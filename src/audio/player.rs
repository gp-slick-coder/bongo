// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, OnceCell, RefCell},
    fmt::{self, Display, Formatter},
    rc::Rc,
};

use async_channel::{Receiver, Sender};
use glib::clone;
use gtk::{glib, prelude::*};
use log::{debug, error, info};

use crate::{
    application::ApplicationAction,
    audio::{
        upnp::{Renderer, Upnp},
        Backend, BackendEvent, Controller, CoverCache, GstBackend, InhibitController,
        MprisController, PlayerState, Queue, Session, Song, Track, WaveformGenerator,
    },
    i18n::i18n_f,
    utils,
};

/// How many songs in a row may fail to play, before we stop trying.
const MAX_FAILED_SONGS: u32 = 3;

#[derive(Clone, Debug)]
pub enum PlaybackAction {
    Play,
    Pause,
    Stop,
    SkipPrevious,
    SkipNext,

    Backend(Session, BackendEvent),
    /// The renderers in the network, and whether we are still searching
    Renderers(Vec<Renderer>, bool),

    /// The next song may be a different one
    UpdateNext,

    VolumeChanged(f64),
    Repeat(RepeatMode),
    Seek(i64),

    Raise,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, glib::Enum, PartialEq, Default)]
#[enum_type(name = "BongoRepeatMode")]
pub enum RepeatMode {
    #[default]
    Consecutive,
    RepeatAll,
    RepeatOne,
}

impl Display for RepeatMode {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            RepeatMode::Consecutive => write!(f, "consecutive"),
            RepeatMode::RepeatAll => write!(f, "repeat-all"),
            RepeatMode::RepeatOne => write!(f, "repeat-one"),
        }
    }
}

#[derive(Clone, Copy, Debug, glib::Enum, PartialEq)]
#[enum_type(name = "BongoReplayGainMode")]
pub enum ReplayGainMode {
    #[enum_value(name = "album")]
    Album,
    #[enum_value(name = "track")]
    Track,
    #[enum_value(name = "off")]
    Off,
}

impl Default for ReplayGainMode {
    fn default() -> Self {
        Self::Off
    }
}

impl From<i32> for ReplayGainMode {
    fn from(value: i32) -> Self {
        match value {
            0 => Self::Album,
            1 => Self::Track,
            2 => Self::Off,
            _ => panic!("invalid ReplayGainMode enum key"),
        }
    }
}

impl From<ReplayGainMode> for i32 {
    fn from(value: ReplayGainMode) -> Self {
        match value {
            ReplayGainMode::Album => 0,
            ReplayGainMode::Track => 1,
            ReplayGainMode::Off => 2,
        }
    }
}

pub struct AudioPlayer {
    app_sender: Sender<ApplicationAction>,
    sender: Sender<PlaybackAction>,
    receiver: RefCell<Option<Receiver<PlaybackAction>>>,
    /// Playback on this computer
    gst_backend: Rc<GstBackend>,
    /// The backend in use
    backend: RefCell<Rc<dyn Backend>>,
    upnp: OnceCell<Upnp>,
    /// Changes with every loaded song
    session: Cell<Session>,
    /// The session in which the current output was selected
    output_session: Cell<Session>,
    /// The volume of this computer, while a renderer is active
    local_volume: Cell<f64>,
    failed_songs: Cell<u32>,
    update_next_id: RefCell<Option<glib::SourceId>>,
    controllers: Vec<Box<dyn Controller>>,
    queue: Queue,
    state: PlayerState,
    waveform_generator: WaveformGenerator,
}

impl fmt::Debug for AudioPlayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioPlayer").finish()
    }
}

impl AudioPlayer {
    pub fn new(app_sender: Sender<ApplicationAction>) -> Rc<Self> {
        let (sender, r) = async_channel::unbounded();
        let receiver = RefCell::new(Some(r));

        let mut controllers: Vec<Box<dyn Controller>> = Vec::new();

        let mpris_controller = MprisController::new(sender.clone());
        controllers.push(Box::new(mpris_controller));

        let inhibit_controller = InhibitController::new();
        controllers.push(Box::new(inhibit_controller));

        let waveform_generator = WaveformGenerator::new();
        controllers.push(Box::new(waveform_generator.clone()));

        let gst_backend = Rc::new(GstBackend::new(sender.clone()));

        let queue = Queue::default();
        let state = PlayerState::default();

        let res = Rc::new(Self {
            app_sender,
            sender,
            receiver,
            backend: RefCell::new(gst_backend.clone()),
            gst_backend,
            upnp: OnceCell::new(),
            session: Cell::new(0),
            output_session: Cell::new(0),
            local_volume: Cell::new(1.0),
            failed_songs: Cell::new(0),
            update_next_id: RefCell::default(),
            controllers,
            queue,
            state,
            waveform_generator,
        });

        res.clone().setup_channel();

        // The cover art is loaded in the background, so it can change
        // after the current song was set
        let this = Rc::downgrade(&res);
        res.state
            .connect_notify_local(Some("cover"), move |state, _| {
                if let (Some(this), Some(song)) = (this.upgrade(), state.current_song()) {
                    for c in &this.controllers {
                        c.set_cover(&song);
                    }
                }
            });

        // Everything that can change which song comes next
        res.queue.model().connect_items_changed(clone!(
            #[weak(rename_to = this)]
            res,
            move |_, _, _, _| this.queue_update_next()
        ));
        for property in ["current", "repeat-mode"] {
            res.queue.connect_notify_local(
                Some(property),
                clone!(
                    #[weak(rename_to = this)]
                    res,
                    move |_, _| this.queue_update_next()
                ),
            );
        }

        res
    }

    fn setup_channel(self: Rc<Self>) {
        let receiver = self.receiver.borrow_mut().take().unwrap();

        glib::MainContext::default().spawn_local(clone!(
            #[strong(rename_to = this)]
            self,
            async move {
                use futures::prelude::*;

                let mut receiver = std::pin::pin!(receiver);
                while let Some(action) = receiver.next().await {
                    this.process_action(action);
                }
            }
        ));
    }

    fn process_action(&self, action: PlaybackAction) -> glib::ControlFlow {
        match action {
            PlaybackAction::Play => self.set_playback_state(PlaybackState::Playing),
            PlaybackAction::Pause => self.set_playback_state(PlaybackState::Paused),
            PlaybackAction::Stop => self.set_playback_state(PlaybackState::Stopped),
            PlaybackAction::SkipPrevious => self.skip_previous(),
            PlaybackAction::SkipNext => self.skip_next(),
            PlaybackAction::Backend(session, event) => self.process_event(session, event),
            PlaybackAction::Renderers(renderers, searching) => {
                self.state.set_renderers(renderers, searching)
            }
            PlaybackAction::UpdateNext => self.update_next(),
            PlaybackAction::VolumeChanged(vol) => self.set_volume(vol),
            PlaybackAction::Raise => self.present(),
            PlaybackAction::Repeat(mode) => self.update_repeat_mode(mode),
            PlaybackAction::Seek(offset) => self.seek_offset(offset),
            // _ => debug!("Received action {:?}", action),
        }

        glib::ControlFlow::Continue
    }

    fn process_event(&self, session: Session, event: BackendEvent) {
        // The volume belongs to the output, everything else to a song
        let oldest = match event {
            BackendEvent::Volume(_) | BackendEvent::Lost => self.output_session.get(),
            _ => self.session.get(),
        };
        if session < oldest {
            debug!("Dropping {event:?} of an old session");
            return;
        }

        match event {
            BackendEvent::Position(pos, notify) => {
                if pos > 0 {
                    self.failed_songs.set(0);
                }
                self.update_position(pos, notify);
            }
            BackendEvent::EndOfStream => self.skip_next(),
            BackendEvent::Volume(volume) => self.volume_reported(volume),
            BackendEvent::NextStarted(uri) => self.next_started(&uri),
            BackendEvent::Paused => self.show_playback_state(PlaybackState::Paused),
            BackendEvent::Resumed => self.show_playback_state(PlaybackState::Playing),
            BackendEvent::Unsupported => {
                let title = self.state.title().unwrap_or_default();
                let output = self.state.output_name().unwrap_or_default();
                self.song_failed(i18n_f(
                    "{} does not support the format of “{}”",
                    &[&output, &title],
                ));
            }
            BackendEvent::Failed => {
                let title = self.state.title().unwrap_or_default();
                let output = self.state.output_name().unwrap_or_default();
                self.song_failed(i18n_f("{} is unable to play “{}”", &[&output, &title]));
            }
            BackendEvent::Blocked(port) => {
                self.show_playback_state(PlaybackState::Paused);
                let output = self.state.output_name().unwrap_or_default();
                self.toast(i18n_f(
                    "{} can not reach this computer. A firewall may block port {}",
                    &[&output, &port.to_string()],
                ));
            }
            BackendEvent::Lost => {
                let output = self.state.output_name().unwrap_or_default();
                self.show_playback_state(PlaybackState::Paused);
                self.select_output(None);
                self.toast(i18n_f("{} is not reachable", &[&output]));
            }
        }
    }

    fn toast(&self, message: String) {
        info!("{message}");
        if let Err(e) = self
            .app_sender
            .send_blocking(ApplicationAction::Toast(message))
        {
            error!("Unable to send Toast: {e}");
        }
    }

    /// The output did not play the current song: go on with the next one,
    /// unless it looks like none of them works.
    fn song_failed(&self, message: String) {
        self.toast(message);

        let failed = self.failed_songs.get() + 1;
        if failed < MAX_FAILED_SONGS && self.state.playing() {
            self.failed_songs.set(failed);
            self.skip_next();
        } else {
            self.failed_songs.set(0);
            self.show_playback_state(PlaybackState::Paused);
        }
    }

    fn backend(&self) -> Rc<dyn Backend> {
        self.backend.borrow().clone()
    }

    /// Replaces the song of the backend.
    fn load(&self, song: Option<&Song>, start: u64, play: bool) {
        let session = self.session.get() + 1;
        self.session.set(session);
        self.backend()
            .load(song.map(Track::from), start, play, session);
        self.queue_update_next();
    }

    /// Makes `song` the current song.
    ///
    /// The queue must already be at the right position.
    fn change_song(&self, song: Song, play: bool) {
        for c in &self.controllers {
            c.set_song(&song);
        }

        self.load(Some(&song), 0, play);
        self.show_song(song);
    }

    fn show_song(&self, song: Song) {
        song.set_playing(true);
        self.state.set_current_song(Some(song.clone()));
        for c in &self.controllers {
            c.set_position(0, false);
        }
        if self.is_remote() {
            Self::cache_cover(&song);
        }
    }

    /// Makes sure that the file server can find the cover art of a song.
    fn cache_cover(song: &Song) {
        fn cache(song: &Song) {
            glib::spawn_future_local(song.cache_cover());
        }

        if song.cover_cache().is_some() {
            return;
        }
        if song.cover_texture().is_some() {
            cache(song);
            return;
        }
        let handler = Rc::new(Cell::new(None));
        handler.set(Some(song.connect_notify_local(
            Some("cover"),
            clone!(
                #[strong]
                handler,
                move |song, _| {
                    if let Some(id) = handler.take() {
                        song.disconnect(id);
                    }
                    cache(song);
                }
            ),
        )));
        song.request_cover();
    }

    /// Changes the state everybody sees, without telling the backend.
    fn show_playback_state(&self, state: PlaybackState) {
        self.state.set_playback_state(&state);
        for c in &self.controllers {
            c.set_playback_state(&state);
        }
    }

    fn set_playback_state(&self, state: PlaybackState) {
        if let Some(current_song) = self.state.current_song() {
            debug!("Current song: {}", current_song.uri());

            self.show_playback_state(state);

            match state {
                PlaybackState::Playing => self.backend().play(),
                PlaybackState::Paused => self.backend().pause(),
                PlaybackState::Stopped => self.backend().stop(),
            }
        } else {
            debug!("Getting the next song");
            if let Some(next_song) = self.queue.next_song() {
                debug!("Next song: {}", next_song.uri());

                self.change_song(next_song, state == PlaybackState::Playing);
                self.show_playback_state(state);
            } else {
                debug!("No songs left");
                self.load(None, 0, false);
                self.state.set_current_song(None);
                self.show_playback_state(PlaybackState::Stopped);
            }
        }
    }

    /// The renderer went on to the next song without a gap.
    fn next_started(&self, uri: &str) {
        // The queue may have changed at the last moment
        if self.queue.peek_next_song().map(|s| s.uri()).as_deref() != Some(uri) {
            self.skip_next();
            return;
        }

        if let Some(current_song) = self.state.current_song() {
            current_song.set_playing(false);
        }
        if let Some(song) = self.queue.next_song() {
            debug!("Playing next (gapless): {}", song.uri());
            for c in &self.controllers {
                c.set_song(&song);
            }
            self.show_song(song);
        }
        self.queue_update_next();
    }

    /// Tells the backend about the next song, once all changes are done.
    fn queue_update_next(&self) {
        if !self.is_remote() || self.update_next_id.borrow().is_some() {
            return;
        }
        let sender = self.sender.clone();
        let id = glib::idle_add_local_once(move || {
            let _ = sender.try_send(PlaybackAction::UpdateNext);
        });
        self.update_next_id.replace(Some(id));
    }

    fn update_next(&self) {
        self.update_next_id.replace(None);
        if !self.is_remote() || self.state.current_song().is_none() {
            return;
        }
        let song = self.queue.peek_next_song();
        if let Some(song) = &song {
            Self::cache_cover(song);
        }
        self.backend().set_next(song.as_ref().map(Track::from));
    }

    /// Whether a renderer is playing, and not this computer.
    fn is_remote(&self) -> bool {
        self.state.output().is_some()
    }

    fn upnp(&self) -> &Upnp {
        self.upnp.get_or_init(|| Upnp::new(self.sender.clone()))
    }

    /// Looks for renderers in the network; the state is notified about them.
    pub fn search_renderers(&self) {
        self.upnp().search();
    }

    /// Selects the output by its unique device name; `None` is this computer.
    ///
    /// The current song continues there at the same position.
    pub fn select_output(&self, udn: Option<&str>) {
        if self.state.output().as_deref() == udn {
            return;
        }
        let renderer = match udn {
            Some(udn) => match self.state.renderer(udn) {
                Some(renderer) => Some(renderer),
                None => return,
            },
            None => None,
        };

        let was_remote = self.is_remote();
        let position = self.state.position();
        let playing = self.state.playing();

        self.backend().deactivate();
        self.session.set(self.session.get() + 1);
        self.output_session.set(self.session.get());
        self.failed_songs.set(0);

        let backend: Rc<dyn Backend> = match &renderer {
            Some(renderer) => {
                info!("Playing on {}", renderer.name);
                if !was_remote {
                    self.local_volume.set(self.state.volume());
                }
                if let Err(e) = utils::settings_manager().set_string("last-renderer", &renderer.udn)
                {
                    error!("Unable to store last-renderer: {e}");
                }
                Rc::new(self.upnp().backend(renderer.clone()))
            }
            None => {
                info!("Playing on this computer");
                self.gst_backend.clone()
            }
        };
        self.backend.replace(backend);
        self.state.set_output(renderer.as_ref());
        self.backend().activate(self.output_session.get());
        if renderer.is_none() {
            self.volume_reported(self.local_volume.get());
        }

        if let Some(song) = self.state.current_song() {
            self.load(Some(&song), position, playing);
            if renderer.is_some() {
                Self::cache_cover(&song);
            }
        }
    }

    /// Called when the application quits.
    pub fn shutdown(&self) {
        self.backend().shutdown();
    }

    pub fn toggle_play(&self) {
        // The current song can be missing from the queue, if it was removed
        if self.queue.is_empty() && self.state.current_song().is_none() {
            return;
        }

        if self.state.playing() {
            self.set_playback_state(PlaybackState::Paused);
        } else {
            self.set_playback_state(PlaybackState::Playing);
        }
    }

    pub fn play(&self) {
        if !self.state.playing() {
            self.set_playback_state(PlaybackState::Playing);
        }
    }

    pub fn pause(&self) {
        if self.state.playing() {
            self.set_playback_state(PlaybackState::Paused);
        }
    }

    pub fn stop(&self) {
        self.set_playback_state(PlaybackState::Stopped);
    }

    pub fn skip_previous(&self) {
        if self.queue.is_empty() {
            return;
        }

        if let Some(current_song) = self.state.current_song() {
            // We only skip to the previous song if we are
            // within a seek backward step, otherwise we just
            // restart the song
            if self.state.position() >= 10 {
                self.backend().seek(0);
                return;
            }

            if self.queue.is_first_song() {
                return;
            }

            debug!("Marking '{}' as not playing", current_song.uri());
            current_song.set_playing(false);
        }

        if let Some(prev_song) = self.queue.previous_song() {
            debug!("Playing previous: {}", prev_song.uri());

            self.change_song(prev_song, self.state.playing());
        }
    }

    pub fn skip_next(&self) {
        if self.queue.is_empty() {
            // The current song was the last one, and it was removed from the
            // queue while playing
            if self.state.current_song().is_some() {
                self.clear_queue();
            }
            return;
        }

        if let Some(current_song) = self.state.current_song() {
            current_song.set_playing(false);
        }

        if let Some(next_song) = self.queue.next_song() {
            debug!("Playing next (skip-next): {}", next_song.uri());

            self.change_song(next_song, self.state.playing());
        } else {
            // The end of the queue: go back to the first song, but do not
            // play it
            self.show_playback_state(PlaybackState::Stopped);
            self.skip_to(0);
            self.backend().stop();
        }
    }

    pub fn skip_to(&self, pos: u32) {
        if self.queue.is_empty() {
            return;
        }

        if Some(pos) == self.queue.current_song_index() {
            return;
        }

        if let Some(current_song) = self.state.current_song() {
            current_song.set_playing(false);
        }

        if let Some(song) = self.queue.skip_song(pos) {
            debug!("Playing next (skip-to): {}", song.uri());

            self.change_song(song, self.state.playing());
        } else {
            self.load(None, 0, false);
            self.state.set_current_song(None);
            self.show_playback_state(PlaybackState::Stopped);
        }
    }

    pub fn seek_backwards(&self) {
        self.seek_offset(-10);
    }

    pub fn seek_forward(&self) {
        self.seek_offset(10);
    }

    pub fn seek_offset(&self, offset: i64) {
        let duration = self.state.duration();
        // Without a duration we do not know how far we can go
        if offset > 0 && duration == 0 {
            return;
        }

        let position = self.state.position().saturating_add_signed(offset);
        self.backend().seek(if offset > 0 {
            position.min(duration)
        } else {
            position
        });
    }

    pub fn seek_position_rel(&self, position: f64) {
        let duration = self.state.duration() as f64;
        let pos = (duration * position).clamp(0.0, duration);
        self.backend().seek(pos as u64);
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    pub fn state(&self) -> &PlayerState {
        &self.state
    }

    pub fn waveform_generator(&self) -> &WaveformGenerator {
        &self.waveform_generator
    }

    pub fn set_current_song(&self, song: Option<Song>) {
        self.state.set_current_song(song);
    }

    fn update_position(&self, position: u64, notify: bool) {
        self.state.set_position(position);

        for c in &self.controllers {
            c.set_position(position, notify);
        }
    }

    /// Shows a volume that was changed by the output itself.
    fn volume_reported(&self, volume: f64) {
        self.state.set_volume_known();
        self.show_volume(volume);
    }

    /// Returns whether the volume is a different one.
    fn show_volume(&self, volume: f64) -> bool {
        // Only propagate if volume actually changed
        if (self.state.volume() - volume).abs() < 0.001 {
            return false;
        }
        debug!("Updating volume to: {}", &volume);

        self.state.set_volume(volume);
        for c in &self.controllers {
            c.set_volume(volume);
        }
        true
    }

    /// Changes the volume, because the user or an MPRIS client asked for it.
    pub fn set_volume(&self, volume: f64) {
        // Until a renderer told us its volume, we would change it blindly
        if self.state.volume_known() && self.show_volume(volume) {
            self.backend().set_volume(volume);
        }
    }

    pub fn toggle_repeat_mode(&self) {
        let cur_mode = self.queue.repeat_mode();
        let new_mode = match cur_mode {
            RepeatMode::Consecutive => RepeatMode::RepeatAll,
            RepeatMode::RepeatAll => RepeatMode::RepeatOne,
            RepeatMode::RepeatOne => RepeatMode::Consecutive,
        };
        self.queue.set_repeat_mode(new_mode);

        for c in &self.controllers {
            c.set_repeat_mode(new_mode);
        }
    }

    fn update_repeat_mode(&self, repeat: RepeatMode) {
        if repeat != self.queue.repeat_mode() {
            self.queue.set_repeat_mode(repeat);

            for c in &self.controllers {
                c.set_repeat_mode(repeat);
            }
        }
    }

    fn present(&self) {
        if let Err(e) = self.app_sender.send_blocking(ApplicationAction::Present) {
            error!("Unable to send Present: {e}");
        }
    }

    pub fn clear_queue(&self) {
        self.stop();
        self.state.set_current_song(None);
        self.queue.clear();

        let mut cover_cache = CoverCache::global().lock().unwrap();
        cover_cache.clear();
    }

    /// Removes a song from the queue, and skips it if it is the current one.
    ///
    /// Use [`Queue::remove_song`] to let the current song play until its end.
    pub fn remove_song(&self, song: &Song) {
        if song.playing() {
            if self.queue.n_songs() == 1 {
                self.clear_queue();
                return;
            }
            self.skip_next();
        }

        self.queue.remove_song(song);
    }

    pub fn set_replaygain(&self, replaygain: ReplayGainMode) {
        self.gst_backend.set_replaygain(replaygain);
    }

    pub fn replaygain_available(&self) -> bool {
        !self.is_remote() && self.gst_backend.replaygain_available()
    }
}
