// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::{Cell, RefCell};

use gtk::{gdk, gio, glib, prelude::*, subclass::prelude::*};

use crate::audio::{PlaybackState, Song};

/// Something that can play songs, other than this computer.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// Never changes, not even when the output gets a new name.
    pub id: String,
    pub name: String,
    pub has_volume: bool,
}

mod imp {
    use glib::{
        ParamSpec, ParamSpecBoolean, ParamSpecDouble, ParamSpecObject, ParamSpecString,
        ParamSpecUInt64,
    };
    use once_cell::sync::Lazy;

    use super::*;

    #[derive(Debug)]
    pub struct PlayerState {
        pub playback_state: Cell<PlaybackState>,
        pub position: Cell<u64>,
        pub current_song: RefCell<Option<Song>>,
        pub cover_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub volume: Cell<f64>,
        // Not known right after another output was selected
        pub volume_known: Cell<bool>,
        // The active output; None is this computer
        pub output: RefCell<Option<Output>>,
        // The outputs we know, in glib::BoxedAnyObject
        pub outputs: gio::ListStore,
        pub searching: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlayerState {
        const NAME: &'static str = "BongoPlayerState";
        type Type = super::PlayerState;

        fn new() -> Self {
            Self {
                playback_state: Cell::new(PlaybackState::Stopped),
                position: Cell::new(0),
                current_song: RefCell::new(None),
                cover_handler: RefCell::new(None),
                volume: Cell::new(1.0),
                volume_known: Cell::new(true),
                output: RefCell::default(),
                outputs: gio::ListStore::new::<glib::BoxedAnyObject>(),
                searching: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for PlayerState {
        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("playing").read_only().build(),
                    ParamSpecUInt64::builder("position").read_only().build(),
                    ParamSpecObject::builder::<Song>("song").read_only().build(),
                    ParamSpecString::builder("title").read_only().build(),
                    ParamSpecString::builder("artist").read_only().build(),
                    ParamSpecString::builder("album").read_only().build(),
                    ParamSpecUInt64::builder("duration").read_only().build(),
                    ParamSpecObject::builder::<gdk::Texture>("cover")
                        .read_only()
                        .build(),
                    ParamSpecDouble::builder("volume")
                        .minimum(0.0)
                        .maximum(1.0)
                        .default_value(1.0)
                        .read_only()
                        .build(),
                    ParamSpecBoolean::builder("volume-known")
                        .default_value(true)
                        .read_only()
                        .build(),
                    ParamSpecBoolean::builder("has-volume")
                        .default_value(true)
                        .read_only()
                        .build(),
                    ParamSpecString::builder("output-name").read_only().build(),
                    ParamSpecBoolean::builder("searching").read_only().build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> glib::Value {
            let obj = self.obj();
            match pspec.name() {
                "playing" => obj.playing().to_value(),
                "position" => obj.position().to_value(),
                "song" => self.current_song.borrow().to_value(),
                "volume" => obj.volume().to_value(),
                "volume-known" => obj.volume_known().to_value(),
                "has-volume" => obj.has_volume().to_value(),
                "output-name" => obj.output_name().to_value(),
                "searching" => obj.searching().to_value(),

                // These are proxies for Song properties
                "title" => obj.title().to_value(),
                "artist" => obj.artist().to_value(),
                "album" => obj.album().to_value(),
                "duration" => obj.duration().to_value(),
                "cover" => obj.cover().to_value(),
                _ => unimplemented!(),
            }
        }
    }
}

// PlayerState is a GObject that we can use to bind to
// widgets and other objects; it contains the current
// state of the audio player: song metadata, playback
// position and duration, etc.
glib::wrapper! {
    pub struct PlayerState(ObjectSubclass<imp::PlayerState>);
}

impl PlayerState {
    pub fn title(&self) -> Option<String> {
        if let Some(song) = &*self.imp().current_song.borrow() {
            return Some(song.title());
        }

        None
    }

    pub fn artist(&self) -> Option<String> {
        if let Some(song) = &*self.imp().current_song.borrow() {
            return Some(song.artist());
        }

        None
    }

    pub fn album(&self) -> Option<String> {
        if let Some(song) = &*self.imp().current_song.borrow() {
            return Some(song.album());
        }

        None
    }

    pub fn duration(&self) -> u64 {
        if let Some(song) = &*self.imp().current_song.borrow() {
            return song.duration();
        }

        0
    }

    pub fn cover(&self) -> Option<gdk::Texture> {
        if let Some(song) = &*self.imp().current_song.borrow() {
            return song.cover_texture();
        }

        None
    }

    pub fn playing(&self) -> bool {
        let playback_state = self.imp().playback_state.get();
        matches!(playback_state, PlaybackState::Playing)
    }

    pub fn set_playback_state(&self, playback_state: &PlaybackState) -> bool {
        let old_state = self.imp().playback_state.replace(*playback_state);
        if old_state != *playback_state {
            self.notify("playing");
            return true;
        }

        false
    }

    pub fn current_song(&self) -> Option<Song> {
        (*self.imp().current_song.borrow()).as_ref().cloned()
    }

    pub fn set_current_song(&self, song: Option<Song>) {
        let imp = self.imp();

        // The cover art is loaded in the background, so we need to
        // notify when it becomes available for the current song
        if let Some(handler) = imp.cover_handler.take() {
            if let Some(old_song) = &*imp.current_song.borrow() {
                old_song.disconnect(handler);
            }
        }
        if let Some(song) = &song {
            song.request_cover();
            let handler = song.connect_notify_local(
                Some("cover"),
                glib::clone!(
                    #[weak(rename_to = state)]
                    self,
                    move |_, _| {
                        state.notify("cover");
                    }
                ),
            );
            imp.cover_handler.replace(Some(handler));
        }

        imp.current_song.replace(song);
        self.imp().position.replace(0);
        self.notify("song");
        self.notify("title");
        self.notify("artist");
        self.notify("album");
        self.notify("duration");
        self.notify("cover");
        self.notify("position");
    }

    pub fn position(&self) -> u64 {
        self.imp().position.get()
    }

    pub fn set_position(&self, position: u64) {
        self.imp().position.replace(position);
        self.notify("position");
    }

    pub fn volume(&self) -> f64 {
        self.imp().volume.get()
    }

    pub fn set_volume(&self, volume: f64) {
        let old_volume = self.imp().volume.replace(volume);
        // We only care about two digits of precision, to avoid
        // notification cycles when we update the volume with a
        // similar value coming from the volume control
        let old_rounded = format!("{:.2}", old_volume);
        let new_rounded = format!("{:.2}", volume);
        if old_rounded != new_rounded {
            self.notify("volume");
        }
    }

    pub fn volume_known(&self) -> bool {
        self.imp().volume_known.get()
    }

    pub fn set_volume_known(&self) {
        if !self.imp().volume_known.replace(true) {
            self.notify("volume-known");
        }
    }

    /// Whether the output has a volume that can be changed.
    pub fn has_volume(&self) -> bool {
        let output = self.imp().output.borrow();
        output.as_ref().is_none_or(|o| o.has_volume)
    }

    /// The ID of the active output; `None` if the music is played on this
    /// computer.
    pub fn output(&self) -> Option<String> {
        self.imp().output.borrow().as_ref().map(|o| o.id.clone())
    }

    pub fn output_name(&self) -> Option<String> {
        self.imp().output.borrow().as_ref().map(|o| o.name.clone())
    }

    pub fn set_output(&self, output: Option<Output>) {
        self.imp().volume_known.set(output.is_none());
        self.imp().output.replace(output);
        self.notify("volume-known");
        self.notify("has-volume");
        self.notify("output-name");
    }

    /// The model of the known outputs, for its signals.
    pub fn outputs_model(&self) -> gio::ListModel {
        self.imp().outputs.clone().upcast()
    }

    /// The known outputs, including the active one.
    pub fn outputs(&self) -> Vec<Output> {
        let mut outputs: Vec<Output> = self
            .imp()
            .outputs
            .iter::<glib::BoxedAnyObject>()
            .flatten()
            .map(|o| o.borrow::<Output>().clone())
            .collect();
        if let Some(active) = &*self.imp().output.borrow() {
            if !outputs.iter().any(|o| o.id == active.id) {
                outputs.push(active.clone());
            }
        }
        outputs
    }

    pub fn set_outputs(&self, outputs: Vec<Output>) {
        let store = &self.imp().outputs;
        let same = store.n_items() as usize == outputs.len()
            && store
                .iter::<glib::BoxedAnyObject>()
                .flatten()
                .zip(&outputs)
                .all(|(old, new)| *old.borrow::<Output>() == *new);
        if !same {
            let items: Vec<_> = outputs.into_iter().map(glib::BoxedAnyObject::new).collect();
            store.splice(0, store.n_items(), &items);
        }
    }

    pub fn searching(&self) -> bool {
        self.imp().searching.get()
    }

    pub fn set_searching(&self, searching: bool) {
        if self.imp().searching.replace(searching) != searching {
            self.notify("searching");
        }
    }
}

impl Default for PlayerState {
    fn default() -> Self {
        glib::Object::new()
    }
}
