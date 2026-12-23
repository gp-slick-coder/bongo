// SPDX-FileCopyrightText: 2026  Bongo contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Finding renderers in the local network, with SSDP.

use std::{
    cell::RefCell,
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, UdpSocket},
    rc::Rc,
    time::Duration,
};

use async_channel::{Receiver, Sender};
use gtk::{gio, glib, prelude::*};
use log::{debug, warn};

use super::{
    didl::parse_sink,
    soap::{Client, Service},
    PORT,
};
use crate::audio::PlaybackAction;

const SSDP_ADDRESS: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;
const DEVICE_TYPE: &str = "urn:schemas-upnp-org:device:MediaRenderer:";
const SEARCH_TIME: Duration = Duration::from_secs(4);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
pub struct Renderer {
    /// The unique device name.
    pub udn: String,
    pub name: String,
    pub address: Ipv4Addr,
    /// Our own address, as seen from the renderer.
    pub local_address: Ipv4Addr,
    pub location: String,
    pub av_transport: Service,
    pub rendering_control: Option<Service>,
    pub max_volume: u32,
    pub can_set_next: bool,
    /// The supported MIME types; empty if they are not known.
    pub sink: Vec<String>,
}

#[derive(Debug)]
struct Discovery {
    client: Client,
    events: Sender<PlaybackAction>,
    renderers: RefCell<Vec<Renderer>>,
    /// Descriptions that are being read
    pending: RefCell<HashSet<String>>,
    /// Devices that answered to the current search
    seen: RefCell<HashSet<String>>,
}

pub async fn run(search: Receiver<()>, events: Sender<PlaybackAction>) {
    let this = Rc::new(Discovery {
        client: Client::new(),
        events,
        renderers: RefCell::default(),
        pending: RefCell::default(),
        seen: RefCell::default(),
    });

    let mut listening = false;
    while search.recv().await.is_ok() {
        if !listening {
            listening = true;
            match announcement_socket() {
                Ok(socket) => {
                    let this = this.clone();
                    glib::MainContext::ref_thread_default()
                        .spawn_local(async move { this.receive(socket).await });
                }
                Err(e) => warn!("Unable to listen for UPnP announcements: {e}"),
            }
        }

        this.send(true);
        this.search().await;
        this.send(false);
        // Requests that came in while we were searching
        while search.try_recv().is_ok() {}
    }
}

fn interfaces() -> Vec<if_addrs::Interface> {
    if_addrs::get_if_addrs()
        .unwrap_or_else(|e| {
            warn!("Unable to list the network interfaces: {e}");
            Vec::new()
        })
        .into_iter()
        .filter(|i| !i.is_loopback() && i.ip().is_ipv4())
        .collect()
}

fn udp_socket() -> Result<gio::Socket, glib::Error> {
    let socket = gio::Socket::new(
        gio::SocketFamily::Ipv4,
        gio::SocketType::Datagram,
        gio::SocketProtocol::Udp,
    )?;
    socket.set_blocking(false);
    Ok(socket)
}

/// A socket that receives the announcements devices send on their own.
fn announcement_socket() -> Result<gio::Socket, glib::Error> {
    let group = gio::InetAddress::from(IpAddr::V4(SSDP_ADDRESS));
    let socket = udp_socket()?;
    // Bound to the group, so that we do not see (or steal) other messages
    socket.bind(&gio::InetSocketAddress::new(&group, SSDP_PORT), true)?;
    for interface in interfaces() {
        if let Err(e) = socket.join_multicast_group(&group, false, Some(&interface.name)) {
            debug!("Unable to listen on {}: {e}", interface.name);
        }
    }
    Ok(socket)
}

/// A socket to send a search on one interface, and to receive the answers.
fn search_socket(address: Ipv4Addr) -> Result<gio::Socket, glib::Error> {
    let bind = |port: u16| {
        let socket = udp_socket()?;
        let address =
            gio::InetSocketAddress::new(&gio::InetAddress::from(IpAddr::V4(address)), port);
        socket.bind(&address, false)?;
        Ok(socket)
    };
    let socket = bind(PORT).or_else(|e: glib::Error| {
        debug!("Port {PORT} is not available, using another one: {e}");
        bind(0)
    })?;
    socket.set_multicast_ttl(2);
    socket.set_multicast_loopback(true);
    #[cfg(target_os = "linux")]
    {
        // The system would send everything on the default interface
        const IPPROTO_IP: i32 = 0;
        const IP_MULTICAST_IF: i32 = 32;
        let value = i32::from_ne_bytes(address.octets());
        socket.set_option(IPPROTO_IP, IP_MULTICAST_IF, value)?;
    }
    Ok(socket)
}

impl Discovery {
    fn send(&self, searching: bool) {
        let renderers = self.renderers.borrow().clone();
        let _ = self
            .events
            .try_send(PlaybackAction::Renderers(renderers, searching));
    }

    async fn search(self: &Rc<Self>) {
        self.seen.borrow_mut().clear();

        let request = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: {SSDP_ADDRESS}:{SSDP_PORT}\r\n\
             MAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {DEVICE_TYPE}1\r\n\r\n"
        );
        let group = gio::InetSocketAddress::new(
            &gio::InetAddress::from(IpAddr::V4(SSDP_ADDRESS)),
            SSDP_PORT,
        );

        let mut sockets = Vec::new();
        let mut tasks = Vec::new();
        for interface in interfaces() {
            let IpAddr::V4(address) = interface.ip() else {
                continue;
            };
            match search_socket(address) {
                Ok(socket) => {
                    let (this, s) = (self.clone(), socket.clone());
                    tasks.push(
                        glib::MainContext::ref_thread_default()
                            .spawn_local(async move { this.receive(s).await }),
                    );
                    sockets.push(socket);
                }
                Err(e) => debug!("Unable to search on {}: {e}", interface.name),
            }
        }

        // Twice, because UDP messages can get lost
        for _ in 0..2 {
            for socket in &sockets {
                if let Err(e) = socket.send_to(Some(&group), &request, None::<&gio::Cancellable>) {
                    debug!("Unable to send a search: {e}");
                }
            }
            glib::timeout_future(Duration::from_millis(400)).await;
        }
        glib::timeout_future(SEARCH_TIME).await;

        for task in tasks {
            task.abort();
        }
        for socket in sockets {
            let _ = socket.close();
        }

        // Ask the devices that did not answer directly, before giving up
        let missing: Vec<Renderer> = self
            .renderers
            .borrow()
            .iter()
            .filter(|r| !self.seen.borrow().contains(&r.udn))
            .cloned()
            .collect();
        for renderer in missing {
            let answer = self.client.get(&renderer.location, REQUEST_TIMEOUT).await;
            if answer.is_err() {
                self.remove(&renderer.udn);
            }
        }
    }

    async fn receive(self: Rc<Self>, socket: gio::Socket) {
        loop {
            SocketExtManual::create_source_future(
                &socket,
                glib::IOCondition::IN,
                None::<&gio::Cancellable>,
                glib::Priority::DEFAULT,
            )
            .await;

            let mut buffer = [0u8; 4096];
            match socket.receive_from(&mut buffer[..], None::<&gio::Cancellable>) {
                Ok((len, address)) => {
                    let sender = address
                        .downcast::<gio::InetSocketAddress>()
                        .ok()
                        .and_then(|a| a.address().to_str().parse::<Ipv4Addr>().ok());
                    let text = String::from_utf8_lossy(&buffer[..len]);
                    if let (Some(sender), Some(message)) = (sender, parse_message(&text)) {
                        self.handle(message, sender);
                    }
                }
                Err(e) if e.matches(gio::IOErrorEnum::WouldBlock) => (),
                Err(e) => {
                    debug!("Stopped to receive UPnP messages: {e}");
                    break;
                }
            }
        }
    }

    fn handle(self: &Rc<Self>, message: Message, sender: Ipv4Addr) {
        match message {
            Message::Gone { udn } => self.remove(&udn),
            Message::Alive { udn, location } => {
                self.seen.borrow_mut().insert(udn.clone());
                let known = self
                    .renderers
                    .borrow()
                    .iter()
                    .any(|r| r.udn == udn && r.location == location);
                // Only read descriptions from the device that sent the message
                let host = glib::Uri::parse(&location, glib::UriFlags::NONE)
                    .ok()
                    .filter(|uri| uri.scheme() == "http")
                    .and_then(|uri| uri.host()?.parse::<Ipv4Addr>().ok());
                if known || host != Some(sender) {
                    return;
                }
                if !self.pending.borrow_mut().insert(location.clone()) {
                    return;
                }

                let this = self.clone();
                glib::MainContext::ref_thread_default().spawn_local(async move {
                    match this.describe(&location, sender).await {
                        Ok(renderer) => this.add(renderer),
                        Err(e) => debug!("Ignoring the device at {location}: {e}"),
                    }
                    this.pending.borrow_mut().remove(&location);
                });
            }
        }
    }

    fn add(&self, renderer: Renderer) {
        debug!("Found {renderer:?}");
        {
            let mut renderers = self.renderers.borrow_mut();
            renderers.retain(|r| r.udn != renderer.udn);
            renderers.push(renderer);
            renderers.sort_by_key(|r| r.name.to_lowercase());
        }
        self.send(true);
    }

    fn remove(&self, udn: &str) {
        let n_renderers = self.renderers.borrow().len();
        self.renderers.borrow_mut().retain(|r| r.udn != udn);
        if self.renderers.borrow().len() != n_renderers {
            debug!("Lost {udn}");
            self.send(true);
        }
    }

    async fn describe(&self, location: &str, address: Ipv4Addr) -> Result<Renderer, String> {
        let get = |url: String| async move {
            self.client
                .get(&url, REQUEST_TIMEOUT)
                .await
                .map_err(|e| format!("{e:?}"))
        };

        let description = parse_description(&get(location.to_string()).await?, location)
            .ok_or("not a usable renderer")?;

        // No message is sent, but the system chooses the address it would use
        let local_address = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .and_then(|s| s.connect((address, SSDP_PORT)).and_then(|_| s.local_addr()))
            .map_err(|e| e.to_string())?;
        let IpAddr::V4(local_address) = local_address.ip() else {
            return Err("not an IPv4 address".to_string());
        };

        let can_set_next = match description.av_transport.1 {
            Some(url) => {
                let scpd = get(url).await.unwrap_or_default();
                has_action(&scpd, "SetNextAVTransportURI")
            }
            None => false,
        };

        let mut max_volume = 100;
        let mut rendering_control = None;
        if let Some((service, scpd_url)) = description.rendering_control {
            let scpd = match scpd_url {
                Some(url) => get(url).await.unwrap_or_default(),
                None => String::new(),
            };
            if has_action(&scpd, "SetVolume") {
                max_volume = parse_max_volume(&scpd).unwrap_or(100);
                rendering_control = Some(service);
            }
        }

        let mut sink = Vec::new();
        if let Some((service, _)) = &description.connection_manager {
            let info = self
                .client
                .call(service, "GetProtocolInfo", &[], REQUEST_TIMEOUT)
                .await;
            if let Some(value) = info.ok().and_then(|mut v| v.remove("Sink")) {
                sink = parse_sink(&value);
            }
        }

        Ok(Renderer {
            udn: description.udn,
            name: description.name,
            address,
            local_address,
            location: location.to_string(),
            av_transport: description.av_transport.0,
            rendering_control,
            max_volume,
            can_set_next,
            sink,
        })
    }
}

#[derive(Debug, PartialEq)]
enum Message {
    Alive { udn: String, location: String },
    Gone { udn: String },
}

/// Parses the answer to a search, or an announcement, of a renderer.
fn parse_message(text: &str) -> Option<Message> {
    let mut lines = text.lines();
    let first = lines.next()?;
    let headers: Vec<(String, &str)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(name, value)| (name.trim().to_lowercase(), value.trim()))
        .collect();
    let header = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| *v);

    let is_answer = first.starts_with("HTTP/1.") && first.contains(" 200");
    let target = if is_answer {
        header("st")?
    } else if first.starts_with("NOTIFY ") {
        header("nt")?
    } else {
        return None;
    };
    if !target.starts_with(DEVICE_TYPE) {
        return None;
    }

    let udn = header("usn")?.split("::").next()?.to_string();
    if !is_answer && header("nts")? == "ssdp:byebye" {
        return Some(Message::Gone { udn });
    }
    Some(Message::Alive {
        udn,
        location: header("location")?.to_string(),
    })
}

/// A service, and the URL of its description.
type DescribedService = (Service, Option<String>);

#[derive(Debug)]
struct Description {
    udn: String,
    name: String,
    av_transport: DescribedService,
    rendering_control: Option<DescribedService>,
    connection_manager: Option<DescribedService>,
}

fn parse_description(xml: &str, location: &str) -> Option<Description> {
    let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}').trim()).ok()?;
    let text = |node: roxmltree::Node, name: &str| {
        node.children()
            .find(|n| n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    };

    let base = text(doc.root_element(), "URLBase").unwrap_or_else(|| location.to_string());
    let resolve = |url: String| {
        glib::Uri::resolve_relative(Some(&base), &url, glib::UriFlags::ENCODED)
            .ok()
            .map(|u| u.to_string())
    };

    let device = doc.descendants().find(|n| {
        n.tag_name().name() == "device"
            && text(*n, "deviceType").is_some_and(|t| t.starts_with(DEVICE_TYPE))
    })?;
    let services = device
        .children()
        .find(|n| n.tag_name().name() == "serviceList")?;
    let service = |name: &str| {
        let prefix = format!("urn:schemas-upnp-org:service:{name}:");
        services.children().find_map(|n| {
            let service_type = text(n, "serviceType").filter(|t| t.starts_with(&prefix))?;
            let service = Service {
                service_type,
                control_url: resolve(text(n, "controlURL")?)?,
            };
            Some((service, text(n, "SCPDURL").and_then(resolve)))
        })
    };

    let udn = text(device, "UDN")?;
    Some(Description {
        name: text(device, "friendlyName").unwrap_or_else(|| udn.clone()),
        udn,
        av_transport: service("AVTransport")?,
        rendering_control: service("RenderingControl"),
        connection_manager: service("ConnectionManager"),
    })
}

fn has_action(scpd: &str, action: &str) -> bool {
    roxmltree::Document::parse(scpd.trim_start_matches('\u{feff}').trim()).is_ok_and(|doc| {
        doc.descendants()
            .filter(|n| n.tag_name().name() == "action")
            .flat_map(|n| n.children())
            .any(|n| n.tag_name().name() == "name" && n.text().is_some_and(|t| t.trim() == action))
    })
}

fn parse_max_volume(scpd: &str) -> Option<u32> {
    let doc = roxmltree::Document::parse(scpd.trim_start_matches('\u{feff}').trim()).ok()?;
    let variable = doc.descendants().find(|n| {
        n.tag_name().name() == "stateVariable"
            && n.children().any(|c| {
                c.tag_name().name() == "name" && c.text().is_some_and(|t| t.trim() == "Volume")
            })
    })?;
    variable
        .descendants()
        .find(|n| n.tag_name().name() == "maximum")?
        .text()?
        .trim()
        .parse()
        .ok()
        .filter(|max| *max > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let answer = "HTTP/1.1 200 OK\r\nLocation: http://192.168.0.3:1684/\r\n\
                      ST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\
                      USN: uuid:a4::urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
        let alive = Message::Alive {
            udn: "uuid:a4".to_string(),
            location: "http://192.168.0.3:1684/".to_string(),
        };
        assert_eq!(parse_message(answer), Some(alive));

        let bye = "NOTIFY * HTTP/1.1\r\nNTS:ssdp:byebye\r\n\
                   nt:urn:schemas-upnp-org:device:MediaRenderer:2\r\n\
                   USN:uuid:a4::urn:schemas-upnp-org:device:MediaRenderer:2\r\n\r\n";
        let udn = "uuid:a4".to_string();
        assert_eq!(parse_message(bye), Some(Message::Gone { udn }));

        for other in [
            "",
            "M-SEARCH * HTTP/1.1\r\nST: ssdp:all\r\n\r\n",
            "HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\nUSN: uuid:a4\r\n\r\n",
            "HTTP/1.1 200 OK\r\n\r\n",
        ] {
            assert_eq!(parse_message(other), None, "{other}");
        }
    }

    const DESCRIPTION: &str = "<?xml version=\"1.0\"?>
        <root xmlns=\"urn:schemas-upnp-org:device-1-0\"><device>
        <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
        <friendlyName>Küche &amp; Bad</friendlyName><UDN>uuid:a4</UDN>
        <serviceList><service>
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
        <SCPDURL>av.xml</SCPDURL><controlURL>/av/control</controlURL>
        </service><service>
        <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
        <SCPDURL>/rc.xml</SCPDURL><controlURL>http://10.0.0.9:5/rc</controlURL>
        </service></serviceList></device></root>";

    #[test]
    fn descriptions() {
        let res = parse_description(DESCRIPTION, "http://10.0.0.9:80/dev/desc.xml").unwrap();
        assert_eq!(res.name, "Küche & Bad");
        assert_eq!(res.udn, "uuid:a4");
        let (service, scpd) = res.av_transport;
        assert!(service.control_url.starts_with("http://10.0.0.9"));
        assert!(service.control_url.ends_with("/av/control"));
        assert!(scpd.unwrap().ends_with("/dev/av.xml"));
        let (service, _) = res.rendering_control.unwrap();
        assert_eq!(service.control_url, "http://10.0.0.9:5/rc");
        assert!(res.connection_manager.is_none());

        let no_transport = DESCRIPTION.replace("AVTransport", "Other");
        assert!(parse_description(&no_transport, "http://10.0.0.9/").is_none());
        assert!(parse_description("<html>", "http://10.0.0.9/").is_none());
    }

    #[test]
    fn service_descriptions() {
        let scpd = "<scpd xmlns=\"x\"><actionList><action> <name>SetVolume</name></action>
            </actionList><serviceStateTable><stateVariable><name>Mute</name></stateVariable>
            <stateVariable><name>Volume</name><allowedValueRange><minimum>0</minimum>
            <maximum>50</maximum></allowedValueRange></stateVariable></serviceStateTable></scpd>";
        assert!(has_action(scpd, "SetVolume"));
        assert!(!has_action(scpd, "Volume"));
        assert!(!has_action("", "SetVolume"));
        assert_eq!(parse_max_volume(scpd), Some(50));
        assert_eq!(parse_max_volume("<scpd/>"), None);
    }
}
