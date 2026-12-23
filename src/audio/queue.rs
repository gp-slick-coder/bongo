// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::Cell;

use gtk::{gio, glib, prelude::*, subclass::prelude::*};

use crate::audio::{song::SongKeys, CoverCache, RepeatMode, ShuffleListModel, Song};

mod imp {
    use glib::{ParamSpec, ParamSpecEnum, ParamSpecObject, ParamSpecUInt, Value};
    use once_cell::sync::Lazy;

    use super::*;

    #[derive(Debug)]
    pub struct Queue {
        pub model: ShuffleListModel,
        pub store: gio::ListStore,
        pub repeat_mode: Cell<RepeatMode>,
        pub current_pos: Cell<Option<u32>>,
        // Where to continue, if the current song was removed from the queue
        pub next_pos: Cell<Option<u32>>,
        pub shuffled: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Queue {
        const NAME: &'static str = "BongoQueue";
        type Type = super::Queue;

        fn new() -> Self {
            let store = gio::ListStore::new::<Song>();
            let model = ShuffleListModel::new(Some(&store));

            Self {
                store,
                model,
                repeat_mode: Cell::new(RepeatMode::default()),
                current_pos: Cell::new(None),
                next_pos: Cell::new(None),
                shuffled: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for Queue {
        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecObject::builder::<Song>("current")
                        .read_only()
                        .build(),
                    ParamSpecEnum::builder::<RepeatMode>("repeat-mode")
                        .read_only()
                        .build(),
                    ParamSpecUInt::builder("n-songs").read_only().build(),
                ]
            });

            PROPERTIES.as_ref()
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "current" => self.obj().current_song().to_value(),
                "repeat-mode" => self.repeat_mode.get().to_value(),
                "n-songs" => self.store.n_items().to_value(),
                _ => unimplemented!(),
            }
        }
    }
}

glib::wrapper! {
    pub struct Queue(ObjectSubclass<imp::Queue>);
}

impl Default for Queue {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Queue {
    pub fn n_songs(&self) -> u32 {
        self.imp().model.n_items()
    }

    pub fn is_empty(&self) -> bool {
        self.imp().model.n_items() == 0
    }

    pub fn model(&self) -> &gio::ListModel {
        self.imp().model.as_ref()
    }

    pub fn song_at(&self, pos: u32) -> Option<Song> {
        if let Some(song) = self.imp().model.item(pos) {
            return Some(song.downcast::<Song>().unwrap());
        }

        None
    }

    pub fn current_song(&self) -> Option<Song> {
        if let Some(pos) = self.imp().current_pos.get() {
            return self.song_at(pos);
        }

        None
    }

    fn set_current_pos(&self, pos: Option<u32>) {
        self.imp().current_pos.set(pos);
        self.imp().next_pos.set(None);
    }

    pub fn set_current_song(&self, song: Option<Song>) {
        if let Some(song) = song {
            for i in 0..self.n_songs() {
                let s = self.song_at(i).unwrap();
                if song.equals(&s) {
                    self.set_current_pos(Some(i));
                    self.notify("current");
                    return;
                }
            }
        } else {
            self.set_current_pos(None);
            self.notify("current");
        }
    }

    pub fn current_song_index(&self) -> Option<u32> {
        self.imp().current_pos.get()
    }

    /// The position of the current song or, if that was removed from the queue,
    /// of the song that comes next.
    pub fn current_or_next_index(&self) -> Option<u32> {
        self.imp().current_pos.get().or(self.imp().next_pos.get())
    }

    pub fn add_song(&self, song: &Song) -> bool {
        if !song.equals(&Song::default()) {
            // Add song to the backing store
            self.imp().store.append(song);
            self.notify("n-songs");
            true
        } else {
            false
        }
    }

    pub fn add_songs(&self, songs: &[impl IsA<glib::Object>]) {
        self.imp()
            .store
            .splice(self.imp().model.n_items(), 0, songs);
        self.notify("n-songs");
    }

    /// Removes a song from the queue.
    ///
    /// If it is the current song, the queue has no current song afterwards,
    /// but it still continues with the song that came after the removed one.
    pub fn remove_song(&self, song: &Song) {
        let imp = self.imp();

        let Some(pos) = (0..self.n_songs()).find(|i| self.song_at(*i).unwrap().equals(song)) else {
            return;
        };
        let removed = self.song_at(pos).unwrap();
        let Some(store_pos) = imp.store.find(&removed) else {
            return;
        };

        match imp.current_pos.get() {
            Some(current) if pos == current => {
                imp.current_pos.set(None);
                imp.next_pos.set(Some(pos));
            }
            Some(current) if pos < current => imp.current_pos.set(Some(current - 1)),
            _ => (),
        }
        match imp.next_pos.get() {
            Some(next) if pos < next => imp.next_pos.set(Some(next - 1)),
            _ => (),
        }

        imp.store.remove(store_pos);

        self.notify("n-songs");
        self.notify("current");
    }

    pub fn clear(&self) {
        let mut cover_cache = CoverCache::global().lock().unwrap();
        cover_cache.clear();

        self.set_current_pos(None);
        self.imp().store.remove_all();
        self.notify("n-songs");
    }

    pub fn skip_song(&self, pos: u32) -> Option<Song> {
        self.set_current_pos(Some(pos));
        self.notify("current");
        self.song_at(pos)
    }

    pub fn previous_song(&self) -> Option<Song> {
        if let Some(current_pos) = self.imp().current_pos.get() {
            if current_pos > 0 {
                let prev = current_pos - 1;
                self.set_current_pos(Some(prev));
                self.notify("current");
                return self.song_at(current_pos - 1);
            }
        } else if let Some(prev) = self.imp().next_pos.get().and_then(|p| p.checked_sub(1)) {
            self.set_current_pos(Some(prev));
            self.notify("current");
            return self.song_at(prev);
        }

        None
    }

    /// The position of the song that comes after the current one.
    fn next_index(&self) -> Option<u32> {
        let n_songs = self.n_songs();
        if n_songs == 0 {
            return None;
        }

        let repeat_mode = self.repeat_mode();
        if let Some(current) = self.current_song_index() {
            match repeat_mode {
                RepeatMode::RepeatOne => Some(current),
                _ if current + 1 < n_songs => Some(current + 1),
                RepeatMode::RepeatAll => Some(0),
                RepeatMode::Consecutive => None,
            }
        } else if let Some(next) = self.imp().next_pos.get() {
            // The current song was removed: continue with the one after it
            if next < n_songs {
                Some(next)
            } else if repeat_mode == RepeatMode::Consecutive {
                None
            } else {
                Some(0)
            }
        } else {
            Some(0)
        }
    }

    /// The song [`Queue::next_song`] would go to, without going there.
    pub fn peek_next_song(&self) -> Option<Song> {
        self.next_index().and_then(|pos| self.song_at(pos))
    }

    pub fn next_song(&self) -> Option<Song> {
        if self.is_empty() {
            return None;
        }

        let next = self.next_index();
        self.set_current_pos(next);
        self.notify("current");
        next.and_then(|pos| self.song_at(pos))
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        self.imp().repeat_mode.get()
    }

    pub fn set_repeat_mode(&self, repeat_mode: RepeatMode) {
        let old_mode = self.imp().repeat_mode.replace(repeat_mode);
        if old_mode != repeat_mode {
            self.notify("repeat-mode");
        }
    }

    pub fn is_first_song(&self) -> bool {
        if let Some(current_pos) = self.imp().current_pos.get() {
            return current_pos == 0;
        }

        false
    }

    pub fn is_last_song(&self) -> bool {
        let n_items = self.imp().model.n_items();

        if let Some(current_pos) = self.imp().current_pos.get() {
            if n_items > 0 {
                return current_pos == n_items - 1;
            }
        }

        if let Some(next_pos) = self.imp().next_pos.get() {
            return next_pos >= n_items;
        }

        false
    }

    pub fn is_shuffled(&self) -> bool {
        self.imp().shuffled.get()
    }

    pub fn set_shuffled(&self, shuffled: bool) {
        if shuffled != self.imp().shuffled.replace(shuffled) {
            if shuffled {
                let current_pos = self.imp().current_pos.get().unwrap_or(0);
                self.imp().model.reshuffle(current_pos);
                if self.imp().next_pos.get().is_some() {
                    self.imp().next_pos.set(Some(0));
                }
            } else if let Some(next_pos) = self.imp().next_pos.get() {
                let next_song = self.song_at(next_pos);
                self.imp().model.unshuffle();
                let next_pos = next_song
                    .and_then(|song| self.imp().store.find(&song))
                    .unwrap_or(self.n_songs());
                self.imp().next_pos.set(Some(next_pos));
            } else {
                let current_pos = self.current_song_index().unwrap_or(0);
                let current_song = self.song_at(current_pos);
                self.imp().model.unshuffle();
                self.set_current_song(current_song);
            }
        }
    }

    pub fn select_song_at(&self, index: u32) {
        if let Some(song) = self.imp().model.item(index) {
            let song = song.downcast_ref::<Song>().unwrap();
            let is_selected = !song.selected();
            song.set_selected(is_selected);
        }
    }

    pub fn unselect_all_songs(&self) {
        for i in 0..self.imp().store.n_items() {
            let song = self.imp().store.item(i).unwrap();
            song.downcast_ref::<Song>().unwrap().set_selected(false);
        }
    }

    pub fn n_selected_songs(&self) -> u32 {
        let mut count = 0;
        for i in 0..self.imp().store.n_items() {
            let song = self.imp().store.item(i).unwrap();
            if song.downcast_ref::<Song>().unwrap().selected() {
                count += 1;
            }
        }

        count
    }

    /// Collects the keys of all songs in the queue, to check many songs
    /// for duplicates without going through the whole queue each time.
    pub fn song_keys(&self) -> SongKeys {
        let mut keys = SongKeys::default();
        for i in 0..self.imp().store.n_items() {
            let item = self.imp().store.item(i).unwrap();
            keys.insert(item.downcast_ref::<Song>().unwrap());
        }

        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(n: u32) -> (Queue, Vec<Song>) {
        let songs: Vec<Song> = (0..n)
            .map(|i| Song::for_uri(&format!("file:///{i}.ogg")))
            .collect();
        let queue = Queue::default();
        queue.add_songs(&songs);
        (queue, songs)
    }

    fn uris(queue: &Queue) -> Vec<String> {
        (0..queue.n_songs())
            .map(|i| queue.song_at(i).unwrap().uri())
            .collect()
    }

    #[test]
    fn remove_before_current_keeps_current() {
        let (queue, songs) = queue(4);
        queue.skip_song(2);
        queue.remove_song(&songs[0]);
        assert_eq!(queue.current_song(), Some(songs[2].clone()));
        assert_eq!(queue.next_song(), Some(songs[3].clone()));
    }

    #[test]
    fn remove_current_continues_with_next() {
        for mode in [
            RepeatMode::Consecutive,
            RepeatMode::RepeatAll,
            RepeatMode::RepeatOne,
        ] {
            let (queue, songs) = queue(4);
            queue.set_repeat_mode(mode);
            queue.skip_song(1);
            queue.remove_song(&songs[1]);
            assert_eq!(queue.current_song(), None);
            // Removing more songs must not lose the place in the queue
            queue.remove_song(&songs[0]);
            queue.remove_song(&songs[2]);
            assert_eq!(queue.next_song(), Some(songs[3].clone()));
        }
    }

    #[test]
    fn remove_current_allows_going_back() {
        let (queue, songs) = queue(3);
        queue.skip_song(1);
        queue.remove_song(&songs[1]);
        assert_eq!(queue.previous_song(), Some(songs[0].clone()));
    }

    #[test]
    fn remove_current_at_the_end() {
        let (queue, songs) = queue(2);
        queue.skip_song(1);
        queue.remove_song(&songs[1]);
        assert!(queue.is_last_song());
        assert_eq!(queue.next_song(), None);

        let (queue, songs) = self::queue(2);
        queue.set_repeat_mode(RepeatMode::RepeatAll);
        queue.skip_song(1);
        queue.remove_song(&songs[1]);
        assert_eq!(queue.next_song(), Some(songs[0].clone()));
    }

    #[test]
    fn peek_matches_next() {
        for mode in [
            RepeatMode::Consecutive,
            RepeatMode::RepeatAll,
            RepeatMode::RepeatOne,
        ] {
            let (queue, _) = queue(3);
            queue.set_repeat_mode(mode);
            for _ in 0..5 {
                let current = queue.current_song_index();
                let peeked = queue.peek_next_song();
                assert_eq!(queue.current_song_index(), current);
                assert_eq!(queue.next_song(), peeked);
            }
        }
    }

    #[test]
    fn remove_only_song_then_add() {
        let (queue, songs) = queue(1);
        queue.skip_song(0);
        queue.remove_song(&songs[0]);
        assert!(queue.is_empty());
        let song = Song::for_uri("file:///new.ogg");
        queue.add_song(&song);
        assert_eq!(queue.next_song(), Some(song));
    }

    #[test]
    fn remove_keeps_shuffled_order() {
        let (queue, songs) = queue(20);
        queue.skip_song(0);
        queue.set_shuffled(true);
        queue.add_song(&Song::for_uri("file:///late.ogg"));

        let changes = std::rc::Rc::new(Cell::new((0, 0, 0)));
        let seen = changes.clone();
        queue
            .model()
            .connect_items_changed(move |_, pos, removed, added| seen.set((pos, removed, added)));

        for song in &songs[3..9] {
            let mut expected = uris(&queue);
            let pos = expected.iter().position(|u| *u == song.uri()).unwrap();
            expected.remove(pos);
            queue.remove_song(song);
            assert_eq!(uris(&queue), expected);
            assert_eq!(changes.get(), (pos as u32, 1, 0));
        }

        // Back to the original order, still at the right place
        queue.skip_song(5);
        let current = queue.current_song().unwrap();
        let next = queue.song_at(6);
        queue.remove_song(&current);
        queue.set_shuffled(false);
        assert_eq!(queue.next_song(), next);
    }
}
