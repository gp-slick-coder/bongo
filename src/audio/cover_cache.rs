// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};

use gtk::{gdk, gio, glib, prelude::*};
use lofty::{prelude::TaggedFileExt, probe::Probe};
use log::{debug, warn};
use once_cell::sync::OnceCell;
use sha2::{Digest, Sha256};

use crate::utils;

#[derive(Clone, Debug)]
pub struct CoverArt {
    texture: gdk::Texture,
    uuid: String,
    // The palette is only needed for the current song, so we compute it
    // on first use; it is shared by all songs using the same cover
    palette: Arc<OnceLock<Option<Vec<gdk::RGBA>>>>,
}

impl CoverArt {
    pub fn texture(&self) -> &gdk::Texture {
        self.texture.as_ref()
    }

    pub fn uuid(&self) -> &str {
        &self.uuid
    }

    pub fn palette(&self) -> Option<&Vec<gdk::RGBA>> {
        self.palette
            .get_or_init(|| utils::load_palette(&self.texture))
            .as_ref()
    }
}

#[derive(Debug)]
pub struct CoverCache {
    entries: HashMap<String, CoverArt>,
    // The UUIDs of covers we tried to load, and found no cover art for
    missing: HashSet<String>,
    // The external cover file found in each folder, if any
    folders: HashMap<PathBuf, Option<PathBuf>>,
}

impl CoverCache {
    pub fn global() -> &'static Mutex<CoverCache> {
        static CACHE: OnceCell<Mutex<CoverCache>> = OnceCell::new();

        CACHE.get_or_init(|| {
            let c = CoverCache::new();
            Mutex::new(c)
        })
    }

    fn new() -> Self {
        CoverCache {
            entries: HashMap::new(),
            missing: HashSet::new(),
            folders: HashMap::new(),
        }
    }

    fn add_entry(&mut self, uuid: &str, cover: CoverArt) -> &CoverArt {
        self.entries.entry(uuid.to_string()).or_insert(cover)
    }

    /// Looks for a cover file (e.g. `cover.jpg`) in `folder`.
    ///
    /// The result is remembered for each folder, so that we only look
    /// once, instead of once per song; this matters on network file
    /// systems, where every lookup is a round trip.
    ///
    /// Two threads may look at the same folder at the same time, before
    /// either has stored its result; this only costs a few lookups, and
    /// both find the same file.
    fn find_folder_cover(folder: &Path) -> Option<PathBuf> {
        if let Some(res) = CoverCache::global().lock().unwrap().folders.get(folder) {
            return res.clone();
        }

        const NAMES: [&str; 8] = [
            "Cover.jpg",
            "Cover.png",
            "cover.jpg",
            "cover.png",
            "Folder.jpg",
            "Folder.png",
            "folder.jpg",
            "folder.png",
        ];

        let res = NAMES.iter().map(|n| folder.join(n)).find(|f| {
            debug!("Looking for external cover file: {:?}", f);
            f.is_file()
        });

        CoverCache::global()
            .lock()
            .unwrap()
            .folders
            .insert(folder.to_path_buf(), res.clone());

        res
    }

    fn load_cover_art(tag: &lofty::tag::Tag, path: Option<&Path>) -> Option<glib::Bytes> {
        if let Some(picture) = tag.get_picture_type(lofty::picture::PictureType::CoverFront) {
            debug!("Found CoverFront");
            return Some(glib::Bytes::from(picture.data()));
        } else {
            // If we don't have a CoverFront picture, we fall back to Other
            // and BandLogo types
            for picture in tag.pictures() {
                let cover_art = match picture.pic_type() {
                    lofty::picture::PictureType::Other => Some(glib::Bytes::from(picture.data())),
                    lofty::picture::PictureType::BandLogo => {
                        Some(glib::Bytes::from(picture.data()))
                    }
                    _ => None,
                };

                if cover_art.is_some() {
                    debug!("Found fallback");
                    return cover_art;
                }
            }
        }

        // We always favour the cover art in the song metadata because it's going
        // to be in a hot cache; looking for a separate file will blow a bunch of
        // caches out of the water, which will slow down loading the song into the
        // playlist model
        if let Some(cover_file) = path.and_then(Self::find_folder_cover) {
            let f = gio::File::for_path(&cover_file);
            if let Ok((res, _)) = f.load_bytes(None::<&gio::Cancellable>) {
                debug!("Loading cover from external cover file {:?}", &cover_file);
                return Some(res);
            }
        }

        debug!("No cover art");

        None
    }

    /// Computes the identifier used to share cover data between songs.
    ///
    /// We use the album and artist to ensure we share the same cover data
    /// for every track in the album; if we don't have an album, we use the
    /// file name.
    pub fn cover_uuid(path: &Path, tag: &lofty::tag::Tag) -> String {
        let mut album_artist = None;
        let mut track_artist = None;
        let mut album = None;

        fn get_text_value(value: &lofty::tag::ItemValue) -> Option<String> {
            match value {
                lofty::tag::ItemValue::Text(s) => Some(s.to_string()),
                _ => None,
            }
        }

        for item in tag.items() {
            match item.key() {
                lofty::prelude::ItemKey::AlbumTitle => album = get_text_value(item.value()),
                lofty::prelude::ItemKey::AlbumArtist => album_artist = get_text_value(item.value()),
                lofty::prelude::ItemKey::TrackArtist => track_artist = get_text_value(item.value()),
                _ => (),
            };
        }

        let mut hasher = Sha256::new();
        if let Some(album) = album {
            hasher.update(&album);

            if let Some(artist) = album_artist {
                hasher.update(&artist);
            } else if let Some(artist) = track_artist {
                hasher.update(&artist);
            }

            if let Some(parent) = path.parent() {
                hasher.update(parent.to_string_lossy().as_bytes());
            }
        } else {
            hasher.update(path.to_string_lossy().as_bytes());
        }

        format!("{:x}", hasher.finalize())
    }

    /// Returns the cover art with the given UUID, if it was loaded already.
    ///
    /// The outer `Option` is `None` if the cover was never loaded; the inner
    /// one is `None` if we know that there is no cover art.
    pub fn lookup_loaded(&self, uuid: &str) -> Option<Option<CoverArt>> {
        if let Some(c) = self.entries.get(uuid) {
            Some(Some(c.clone()))
        } else if self.missing.contains(uuid) {
            Some(None)
        } else {
            None
        }
    }

    /// Loads the cover art with the given UUID from the song at `path`.
    ///
    /// The UUID is computed when reading the song's metadata, see
    /// [`CoverCache::cover_uuid`]. This is a blocking operation: it reads
    /// the file's tags, including the embedded pictures, and decodes the
    /// cover. It is meant to be called from a worker thread, and only takes
    /// the global cache lock briefly.
    ///
    /// The color palette and the cached copy used by MPRIS are created
    /// later, only for the songs that need them.
    pub fn load_for_path(path: &Path, uuid: &str) -> Option<CoverArt> {
        let now = Instant::now();

        let res = Self::read_cover_texture(path).map(|texture| CoverArt {
            texture,
            uuid: uuid.to_string(),
            palette: Arc::default(),
        });

        let mut cache = CoverCache::global().lock().unwrap();
        let res = match res {
            Some(cover) => Some(cache.add_entry(uuid, cover).clone()),
            None => {
                cache.missing.insert(uuid.to_string());
                None
            }
        };

        debug!(
            "Cover for {:?} loading time: {} ms",
            path,
            now.elapsed().as_millis()
        );

        res
    }

    fn read_cover_texture(path: &Path) -> Option<gdk::Texture> {
        let probe = match Probe::open(path) {
            Ok(p) => p,
            Err(e) => {
                warn!("Unable to open {:?} for cover data: {}", path, e);
                return None;
            }
        };

        let tagged_file = match probe.guess_file_type() {
            Ok(probe) => match probe.read() {
                Ok(f) => f,
                Err(e) => {
                    warn!("Unable to read cover data from {:?}: {}", path, e);
                    return None;
                }
            },
            Err(e) => {
                warn!("Unable to open {:?} for cover data: {}", path, e);
                return None;
            }
        };

        // Prefer the primary tag; otherwise, use the first tag that has
        // a picture, or just the first tag
        let tag = tagged_file.primary_tag().or_else(|| {
            tagged_file
                .tags()
                .iter()
                .find(|t| !t.pictures().is_empty())
                .or_else(|| tagged_file.first_tag())
        })?;

        let cover_art = Self::load_cover_art(tag, path.parent())?;
        let cover_pixbuf = utils::load_cover_texture(&cover_art)?;

        Some(gdk::Texture::for_pixbuf(&cover_pixbuf))
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.missing.clear();
        self.folders.clear();
    }
}
