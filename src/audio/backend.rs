// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{fmt, future::Future, path::PathBuf};

use futures::future::{BoxFuture, FutureExt, Shared};
use gtk::prelude::*;

use crate::audio::Song;

/// Identifies one `load()` or one change of the output.
///
/// It only ever grows. Backends send it back with every event, so that late
/// events of a previous song can be told apart, and dropped.
pub type Session = u64;

/// The cached copy of a cover art, which may still have to be written.
#[derive(Clone)]
pub struct CoverFile {
    uuid: String,
    path: Shared<BoxFuture<'static, Option<PathBuf>>>,
}

impl CoverFile {
    pub fn new(uuid: String, path: impl Future<Output = Option<PathBuf>> + Send + 'static) -> Self {
        Self {
            uuid,
            path: path.boxed().shared(),
        }
    }

    /// Waits for the copy. `None` if there is no cover art after all.
    pub async fn path(&self) -> Option<PathBuf> {
        self.path.clone().await
    }
}

impl PartialEq for CoverFile {
    fn eq(&self, other: &Self) -> bool {
        self.uuid == other.uuid
    }
}

impl fmt::Debug for CoverFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CoverFile").field(&self.uuid).finish()
    }
}

/// What a backend needs to know about a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// In seconds; 0 if it is not known.
    pub duration: u64,
    /// Only set if the backend shows it, see [`Song::cover_file`].
    pub cover: Option<CoverFile>,
}

impl From<&Song> for Track {
    fn from(song: &Song) -> Self {
        Self {
            uri: song.uri(),
            path: song.file().path(),
            title: song.title(),
            artist: song.artist(),
            album: song.album(),
            duration: song.duration(),
            cover: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum BackendEvent {
    /// The position in seconds, and whether it is the result of a seek.
    Position(u64, bool),
    EndOfStream,
    /// The volume was changed by somebody else. It must not be sent back.
    Volume(f64),
    /// The song announced with `set_next()` is playing now.
    NextStarted(String),
    /// Somebody else paused or stopped the output.
    Paused,
    /// Somebody else resumed the output.
    Resumed,
    /// The output does not support the format of the song.
    Unsupported,
    /// The output did not start to play the song.
    Failed,
    /// The output never asked for the song; the value is our port.
    Blocked(u32),
    /// The output does not answer any more.
    Lost,
}

/// Something that plays songs.
pub trait Backend {
    /// Makes this the active backend.
    fn activate(&self, session: Session);
    /// Makes this backend inactive. It must be silent afterwards.
    fn deactivate(&self);

    /// Replaces the current song. Without `play` nothing must be audible.
    fn load(&self, track: Option<Track>, start: u64, play: bool, session: Session);
    fn play(&self);
    fn pause(&self);
    fn stop(&self);
    fn seek(&self, position: u64);
    fn set_volume(&self, volume: f64);

    /// Announces the song after the current one, for gapless playback.
    fn set_next(&self, _track: Option<Track>) {}

    /// Called when the application quits.
    fn shutdown(&self) {}
}
