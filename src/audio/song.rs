// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    fmt::{self, Display, Formatter},
    future::Future,
    path::PathBuf,
    sync::OnceLock,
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
        cover_cache::{CoverArt, CoverCache},
        tag_cache::{CachedTags, FileStamp, TagCache},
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

    pub fn from_uri(uri: &str) -> Self {
        Self::load(uri).unwrap_or_default()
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
                    cover_uuid: None,
                    uuid: tags.uuid,
                    duration: tags.duration,
                    file,
                });
            }
        }

        // We skip the cover art here: decoding it is by far the most
        // expensive part of loading a song, and embedded pictures can be
        // several megabytes each. The cover is loaded on demand instead,
        // see Song::ensure_cover()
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

        let mut artist = None;
        let mut title = None;
        let mut album = None;
        if let Some(tag) = tagged_file.primary_tag() {
            debug!("Found primary tag");
            artist = Some(tag.get_strings(ItemKey::TrackArtist).join(", "));
            title = tag.title().map(|s| s.to_string());
            album = tag.album().map(|s| s.to_string());
        } else {
            warn!("Unable to load primary tag for: {}", uri);
            for tag in tagged_file.tags() {
                debug!("Found tag: {:?}", tag.tag_type());
                artist = Some(tag.get_strings(ItemKey::TrackArtist).join(", "));
                title = tag.title().map(|s| s.to_string());
                album = tag.album().map(|s| s.to_string());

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
            cover_uuid: None,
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
        pub cover_cache_requested: Cell<bool>,
        pub playing: Cell<bool>,
        pub selected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Song {
        const NAME: &'static str = "AmberolSong";
        type Type = super::Song;
    }

    impl ObjectImpl for Song {
        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecString::builder("uri").construct_only().build(),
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
                "uri" => {
                    let obj = self.obj();
                    if let Ok(p) = value.get::<&str>() {
                        self.data.replace(SongData::from_uri(p));
                        obj.notify("artist");
                        obj.notify("title");
                        obj.notify("album");
                        obj.notify("duration");
                        obj.notify("cover");
                    }
                }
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

/// The thread pool used to read song metadata.
///
/// Reading tags is mostly waiting on I/O, which can be slow on network
/// file systems, so we read many files at the same time.
fn song_thread_pool() -> &'static glib::ThreadPool {
    static POOL: OnceLock<glib::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let n_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(4, 16) as u32;
        glib::ThreadPool::shared(Some(n_threads)).expect("Unable to create song thread pool")
    })
}

/// The thread pool used to load cover art.
///
/// Decoding large covers needs a lot of memory, so we limit the number
/// of covers we load at the same time.
fn cover_thread_pool() -> &'static glib::ThreadPool {
    static POOL: OnceLock<glib::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let n_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4) as u32;
        glib::ThreadPool::shared(Some(n_threads)).expect("Unable to create cover thread pool")
    })
}

glib::wrapper! {
    pub struct Song(ObjectSubclass<imp::Song>);
}

impl Song {
    pub fn new(uri: &str) -> Self {
        glib::Object::builder::<Self>().property("uri", uri).build()
    }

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
        let task = song_thread_pool().push_future(move || SongData::load(&uri));

        async move {
            match task {
                Ok(task) => match task.await {
                    Ok(data) => data.map(Song::from_data),
                    Err(_) => {
                        warn!("Song loading task panicked");
                        None
                    }
                },
                Err(e) => {
                    warn!("Unable to schedule song loading: {}", e);
                    None
                }
            }
        }
    }

    /// Writes the song metadata cache to disk, on a worker thread.
    pub fn save_tag_cache() {
        if let Err(e) = song_thread_pool().push(|| TagCache::global().lock().unwrap().save()) {
            warn!("Unable to schedule saving the tag cache: {}", e);
        }
    }

    pub fn from_uri(uri: &str) -> Result<Song, &'static str> {
        let res = Song::new(uri);
        if res.equals(&Song::default()) {
            Err("Invalid song")
        } else {
            Ok(res)
        }
    }

    pub fn empty() -> Self {
        glib::Object::new()
    }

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
    /// expensive part of reading a song. Once loaded, the `cover` property
    /// is notified.
    fn ensure_cover(&self) {
        let imp = self.imp();
        if imp.cover_requested.replace(true) {
            return;
        }

        let path = {
            let data = imp.data.borrow();
            // Songs without a UUID are either empty or invalid
            if data.uuid().is_none() || data.cover_art.is_some() {
                return;
            }
            match data.file().path() {
                Some(p) => p,
                None => return,
            }
        };

        let pool = cover_thread_pool();
        let task = match pool.push_future(move || CoverCache::load_for_path(&path)) {
            Ok(task) => task,
            Err(e) => {
                warn!("Unable to schedule cover loading: {}", e);
                return;
            }
        };

        let song = self.downgrade();
        glib::spawn_future_local(async move {
            let res = match task.await {
                Ok(res) => res,
                Err(_) => {
                    warn!("Cover loading task panicked");
                    return;
                }
            };

            if let (Some(song), Some((cover_art, cover_uuid))) = (song.upgrade(), res) {
                {
                    let mut data = song.imp().data.borrow_mut();
                    data.cover_art = Some(cover_art);
                    data.cover_uuid = Some(cover_uuid);
                }
                song.notify("cover");
            }
        });
    }

    pub fn cover_texture(&self) -> Option<gdk::Texture> {
        self.ensure_cover();
        self.imp().data.borrow().cover_texture().cloned()
    }

    pub fn cover_color(&self) -> Option<gdk::RGBA> {
        self.ensure_cover();
        self.imp().data.borrow().cover_palette().map(|p| p[0])
    }

    pub fn cover_palette(&self) -> Option<Vec<gdk::RGBA>> {
        self.ensure_cover();
        self.imp().data.borrow().cover_palette().cloned()
    }

    pub fn cover_uuid(&self) -> Option<String> {
        self.imp().data.borrow().cover_uuid().map(|s| s.to_string())
    }

    /// Returns the path of a cached copy of the cover art.
    ///
    /// The copy is only created when it is first asked for, on a worker
    /// thread; until it exists this returns `None`, and the `cover`
    /// property is notified once it has been written.
    pub fn cover_cache(&self) -> Option<PathBuf> {
        self.ensure_cover();

        let (uuid, texture) = {
            let data = self.imp().data.borrow();
            let cover = data.cover_art.as_ref()?;
            (cover.uuid().to_string(), cover.texture().clone())
        };

        let path = utils::cover_cache_path(&uuid);
        if path.exists() {
            return Some(path);
        }

        if self.imp().cover_cache_requested.replace(true) {
            return None;
        }

        let task = match cover_thread_pool()
            .push_future(move || utils::cache_cover_art(&uuid, &texture))
        {
            Ok(task) => task,
            Err(e) => {
                warn!("Unable to schedule cover caching: {}", e);
                return None;
            }
        };

        let song = self.downgrade();
        glib::spawn_future_local(async move {
            if let (Some(song), Ok(Some(_))) = (song.upgrade(), task.await) {
                song.notify("cover");
            }
        });

        None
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
