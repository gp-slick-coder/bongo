// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The description of a song for a renderer: DIDL-Lite and MIME types.

use std::path::Path;

use gtk::gio;

use super::soap::{escape, format_time};
use crate::audio::Track;

/// Byte ranges are supported, and the data is not converted.
pub const DLNA_FEATURES: &str =
    "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";

pub fn metadata(track: &Track, mime: &str, url: &str, cover_url: Option<&str>) -> String {
    let duration = match track.duration {
        0 => String::new(),
        secs => format!(" duration=\"{}\"", format_time(secs)),
    };
    let cover = cover_url
        .map(|url| format!("<upnp:albumArtURI>{}</upnp:albumArtURI>", escape(url)))
        .unwrap_or_default();
    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
         <item id=\"0\" parentID=\"-1\" restricted=\"1\">\
         <dc:title>{title}</dc:title><dc:creator>{artist}</dc:creator>\
         <upnp:artist>{artist}</upnp:artist><upnp:album>{album}</upnp:album>{cover}\
         <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"http-get:*:{mime}:{DLNA_FEATURES}\"{duration}>{url}</res>\
         </item></DIDL-Lite>",
        title = escape(&track.title),
        artist = escape(&track.artist),
        album = escape(&track.album),
        mime = escape(mime),
        url = escape(url),
    )
}

/// The MIME types in use for a file, the most common one first.
fn mime_types(path: &Path) -> Vec<String> {
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let types: &[&str] = match extension.as_str() {
        "flac" => &["audio/flac", "audio/x-flac", "application/flac"],
        "mp3" => &["audio/mpeg", "audio/mp3", "audio/x-mp3", "audio/mpeg3"],
        "m4a" | "mp4" | "m4b" => &["audio/mp4", "audio/m4a", "audio/x-m4a", "video/mp4"],
        "wav" => &["audio/wav", "audio/x-wav", "audio/wave"],
        "aif" | "aiff" | "aifc" => &["audio/aiff", "audio/x-aiff", "audio/aif"],
        "ogg" | "oga" => &["audio/ogg", "audio/x-ogg", "application/ogg"],
        "opus" => &["audio/opus", "audio/ogg", "audio/x-ogg", "application/ogg"],
        "aac" => &["audio/aac", "audio/x-aac", "audio/vnd.dlna.adts"],
        "wv" => &["audio/x-wavpack", "audio/wavpack"],
        "ape" => &["audio/x-ape", "audio/ape", "audio/x-monkeys-audio"],
        "mpc" => &["audio/x-musepack", "audio/musepack"],
        "wma" => &["audio/x-ms-wma", "audio/wma"],
        "dsf" => &["audio/x-dsf", "audio/dsf", "audio/dsd", "audio/x-dsd"],
        "dff" => &["audio/x-dff", "audio/dff", "audio/dsd", "audio/x-dsd"],
        _ => {
            let (content_type, _) = gio::content_type_guess(Some(path), None);
            return gio::content_type_get_mime_type(&content_type)
                .map(|m| m.to_string())
                .into_iter()
                .collect();
        }
    };
    types.iter().map(|t| t.to_string()).collect()
}

/// The MIME type to use for a file, or `None` if the renderer can not play it.
///
/// `sink` is the list of MIME types the renderer supports; if it is empty, the
/// renderer did not tell us.
pub fn supported_mime_type(path: &Path, sink: &[String]) -> Option<String> {
    mime_types(path).into_iter().find(|mime| {
        sink.is_empty()
            || sink
                .iter()
                .any(|s| s == "*" || s == "audio/*" || s.eq_ignore_ascii_case(mime))
    })
}

/// Parses the `Sink` value of `GetProtocolInfo` into MIME types.
pub fn parse_sink(sink: &str) -> Vec<String> {
    let mut types: Vec<String> = Vec::new();
    for info in sink.split(',') {
        let mut fields = info.trim().split(':');
        if fields.next() != Some("http-get") {
            continue;
        }
        if let Some(mime) = fields.nth(1) {
            let mime = mime.split(';').next().unwrap_or_default().trim();
            if !mime.is_empty() && !types.iter().any(|t| t == mime) {
                types.push(mime.to_string());
            }
        }
    }
    types
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        Track {
            uri: "file:///a.flac".to_string(),
            path: Some("/a.flac".into()),
            title: "Tom & \"Jerry\" <live>".to_string(),
            artist: "Björk's".to_string(),
            album: String::new(),
            duration: 258,
            cover: None,
        }
    }

    #[test]
    fn metadata_is_escaped() {
        let xml = metadata(&track(), "audio/flac", "http://h/a?b&c", Some("http://h/c"));
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let text = |name: &str| {
            doc.descendants()
                .find(|n| n.tag_name().name() == name)
                .map(|n| n.text().unwrap_or_default().to_string())
        };
        assert_eq!(text("title").unwrap(), "Tom & \"Jerry\" <live>");
        assert_eq!(text("artist").unwrap(), "Björk's");
        assert_eq!(text("album").unwrap(), "");
        assert_eq!(text("res").unwrap(), "http://h/a?b&c");
        assert_eq!(text("albumArtURI").unwrap(), "http://h/c");
        let res = doc.descendants().find(|n| n.tag_name().name() == "res");
        assert_eq!(res.unwrap().attribute("duration"), Some("0:04:18"));
    }

    #[test]
    fn missing_values() {
        let track = Track {
            duration: 0,
            ..track()
        };
        let xml = metadata(&track, "audio/flac", "http://h/a", None);
        assert!(!xml.contains("duration="));
        assert!(!xml.contains("albumArtURI"));
    }

    #[test]
    fn mime_type_aliases() {
        let sink = parse_sink(
            "http-get:*:audio/L16;rate=44100:DLNA.ORG_PN=LPCM, http-get:*:audio/x-flac:*,\
             rtsp:*:audio/mpeg:*,http-get:*:audio/ogg:*",
        );
        assert_eq!(sink, ["audio/L16", "audio/x-flac", "audio/ogg"]);
        let mime = |name: &str| supported_mime_type(Path::new(name), &sink);
        assert_eq!(mime("/a.FLAC").as_deref(), Some("audio/x-flac"));
        assert_eq!(mime("/a.opus").as_deref(), Some("audio/ogg"));
        assert_eq!(mime("/a.mp3"), None);
        assert_eq!(
            supported_mime_type(Path::new("/a.mp3"), &[]).as_deref(),
            Some("audio/mpeg")
        );
    }
}
