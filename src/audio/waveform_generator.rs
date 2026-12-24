// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{cell::RefCell, path::PathBuf};

use glib::clone;
use gst::prelude::*;
use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use log::{debug, warn};

use crate::audio::{Controller, PlaybackState, RepeatMode, Song};

/// The number of peaks we compute for each second of a song.
const PEAKS_PER_SECOND: u64 = 4;

/// The directory of the cached waveforms.
#[cfg(not(test))]
fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("bongo").join("waveforms")
}

/// The tests must not touch the cache of the user.
#[cfg(test)]
fn cache_dir() -> PathBuf {
    std::env::temp_dir().join(format!("bongo-test-waveforms-{}", std::process::id()))
}

fn cache_path(uuid: &str) -> PathBuf {
    cache_dir().join(format!("{}.json", uuid))
}

/// Whether the number of peaks is plausible for a song of `duration` seconds.
///
/// Older versions could cache the peaks of one song under the UUID of
/// another. The duration is in whole seconds, and can be an estimate, so we
/// allow for a small difference.
fn peaks_match_duration(n_peaks: usize, duration: u64) -> bool {
    if duration == 0 {
        // Unknown duration
        return true;
    }

    let expected = duration * PEAKS_PER_SECOND;
    let tolerance = u64::max(2 * PEAKS_PER_SECOND, expected / 50);
    expected.abs_diff(n_peaks as u64) <= tolerance
}

mod imp {
    use glib::{ParamSpec, ParamSpecBoolean, Value};
    use once_cell::sync::Lazy;

    use super::*;

    #[derive(Debug, Default)]
    pub struct WaveformGenerator {
        pub song: RefCell<Option<Song>>,
        pub peaks: RefCell<Option<Vec<(f64, f64)>>>,
        pub pipeline: RefCell<Option<(gst::Element, gst::bus::BusWatchGuard)>>,
        pub cache_load: RefCell<Option<glib::JoinHandle<()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaveformGenerator {
        const NAME: &'static str = "WaveformGenerator";
        type Type = super::WaveformGenerator;
    }

    impl WaveformGenerator {
        /// Stops the running pipeline, if any.
        ///
        /// This also removes the bus watch, so messages that are still
        /// queued on the bus are dropped.
        pub fn stop_pipeline(&self) {
            if let Some((pipeline, _bus_watch)) = self.pipeline.take() {
                pipeline.send_event(gst::event::Eos::new());
                match pipeline.set_state(gst::State::Null) {
                    Ok(_) => {}
                    Err(err) => warn!("Unable to set existing pipeline to Null state: {}", err),
                }
            }
        }

        /// Stops everything that could still report peaks.
        pub fn stop(&self) {
            if let Some(cache_load) = self.cache_load.take() {
                cache_load.abort();
            }
            self.stop_pipeline();
        }
    }

    impl ObjectImpl for WaveformGenerator {
        fn dispose(&self) {
            self.stop();
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> =
                Lazy::new(|| vec![ParamSpecBoolean::builder("has-peaks").read_only().build()]);

            PROPERTIES.as_ref()
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "has-peaks" => self.obj().peaks().is_some().to_value(),
                _ => unimplemented!(),
            }
        }
    }
}

glib::wrapper! {
    pub struct WaveformGenerator(ObjectSubclass<imp::WaveformGenerator>);
}

impl Default for WaveformGenerator {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Controller for WaveformGenerator {
    fn set_playback_state(&self, _playback_state: &PlaybackState) {}

    fn set_song(&self, song: &Song) {
        // Whatever is still running belongs to the previous song
        self.imp().stop();
        self.imp().peaks.replace(None);

        self.imp().song.replace(Some(song.clone()));
        self.load_peaks();
    }

    fn set_position(&self, _position: u64, _notify: bool) {}
    fn set_repeat_mode(&self, _mode: RepeatMode) {}
    fn set_volume(&self, _volume: f64) {}
}

impl WaveformGenerator {
    pub fn new() -> Self {
        WaveformGenerator::default()
    }

    pub fn peaks(&self) -> Option<Vec<(f64, f64)>> {
        (*self.imp().peaks.borrow()).as_ref().cloned()
    }

    /// Caches the peaks computed from `song`.
    fn save_peaks(&self, song: &Song) {
        if let Some(peaks) = self.peaks() {
            if let Some(uuid) = song.uuid() {
                glib::mkdir_with_parents(cache_dir(), 0o755);

                let cache = cache_path(&uuid);

                let j = serde_json::to_string(&peaks).unwrap();
                let file = gio::File::for_path(&cache);
                file.replace_contents_async(
                    j,
                    None,
                    false,
                    gio::FileCreateFlags::NONE,
                    gio::Cancellable::NONE,
                    move |_| {
                        debug!("Waveform cached at: {:?}", &cache);
                    },
                );
            }
        }

        self.notify("has-peaks");
    }

    async fn load_peaks_cache(&self, cache: impl AsRef<std::path::Path>, duration: u64) {
        let file = gio::File::for_path(&cache);
        if let Ok((bytes, _tag)) = file.load_contents_future().await {
            match serde_json::from_slice::<Vec<(f64, f64)>>(&bytes[..]) {
                Ok(p) if !peaks_match_duration(p.len(), duration) => {
                    debug!(
                        "Cached waveform has {} peaks for {} seconds, replacing it",
                        p.len(),
                        duration
                    );
                    self.generate_peaks();
                }
                Ok(p) => {
                    debug!("Loaded cached waveform file");
                    self.imp().peaks.replace(Some(p));
                    self.notify("has-peaks");
                }
                Err(err) => {
                    debug!("Could not parse cached waveform file: {}", err);
                    self.generate_peaks();
                }
            }
        } else {
            debug!("Could not read cached waveform file");
            self.generate_peaks();
        }
    }

    fn load_peaks(&self) {
        let song = match self.imp().song.borrow().as_ref() {
            Some(s) => s.clone(),
            None => return,
        };

        if let Some(uuid) = song.uuid() {
            let cache = cache_path(&uuid);
            let duration = song.duration();

            let ctx = glib::MainContext::default();
            let cache_load = ctx.spawn_local(clone!(
                #[weak(rename_to = this)]
                self,
                async move { this.load_peaks_cache(&cache, duration).await }
            ));
            self.imp().cache_load.replace(Some(cache_load));
        }
    }

    fn generate_peaks(&self) {
        // Stop any running pipeline, and ensure that we have nothing to
        // report
        self.imp().stop_pipeline();

        let song = match self.imp().song.borrow().as_ref() {
            Some(s) => s.clone(),
            None => {
                self.imp().peaks.replace(None);
                self.notify("has-peaks");
                return;
            }
        };

        // Reset the peaks vector
        let peaks: Vec<(f64, f64)> = Vec::new();
        self.imp().peaks.replace(Some(peaks));

        let interval = gst::ClockTime::SECOND.nseconds() / PEAKS_PER_SECOND;
        let pipeline_str = format!("uridecodebin name=uridecodebin ! audioconvert ! audio/x-raw,channels=2 ! level name=level interval={interval} ! fakesink name=faked");
        let pipeline = match gst::parse::launch(&pipeline_str) {
            Ok(pipeline) => pipeline,
            Err(err) => {
                warn!("Unable to generate the waveform: {}", err);
                self.imp().peaks.replace(None);
                self.notify("has-peaks");
                return;
            }
        };

        let uridecodebin = pipeline
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .by_name("uridecodebin")
            .unwrap();
        uridecodebin.set_property("uri", song.uri());

        let fakesink = pipeline
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .by_name("faked")
            .unwrap();
        fakesink.set_property("qos", false);
        fakesink.set_property("sync", false);

        let bus = pipeline
            .bus()
            .expect("Pipeline without bus. Shouldn't happen!");

        debug!("Adding bus watch");
        let bus_watch = bus
            .add_watch_local(clone!(
                #[weak(rename_to = this)]
                self,
                #[weak]
                pipeline,
                #[strong]
                song,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move |_, msg| {
                    use gst::MessageView;

                    match msg.view() {
                        MessageView::Eos(..) => {
                            debug!("End of waveform stream");
                            pipeline
                                .set_state(gst::State::Null)
                                .expect("Unable to set 'null' state");
                            // We're done
                            this.imp().pipeline.replace(None);
                            this.save_peaks(&song);
                            return glib::ControlFlow::Break;
                        }
                        MessageView::Error(err) => {
                            warn!("Pipeline error: {:?}", err);
                            pipeline
                                .set_state(gst::State::Null)
                                .expect("Unable to set 'null' state");
                            // We're done
                            this.imp().pipeline.replace(None);
                            this.save_peaks(&song);
                            return glib::ControlFlow::Break;
                        }
                        MessageView::Element(element) => {
                            if let Some(s) = element.structure() {
                                if s.has_name("level") {
                                    let peaks_array = s.get::<&glib::ValueArray>("peak").unwrap();
                                    let v1 = peaks_array[0].get::<f64>().unwrap();
                                    let v2 = peaks_array[1].get::<f64>().unwrap();
                                    // Normalize peaks between 0 and 1
                                    let peak1 = f64::powf(10.0, v1 / 20.0);
                                    let peak2 = f64::powf(10.0, v2 / 20.0);
                                    if let Some(ref mut peaks) = *this.imp().peaks.borrow_mut() {
                                        peaks.push((peak1, peak2));
                                    }
                                }
                            }
                        }
                        _ => (),
                    };

                    glib::ControlFlow::Continue
                }
            ))
            .expect("failed to add bus watch");

        match pipeline.set_state(gst::State::Playing) {
            Ok(_) => {
                self.imp().pipeline.replace(Some((pipeline, bus_watch)));
            }
            Err(err) => {
                warn!("Unable to generate the waveform: {}", err);
                pipeline
                    .set_state(gst::State::Null)
                    .expect("Pipeline reset failed");
                self.imp().peaks.replace(None);
                self.notify("has-peaks");
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::Path,
        sync::Mutex,
        time::{Duration, Instant},
    };

    use super::*;

    // The generator uses the default main context, which only one thread can
    // run at a time
    static MAIN_CONTEXT: Mutex<()> = Mutex::new(());

    fn with_main_context(test: impl FnOnce(&glib::MainContext)) {
        let _lock = MAIN_CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
        gst::init().unwrap();
        fs::create_dir_all(cache_dir()).unwrap();

        let ctx = glib::MainContext::default();
        let _guard = ctx.acquire().unwrap();
        test(&ctx);

        fs::remove_dir_all(cache_dir()).unwrap();
    }

    fn run_until(ctx: &glib::MainContext, condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(30), "Timed out");
            if !ctx.iteration(false) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn run_for(ctx: &glib::MainContext, duration: Duration) {
        let start = Instant::now();
        run_until(ctx, || start.elapsed() >= duration);
    }

    /// Creates a silent song.
    fn song(uuid: &str, duration: u32) -> Song {
        const RATE: u32 = 8000;

        let size = duration * RATE;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + size).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // Channels
        wav.extend_from_slice(&RATE.to_le_bytes());
        wav.extend_from_slice(&RATE.to_le_bytes()); // Bytes per second
        wav.extend_from_slice(&1u16.to_le_bytes()); // Bytes per frame
        wav.extend_from_slice(&8u16.to_le_bytes()); // Bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&size.to_le_bytes());
        wav.resize(wav.len() + size as usize, 128);

        let path = cache_dir().join(format!("{uuid}.wav"));
        fs::write(&path, wav).unwrap();
        Song::for_test(&gio::File::for_path(path).uri(), uuid, duration.into())
    }

    fn write_cache(uuid: &str, peaks: &[(f64, f64)]) {
        fs::write(cache_path(uuid), serde_json::to_string(peaks).unwrap()).unwrap();
    }

    fn read_cache(path: &Path) -> Option<Vec<(f64, f64)>> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    #[test]
    fn plausible_peaks() {
        assert!(peaks_match_duration(60, 15));
        assert!(peaks_match_duration(64, 15));
        assert!(peaks_match_duration(5064, 1265));
        assert!(peaks_match_duration(1940, 0));
        assert!(!peaks_match_duration(1940, 15));
        assert!(!peaks_match_duration(0, 15));
        assert!(!peaks_match_duration(1200, 200));
    }

    #[test]
    fn song_change_stops_pipeline() {
        with_main_context(|ctx| {
            let long = song("long", 3600);
            let short = song("short", 15);
            let cached = vec![(0.5, 0.25); 60];
            write_cache("short", &cached);

            let generator = WaveformGenerator::new();
            generator.set_song(&long);
            run_until(ctx, || generator.peaks().is_some_and(|p| !p.is_empty()));
            assert!(generator.imp().pipeline.borrow().is_some());

            generator.set_song(&short);
            assert!(generator.imp().pipeline.borrow().is_none());
            assert!(generator.peaks().is_none());

            run_until(ctx, || generator.peaks().is_some());
            run_for(ctx, Duration::from_millis(500));
            assert_eq!(generator.peaks(), Some(cached.clone()));
            assert_eq!(read_cache(&cache_path("short")), Some(cached));
            assert!(!cache_path("long").exists());
        });
    }

    #[test]
    fn late_cache_load_is_ignored() {
        with_main_context(|ctx| {
            let old = song("old", 15);
            let new = song("new", 15);
            write_cache("new", &[(0.5, 0.5); 60]);

            // Reading from a named pipe blocks until we write to it, so the
            // old cache always loads after the new one
            let old_cache = cache_path("old");
            let status = std::process::Command::new("mkfifo")
                .arg(&old_cache)
                .status()
                .unwrap();
            assert!(status.success());

            let generator = WaveformGenerator::new();
            generator.set_song(&old);
            // Start reading the old cache
            run_for(ctx, Duration::from_millis(100));
            assert!(generator.peaks().is_none());

            generator.set_song(&new);
            run_until(ctx, || generator.peaks().is_some());

            // On a thread, as this would block if nobody reads the old cache
            std::thread::spawn(move || {
                let peaks = serde_json::to_string(&vec![(0.1, 0.1); 60]).unwrap();
                let _ = fs::write(old_cache, peaks);
            });
            run_for(ctx, Duration::from_millis(500));
            assert_eq!(generator.peaks(), Some(vec![(0.5, 0.5); 60]));
        });
    }

    #[test]
    fn wrong_cache_is_replaced() {
        with_main_context(|ctx| {
            let song = song("wrong", 15);
            write_cache("wrong", &[(0.5, 0.5); 1940]);

            let generator = WaveformGenerator::new();
            generator.set_song(&song);

            let path = cache_path("wrong");
            run_until(ctx, || read_cache(&path).is_some_and(|p| p.len() != 1940));
            assert_eq!(read_cache(&path), generator.peaks());
            assert!(peaks_match_duration(generator.peaks().unwrap().len(), 15));
        });
    }
}
