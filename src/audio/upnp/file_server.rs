// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The HTTP server a renderer fetches the songs from.
//!
//! It only serves the files that were registered, to a single address.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    rc::Rc,
};

use gtk::{gio, glib, prelude::*};
use log::{debug, warn};
use soup::prelude::*;

use super::{didl::DLNA_FEATURES, socket_address, with_port};
use crate::audio::CoverFile;

const CHUNK_SIZE: u64 = 256 * 1024;

#[derive(Debug)]
struct Entry {
    path: PathBuf,
    mime: String,
    cover: Option<CoverFile>,
    requested: Cell<bool>,
}

type Entries = Rc<RefCell<HashMap<String, Rc<Entry>>>>;

#[derive(Clone, Debug)]
pub struct Registered {
    /// Different for every registration, even of the same file.
    pub token: String,
    pub url: String,
    pub cover_url: Option<String>,
}

#[derive(Debug)]
pub struct FileServer {
    server: soup::Server,
    base_url: String,
    port: u32,
    entries: Entries,
}

impl Drop for FileServer {
    fn drop(&mut self) {
        ServerExt::disconnect(&self.server);
    }
}

impl FileServer {
    /// Listens on `local`, for requests from `remote` only.
    pub fn new(local: Ipv4Addr, remote: Ipv4Addr) -> Result<Self, glib::Error> {
        let server = soup::Server::builder().build();
        with_port(|port| {
            let address = socket_address(local, port);
            server.listen(&address, soup::ServerListenOptions::empty())
        })?;
        let port = server.uris().first().map_or(0, |uri| uri.port()) as u32;
        debug!("Serving files on {local}:{port} for {remote}");

        let entries = Entries::default();
        server.add_handler(
            None,
            glib::clone!(
                #[strong]
                entries,
                move |_, msg, path, _| handle(msg, path, remote, &entries)
            ),
        );

        Ok(Self {
            server,
            base_url: format!("http://{local}:{port}"),
            port,
            entries,
        })
    }

    pub fn port(&self) -> u32 {
        self.port
    }

    pub fn register(&self, path: &Path, mime: &str, cover: Option<&CoverFile>) -> Registered {
        let token = format!("{:032x}", rand::random::<u128>());
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("bin");
        let registered = Registered {
            url: format!("{}/{token}/song.{extension}", self.base_url),
            cover_url: cover.map(|_| format!("{}/{token}/cover.png", self.base_url)),
            token: token.clone(),
        };
        let entry = Entry {
            path: path.to_path_buf(),
            mime: mime.to_string(),
            cover: cover.cloned(),
            requested: Cell::new(false),
        };
        self.entries.borrow_mut().insert(token, Rc::new(entry));
        registered
    }

    /// Forgets all files, except the ones with these tokens.
    pub fn retain(&self, tokens: &[&str]) {
        self.entries
            .borrow_mut()
            .retain(|token, _| tokens.contains(&token.as_str()));
    }

    /// Whether this is a URL of one of our files, registered or not.
    pub fn serves(&self, url: &str) -> bool {
        url.contains(self.base_url.trim_start_matches("http://"))
    }

    /// Whether the renderer ever asked for this file.
    pub fn requested(&self, token: &str) -> bool {
        self.entries
            .borrow()
            .get(token)
            .is_some_and(|e| e.requested.get())
    }
}

fn handle(msg: &soup::ServerMessage, path: &str, remote: Ipv4Addr, entries: &Entries) {
    let from_renderer = msg
        .remote_address()
        .and_downcast::<gio::InetSocketAddress>()
        .is_some_and(|a| a.address().to_str() == remote.to_string());
    if !from_renderer {
        msg.set_status(403, None);
        return;
    }
    if !matches!(msg.method().as_deref(), Some("GET" | "HEAD")) {
        msg.set_status(405, None);
        return;
    }

    let mut parts = path.trim_start_matches('/').splitn(2, '/');
    let token = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    let Some(entry) = entries.borrow().get(token).cloned() else {
        msg.set_status(404, None);
        return;
    };

    let cover = entry.cover.clone().filter(|_| name == "cover.png");
    let is_song = name.starts_with("song.");
    if !is_song && cover.is_none() {
        msg.set_status(404, None);
        return;
    }
    if is_song {
        entry.requested.set(true);
    }

    debug!(
        "{} {name}, range {:?}",
        msg.method().unwrap_or_default(),
        msg.request_headers().and_then(|h| h.one("Range"))
    );
    let msg = msg.clone();
    msg.pause();
    glib::MainContext::ref_thread_default().spawn_local(async move {
        let (path, mime) = match cover {
            // It may still be loading, or turn out not to exist
            Some(cover) => match cover.path().await {
                Some(path) => (path, "image/png"),
                None => {
                    msg.set_status(404, None);
                    msg.unpause();
                    return;
                }
            },
            None => (entry.path.clone(), entry.mime.as_str()),
        };
        if let Err(e) = serve(&msg, &gio::File::for_path(&path), mime).await {
            warn!("Unable to serve {}: {e}", path.display());
            // The headers may already promise more data: only closing the
            // connection tells the renderer that something went wrong
            if let Some(socket) = msg.socket() {
                let _ = socket.close();
            }
            msg.unpause();
        }
    });
}

async fn serve(
    msg: &soup::ServerMessage,
    file: &gio::File,
    mime: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let priority = glib::Priority::DEFAULT;
    let (Some(request), Some(headers), Some(body)) = (
        msg.request_headers(),
        msg.response_headers(),
        msg.response_body(),
    ) else {
        return Err("incomplete message".into());
    };

    let info = file
        .query_info_future("standard::size", gio::FileQueryInfoFlags::NONE, priority)
        .await;
    let size = match info {
        Ok(info) => info.size().max(0) as u64,
        Err(e) => {
            debug!("Unable to read {}: {e}", file.uri());
            msg.set_status(404, None);
            msg.unpause();
            return Ok(());
        }
    };

    headers.replace("Accept-Ranges", "bytes");
    headers.replace("Content-Type", mime);
    headers.replace("contentFeatures.dlna.org", DLNA_FEATURES);
    headers.replace("transferMode.dlna.org", "Streaming");

    let (start, end) = match parse_range(request.one("Range").as_deref(), size) {
        Range::All => {
            msg.set_status(200, None);
            (0, size)
        }
        Range::Part(start, end) => {
            headers.set_content_range(start as i64, end as i64 - 1, size as i64);
            msg.set_status(206, None);
            (start, end)
        }
        Range::Invalid => {
            headers.replace("Content-Range", &format!("bytes */{size}"));
            msg.set_status(416, None);
            msg.unpause();
            return Ok(());
        }
    };
    headers.set_content_length((end - start) as i64);

    if msg.method().as_deref() == Some("HEAD") || start == end {
        msg.unpause();
        return Ok(());
    }

    // true: the chunk was sent, false: the connection is gone
    let (sender, receiver) = async_channel::unbounded();
    body.set_accumulate(false);
    msg.connect_wrote_chunk(glib::clone!(
        #[strong]
        sender,
        move |_| {
            let _ = sender.try_send(true);
        }
    ));
    msg.connect_disconnected(glib::clone!(
        #[strong]
        sender,
        move |_| {
            let _ = sender.try_send(false);
        }
    ));
    msg.connect_finished(move |_| {
        let _ = sender.try_send(false);
    });

    let stream = file.read_future(priority).await?;
    if start > 0 {
        stream.seek(start as i64, glib::SeekType::Set, None::<&gio::Cancellable>)?;
    }

    let mut left = end - start;
    while left > 0 {
        let bytes = stream
            .read_bytes_future(CHUNK_SIZE.min(left) as usize, priority)
            .await?;
        if bytes.is_empty() {
            return Err("the file is shorter than expected".into());
        }
        left -= bytes.len() as u64;
        body.append_bytes(&bytes);
        if left == 0 {
            body.complete();
        }
        msg.unpause();

        if left > 0 && !receiver.recv().await.unwrap_or(false) {
            debug!("The renderer closed the connection");
            break;
        }
    }

    Ok(())
}

#[derive(Debug, PartialEq)]
enum Range {
    All,
    /// From the first to one after the last byte.
    Part(u64, u64),
    Invalid,
}

/// Parses a `Range` header. What we do not understand is ignored, as the
/// standard asks for, and the whole file is sent.
fn parse_range(header: Option<&str>, size: u64) -> Range {
    let parse = || {
        let range = header?.trim().strip_prefix("bytes=")?;
        let (first, last) = range.split_once('-')?;
        let (first, last) = (first.trim(), last.trim());
        if first.is_empty() {
            let suffix: u64 = last.parse().ok()?;
            return Some(match suffix.min(size) {
                0 => Range::Invalid,
                n => Range::Part(size - n, size),
            });
        }
        let first: u64 = first.parse().ok()?;
        let last: u64 = match last {
            "" => u64::MAX,
            last => last.parse().ok()?,
        };
        if last < first {
            None
        } else if first >= size {
            Some(Range::Invalid)
        } else {
            Some(Range::Part(first, last.min(size - 1) + 1))
        }
    };
    parse().unwrap_or(Range::All)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let range = |header| parse_range(Some(header), 1000);
        assert_eq!(parse_range(None, 1000), Range::All);
        assert_eq!(range("bytes=0-99"), Range::Part(0, 100));
        assert_eq!(range("bytes=500-"), Range::Part(500, 1000));
        assert_eq!(range("bytes=990-5000"), Range::Part(990, 1000));
        assert_eq!(range("bytes=-10"), Range::Part(990, 1000));
        assert_eq!(range("bytes=-5000"), Range::Part(0, 1000));
        assert_eq!(range("bytes=1000-"), Range::Invalid);
        assert_eq!(range("bytes=-0"), Range::Invalid);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Range::Invalid);
        for ignored in ["bytes=9-5", "bytes=a-b", "bytes=0-1,5-6", "lines=1-2", ""] {
            assert_eq!(range(ignored), Range::All, "{ignored}");
        }
    }
}
