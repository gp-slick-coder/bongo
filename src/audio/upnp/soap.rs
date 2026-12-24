// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The UPnP control protocol: SOAP requests and their answers.

use std::{collections::HashMap, time::Duration};

use futures::future::{select, Either};
use gtk::{
    gio,
    glib::{self, prelude::*},
};
use log::debug;
use soup::prelude::*;

#[derive(Debug, PartialEq)]
pub enum Error {
    /// The device did not answer, or its answer made no sense.
    Network(String),
    /// The device answered, but refused the request.
    Fault(u32, String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub service_type: String,
    pub control_url: String,
}

pub type Values = HashMap<String, String>;

/// An HTTP client for requests to a device in the local network.
#[derive(Clone, Debug)]
pub struct Client {
    session: soup::Session,
}

impl Client {
    pub fn new() -> Self {
        let session = soup::Session::new();
        // The devices are in the local network, never behind a proxy
        session.set_proxy_resolver(None::<&gio::ProxyResolver>);
        Self { session }
    }

    async fn send(&self, msg: &soup::Message, timeout: Duration) -> Result<String, Error> {
        let request = self
            .session
            .send_and_read_future(msg, glib::Priority::DEFAULT);
        match select(request, glib::timeout_future(timeout)).await {
            Either::Left((Ok(bytes), _)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Either::Left((Err(e), _)) => Err(Error::Network(e.to_string())),
            Either::Right(_) => Err(Error::Network("timeout".to_string())),
        }
    }

    pub async fn get(&self, url: &str, timeout: Duration) -> Result<String, Error> {
        let msg =
            soup::Message::new("GET", url).map_err(|_| Error::Network(format!("bad URL {url}")))?;
        let body = self.send(&msg, timeout).await?;
        match status_code(&msg) {
            200 => Ok(body),
            status => Err(Error::Network(format!("HTTP status {status}"))),
        }
    }

    pub async fn call(
        &self,
        service: &Service,
        action: &str,
        args: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Values, Error> {
        let msg = soup::Message::new("POST", &service.control_url)
            .map_err(|_| Error::Network(format!("bad URL {}", service.control_url)))?;
        if let Some(headers) = msg.request_headers() {
            headers.append(
                "SOAPAction",
                &format!("\"{}#{action}\"", service.service_type),
            );
        }
        let body = envelope(&service.service_type, action, args);
        msg.set_request_body_from_bytes(
            Some("text/xml; charset=\"utf-8\""),
            Some(&glib::Bytes::from_owned(body.into_bytes())),
        );

        let body = self.send(&msg, timeout).await?;
        let res = match status_code(&msg) {
            200 => parse_response(&body, action),
            status => Err(parse_fault(&body, status)),
        };
        if let Err(e) = &res {
            debug!("{action} failed: {e:?}");
        }
        res
    }
}

fn status_code(msg: &soup::Message) -> u32 {
    msg.property::<u32>("status-code")
}

pub fn escape(text: &str) -> String {
    let mut res = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => res.push_str("&amp;"),
            '<' => res.push_str("&lt;"),
            '>' => res.push_str("&gt;"),
            '"' => res.push_str("&quot;"),
            '\'' => res.push_str("&apos;"),
            // Not allowed in XML, not even escaped
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => (),
            '\u{fffe}' | '\u{ffff}' => (),
            c => res.push(c),
        }
    }
    res
}

fn envelope(service_type: &str, action: &str, args: &[(&str, &str)]) -> String {
    let args: String = args
        .iter()
        .map(|(name, value)| format!("<{name}>{}</{name}>", escape(value)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
         <u:{action} xmlns:u=\"{service_type}\">{args}</u:{action}>\
         </s:Body></s:Envelope>"
    )
}

/// Parses the answer of a device. Some start with a byte order mark.
pub fn parse_xml(xml: &str) -> Result<roxmltree::Document<'_>, roxmltree::Error> {
    roxmltree::Document::parse(xml.trim_start_matches('\u{feff}').trim())
}

fn parse_response(xml: &str, action: &str) -> Result<Values, Error> {
    let doc = parse_xml(xml).map_err(|e| Error::Network(format!("bad answer: {e}")))?;
    let name = format!("{action}Response");
    let response = doc
        .descendants()
        .find(|n| n.tag_name().name() == name)
        .ok_or_else(|| Error::Network(format!("no {name} in the answer")))?;
    Ok(response
        .children()
        .filter(|n| n.is_element())
        .map(|n| {
            let value = n.text().unwrap_or_default().trim().to_string();
            (n.tag_name().name().to_string(), value)
        })
        .collect())
}

fn parse_fault(xml: &str, status: u32) -> Error {
    let text = |name: &str| {
        parse_xml(xml).ok().and_then(|doc| {
            doc.descendants()
                .find(|n| n.tag_name().name() == name)
                .and_then(|n| n.text().map(|t| t.trim().to_string()))
        })
    };
    let code = text("errorCode").and_then(|c| c.parse().ok());
    Error::Fault(
        code.unwrap_or(status),
        text("errorDescription").unwrap_or_default(),
    )
}

/// Formats seconds as `H:MM:SS`.
pub fn format_time(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// Parses `H+:MM:SS[.F+]`. `None` for `NOT_IMPLEMENTED` and nonsense values.
pub fn parse_time(text: &str) -> Option<u64> {
    let mut parts = text.trim().split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let mins: u64 = parts.next()?.parse().ok()?;
    let secs: u64 = parts.next()?.split('.').next()?.parse().ok()?;
    // Some renderers report 2^32 seconds if they do not know the time
    if parts.next().is_some() || mins > 59 || secs > 59 || hours > 1000 {
        return None;
    }
    Some(hours * 3600 + mins * 60 + secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time() {
        assert_eq!(format_time(0), "0:00:00");
        assert_eq!(format_time(3725), "1:02:05");
        assert_eq!(parse_time("1:02:05"), Some(3725));
        assert_eq!(parse_time("00:04:18.250"), Some(258));
        for bad in [
            "NOT_IMPLEMENTED",
            "1193046:28:15",
            "",
            "5",
            "0:99:00",
            "1:2:3:4",
            "-1:00:00",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn request_and_response() {
        let xml = envelope("urn:x:1", "Set", &[("Title", "a<b & \"ü\"\u{1}")]);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let title = doc.descendants().find(|n| n.has_tag_name("Title")).unwrap();
        assert_eq!(title.text(), Some("a<b & \"ü\""));

        let xml = "<s:Envelope xmlns:s=\"s\"><s:Body><u:GetVolumeResponse xmlns:u=\"u\">\
                   <CurrentVolume>42</CurrentVolume><Empty/></u:GetVolumeResponse>\
                   </s:Body></s:Envelope>";
        let values = parse_response(xml, "GetVolume").unwrap();
        assert_eq!(values["CurrentVolume"], "42");
        assert_eq!(values["Empty"], "");
        assert!(matches!(
            parse_response("no xml", "GetVolume"),
            Err(Error::Network(_))
        ));
    }

    #[test]
    fn fault() {
        let xml = "<s:Fault xmlns:s=\"s\"><detail><UPnPError><errorCode>701</errorCode>\
                   <errorDescription>Transition not available</errorDescription>\
                   </UPnPError></detail></s:Fault>";
        let expected = Error::Fault(701, "Transition not available".to_string());
        assert_eq!(parse_fault(xml, 500), expected);
        assert_eq!(parse_fault("", 500), Error::Fault(500, String::new()));
    }
}
