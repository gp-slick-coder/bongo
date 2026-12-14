// SPDX-FileCopyrightText: 2026  Amberol contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A persistent cache of song metadata.
//!
//! Reading the tags of a song requires opening and parsing the file, which
//! can be slow on network file systems. We store the metadata we need for
//! each file, together with its modification time and size, so that files
//! that did not change are not read again the next time they are added to
//! the queue.
//!
//! The cache only grows: entries for files that were moved or deleted are
//! never removed. Each entry takes a few hundred bytes. We deliberately do
//! not check whether files still exist, as that would mean a round trip
//! per file on network file systems, and would drop every entry of a share
//! that is not mounted at the moment.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Instant, UNIX_EPOCH},
};

use gtk::glib;
use log::{debug, warn};
use serde::{Deserialize, Serialize};

use crate::audio::workers::{self, Pool};

// Bump this whenever the format, or the meaning of a field, changes
const VERSION: u64 = 2;

/// The cached metadata of a song.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedTags {
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub duration: u64,
    pub uuid: Option<String>,
    pub cover_uuid: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    mtime: u64,
    size: u64,
    #[serde(flatten)]
    tags: CachedTags,
}

#[derive(Debug, Deserialize)]
struct CacheFile {
    version: u64,
    songs: HashMap<String, Entry>,
}

#[derive(Debug, Default)]
pub struct TagCache {
    entries: HashMap<String, Entry>,
    modified: bool,
}

/// Identifies a version of a file: if either changes, the cached
/// metadata is stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    mtime: u64,
    size: u64,
}

impl FileStamp {
    pub fn for_path(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        let mtime = metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos() as u64;

        Some(FileStamp {
            mtime,
            size: metadata.len(),
        })
    }
}

fn cache_path() -> PathBuf {
    let mut path = glib::user_cache_dir();
    path.push("amberol");
    path.push("tags.json");
    path
}

impl TagCache {
    pub fn global() -> &'static Mutex<TagCache> {
        static CACHE: OnceLock<Mutex<TagCache>> = OnceLock::new();

        CACHE.get_or_init(|| Mutex::new(TagCache::load()))
    }

    fn load() -> Self {
        let now = Instant::now();
        let path = cache_path();

        let Ok(bytes) = fs::read(&path) else {
            return TagCache::default();
        };

        let file: CacheFile = match serde_json::from_slice(&bytes) {
            Ok(f) => f,
            Err(e) => {
                warn!("Unable to parse the tag cache {:?}: {}", path, e);
                return TagCache::default();
            }
        };

        if file.version != VERSION {
            debug!("Ignoring tag cache with a different version");
            return TagCache::default();
        }

        debug!(
            "Loaded {} entries from the tag cache in {} ms",
            file.songs.len(),
            now.elapsed().as_millis()
        );

        TagCache {
            entries: file.songs,
            modified: false,
        }
    }

    /// Returns the cached metadata for `uri`, if the file did not change.
    pub fn lookup(&self, uri: &str, stamp: FileStamp) -> Option<CachedTags> {
        self.entries
            .get(uri)
            .filter(|e| e.mtime == stamp.mtime && e.size == stamp.size)
            .map(|e| e.tags.clone())
    }

    pub fn insert(&mut self, uri: &str, stamp: FileStamp, tags: CachedTags) {
        self.entries.insert(
            uri.to_string(),
            Entry {
                mtime: stamp.mtime,
                size: stamp.size,
                tags,
            },
        );
        self.modified = true;
    }

    /// Writes the cache to disk on a worker thread, if anything changed.
    pub fn save() {
        workers::run(Pool::Serial, || {
            // Serialize under the lock, but write the file after releasing
            // it, so that songs can be read in the meantime
            let bytes = {
                let mut cache = TagCache::global().lock().unwrap();
                if !cache.modified {
                    return;
                }

                #[derive(Serialize)]
                struct CacheFileRef<'a> {
                    version: u64,
                    songs: &'a HashMap<String, Entry>,
                }

                let res = serde_json::to_vec(&CacheFileRef {
                    version: VERSION,
                    songs: &cache.entries,
                });
                match res {
                    Ok(bytes) => {
                        cache.modified = false;
                        bytes
                    }
                    Err(e) => {
                        warn!("Unable to serialize the tag cache: {}", e);
                        return;
                    }
                }
            };

            let now = Instant::now();
            let path = cache_path();
            if let Some(dir) = path.parent() {
                glib::mkdir_with_parents(dir, 0o755);
            }

            match glib::file_set_contents(&path, &bytes) {
                Ok(_) => debug!(
                    "Saved the tag cache ({} bytes) in {} ms",
                    bytes.len(),
                    now.elapsed().as_millis()
                ),
                Err(e) => {
                    warn!("Unable to save the tag cache {:?}: {}", path, e);
                    // Try again next time
                    TagCache::global().lock().unwrap().modified = true;
                }
            }
        });
    }
}
