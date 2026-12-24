// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Plays songs on a renderer.
//!
//! [`UpnpBackend`] lives on the main thread, and only sends commands to the
//! worker on the network thread, which talks to the renderer.

use std::{
    pin::pin,
    sync::mpsc,
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender};
use futures::future::{select, Either};
use gtk::glib;
use log::{debug, error, warn};

use super::{
    didl,
    discovery::Renderer,
    file_server::FileServer,
    local_address,
    soap::{format_time, parse_time, Client, Error, Service, Values},
    tracker::{Change, Tracker, TransportState},
};
use crate::audio::{Backend, BackendEvent, PlaybackAction, Session, Track};

const POLL_TIMEOUT: Duration = Duration::from_secs(2);
/// Some renderers open the song before they answer.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(8);
const QUIT_TIMEOUT: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(250);
/// Failed requests in a row, until we give up on the renderer.
const MAX_FAILURES: u32 = 3;

// The clock of the worker counts seconds, like the one of the tracker

/// Between two changes of the volume.
const VOLUME_INTERVAL: f64 = 0.1;
/// Between two questions for the volume, and after we changed it.
const VOLUME_POLL_INTERVAL: f64 = 2.0;
/// Between two questions for the state, until the song has started.
const START_POLL_INTERVAL: f64 = 0.3;
const PLAYING_POLL_INTERVAL: f64 = 1.0;
const PAUSED_POLL_INTERVAL: f64 = 2.0;
/// Between two attempts to stop the renderer.
const STOP_INTERVAL: f64 = 1.0;

#[derive(Debug)]
pub enum Command {
    Connect(Box<Renderer>, Session),
    Disconnect,
    Load(Load),
    Play,
    Pause,
    Stop,
    Seek(u64),
    SetVolume(f64),
    SetNext(Option<Track>),
    Quit(mpsc::Sender<()>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    track: Option<Track>,
    start: u64,
    play: bool,
    session: Session,
}

#[derive(Debug)]
pub struct UpnpBackend {
    renderer: Renderer,
    commands: Sender<Command>,
}

impl UpnpBackend {
    pub fn new(renderer: Renderer, commands: Sender<Command>) -> Self {
        Self { renderer, commands }
    }

    fn send(&self, command: Command) {
        if let Err(e) = self.commands.try_send(command) {
            error!("The network thread is gone: {e}");
        }
    }
}

impl Backend for UpnpBackend {
    fn activate(&self, session: Session) {
        self.send(Command::Connect(Box::new(self.renderer.clone()), session));
    }

    fn deactivate(&self) {
        self.send(Command::Disconnect);
    }

    fn load(&self, track: Option<Track>, start: u64, play: bool, session: Session) {
        self.send(Command::Load(Load {
            track,
            start,
            play,
            session,
        }));
    }

    fn play(&self) {
        self.send(Command::Play);
    }

    fn pause(&self) {
        self.send(Command::Pause);
    }

    fn stop(&self) {
        self.send(Command::Stop);
    }

    fn seek(&self, position: u64) {
        self.send(Command::Seek(position));
    }

    fn set_volume(&self, volume: f64) {
        self.send(Command::SetVolume(volume));
    }

    fn set_next(&self, track: Option<Track>) {
        self.send(Command::SetNext(track));
    }

    fn shutdown(&self) {
        let (sender, receiver) = mpsc::channel();
        self.send(Command::Quit(sender));
        let _ = receiver.recv_timeout(QUIT_TIMEOUT);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Transport {
    Play,
    Pause,
    Stop,
}

/// What we were asked for, and did not do yet. New commands replace the ones
/// they make pointless, so that a slow renderer never lags behind.
#[derive(Debug, Default)]
struct Wanted {
    disconnect: bool,
    connect: Option<(Box<Renderer>, Session)>,
    load: Option<Load>,
    transport: Option<Transport>,
    seek: Option<u64>,
    volume: Option<f64>,
    next: Option<Option<Track>>,
    quit: Option<mpsc::Sender<()>>,
}

impl Wanted {
    fn push(&mut self, command: Command) {
        match command {
            Command::Connect(renderer, session) => {
                *self = Self {
                    disconnect: true,
                    connect: Some((renderer, session)),
                    quit: self.quit.take(),
                    ..Default::default()
                }
            }
            Command::Disconnect => {
                *self = Self {
                    disconnect: true,
                    quit: self.quit.take(),
                    ..Default::default()
                }
            }
            Command::Load(load) => {
                self.load = Some(load);
                self.transport = None;
                self.seek = None;
                self.next = None;
            }
            Command::Play => match &mut self.load {
                Some(load) => load.play = true,
                None => self.transport = Some(Transport::Play),
            },
            Command::Pause => match &mut self.load {
                Some(load) => load.play = false,
                None => self.transport = Some(Transport::Pause),
            },
            Command::Stop => {
                self.seek = None;
                match &mut self.load {
                    Some(load) => {
                        load.play = false;
                        load.start = 0;
                    }
                    None => self.transport = Some(Transport::Stop),
                }
            }
            Command::Seek(position) => match &mut self.load {
                Some(load) => load.start = position,
                None => self.seek = Some(position),
            },
            Command::SetVolume(volume) => self.volume = Some(volume),
            Command::SetNext(track) => self.next = Some(track),
            Command::Quit(sender) => self.quit = Some(sender),
        }
    }

    /// Whether we have to leave the renderer right away.
    fn leaves(&self) -> bool {
        self.disconnect || self.quit.is_some()
    }

    /// Whether the current song is not wanted any more.
    fn supersedes(&self) -> bool {
        self.leaves() || self.load.is_some()
    }
}

/// Why we stopped in the middle of something.
#[derive(Debug, PartialEq)]
enum Abort {
    /// The renderer does not answer any more.
    Lost,
    /// There is something more important to do.
    Interrupted,
}

struct Output {
    renderer: Renderer,
    server: FileServer,
    session: Session,
    /// The song to play. It only is on the renderer if there is a tracker.
    track: Option<Track>,
    /// Where to start `track`, once it is played
    start: u64,
    /// Set while the renderer has our song
    tracker: Option<Tracker>,
    /// We are done with our song, but the renderer did not confirm yet that
    /// it stopped
    unstopped: bool,
    /// Where to seek to when the song has started
    pending_seek: Option<u64>,
    next: Option<Track>,
    next_sent: Option<Track>,
    /// The last position we reported
    position: Option<u64>,
    volume: Option<u32>,
    failures: u32,
    last_poll: f64,
    last_volume_poll: f64,
    last_volume_change: f64,
    last_stop: f64,
}

struct Worker {
    commands: Receiver<Command>,
    events: Sender<PlaybackAction>,
    client: Client,
    wanted: Wanted,
    clock: Instant,
}

/// Handles the commands, until the sender is gone.
pub async fn run(commands: Receiver<Command>, events: Sender<PlaybackAction>) {
    let mut worker = Worker {
        commands,
        events,
        client: Client::new(),
        wanted: Wanted::default(),
        clock: Instant::now(),
    };
    let mut output: Option<Output> = None;

    loop {
        let urgent = worker.wanted.leaves() || (output.is_some() && worker.wanted.supersedes());
        let command = match &output {
            _ if urgent => None,
            Some(_) => {
                let tick = glib::timeout_future(TICK);
                match select(pin!(worker.commands.recv()), tick).await {
                    Either::Left((command, _)) => Some(command),
                    Either::Right(_) => None,
                }
            }
            None => Some(worker.commands.recv().await),
        };
        match command {
            Some(Ok(command)) => worker.wanted.push(command),
            Some(Err(_)) => return,
            None => (),
        }
        worker.receive();

        if let Some(done) = worker.wanted.quit.take() {
            if let Some(output) = &mut output {
                worker.release(output, QUIT_TIMEOUT).await;
            }
            let _ = done.send(());
            return;
        }

        if std::mem::take(&mut worker.wanted.disconnect) {
            if let Some(mut output) = output.take() {
                worker.release(&mut output, POLL_TIMEOUT).await;
            }
        }
        if let Some((renderer, session)) = worker.wanted.connect.take() {
            output = worker.connect(*renderer, session);
        }

        let Some(current) = &mut output else {
            continue;
        };
        if worker.step(current).await == Err(Abort::Lost) {
            warn!("{} does not answer any more", current.renderer.name);
            worker.send(current, BackendEvent::Lost);
            output = None;
        }
    }
}

impl Worker {
    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    /// Takes in everything that was sent in the meantime.
    fn receive(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            self.wanted.push(command);
        }
    }

    fn send(&self, output: &Output, event: BackendEvent) {
        let _ = self
            .events
            .try_send(PlaybackAction::Backend(output.session, event));
    }

    fn connect(&self, renderer: Renderer, session: Session) -> Option<Output> {
        debug!("Connecting to {}", renderer.name);
        // Our address may have changed since the renderer was found
        let server = local_address(renderer.address)
            .and_then(|local| FileServer::new(local, renderer.address));
        match server {
            Ok(server) => Some(Output {
                renderer,
                server,
                session,
                track: None,
                start: 0,
                tracker: None,
                unstopped: false,
                pending_seek: None,
                next: None,
                next_sent: None,
                position: None,
                volume: None,
                failures: 0,
                last_poll: f64::MIN,
                last_volume_poll: f64::MIN,
                last_volume_change: f64::MIN,
                last_stop: f64::MIN,
            }),
            Err(e) => {
                error!("Unable to start the file server: {e}");
                let _ = self
                    .events
                    .try_send(PlaybackAction::Backend(session, BackendEvent::Lost));
                None
            }
        }
    }

    /// Leaves the renderer. It is stopped, but only if it still has our song.
    async fn release(&self, output: &mut Output, timeout: Duration) {
        if output.tracker.take().is_some() || output.unstopped {
            let args = [("InstanceID", "0")];
            let service = &output.renderer.av_transport;
            let _ = self.client.call(service, "Stop", &args, timeout).await;
        }
    }

    /// Sends a request, and takes in commands while it waits for the answer.
    /// It does not wait any longer if we have to leave the renderer.
    async fn call(
        &mut self,
        service: &Service,
        action: &str,
        args: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Result<Values, Error>, Abort> {
        let mut answer = pin!(self.client.call(service, action, args, timeout));
        loop {
            match select(answer.as_mut(), pin!(self.commands.recv())).await {
                Either::Left((res, _)) => return Ok(res),
                Either::Right((Ok(command), _)) => self.wanted.push(command),
                Either::Right((Err(_), _)) => return Err(Abort::Interrupted),
            }
            if self.wanted.leaves() {
                debug!("{action} was interrupted");
                return Err(Abort::Interrupted);
            }
        }
    }

    /// Sends a request to the transport of the renderer. If there is no
    /// answer, it tries again. `Ok(Err(_))` means that the request was refused.
    async fn transport(
        &mut self,
        output: &mut Output,
        action: &str,
        args: &[(&str, &str)],
    ) -> Result<Result<Values, Error>, Abort> {
        let mut all_args = vec![("InstanceID", "0")];
        all_args.extend_from_slice(args);
        loop {
            debug!("{action}");
            let service = &output.renderer.av_transport;
            match self
                .call(service, action, &all_args, COMMAND_TIMEOUT)
                .await?
            {
                Err(Error::Network(_)) => output.failed()?,
                res => {
                    output.failures = 0;
                    return Ok(res);
                }
            }
            if self.wanted.supersedes() {
                return Err(Abort::Interrupted);
            }
        }
    }

    /// Stops our song. If that does not work, `step()` tries again.
    async fn stop(&mut self, output: &mut Output) -> Result<(), Abort> {
        output.pending_seek = None;
        output.next_sent = None;
        if output.tracker.take().is_some() {
            output.unstopped = true;
            output.last_stop = f64::MIN;
        }
        self.confirm_stop(output).await
    }

    async fn confirm_stop(&mut self, output: &mut Output) -> Result<(), Abort> {
        let first = output.last_stop == f64::MIN;
        if !output.unstopped || self.now() - output.last_stop < STOP_INTERVAL {
            return Ok(());
        }
        output.last_stop = self.now();

        // It may have stopped in the meantime, or play something else
        if !first {
            let Some((state, info)) = self.fetch_state(output).await? else {
                return Ok(());
            };
            let uri = info.get("TrackURI").map_or("", |s| s);
            if state == TransportState::Stopped || !(uri.is_empty() || output.server.serves(uri)) {
                output.unstopped = false;
                return Ok(());
            }
        }

        debug!("Stop");
        let args = [("InstanceID", "0")];
        let service = &output.renderer.av_transport;
        match self.call(service, "Stop", &args, POLL_TIMEOUT).await? {
            Ok(_) => {
                output.unstopped = false;
                output.failures = 0;
                Ok(())
            }
            Err(Error::Fault(..)) => {
                output.failures = 0;
                Ok(())
            }
            Err(Error::Network(_)) => output.failed(),
        }
    }

    async fn step(&mut self, output: &mut Output) -> Result<(), Abort> {
        self.change_volume(output).await?;

        if let Some(load) = self.wanted.load.take() {
            output.session = load.session;
            output.track = load.track;
            output.start = load.start;
            output.position = None;
            output.next = None;
            if load.play && output.track.is_some() {
                self.start(output).await?;
            } else {
                self.stop(output).await?;
            }
            self.receive();
        }
        if self.wanted.supersedes() {
            return Ok(());
        }

        if let Some(position) = self.wanted.seek.take() {
            self.seek(output, position).await?;
        }
        if let Some(transport) = self.wanted.transport.take() {
            self.change_transport(output, transport).await?;
        }
        if let Some(next) = self.wanted.next.take() {
            output.next = next;
        }

        self.confirm_stop(output).await?;
        self.poll(output).await?;
        self.receive();
        if !self.wanted.supersedes() {
            self.announce_next(output).await?;
        }
        self.report_position(output);
        Ok(())
    }

    /// Makes the renderer play the current song from `output.start`.
    async fn start(&mut self, output: &mut Output) -> Result<(), Abort> {
        let Some(track) = output.track.clone() else {
            return Ok(());
        };
        let path = track.path.clone().unwrap_or_default();
        let Some(mime) = didl::supported_mime_type(&path, &output.renderer.sink) else {
            debug!("{} does not support {}", output.renderer.name, track.uri);
            self.stop(output).await?;
            self.send(output, BackendEvent::Unsupported);
            return Ok(());
        };

        let file = output.server.register(&path, &mime, track.cover.as_ref());
        output.server.retain(&[&file.token]);
        let metadata = didl::metadata(&track, &mime, &file.url, file.cover_url.as_deref());
        let args = [
            ("CurrentURI", file.url.as_str()),
            ("CurrentURIMetaData", metadata.as_str()),
        ];

        let mut res = self.transport(output, "SetAVTransportURI", &args).await?;
        if res.is_err() {
            // Some renderers only accept a new song when they are stopped,
            // whoever started the old one
            let _ = self.transport(output, "Stop", &[]).await?;
            res = self.transport(output, "SetAVTransportURI", &args).await?;
        }
        if let Err(e) = res {
            return self.refused(output, &track.uri, e).await;
        }
        output.next_sent = None;
        output.pending_seek = Some(output.start).filter(|s| *s > 0);
        output.tracker = Some(Tracker::new(file.token, track.duration, self.now()));
        output.unstopped = false;

        // Do not even start, if there is something else to play by now
        self.receive();
        if self.wanted.supersedes() {
            return Ok(());
        }

        if let Err(e) = self.transport(output, "Play", &[("Speed", "1")]).await? {
            return self.refused(output, &track.uri, e).await;
        }
        let now = self.now();
        if let Some(tracker) = &mut output.tracker {
            tracker.set_playing(true, now);
        }
        output.last_poll = f64::MIN;
        Ok(())
    }

    async fn refused(&mut self, output: &mut Output, uri: &str, e: Error) -> Result<(), Abort> {
        warn!("{} refused {uri}: {e:?}", output.renderer.name);
        self.stop(output).await?;
        self.send(output, BackendEvent::Failed);
        Ok(())
    }

    async fn seek(&mut self, output: &mut Output, position: u64) -> Result<(), Abort> {
        let started = output.tracker.as_ref().map(|t| t.started());
        match started {
            // Not on the renderer (any more)
            None => output.start = position,
            Some(false) => output.pending_seek = Some(position),
            Some(true) => {
                let target = format_time(position);
                let args = [("Unit", "REL_TIME"), ("Target", target.as_str())];
                if let Err(e) = self.transport(output, "Seek", &args).await? {
                    warn!("{} refused to seek: {e:?}", output.renderer.name);
                    return Ok(());
                }
                let now = self.now();
                if let Some(tracker) = &mut output.tracker {
                    tracker.seek(position as f64, now);
                }
            }
        }
        output.position = Some(position);
        self.send(output, BackendEvent::Position(position, true));
        Ok(())
    }

    async fn change_transport(
        &mut self,
        output: &mut Output,
        transport: Transport,
    ) -> Result<(), Abort> {
        let now = self.now();
        let state = output
            .tracker
            .as_ref()
            .map(|t| (t.playing(), t.started(), t.position(now) as u64));
        match (transport, state) {
            (Transport::Play, None) => self.start(output).await?,
            (Transport::Play, Some((true, _, _))) => (),
            (Transport::Play, Some((false, _, position))) => {
                match self.transport(output, "Play", &[("Speed", "1")]).await? {
                    Ok(_) => {
                        let now = self.now();
                        if let Some(tracker) = &mut output.tracker {
                            tracker.set_playing(true, now);
                        }
                    }
                    Err(_) => {
                        output.start = position;
                        self.start(output).await?;
                    }
                }
            }
            (Transport::Pause, Some((true, true, position))) => {
                match self.transport(output, "Pause", &[]).await? {
                    Ok(_) => {
                        let now = self.now();
                        if let Some(tracker) = &mut output.tracker {
                            tracker.set_playing(false, now);
                        }
                    }
                    // Not all renderers can pause
                    Err(_) => {
                        output.start = position;
                        self.stop(output).await?;
                    }
                }
            }
            (Transport::Pause, Some((true, false, _))) => {
                output.start = output.pending_seek.unwrap_or(0);
                self.stop(output).await?;
            }
            (Transport::Pause, _) => (),
            (Transport::Stop, _) => {
                output.start = 0;
                output.position = Some(0);
                self.send(output, BackendEvent::Position(0, true));
                self.stop(output).await?;
            }
        }
        Ok(())
    }

    async fn change_volume(&mut self, output: &mut Output) -> Result<(), Abort> {
        let now = self.now();
        let Some(service) = &output.renderer.rendering_control else {
            self.wanted.volume = None;
            return Ok(());
        };
        let args = [("InstanceID", "0"), ("Channel", "Master")];

        if now - output.last_volume_change >= VOLUME_INTERVAL {
            if let Some(volume) = self.wanted.volume.take() {
                let max = output.renderer.max_volume;
                let value = (volume.clamp(0.0, 1.0) * max as f64).round() as u32;
                // Never change it before we know it
                if output.volume.is_some_and(|v| v != value) {
                    let text = value.to_string();
                    let args = [args[0], args[1], ("DesiredVolume", text.as_str())];
                    let res = self.call(service, "SetVolume", &args, POLL_TIMEOUT).await?;
                    // If it failed, we do not know the volume any more: the
                    // next answer is reported, whatever it is
                    output.volume = res.is_ok().then_some(value);
                    output.last_volume_change = self.now();
                }
                return Ok(());
            }
        }

        // Somebody can change the volume on the device; but right after we
        // changed it, the renderer may still report the old one
        if now - output.last_volume_poll >= VOLUME_POLL_INTERVAL
            && now - output.last_volume_change >= VOLUME_POLL_INTERVAL
        {
            let res = self.call(service, "GetVolume", &args, POLL_TIMEOUT).await?;
            output.last_volume_poll = self.now();
            let value = res
                .ok()
                .and_then(|v| v.get("CurrentVolume")?.parse::<u32>().ok());
            if value.is_some() && value != output.volume {
                output.volume = value;
                let volume = value.unwrap_or(0) as f64 / output.renderer.max_volume as f64;
                self.send(output, BackendEvent::Volume(volume.min(1.0)));
            }
        }
        Ok(())
    }

    /// Asks the renderer for its state. `None` if there was no answer.
    ///
    /// A refused question is an answer, too: the renderer is there, but busy.
    async fn fetch_state(
        &mut self,
        output: &mut Output,
    ) -> Result<Option<(TransportState, Values)>, Abort> {
        let args = [("InstanceID", "0")];
        let mut answers = [Values::new(), Values::new()];
        for (answer, action) in answers
            .iter_mut()
            .zip(["GetTransportInfo", "GetPositionInfo"])
        {
            let service = &output.renderer.av_transport;
            match self.call(service, action, &args, POLL_TIMEOUT).await? {
                Ok(values) => *answer = values,
                Err(Error::Fault(..)) => (),
                Err(Error::Network(_)) => {
                    output.failed()?;
                    return Ok(None);
                }
            }
        }
        output.failures = 0;
        let [state, info] = answers;
        let state = TransportState::parse(state.get("CurrentTransportState").map_or("", |s| s));
        Ok(Some((state, info)))
    }

    /// Follows what the renderer is doing.
    async fn poll(&mut self, output: &mut Output) -> Result<(), Abort> {
        let interval = match &output.tracker {
            None => return Ok(()),
            Some(t) if !t.started() => START_POLL_INTERVAL,
            Some(t) if t.playing() => PLAYING_POLL_INTERVAL,
            Some(_) => PAUSED_POLL_INTERVAL,
        };
        if self.now() - output.last_poll < interval {
            return Ok(());
        }
        output.last_poll = self.now();

        let Some((state, info)) = self.fetch_state(output).await? else {
            return Ok(());
        };
        let uri = info.get("TrackURI").map_or("", |s| s);
        let position = info.get("RelTime").and_then(|t| parse_time(t));
        let now = self.now();
        let Some(tracker) = &mut output.tracker else {
            return Ok(());
        };
        let change = tracker.update(state, uri, position, now);
        let position = tracker.position(now) as u64;
        if change != Change::None {
            debug!("{change:?} at {position} s ({state:?}, {uri})");
        }

        match change {
            Change::None => (),
            Change::Started => {
                if let Some(position) = output.pending_seek.take() {
                    self.seek(output, position).await?;
                }
            }
            Change::NotStarted => {
                let requested = output.server.requested(tracker.token());
                let port = output.server.port();
                self.stop(output).await?;
                self.send(
                    output,
                    if requested {
                        BackendEvent::Failed
                    } else {
                        BackendEvent::Blocked(port)
                    },
                );
            }
            Change::Ended => {
                output.start = 0;
                if state == TransportState::Stopped {
                    output.tracker = None;
                    output.next_sent = None;
                } else {
                    // It already plays a song we do not want
                    self.stop(output).await?;
                }
                self.send(output, BackendEvent::EndOfStream);
            }
            Change::NextStarted => {
                if let (Some(next), Some(token)) =
                    (output.next_sent.take(), tracker.next().map(str::to_string))
                {
                    let started =
                        std::mem::replace(tracker, Tracker::new(token, next.duration, now));
                    debug!("{} is done", started.token());
                    let position = info.get("RelTime").and_then(|t| parse_time(t));
                    tracker.update(state, uri, position, now);
                    output.server.retain(&[tracker.token()]);
                    output.track = Some(next.clone());
                    output.start = 0;
                    output.next = None;
                    output.position = None;
                    self.send(output, BackendEvent::NextStarted(next.uri));
                }
            }
            Change::PausedOutside => self.send(output, BackendEvent::Paused),
            Change::ResumedOutside => self.send(output, BackendEvent::Resumed),
            Change::StoppedOutside | Change::TakenOver => {
                let was_playing = tracker.playing();
                output.tracker = None;
                output.next_sent = None;
                output.start = position;
                if was_playing {
                    self.send(output, BackendEvent::Paused);
                }
            }
        }
        Ok(())
    }

    /// Tells the renderer which song comes next, for gapless playback.
    async fn announce_next(&mut self, output: &mut Output) -> Result<(), Abort> {
        if !output.renderer.can_set_next || output.next == output.next_sent {
            return Ok(());
        }
        if !output.tracker.as_ref().is_some_and(|t| t.started()) {
            return Ok(());
        }

        // An unsupported song is not announced: the normal way reports it
        let next = output.next.as_ref().and_then(|track| {
            let path = track.path.clone()?;
            let mime = didl::supported_mime_type(&path, &output.renderer.sink)?;
            Some((track, path, mime))
        });
        let (file, metadata) = match &next {
            Some((track, path, mime)) => {
                let file = output.server.register(path, mime, track.cover.as_ref());
                let metadata = didl::metadata(track, mime, &file.url, file.cover_url.as_deref());
                (Some(file), metadata)
            }
            None if output.tracker.as_ref().is_some_and(|t| t.next().is_none()) => {
                output.next_sent = output.next.clone();
                return Ok(());
            }
            None => (None, String::new()),
        };

        output.next_sent = output.next.clone();
        let url = file.as_ref().map_or("", |f| f.url.as_str());
        let args = [("NextURI", url), ("NextURIMetaData", metadata.as_str())];
        let accepted = self
            .transport(output, "SetNextAVTransportURI", &args)
            .await?
            .is_ok();

        if let Some(tracker) = &mut output.tracker {
            tracker.set_next(file.filter(|_| accepted).map(|f| f.token));
            let mut tokens = vec![tracker.token()];
            tokens.extend(tracker.next());
            output.server.retain(&tokens);
        }
        Ok(())
    }

    fn report_position(&self, output: &mut Output) {
        let now = self.now();
        let position = match &output.tracker {
            Some(t) if t.started() => t.position(now) as u64,
            _ => return,
        };
        if output.position != Some(position) {
            output.position = Some(position);
            self.send(output, BackendEvent::Position(position, false));
        }
    }
}

impl Output {
    fn failed(&mut self) -> Result<(), Abort> {
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            Err(Abort::Lost)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, net::Ipv4Addr, rc::Rc};

    use soup::prelude::*;

    use super::*;

    fn load(session: Session) -> Command {
        Command::Load(Load {
            track: None,
            start: 0,
            play: true,
            session,
        })
    }

    #[test]
    fn only_the_last_song_counts() {
        let mut wanted = Wanted::default();
        for i in 0..10 {
            wanted.push(load(i));
            wanted.push(Command::SetNext(None));
            wanted.push(Command::Seek(i));
            wanted.push(Command::Pause);
        }
        wanted.push(load(10));
        assert_eq!(wanted.load.as_ref().unwrap().session, 10);
        assert!(wanted.load.as_ref().unwrap().play);
        assert_eq!(wanted.seek, None);
        assert_eq!(wanted.transport, None);
        assert!(wanted.next.is_none());
    }

    #[test]
    fn commands_change_a_waiting_song() {
        let mut wanted = Wanted::default();
        wanted.push(load(1));
        wanted.push(Command::Seek(30));
        wanted.push(Command::Pause);
        let song = wanted.load.as_ref().unwrap();
        assert_eq!((song.start, song.play), (30, false));
        wanted.push(Command::Play);
        assert!(wanted.load.as_ref().unwrap().play);

        // The end of the queue: the first song is loaded, but never played
        wanted.push(Command::Stop);
        let song = wanted.load.as_ref().unwrap();
        assert_eq!((song.start, song.play), (0, false));
    }

    #[test]
    fn a_new_renderer_starts_from_scratch() {
        let mut wanted = Wanted::default();
        wanted.push(load(1));
        wanted.push(Command::SetVolume(1.0));
        wanted.push(Command::Disconnect);
        assert!(wanted.load.is_none());
        // The volume of this computer must never reach a renderer
        assert!(wanted.volume.is_none());
        assert!(wanted.disconnect);
    }

    /// A renderer that can misbehave.
    #[derive(Default)]
    struct Fake {
        /// These actions are refused.
        refuse: Vec<&'static str>,
        /// This action is never answered.
        hang: Option<&'static str>,
        playing: bool,
        paused: bool,
        uri: String,
        log: Vec<String>,
    }

    type SharedFake = Rc<RefCell<Fake>>;

    const LOCALHOST: Ipv4Addr = Ipv4Addr::LOCALHOST;

    fn answer(fake: &SharedFake, msg: &soup::ServerMessage) {
        let headers = msg.request_headers().unwrap();
        let action = headers.one("SOAPAction").unwrap();
        let action = action.split('#').nth(1).unwrap().trim_matches('"');
        let body = msg.request_body().unwrap().flatten();
        let body = String::from_utf8(body.unwrap().to_vec()).unwrap();

        let mut fake = fake.borrow_mut();
        if !action.starts_with("Get") {
            fake.log.push(action.to_string());
        }
        if fake.hang == Some(action) {
            msg.pause();
            return;
        }
        if fake.refuse.contains(&action) {
            msg.set_status(500, None);
            return;
        }
        match action {
            "SetAVTransportURI" => {
                let uri = body.split("<CurrentURI>").nth(1).unwrap();
                fake.uri = uri.split('<').next().unwrap().to_string();
            }
            "Play" => (fake.playing, fake.paused) = (true, false),
            "Pause" => fake.paused = true,
            "Stop" => (fake.playing, fake.paused) = (false, false),
            _ => (),
        }
        let state = match (fake.playing, fake.paused) {
            (true, true) => "PAUSED_PLAYBACK",
            (true, false) => "PLAYING",
            _ => "STOPPED",
        };
        let values = format!(
            "<CurrentTransportState>{state}</CurrentTransportState><CurrentVolume>20</CurrentVolume>\
             <TrackURI>{}</TrackURI><RelTime>0:00:05</RelTime>",
            fake.uri
        );
        let body = format!("<r><{action}Response>{values}</{action}Response></r>");
        msg.set_response(Some("text/xml"), soup::MemoryUse::Copy, body.as_bytes());
        msg.set_status(200, None);
    }

    /// Runs `test` with a worker that is connected to a fake renderer.
    fn with_fake<F: std::future::Future<Output = ()>>(
        test: impl FnOnce(SharedFake, Sender<Command>, Receiver<PlaybackAction>) -> F,
    ) {
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let fake = SharedFake::default();
                let server = soup::Server::builder().build();
                let shared = fake.clone();
                server.add_handler(None, move |_, msg, _, _| answer(&shared, msg));
                let address = super::super::socket_address(LOCALHOST, 0);
                server
                    .listen(&address, soup::ServerListenOptions::empty())
                    .unwrap();
                let port = server.uris().first().unwrap().port();

                let service = |name: &str| Service {
                    service_type: format!("urn:schemas-upnp-org:service:{name}:1"),
                    control_url: format!("http://{LOCALHOST}:{port}/{name}"),
                };
                let renderer = Renderer {
                    udn: "uuid:fake".to_string(),
                    name: "Fake".to_string(),
                    address: LOCALHOST,
                    location: String::new(),
                    av_transport: service("AVTransport"),
                    rendering_control: Some(service("RenderingControl")),
                    max_volume: 100,
                    can_set_next: false,
                    sink: Vec::new(),
                };
                let (commands, receiver) = async_channel::unbounded();
                let (sender, events) = async_channel::unbounded();
                context.spawn_local(run(receiver, sender));
                commands
                    .try_send(Command::Connect(Box::new(renderer), 1))
                    .unwrap();
                context.block_on(test(fake, commands, events));
            })
            .unwrap();
    }

    fn song() -> Command {
        Command::Load(Load {
            track: Some(Track {
                uri: "file:///song.flac".to_string(),
                path: Some("/song.flac".into()),
                title: "Song".to_string(),
                artist: String::new(),
                album: String::new(),
                duration: 100,
                cover: None,
            }),
            start: 0,
            play: true,
            session: 1,
        })
    }

    async fn wait_for(what: &str, condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting: {}",
                what
            );
            glib::timeout_future(Duration::from_millis(20)).await;
        }
    }

    async fn sleep(secs: f64) {
        glib::timeout_future(Duration::from_secs_f64(secs)).await;
    }

    fn volumes(events: &Receiver<PlaybackAction>) -> Vec<f64> {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|e| match e {
                PlaybackAction::Backend(_, BackendEvent::Volume(v)) => Some(v),
                _ => None,
            })
            .collect()
    }

    fn lost(events: &Receiver<PlaybackAction>) -> bool {
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, PlaybackAction::Backend(_, BackendEvent::Lost)))
    }

    #[test]
    fn a_refused_stop_is_repeated() {
        with_fake(|fake, commands, _events| async move {
            commands.try_send(song()).unwrap();
            wait_for("start", || fake.borrow().playing).await;
            fake.borrow_mut().refuse = vec!["Stop"];
            commands.try_send(Command::Stop).unwrap();
            wait_for("stop", || fake.borrow().log.iter().any(|a| a == "Stop")).await;
            assert!(fake.borrow().playing);
            fake.borrow_mut().refuse.clear();
            wait_for("second stop", || !fake.borrow().playing).await;
        });
    }

    #[test]
    fn a_stop_is_not_repeated_for_somebody_else() {
        with_fake(|fake, commands, _events| async move {
            commands.try_send(song()).unwrap();
            wait_for("start", || fake.borrow().playing).await;
            fake.borrow_mut().refuse = vec!["Stop"];
            commands.try_send(Command::Stop).unwrap();
            wait_for("stop", || fake.borrow().log.iter().any(|a| a == "Stop")).await;
            fake.borrow_mut().uri = "http://192.168.0.7/radio".to_string();
            fake.borrow_mut().refuse.clear();
            sleep(2.0).await;
            assert!(fake.borrow().playing);
        });
    }

    #[test]
    fn a_hanging_renderer_does_not_delay_leaving() {
        with_fake(|fake, commands, _events| async move {
            fake.borrow_mut().hang = Some("Play");
            commands.try_send(song()).unwrap();
            wait_for("play", || fake.borrow().log.iter().any(|a| a == "Play")).await;

            let (sender, receiver) = mpsc::channel();
            let now = Instant::now();
            commands.try_send(Command::Quit(sender)).unwrap();
            wait_for("quit", || receiver.try_recv().is_ok()).await;
            assert!(now.elapsed() < Duration::from_millis(500));
            assert_eq!(fake.borrow().log.last().unwrap(), "Stop");
        });
    }

    #[test]
    fn quitting_stops_a_paused_renderer() {
        with_fake(|fake, commands, _events| async move {
            commands.try_send(song()).unwrap();
            wait_for("start", || fake.borrow().playing).await;
            commands.try_send(Command::Pause).unwrap();
            wait_for("pause", || fake.borrow().paused).await;
            sleep(1.0).await;

            let (sender, receiver) = mpsc::channel();
            commands.try_send(Command::Quit(sender)).unwrap();
            wait_for("quit", || receiver.try_recv().is_ok()).await;
            assert!(!fake.borrow().playing);
        });
    }

    #[test]
    fn refused_questions_do_not_disconnect() {
        with_fake(|fake, commands, events| async move {
            commands.try_send(song()).unwrap();
            wait_for("start", || fake.borrow().playing).await;
            fake.borrow_mut().refuse = vec!["GetPositionInfo", "GetTransportInfo"];
            sleep(4.5).await;
            assert!(!lost(&events));
        });
    }

    #[test]
    fn a_failed_volume_change_is_corrected() {
        with_fake(|fake, commands, events| async move {
            sleep(0.6).await;
            assert_eq!(volumes(&events), [0.2]);
            fake.borrow_mut().refuse = vec!["SetVolume"];
            commands.try_send(Command::SetVolume(0.9)).unwrap();
            sleep(3.0).await;
            assert_eq!(volumes(&events), [0.2]);
        });
    }
}
