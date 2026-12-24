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

use std::{
    net::{IpAddr, Ipv4Addr, UdpSocket},
    thread,
};

use async_channel::Sender;
use gtk::{gio, glib};
use log::{debug, error};

pub use self::{backend::UpnpBackend, discovery::Renderer};
use crate::audio::PlaybackAction;

/// The port of the file server (TCP), and the one searches for renderers are
/// sent from (UDP). It is fixed, so that a firewall rule can name it; if it is
/// taken, another one is used.
pub const PORT: u16 = 8099;

fn socket_address(address: Ipv4Addr, port: u16) -> gio::InetSocketAddress {
    gio::InetSocketAddress::new(&gio::InetAddress::from(IpAddr::V4(address)), port)
}

/// Calls `bind` with our port, or with 0 (any port) if that is taken.
fn with_port<T>(bind: impl Fn(u16) -> Result<T, glib::Error>) -> Result<T, glib::Error> {
    bind(PORT).or_else(|e| {
        debug!("Port {PORT} is not available, using another one: {e}");
        bind(0)
    })
}

/// Our own address, as seen from a device in the network.
fn local_address(remote: Ipv4Addr) -> Result<Ipv4Addr, glib::Error> {
    // No message is sent, but the system chooses the address it would use
    let address = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| s.connect((remote, PORT)).and_then(|_| s.local_addr()))
        .map_err(|e| glib::Error::new(gio::IOErrorEnum::NetworkUnreachable, &e.to_string()))?;
    match address.ip() {
        IpAddr::V4(address) => Ok(address),
        IpAddr::V6(_) => Err(glib::Error::new(
            gio::IOErrorEnum::NotSupported,
            "not an IPv4 address",
        )),
    }
}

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
