// SPDX-FileCopyrightText: 2026  Amberol contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A persistent cache of song metadata.
//!
//! Reading the tags of a song requires opening and parsing the file, which
//! can be slow on network file systems. We store the metadata we need for
//! each file, together with its modification time and size, so that files
//! that did not change are not read again the next time they are added to
//! the queue.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Instant, UNIX_EPOCH},
};

use gtk::glib;
use log::{debug, warn};
use serde_json::{json, Map, Value};

// Bump this whenever the format, or the meaning of a field, changes
const VERSION: u64 = 1;

/// The cached metadata of a song.
#[derive(Clone, Debug)]
pub struct CachedTags {
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
    pub duration: u64,
    pub uuid: Option<String>,
}

#[derive(Debug)]
struct Entry {
    mtime: u64,
    size: u64,
    tags: CachedTags,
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

fn get_string(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

impl TagCache {
    pub fn global() -> &'static Mutex<TagCache> {
        static CACHE: OnceLock<Mutex<TagCache>> = OnceLock::new();

        CACHE.get_or_init(|| Mutex::new(TagCache::load()))
    }

    fn load() -> Self {
        let now = Instant::now();
        let path = cache_path();

        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(_) => return TagCache::default(),
        };

        let root: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                warn!("Unable to parse the tag cache {:?}: {}", path, e);
                return TagCache::default();
            }
        };

        if root.get("version").and_then(|v| v.as_u64()) != Some(VERSION) {
            debug!("Ignoring tag cache with a different version");
            return TagCache::default();
        }

        let mut entries = HashMap::new();
        if let Some(songs) = root.get("songs").and_then(|v| v.as_object()) {
            for (uri, value) in songs {
                let Some(obj) = value.as_object() else {
                    continue;
                };
                let (Some(mtime), Some(size), Some(duration)) = (
                    obj.get("mtime").and_then(|v| v.as_u64()),
                    obj.get("size").and_then(|v| v.as_u64()),
                    obj.get("duration").and_then(|v| v.as_u64()),
                ) else {
                    continue;
                };

                entries.insert(
                    uri.clone(),
                    Entry {
                        mtime,
                        size,
                        tags: CachedTags {
                            artist: get_string(obj, "artist"),
                            title: get_string(obj, "title"),
                            album: get_string(obj, "album"),
                            duration,
                            uuid: get_string(obj, "uuid"),
                        },
                    },
                );
            }
        }

        debug!(
            "Loaded {} entries from the tag cache in {} ms",
            entries.len(),
            now.elapsed().as_millis()
        );

        TagCache {
            entries,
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

    /// Writes the cache to disk, if anything changed.
    ///
    /// This is a blocking operation, and is meant to be called from a
    /// worker thread.
    pub fn save(&mut self) {
        if !self.modified {
            return;
        }

        let now = Instant::now();

        let songs: Map<String, Value> = self
            .entries
            .iter()
            .map(|(uri, e)| {
                (
                    uri.clone(),
                    json!({
                        "mtime": e.mtime,
                        "size": e.size,
                        "artist": e.tags.artist,
                        "title": e.tags.title,
                        "album": e.tags.album,
                        "duration": e.tags.duration,
                        "uuid": e.tags.uuid,
                    }),
                )
            })
            .collect();
        let root = json!({ "version": VERSION, "songs": songs });

        let path = cache_path();
        let Some(dir) = path.parent() else {
            return;
        };
        glib::mkdir_with_parents(dir, 0o755);

        // Write to a temporary file first, and then move it into place, so
        // that a crash cannot leave a partially written cache behind
        let tmp_path = dir.join(format!("tags.json.{}.tmp", glib::random_int()));
        let res = serde_json::to_vec(&root)
            .map_err(|e| e.to_string())
            .and_then(|bytes| fs::write(&tmp_path, bytes).map_err(|e| e.to_string()))
            .and_then(|_| fs::rename(&tmp_path, &path).map_err(|e| e.to_string()));

        match res {
            Ok(_) => {
                self.modified = false;
                debug!(
                    "Saved {} entries to the tag cache in {} ms",
                    self.entries.len(),
                    now.elapsed().as_millis()
                );
            }
            Err(e) => {
                warn!("Unable to save the tag cache {:?}: {}", path, e);
                let _ = fs::remove_file(&tmp_path);
            }
        }
    }
}
