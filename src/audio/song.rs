// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fmt::{self, Display, Formatter},
    future::Future,
    path::PathBuf,
    time::Instant,
};

use glib::{ParamSpec, ParamSpecBoolean, ParamSpecObject, ParamSpecString, ParamSpecUInt, Value};
use gtk::{gdk, gio, glib, prelude::*, subclass::prelude::*};
use itertools::Itertools;
use lofty::{
    config::ParseOptions,
    prelude::{Accessor, TaggedFileExt},
    probe::Probe,
    tag::ItemKey,
};
use log::{debug, warn};
use once_cell::sync::Lazy;
use sha2::{Digest, Sha256};

use crate::{
    audio::{
        backend::CoverFile,
        cover_cache::{CoverArt, CoverCache},
        tag_cache::{CachedTags, FileStamp, TagCache},
        workers::{self, Pool},
    },
    i18n::i18n,
    utils,
};

#[derive(Debug, Clone)]
pub struct SongData {
    artist: Option<String>,
    title: Option<String>,
    album: Option<String>,
    cover_art: Option<CoverArt>,
    cover_uuid: Option<String>,
    uuid: Option<String>,
    duration: u64,
    file: gio::File,
}

impl SongData {
    pub fn artist(&self) -> Option<&str> {
        self.artist.as_deref()
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn album(&self) -> Option<&str> {
        self.album.as_deref()
    }

    pub fn uuid(&self) -> Option<&str> {
        self.uuid.as_deref()
    }

    pub fn cover_uuid(&self) -> Option<&str> {
        self.cover_uuid.as_deref()
    }

    pub fn duration(&self) -> u64 {
        self.duration
    }

    pub fn cover_texture(&self) -> Option<&gdk::Texture> {
        if let Some(cover) = &self.cover_art {
            return Some(cover.texture());
        }

        None
    }

    pub fn cover_palette(&self) -> Option<&Vec<gdk::RGBA>> {
        self.cover_art.as_ref().and_then(|c| c.palette())
    }

    /// Reads the song's metadata, without the cover art.
    ///
    /// This is a blocking operation, and can be called from any thread.
    /// Returns `None` if the file is not a song we can read.
    pub fn load(uri: &str) -> Option<Self> {
        let now = Instant::now();

        let file = gio::File::for_uri(uri);
        let path = match file.path() {
            Some(p) => p,
            None => {
                warn!("Unable to find local path for {}", uri);
                return None;
            }
        };

        let (mime_type, _) = gio::content_type_guess(Some(&path), None);
        if !mime_type.starts_with("audio") || mime_type.ends_with("x-mpegurl") {
            return None;
        }

        // Files that did not change since we last read them don't need
        // to be read again
        let stamp = FileStamp::for_path(&path);
        if let Some(stamp) = stamp {
            let cached = TagCache::global().lock().unwrap().lookup(uri, stamp);
            if let Some(tags) = cached {
                debug!("Using cached tags for {}", uri);
                return Some(SongData {
                    artist: tags.artist,
                    title: tags.title,
                    album: tags.album,
                    cover_art: None,
                    cover_uuid: tags.cover_uuid,
                    uuid: tags.uuid,
                    duration: tags.duration,
                    file,
                });
            }
        }

        // We skip the cover art here: decoding it is by far the most
        // expensive part of loading a song, and embedded pictures can be
        // several megabytes each. The cover is loaded on demand instead,
        // see Song::request_cover()
        let file_probe = match Probe::open(&path) {
            Ok(p) => p.options(ParseOptions::new().read_cover_art(false)),
            Err(e) => {
                warn!("Unable to open file {:?}: {}", path, e);
                return None;
            }
        };

        let tagged_file = match file_probe.guess_file_type() {
            Ok(t) => match t.read() {
                Ok(f) => f,
                Err(e) => {
                    warn!("Unable to read parsed file {:?}: {}", path, e);
                    return None;
                }
            },
            Err(e) => {
                warn!("Unable to parse file type {:?}: {}", path, e);
                return None;
            }
        };

        // The cover UUID is computed from the same tag as the metadata, so
        // that the cover can be found in the cache without reading the
        // file again
        let mut artist = None;
        let mut title = None;
        let mut album = None;
        let mut cover_uuid = None;
        if let Some(tag) = tagged_file.primary_tag() {
            debug!("Found primary tag");
            artist = Some(tag.get_strings(ItemKey::TrackArtist).join(", "));
            title = tag.title().map(|s| s.to_string());
            album = tag.album().map(|s| s.to_string());
            cover_uuid = Some(CoverCache::cover_uuid(&path, tag));
        } else {
            warn!("Unable to load primary tag for: {}", uri);
            for tag in tagged_file.tags() {
                debug!("Found tag: {:?}", tag.tag_type());
                artist = Some(tag.get_strings(ItemKey::TrackArtist).join(", "));
                title = tag.title().map(|s| s.to_string());
                album = tag.album().map(|s| s.to_string());
                cover_uuid = Some(CoverCache::cover_uuid(&path, tag));

                if artist.is_some() && title.is_some() {
                    break;
                }
            }
        };

        let uuid = match file.query_info(
            "standard::display-name",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        ) {
            Ok(info) => {
                let mut hasher = Sha256::new();

                hasher.update(info.display_name().as_str());

                if let Some(ref artist) = artist {
                    hasher.update(artist);
                }
                if let Some(ref title) = title {
                    hasher.update(title);
                }
                if let Some(ref album) = album {
                    hasher.update(album);
                }

                Some(format!("{:x}", hasher.finalize()))
            }
            _ => None,
        };

        let properties = lofty::prelude::AudioFile::properties(&tagged_file);
        let duration = properties.duration().as_secs();

        if let Some(stamp) = stamp {
            TagCache::global().lock().unwrap().insert(
                uri,
                stamp,
                CachedTags {
                    artist: artist.clone(),
                    title: title.clone(),
                    album: album.clone(),
                    duration,
                    uuid: uuid.clone(),
                    cover_uuid: cover_uuid.clone(),
                },
            );
        }

        debug!(
            "Song {:?} ('{:?}') loading time: {} ms",
            &uuid,
            &title,
            now.elapsed().as_millis()
        );

        Some(SongData {
            artist,
            title,
            album,
            cover_art: None,
            cover_uuid,
            uuid,
            duration,
            file,
        })
    }

    pub fn uri(&self) -> String {
        self.file.uri().to_string()
    }

    pub fn file(&self) -> gio::File {
        self.file.clone()
    }
}

impl Default for SongData {
    fn default() -> Self {
        SongData {
            artist: Some("Invalid Artist".to_string()),
            title: Some("Invalid Title".to_string()),
            album: Some("Invalid Album".to_string()),
            cover_art: None,
            cover_uuid: None,
            uuid: None,
            duration: 0,
            file: gio::File::for_path("/does-not-exist"),
        }
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub struct Song {
        pub data: RefCell<SongData>,
        pub cover_requested: Cell<bool>,
        pub playing: Cell<bool>,
        pub selected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Song {
        const NAME: &'static str = "BongoSong";
        type Type = super::Song;
    }

    impl ObjectImpl for Song {
        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecString::builder("uri").read_only().build(),
                    ParamSpecString::builder("artist").read_only().build(),
                    ParamSpecString::builder("title").read_only().build(),
                    ParamSpecString::builder("album").read_only().build(),
                    ParamSpecUInt::builder("duration").read_only().build(),
                    ParamSpecObject::builder::<gdk::Texture>("cover")
                        .read_only()
                        .build(),
                    ParamSpecBoolean::builder("playing").build(),
                    ParamSpecBoolean::builder("selected").build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "playing" => {
                    let p = value.get::<bool>().expect("Value must be a boolean");
                    self.playing.set(p);
                }
                "selected" => {
                    let p = value.get::<bool>().expect("Value must be a boolean");
                    self.selected.set(p);
                }
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            let obj = self.obj();
            match pspec.name() {
                "artist" => obj.artist().to_value(),
                "title" => obj.title().to_value(),
                "album" => obj.album().to_value(),
                "duration" => obj.duration().to_value(),
                "uri" => obj.uri().to_value(),
                "cover" => obj.cover_texture().to_value(),
                "playing" => self.playing.get().to_value(),
                "selected" => self.selected.get().to_value(),
                _ => unimplemented!(),
            }
        }
    }
}

thread_local! {
    // The songs waiting for a cover that is being loaded, by cover UUID
    static PENDING_COVERS: RefCell<HashMap<String, Vec<glib::WeakRef<Song>>>> =
        RefCell::new(HashMap::new());
}

glib::wrapper! {
    pub struct Song(ObjectSubclass<imp::Song>);
}

impl Song {
    fn from_data(data: SongData) -> Self {
        let song = Self::empty();
        song.imp().data.replace(data);
        song
    }

    /// Starts reading the song at `uri` on a worker thread.
    ///
    /// The work is scheduled immediately, so many songs can be read in
    /// parallel; the returned future resolves on the calling thread's main
    /// context, with `None` if the file is not a song we can read.
    pub fn load_async(uri: String) -> impl Future<Output = Option<Song>> {
        let task = workers::spawn(Pool::Songs, move || SongData::load(&uri));

        async move { task.await.flatten().map(Song::from_data) }
    }

    /// Writes the song metadata cache to disk, on a worker thread.
    pub fn save_tag_cache() {
        TagCache::save();
    }

    #[cfg(test)]
    pub fn for_uri(uri: &str) -> Self {
        Self::from_data(SongData {
            file: gio::File::for_uri(uri),
            ..Default::default()
        })
    }

    #[cfg(test)]
    pub fn for_test(uri: &str, uuid: &str, duration: u64) -> Self {
        Self::from_data(SongData {
            file: gio::File::for_uri(uri),
            uuid: Some(uuid.to_string()),
            duration,
            ..Default::default()
        })
    }

    pub fn empty() -> Self {
        glib::Object::new()
    }

    /// Whether two songs are the same song.
    ///
    /// Songs are equal if they have the same UUID or, if either has no
    /// UUID, the same URI. [`SongKeys`] must follow the same rules.
    pub fn equals(&self, other: &Self) -> bool {
        if self.uuid().is_some() && other.uuid().is_some() {
            self.uuid() == other.uuid()
        } else {
            self.uri() == other.uri()
        }
    }

    pub fn uri(&self) -> String {
        self.imp().data.borrow().uri()
    }

    pub fn artist(&self) -> String {
        match self.imp().data.borrow().artist() {
            Some(artist) => artist.to_string(),
            None => i18n("Unknown artist"),
        }
    }

    pub fn title(&self) -> String {
        match self.imp().data.borrow().title() {
            Some(title) => title.to_string(),
            None => i18n("Unknown title"),
        }
    }

    pub fn album(&self) -> String {
        match self.imp().data.borrow().album() {
            Some(album) => album.to_string(),
            None => i18n("Unknown album"),
        }
    }

    /// Starts loading the cover art in the background, unless it has
    /// already been loaded or requested.
    ///
    /// The cover is not loaded when the song is created, as it is the most
    /// expensive part of reading a song; whoever shows the cover asks for
    /// it. Once loaded, the `cover` property is notified. Songs sharing the
    /// same cover (e.g. the tracks of an album) share a single load.
    pub fn request_cover(&self) {
        let imp = self.imp();
        if imp.cover_requested.replace(true) {
            return;
        }

        let (path, uuid) = {
            let data = imp.data.borrow();
            if data.cover_art.is_some() {
                return;
            }
            match (data.file().path(), data.cover_uuid()) {
                (Some(p), Some(u)) => (p, u.to_string()),
                _ => return,
            }
        };

        // The cover may already be loaded for another song
        let loaded = CoverCache::global().lock().unwrap().lookup_loaded(&uuid);
        if let Some(cover) = loaded {
            if let Some(cover) = cover {
                self.set_cover_art(cover);
            }
            return;
        }

        // The cover may be loading for another song already
        let first = PENDING_COVERS.with_borrow_mut(|pending| {
            let waiting = pending.entry(uuid.clone()).or_default();
            waiting.push(self.downgrade());
            waiting.len() == 1
        });
        if !first {
            return;
        }

        let task = workers::spawn(Pool::Covers, {
            let uuid = uuid.clone();
            move || CoverCache::load_for_path(&path, &uuid)
        });

        glib::spawn_future_local(async move {
            let cover = task.await.flatten();
            let waiting = PENDING_COVERS
                .with_borrow_mut(|pending| pending.remove(&uuid))
                .unwrap_or_default();

            if let Some(cover) = cover {
                for song in waiting.iter().filter_map(|s| s.upgrade()) {
                    song.set_cover_art(cover.clone());
                }
            }
        });
    }

    fn set_cover_art(&self, cover: CoverArt) {
        self.imp().data.borrow_mut().cover_art = Some(cover);
        self.notify("cover");
    }

    pub fn cover_texture(&self) -> Option<gdk::Texture> {
        self.imp().data.borrow().cover_texture().cloned()
    }

    pub fn cover_color(&self) -> Option<gdk::RGBA> {
        self.imp().data.borrow().cover_palette().map(|p| p[0])
    }

    pub fn cover_palette(&self) -> Option<Vec<gdk::RGBA>> {
        self.imp().data.borrow().cover_palette().cloned()
    }

    pub fn cover_uuid(&self) -> Option<String> {
        self.imp().data.borrow().cover_uuid().map(|s| s.to_string())
    }

    /// Returns the path of the cached copy of the cover art, if it exists.
    ///
    /// See [`Song::cover_file`] to create it.
    pub fn cover_cache(&self) -> Option<PathBuf> {
        let path = utils::cover_cache_path(self.imp().data.borrow().cover_uuid()?);
        path.exists().then_some(path)
    }

    /// Loads the cover art, if it is not loaded yet, and writes a copy of it
    /// into the cache directory, so that it can be referenced by URI.
    ///
    /// This starts right away, on a worker thread. The result can be awaited
    /// on any thread. `None` if we already know that there is no cover art.
    pub fn cover_file(&self) -> Option<CoverFile> {
        let data = self.imp().data.borrow();
        let uuid = data.cover_uuid()?.to_string();
        let texture = data.cover_texture().cloned();
        let path = data.file().path()?;

        let known = CoverCache::global().lock().unwrap().lookup_loaded(&uuid);
        if texture.is_none() && matches!(known, Some(None)) {
            return None;
        }
        let texture = texture.or_else(|| Some(known??.texture().clone()));

        let task = workers::spawn(Pool::Covers, {
            let uuid = uuid.clone();
            move || {
                let cached = utils::cover_cache_path(&uuid);
                if cached.exists() {
                    return Some(cached);
                }
                let texture = match texture {
                    Some(texture) => texture,
                    None => CoverCache::load_for_path(&path, &uuid)?.texture().clone(),
                };
                utils::cache_cover_art(&uuid, &texture)
            }
        });
        Some(CoverFile::new(uuid, async move { task.await.flatten() }))
    }

    pub fn duration(&self) -> u64 {
        self.imp().data.borrow().duration()
    }

    pub fn playing(&self) -> bool {
        self.imp().playing.get()
    }

    pub fn set_playing(&self, playing: bool) {
        let was_playing = self.imp().playing.replace(playing);
        if was_playing != playing {
            self.notify("playing");
        }
    }

    pub fn selected(&self) -> bool {
        self.imp().selected.get()
    }

    pub fn set_selected(&self, selected: bool) {
        let was_selected = self.imp().selected.replace(selected);
        if was_selected != selected {
            self.notify("selected");
        }
    }

    pub fn uuid(&self) -> Option<String> {
        self.imp().data.borrow().uuid().map(|s| s.to_string())
    }

    pub fn search_key(&self) -> String {
        format!("{} {} {}", self.artist(), self.album(), self.title())
    }

    pub fn file(&self) -> gio::File {
        self.imp().data.borrow().file()
    }
}

impl Default for Song {
    fn default() -> Self {
        Self::empty()
    }
}

impl Display for Song {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        write!(
            f,
            "Song {{ uuid: {}, uri: {}, artist: '{}', title: '{}' }}",
            self.uuid().unwrap(),
            self.uri(),
            self.artist(),
            self.title()
        )
    }
}

/// The keys of a set of songs, to check many songs for duplicates without
/// going through the whole set each time.
///
/// This follows the same rules as [`Song::equals`].
#[derive(Debug, Default)]
pub struct SongKeys {
    uuids: HashSet<String>,
    uris: HashSet<String>,
    uris_without_uuid: HashSet<String>,
}

impl SongKeys {
    pub fn insert(&mut self, song: &Song) {
        let uri = song.uri();
        match song.uuid() {
            Some(uuid) => {
                self.uuids.insert(uuid);
            }
            None => {
                self.uris_without_uuid.insert(uri.clone());
            }
        }
        self.uris.insert(uri);
    }

    /// Whether the set contains a song equal to `song`.
    pub fn contains(&self, song: &Song) -> bool {
        let uri = song.uri();
        match song.uuid() {
            Some(uuid) => self.uuids.contains(&uuid) || self.uris_without_uuid.contains(&uri),
            None => self.uris.contains(&uri),
        }
    }
}
