// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback on UPnP/DLNA renderers.
//!
//! The renderer fetches the original files from Bongo. All network code runs
//! on its own thread, so a slow device never blocks the user interface.

mod backend;
mod didl;
mod discovery;
mod file_server;
mod soap;
mod tracker;

use std::thread;

use async_channel::Sender;
use gtk::glib;
use log::error;

pub use self::{backend::UpnpBackend, discovery::Renderer};
use crate::audio::PlaybackAction;

/// The port of the file server (TCP), and the one searches for renderers are
/// sent from (UDP). It is fixed, so that a firewall rule can name it; if it is
/// taken, another one is used.
pub const PORT: u16 = 8099;

/// The network thread, for as long as this exists.
#[derive(Debug)]
pub struct Upnp {
    search: Sender<()>,
    commands: Sender<backend::Command>,
}

impl Upnp {
    pub fn new(events: Sender<PlaybackAction>) -> Self {
        let (search, search_receiver) = async_channel::unbounded();
        let (commands, commands_receiver) = async_channel::unbounded();

        let spawned = thread::Builder::new()
            .name("upnp".to_string())
            .spawn(move || {
                let context = glib::MainContext::new();
                let res = context.with_thread_default(|| {
                    context.spawn_local(discovery::run(search_receiver, events.clone()));
                    context.block_on(backend::run(commands_receiver, events));
                });
                if let Err(e) = res {
                    error!("Unable to run the network thread: {e}");
                }
            });
        if let Err(e) = spawned {
            error!("Unable to start the network thread: {e}");
        }

        Self { search, commands }
    }

    /// Looks for renderers. The results arrive as `PlaybackAction::Renderers`.
    pub fn search(&self) {
        let _ = self.search.try_send(());
    }

    pub fn backend(&self, renderer: Renderer) -> UpnpBackend {
        UpnpBackend::new(renderer, self.commands.clone())
    }
}
