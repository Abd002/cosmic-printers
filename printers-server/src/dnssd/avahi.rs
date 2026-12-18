//! DNS-SD through Avahi's D-Bus interface, for CUPS 2.

use cups_rs::{Error, Result};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, MessageIterator, connection::Builder, fdo::DBusProxy};
use zbus::message::Type;
use zbus::zvariant::OwnedObjectPath;
use zbus::{MatchRule, Message};

const AVAHI: &str = "org.freedesktop.Avahi";
const AVAHI_SERVER: &str = "org.freedesktop.Avahi.Server";
const AVAHI_BROWSER: &str = "org.freedesktop.Avahi.ServiceBrowser";
const UNSPECIFIED: i32 = -1;
const IPV4: i32 = 0;
const IPV6: i32 = 1;
const CALL_TIMEOUT: Duration = Duration::from_secs(6);
const ADDRESS_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DnssdBrowseEvent {
    pub added: bool,
    pub interface_index: u32,
    pub name: String,
    pub service_type: String,
    pub domain: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DnssdResolveEvent {
    pub name: String,
    pub service_type: String,
    pub domain: String,
    pub interface_index: u32,
    pub full_name: String,
    pub hostname: String,
    pub port: u16,
    pub txt: Vec<(String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DnssdResolvedService {
    pub service: DnssdResolveEvent,
    pub addresses: Vec<IpAddr>,
}

type Browsers = Arc<Mutex<HashMap<String, Sender<DnssdBrowseEvent>>>>;

pub struct Dnssd {
    connection: Connection,
    avahi: String,
    browsers: Browsers,
}

pub struct DnssdBrowser;

pub struct DnssdServiceResolver {
    answers: Receiver<(DnssdResolveEvent, IpAddr)>,
    resolved: Option<DnssdResolvedService>,
    first_answer: Option<Instant>,
}

impl Dnssd {
    pub fn new(error_sender: Sender<String>) -> Result<Self> {
        let connection = Builder::system()
            .and_then(|builder| builder.method_timeout(CALL_TIMEOUT).build())
            .map_err(network_error)?;
        let bus = DBusProxy::new(&connection).map_err(network_error)?;

        let owner = bus
            .get_name_owner(AVAHI.try_into().expect("a valid bus name"))
            .map_err(|_| Error::NetworkError("Avahi is not running".into()))?
            .to_string();

        let owner_changes = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface("org.freedesktop.DBus")
            .and_then(|rule| rule.member("NameOwnerChanged"))
            .and_then(|rule| rule.arg(0, AVAHI))
            .map_err(network_error)?
            .build();
        bus.add_match_rule(owner_changes)
            .map_err(|error| network_error(error.into()))?;

        let messages = MessageIterator::from(&connection);
        let browsers = Browsers::default();
        let (forward_to, avahi) = (Arc::clone(&browsers), owner.clone());
        std::thread::spawn(move || forward(messages, &avahi, &forward_to, &error_sender));

        Ok(Self {
            connection,
            avahi: owner,
            browsers,
        })
    }

    pub fn browse(
        &self,
        service_type: &str,
        domain: Option<&str>,
        sender: Sender<DnssdBrowseEvent>,
    ) -> Result<DnssdBrowser> {
        lock(&self.browsers).insert(service_type.to_string(), sender);

        let started = self.connection.call_method(
            Some(self.avahi.as_str()),
            "/",
            Some(AVAHI_SERVER),
            "ServiceBrowserNew",
            &(
                UNSPECIFIED,
                UNSPECIFIED,
                service_type,
                domain.unwrap_or_default(),
                0u32,
            ),
        );
        match started.and_then(|reply| reply.body().deserialize::<OwnedObjectPath>()) {
            Ok(_) => Ok(DnssdBrowser),
            Err(error) => {
                lock(&self.browsers).remove(service_type);
                Err(network_error(error))
            }
        }
    }

    pub fn resolve_service(&self, service: &DnssdBrowseEvent) -> Result<DnssdServiceResolver> {
        let (sender, answers) = mpsc::channel();
        for protocol in [IPV4, IPV6] {
            let (connection, avahi) = (self.connection.clone(), self.avahi.clone());
            let (service, sender) = (service.clone(), sender.clone());
            std::thread::spawn(
                move || match resolve(&connection, &avahi, &service, protocol) {
                    Ok(answer) => {
                        let _ = sender.send(answer);
                    }
                    // A host without an address of one kind is ordinary.
                    Err(error) => {
                        tracing::debug!(service_name = service.name, protocol, %error, "Avahi did not resolve a service");
                    }
                },
            );
        }
        Ok(DnssdServiceResolver {
            answers,
            resolved: None,
            first_answer: None,
        })
    }
}

impl Drop for Dnssd {
    fn drop(&mut self) {
        let _ = self.connection.clone().close();
    }
}

impl DnssdServiceResolver {
    pub fn try_recv(&mut self) -> Result<Option<DnssdResolvedService>> {
        let finished = loop {
            let (service, address) = match self.answers.try_recv() {
                Ok(answer) => answer,
                Err(error) => break error == TryRecvError::Disconnected,
            };
            self.first_answer.get_or_insert_with(Instant::now);
            let resolved = self.resolved.get_or_insert_with(|| DnssdResolvedService {
                service,
                addresses: Vec::new(),
            });
            resolved.addresses.push(address);
            resolved.addresses.sort();
        };
        let waited = self
            .first_answer
            .is_some_and(|at| at.elapsed() >= ADDRESS_WAIT);
        if !finished && !waited {
            return Ok(None);
        }
        self.first_answer = None;
        Ok(self.resolved.take())
    }
}

fn forward(messages: MessageIterator, avahi: &str, browsers: &Browsers, errors: &Sender<String>) {
    for message in messages {
        let Ok(message) = message else { break };
        let header = message.header();
        let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
            continue;
        };

        // Any local program can address a signal to this connection.
        let sender = header.sender().map(|name| name.as_str());
        if sender != Some(avahi) && sender != Some("org.freedesktop.DBus") {
            continue;
        }

        match (interface.as_str(), member.as_str()) {
            (AVAHI_BROWSER, "ItemNew") => forward_item(&message, true, browsers),
            (AVAHI_BROWSER, "ItemRemove") => forward_item(&message, false, browsers),
            (AVAHI_BROWSER, "Failure") => {
                let why = message.body().deserialize::<String>().unwrap_or_default();
                let _ = errors.send(format!("Avahi could not browse: {why}"));
            }
            ("org.freedesktop.DBus", "NameOwnerChanged") => {
                let body = message.body();
                if let Ok((AVAHI, old, _)) = body.deserialize::<(&str, &str, &str)>()
                    && !old.is_empty()
                {
                    // What libcups3 reports, and what the browse loop starts over on.
                    let _ = errors.send("Avahi server crashed.".to_string());
                    break;
                }
            }
            _ => {}
        }
    }
    lock(browsers).clear();
}

fn forward_item(message: &Message, added: bool, browsers: &Browsers) {
    let body = message.body();
    let Ok((interface, _protocol, name, service_type, domain, _flags)) =
        body.deserialize::<(i32, i32, String, String, String, u32)>()
    else {
        return;
    };
    if let Some(sender) = lock(browsers).get(&service_type) {
        let _ = sender.send(DnssdBrowseEvent {
            added,
            interface_index: interface.cast_unsigned(),
            name,
            service_type,
            domain,
        });
    }
}

type ResolveReply = (
    i32,
    i32,
    String,
    String,
    String,
    String,
    i32,
    String,
    u16,
    Vec<Vec<u8>>,
    u32,
);

fn resolve(
    connection: &Connection,
    avahi: &str,
    service: &DnssdBrowseEvent,
    address_protocol: i32,
) -> zbus::Result<(DnssdResolveEvent, IpAddr)> {
    let reply = connection.call_method(
        Some(avahi),
        "/",
        Some(AVAHI_SERVER),
        "ResolveService",
        &(
            service.interface_index.cast_signed(),
            address_protocol,
            &service.name,
            &service.service_type,
            &service.domain,
            address_protocol,
            0u32,
        ),
    )?;
    let body = reply.body();
    let (_, _, _, _, _, hostname, _, address, port, txt, _) = body.deserialize::<ResolveReply>()?;
    let address = address
        .parse::<IpAddr>()
        .map_err(|error| zbus::Error::Failure(error.to_string()))?;

    let event = DnssdResolveEvent {
        name: service.name.clone(),
        service_type: service.service_type.clone(),
        domain: service.domain.clone(),
        interface_index: service.interface_index,
        full_name: format!(
            "{}.{}.{}",
            service.name, service.service_type, service.domain
        ),
        hostname: host_name(&hostname, address),
        port,
        txt: txt.iter().filter_map(|record| txt_pair(record)).collect(),
    };
    Ok((event, address))
}

fn host_name(hostname: &str, address: IpAddr) -> String {
    if address.is_loopback() {
        "localhost".to_string()
    } else {
        hostname.trim_end_matches('.').to_string()
    }
}

fn txt_pair(record: &[u8]) -> Option<(String, String)> {
    let record = String::from_utf8_lossy(record);
    let (key, value) = record.split_once('=')?;
    Some((key.to_string(), value.to_string()))
}

fn network_error(error: zbus::Error) -> Error {
    Error::NetworkError(error.to_string())
}

fn lock(
    browsers: &Browsers,
) -> std::sync::MutexGuard<'_, HashMap<String, Sender<DnssdBrowseEvent>>> {
    browsers.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    const V4: &str = "192.0.2.1";
    const V6: &str = "fe80::1";

    fn answer(address: &str) -> (DnssdResolveEvent, IpAddr) {
        let event = DnssdResolveEvent {
            name: "Acme".into(),
            service_type: "_ipp._tcp".into(),
            domain: "local".into(),
            interface_index: 2,
            full_name: "Acme._ipp._tcp.local".into(),
            hostname: "acme.local".into(),
            port: 631,
            txt: Vec::new(),
        };
        (event, address.parse().unwrap())
    }

    fn resolver() -> (Sender<(DnssdResolveEvent, IpAddr)>, DnssdServiceResolver) {
        let (sender, answers) = mpsc::channel();
        let resolver = DnssdServiceResolver {
            answers,
            resolved: None,
            first_answer: None,
        };
        (sender, resolver)
    }

    fn addresses(resolver: &mut DnssdServiceResolver) -> Option<Vec<String>> {
        let resolved = resolver.try_recv().unwrap()?;
        Some(resolved.addresses.iter().map(IpAddr::to_string).collect())
    }

    #[test]
    fn both_answers_are_reported_once_with_ipv4_first() {
        let (sender, mut resolver) = resolver();
        sender.send(answer(V6)).unwrap();
        assert_eq!(addresses(&mut resolver), None);

        sender.send(answer(V4)).unwrap();
        drop(sender);
        assert_eq!(addresses(&mut resolver), Some(vec![V4.into(), V6.into()]));
        assert_eq!(addresses(&mut resolver), None);
    }

    #[test]
    fn one_answer_is_reported_after_the_wait() {
        let (sender, mut resolver) = resolver();
        sender.send(answer(V4)).unwrap();
        assert_eq!(addresses(&mut resolver), None);

        resolver.first_answer = Instant::now().checked_sub(ADDRESS_WAIT);
        assert_eq!(addresses(&mut resolver), Some(vec![V4.into()]));
    }

    #[test]
    fn two_failed_lookups_report_nothing() {
        let (sender, mut resolver) = resolver();
        drop(sender);
        assert_eq!(addresses(&mut resolver), None);
    }

    #[test]
    fn only_a_loopback_service_is_named_localhost() {
        for address in ["127.0.0.1", "::1"] {
            let address = address.parse().unwrap();
            assert_eq!(host_name("desktop.local.", address), "localhost");
        }
        assert_eq!(
            host_name("desktop.local.", V4.parse().unwrap()),
            "desktop.local"
        );
    }

    #[test]
    fn a_text_record_without_a_value_is_dropped() {
        let pair = |key: &str, value: &str| Some((key.to_string(), value.to_string()));
        assert_eq!(txt_pair(b"rp=ipp/print"), pair("rp", "ipp/print"));
        assert_eq!(txt_pair(b"note=a=b"), pair("note", "a=b"));
        assert_eq!(txt_pair(b"Color"), None);
    }

    #[test]
    fn an_announcement_reaches_the_browser_of_its_type() {
        let (sender, events) = mpsc::channel();
        let browsers = Browsers::default();
        lock(&browsers).insert("_ipp._tcp".into(), sender);

        for (member, service_type) in [
            ("ItemNew", "_ipp._tcp"),
            ("ItemNew", "_ipps._tcp"),
            ("ItemRemove", "_ipp._tcp"),
        ] {
            let message = Message::signal("/", AVAHI_BROWSER, member)
                .unwrap()
                .build(&(2, IPV4, "Acme", service_type, "local", 0u32))
                .unwrap();
            forward_item(&message, member == "ItemNew", &browsers);
        }

        let added = events.try_iter().map(|event| event.added);
        assert_eq!(added.collect::<Vec<_>>(), [true, false]);
    }
}
