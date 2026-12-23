// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use async_channel::Sender;
use glib::clone;
use gst::prelude::*;
use gtk::glib;
use log::{debug, error, warn};

use crate::audio::{
    backend::{Backend, BackendEvent, Session, Track},
    PlaybackAction, ReplayGainMode,
};

#[derive(Debug)]
pub struct GstBackend {
    sender: Sender<PlaybackAction>,
    gst_player: gst_play::Play,
    replaygain: Option<GstReplayGain>,
    session: Arc<AtomicU64>,
    loaded: Cell<bool>,
}

#[derive(Debug)]
pub struct GstReplayGain {
    rg_filter_bin: gst::Element,
    rg_volume: gst::Element,
}

fn send(sender: &Sender<PlaybackAction>, session: &AtomicU64, event: BackendEvent) {
    let session = session.load(Ordering::Relaxed);
    if let Err(e) = sender.send_blocking(PlaybackAction::Backend(session, event)) {
        error!("Failed to send a backend event: {e}");
    }
}

impl GstReplayGain {
    pub fn new() -> Result<GstReplayGain, Box<dyn std::error::Error>> {
        let rg_volume = gst::ElementFactory::make_with_name("rgvolume", Some("rg volume"))?;
        let rg_limiter = gst::ElementFactory::make_with_name("rglimiter", Some("rg limiter"))?;

        let filter_bin = gst::Bin::builder().name("filter bin").build();
        filter_bin.add(&rg_volume)?;
        filter_bin.add(&rg_limiter)?;
        rg_volume.link(&rg_limiter)?;

        let pad_src = rg_limiter.static_pad("src").unwrap();
        pad_src.set_active(true).unwrap();
        let ghost_src = gst::GhostPad::with_target(&pad_src)?;
        filter_bin.add_pad(&ghost_src)?;

        let pad_sink = rg_volume.static_pad("sink").unwrap();
        pad_sink.set_active(true).unwrap();
        let ghost_sink = gst::GhostPad::with_target(&pad_sink)?;
        filter_bin.add_pad(&ghost_sink)?;

        Ok(Self {
            rg_filter_bin: filter_bin.upcast(),
            rg_volume,
        })
    }

    pub fn set_mode(&self, playbin: gst::Element, replaygain: ReplayGainMode) {
        let identity = gst::ElementFactory::make_with_name("identity", None).unwrap();

        let (filter, album_mode) = match replaygain {
            ReplayGainMode::Album => (self.rg_filter_bin.as_ref(), true),
            ReplayGainMode::Track => (self.rg_filter_bin.as_ref(), false),
            ReplayGainMode::Off => (&identity, true),
        };

        self.rg_volume.set_property("album-mode", album_mode);
        playbin.set_property("audio-filter", filter);
    }
}

impl GstBackend {
    pub fn new(sender: Sender<PlaybackAction>) -> Self {
        let gst_player = gst_play::Play::default();

        gst_player.set_video_track_enabled(false);

        let mut config = gst_player.config();
        config.set_position_update_interval(250);
        gst_player.set_config(config).unwrap();

        let res = Self {
            sender,
            gst_player,
            replaygain: GstReplayGain::new().ok(),
            session: Arc::default(),
            loaded: Cell::new(false),
        };

        res.setup_signals();

        res
    }

    fn setup_signals(&self) {
        let bus = self.gst_player.message_bus();
        bus.set_sync_handler(clone!(
            #[strong(rename_to = sender)]
            self.sender,
            #[strong(rename_to = session)]
            self.session,
            move |_bus, msg| {
                let Ok(play_msg) = gst_play::PlayMessage::parse(&msg) else {
                    return gst::BusSyncReply::Drop;
                };

                match play_msg {
                    gst_play::PlayMessage::Error(message) => {
                        error!("GStreamer error: {}", message.error());
                    }
                    gst_play::PlayMessage::Warning(message) => {
                        warn!("GStreamer warning: {}", message.error());
                    }
                    gst_play::PlayMessage::EndOfStream(_) => {
                        send(&sender, &session, BackendEvent::EndOfStream);
                    }
                    gst_play::PlayMessage::PositionUpdated(message) => {
                        if let Some(position) = message.position() {
                            let event = BackendEvent::Position(position.seconds(), false);
                            send(&sender, &session, event);
                        }
                    }
                    gst_play::PlayMessage::SeekDone(message) => {
                        if let Some(position) = message.position() {
                            let event = BackendEvent::Position(position.seconds(), true);
                            send(&sender, &session, event);
                        }
                    }
                    gst_play::PlayMessage::VolumeChanged(message) => {
                        let volume = gst_audio::StreamVolume::convert_volume(
                            gst_audio::StreamVolumeFormat::Linear,
                            gst_audio::StreamVolumeFormat::Cubic,
                            message.volume(),
                        );
                        send(&sender, &session, BackendEvent::Volume(volume));
                    }
                    _ => {}
                }

                gst::BusSyncReply::Drop
            }
        ));
    }

    pub fn set_replaygain(&self, replaygain: ReplayGainMode) {
        if let Some(ref r) = self.replaygain {
            r.set_mode(self.gst_player.pipeline(), replaygain);
        }
    }

    pub fn replaygain_available(&self) -> bool {
        self.replaygain.is_some()
    }
}

impl Backend for GstBackend {
    fn activate(&self, session: Session) {
        self.session.store(session, Ordering::Relaxed);
    }

    fn deactivate(&self) {
        self.gst_player.stop();
    }

    fn load(&self, track: Option<Track>, start: u64, play: bool, session: Session) {
        // Stop the events of the previous song first
        if self.loaded.replace(track.is_some()) {
            self.gst_player.pause();
        }
        self.session.store(session, Ordering::Relaxed);

        let Some(track) = track else {
            self.gst_player.stop();
            self.gst_player.set_uri(None);
            return;
        };

        self.gst_player.set_uri(Some(&track.uri));
        self.seek(start);
        if play {
            self.gst_player.play();
        }
    }

    fn play(&self) {
        self.gst_player.play();
    }

    fn pause(&self) {
        self.gst_player.pause();
    }

    fn stop(&self) {
        self.gst_player.stop();
    }

    fn seek(&self, position: u64) {
        self.gst_player.seek(gst::ClockTime::from_seconds(position));
    }

    fn set_volume(&self, volume: f64) {
        let linear_volume = gst_audio::StreamVolume::convert_volume(
            gst_audio::StreamVolumeFormat::Cubic,
            gst_audio::StreamVolumeFormat::Linear,
            volume,
        );
        debug!("Setting volume to: {}", &linear_volume);
        self.gst_player.set_volume(linear_volume);
    }
}
