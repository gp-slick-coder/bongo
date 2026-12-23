// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes sense of the state a renderer reports.

/// How long a renderer may take to follow a request, in seconds. Until then,
/// a state that contradicts the request does not mean anything.
const SETTLE_TIME: f64 = 3.0;
/// How long a renderer may take to start a song.
const START_TIME: f64 = 10.0;
/// A song that stops this close to its end has ended.
const END_MARGIN: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransportState {
    Playing,
    Paused,
    Stopped,
    Transitioning,
}

impl TransportState {
    pub fn parse(state: &str) -> Self {
        match state {
            "PLAYING" => Self::Playing,
            "PAUSED_PLAYBACK" => Self::Paused,
            "STOPPED" | "NO_MEDIA_PRESENT" => Self::Stopped,
            _ => Self::Transitioning,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    None,
    /// The song plays for the first time.
    Started,
    /// The song did not start in time.
    NotStarted,
    Ended,
    /// The next song started without a gap.
    NextStarted,
    PausedOutside,
    ResumedOutside,
    StoppedOutside,
    /// Somebody else plays something on the renderer.
    TakenOver,
}

/// Follows one song on the renderer. All times are in seconds.
///
/// Songs are recognised by the token in their URL, because some renderers
/// change the way a URL is written.
#[derive(Debug)]
pub struct Tracker {
    token: String,
    next: Option<String>,
    /// Songs that were announced as the next one, and then replaced
    replaced: Vec<String>,
    duration: f64,
    started: bool,
    playing: bool,
    position: f64,
    /// When `position` was right
    updated: f64,
    /// When the last request was made
    requested: f64,
}

impl Tracker {
    pub fn new(token: String, duration: u64, now: f64) -> Self {
        Self {
            token,
            next: None,
            replaced: Vec::new(),
            duration: duration as f64,
            started: false,
            playing: true,
            position: 0.0,
            updated: now,
            requested: now,
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn next(&self) -> Option<&str> {
        self.next.as_deref()
    }

    pub fn set_next(&mut self, token: Option<String>) {
        self.replaced.extend(self.next.take());
        self.next = token;
    }

    pub fn started(&self) -> bool {
        self.started
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Called after asking the renderer to play or to pause.
    pub fn set_playing(&mut self, playing: bool, now: f64) {
        self.position = self.position(now);
        self.updated = now;
        self.playing = playing;
        self.requested = now;
    }

    /// Called after asking the renderer to seek.
    pub fn seek(&mut self, position: f64, now: f64) {
        self.position = position;
        self.updated = now;
        self.requested = now;
    }

    /// The position, advanced since the renderer last reported it.
    pub fn position(&self, now: f64) -> f64 {
        let mut position = self.position;
        if self.started && self.playing {
            position += (now - self.updated).max(0.0);
        }
        if self.duration > 0.0 {
            position = position.min(self.duration);
        }
        position
    }

    pub fn update(
        &mut self,
        state: TransportState,
        uri: &str,
        position: Option<u64>,
        now: f64,
    ) -> Change {
        use TransportState::*;

        let settled = now - self.requested > SETTLE_TIME;

        if !uri.is_empty() && !uri.contains(&self.token) {
            let is_next = self.next.as_deref().is_some_and(|t| uri.contains(t));
            if is_next && self.started && state != Stopped {
                return Change::NextStarted;
            }
            if is_next || self.replaced.iter().any(|t| uri.contains(t.as_str())) {
                return if self.started {
                    Change::Ended
                } else {
                    self.not_started(now)
                };
            }
            // Before the start, this is still the song from before
            return if self.started {
                Change::TakenOver
            } else {
                self.not_started(now)
            };
        }

        match state {
            Transitioning if self.started => Change::None,
            Transitioning => self.not_started(now),
            Playing => {
                let first = !self.started;
                if first {
                    self.started = true;
                    self.updated = now;
                }
                if let Some(position) = position.map(|p| p as f64) {
                    // Right after a seek, some renderers report the old position
                    let expected = self.position(now);
                    // The renderer reports whole seconds: only correct ours
                    // if it is wrong, so it does not jump back and forth
                    let wrong = position > expected + 0.5 || position + 1.5 < expected;
                    if first || (wrong && settled) {
                        self.position = position;
                        self.updated = now;
                    }
                }
                if first {
                    Change::Started
                } else if !self.playing && settled {
                    self.set_playing(true, now);
                    Change::ResumedOutside
                } else {
                    Change::None
                }
            }
            Paused => {
                if self.started && self.playing && settled {
                    self.set_playing(false, now);
                    Change::PausedOutside
                } else if self.started {
                    Change::None
                } else {
                    self.not_started(now)
                }
            }
            Stopped if !self.started => {
                // Very short songs can end before we ever see them playing
                let elapsed = now - self.requested;
                if self.duration > 0.0 && self.duration <= END_MARGIN && elapsed > END_MARGIN + 1.0
                {
                    Change::Ended
                } else {
                    self.not_started(now)
                }
            }
            Stopped => {
                // The position is the one from before: many renderers reset
                // it to 0 when they stop
                let at_end =
                    self.duration <= 0.0 || self.position(now) + END_MARGIN >= self.duration;
                if self.playing && at_end {
                    Change::Ended
                } else if self.playing && !settled {
                    Change::None
                } else {
                    Change::StoppedOutside
                }
            }
        }
    }

    fn not_started(&self, now: f64) -> Change {
        if now - self.requested > START_TIME {
            Change::NotStarted
        } else {
            Change::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TransportState::*, *};

    const URL: &str = "http://192.168.0.2:8099/one/song.flac";
    const NEXT: &str = "http://192.168.0.2:8099/two/song.flac";

    /// A 100 s song that started to play at 1 s.
    fn started() -> Tracker {
        let mut t = Tracker::new("one".to_string(), 100, 0.0);
        assert_eq!(t.update(Playing, URL, Some(0), 1.0), Change::Started);
        t
    }

    #[test]
    fn end_of_song() {
        let mut t = started();
        assert_eq!(t.update(Playing, URL, Some(97), 98.0), Change::None);
        // The position is reset to 0
        assert_eq!(t.update(Stopped, URL, Some(0), 99.0), Change::Ended);
    }

    #[test]
    fn stopped_before_the_start() {
        let mut t = Tracker::new("one".to_string(), 100, 0.0);
        assert_eq!(t.update(Stopped, URL, Some(0), 0.5), Change::None);
        assert_eq!(t.update(Stopped, "", None, 1.0), Change::None);
        assert_eq!(t.update(Playing, "http://old", Some(9), 1.5), Change::None);
        assert_eq!(t.update(Transitioning, URL, None, 2.0), Change::None);
        assert!(!t.started());
        assert_eq!(t.update(Playing, URL, Some(0), 3.0), Change::Started);
    }

    #[test]
    fn never_starts() {
        for state in [Stopped, Transitioning, Paused] {
            let mut t = Tracker::new("one".to_string(), 100, 0.0);
            assert_eq!(t.update(state, URL, None, 9.0), Change::None);
            assert_eq!(t.update(state, URL, None, 10.5), Change::NotStarted);
        }
    }

    #[test]
    fn very_short_song() {
        let mut t = Tracker::new("one".to_string(), 1, 0.0);
        assert_eq!(t.update(Stopped, URL, None, 1.0), Change::None);
        assert_eq!(t.update(Stopped, URL, None, 5.0), Change::Ended);
    }

    #[test]
    fn stopped_outside() {
        let mut t = started();
        assert_eq!(t.update(Playing, URL, Some(50), 51.0), Change::None);
        assert_eq!(
            t.update(Stopped, URL, Some(0), 52.0),
            Change::StoppedOutside
        );
        assert_eq!(t.position(52.0), 51.0);
    }

    #[test]
    fn paused_and_resumed_outside() {
        let mut t = started();
        assert_eq!(t.update(Paused, URL, Some(9), 10.0), Change::PausedOutside);
        assert_eq!(t.update(Paused, URL, Some(9), 20.0), Change::None);
        assert_eq!(t.position(30.0), 9.0);
        assert_eq!(
            t.update(Playing, URL, Some(9), 30.0),
            Change::ResumedOutside
        );
        assert_eq!(t.position(31.0), 10.0);
    }

    #[test]
    fn slow_to_follow() {
        let mut t = started();
        t.set_playing(false, 10.0);
        assert_eq!(t.update(Playing, URL, Some(9), 10.5), Change::None);
        assert_eq!(t.update(Paused, URL, Some(9), 11.5), Change::None);
        t.set_playing(true, 20.0);
        assert_eq!(t.update(Paused, URL, Some(9), 20.5), Change::None);
    }

    #[test]
    fn seek_ignores_the_old_position() {
        let mut t = started();
        t.seek(80.0, 10.0);
        t.update(Playing, URL, Some(9), 11.0);
        assert_eq!(t.position(11.0), 81.0);
        t.update(Playing, URL, Some(70), 15.0);
        assert_eq!(t.position(15.0), 70.0);
        // Close to the end after a seek
        t.seek(99.0, 16.0);
        assert_eq!(t.update(Stopped, URL, Some(0), 17.0), Change::Ended);
    }

    #[test]
    fn position_is_smooth() {
        let mut t = started();
        for i in 1..50 {
            let now = 1.0 + i as f64 * 1.03;
            t.update(Playing, URL, Some((now - 1.0) as u64), now);
            assert!((t.position(now) - (now - 1.0)).abs() < 0.01);
        }
    }

    #[test]
    fn taken_over() {
        let mut t = started();
        let other = "http://192.168.0.7/radio";
        assert_eq!(t.update(Playing, other, Some(0), 5.0), Change::TakenOver);
    }

    #[test]
    fn gapless() {
        let mut t = started();
        t.set_next(Some("two".to_string()));
        assert_eq!(t.update(Playing, URL, Some(98), 99.0), Change::None);
        assert_eq!(t.update(Playing, NEXT, Some(0), 100.0), Change::NextStarted);

        // The queue changed, but the renderer still plays the old next song
        let mut t = started();
        t.set_next(Some("two".to_string()));
        t.set_next(None);
        assert_eq!(t.update(Playing, NEXT, Some(0), 100.0), Change::Ended);
    }
}
