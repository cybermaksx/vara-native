//! Command channel (TCP 8300): CR-terminated ASCII lines.
//!
//! The command set follows the original author's published list "VARA Protocol Native TNC
//! Commands" (February 2022) and what PAT and Winlink Express send. Every recognised command is
//! answered `OK`, anything else `WRONG`, as that list specifies.

use crate::dat::Bandwidth;

const CR: u8 = b'\r';

/// Longest command line accepted, terminator excluded.
pub const MAX_LINE: usize = 1024;

/// At most this many callsigns follow `MYCALL`.
pub const MAX_MYCALLS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Off,
    Text,
    Files,
}

/// Application to modem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Retry cycle for RMS gateways (the default).
    WinlinkSession,
    /// Longer retry cycle for station-to-station links.
    P2pSession,
    Connect { from: String, to: String },
    /// Close the link once the TX buffer is empty.
    Disconnect,
    /// Close the link at once.
    Abort,
    Bandwidth(Bandwidth),
    Listen(bool),
    MyCall(Vec<String>),
    Compression(Compression),
    Chat(bool),
    Public(bool),
    Cwid(bool),
    CqFrame { from: String, bandwidth: Option<Bandwidth> },
    Version,
    /// Not part of the command set; answered `WRONG`. Kept verbatim.
    Unknown(String),
}

/// Modem to application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Ok,
    Wrong,
    PttOn,
    PttOff,
    BusyOn,
    BusyOff,
    Connected { from: String, to: String, bandwidth: Bandwidth },
    Disconnected,
    /// Bytes waiting in the transmit queue.
    Buffer(usize),
    Pending,
    CancelPending,
    Version(String),
    IAmAlive,
    /// Not modelled yet; kept verbatim.
    Unknown(String),
}

fn bandwidth_name(bw: Bandwidth) -> &'static str {
    match bw {
        Bandwidth::Hz500 => "500",
        Bandwidth::Hz2300 => "2300",
        Bandwidth::Hz2750 => "2750",
    }
}

fn parse_bandwidth(s: &str) -> Option<Bandwidth> {
    match s {
        "500" => Some(Bandwidth::Hz500),
        "2300" => Some(Bandwidth::Hz2300),
        "2750" => Some(Bandwidth::Hz2750),
        _ => None,
    }
}

/// A callsign as the command list defines it: 3 to 7 of A-Z and 0-9, then optionally `-1` to
/// `-15`, `-T` or `-R`. Lower case is accepted too.
pub fn is_callsign(s: &str) -> bool {
    let (base, ssid) = match s.split_once('-') {
        Some((b, ssid)) => (b, Some(ssid)),
        None => (s, None),
    };
    // Applications differ in case; callsigns are kept as sent, so CONNECTED echoes them unchanged.
    let base_ok = (3..=7).contains(&base.len()) && base.bytes().all(|b| b.is_ascii_alphanumeric());
    let ssid_ok = match ssid {
        None => true,
        Some("T" | "R" | "t" | "r") => true,
        Some(n) => !n.starts_with('0') && n.parse::<u8>().is_ok_and(|n| (1..=15).contains(&n)),
    };
    base_ok && ssid_ok
}

fn on_off(word: &str) -> Option<bool> {
    match word {
        "ON" => Some(true),
        "OFF" => Some(false),
        _ => None,
    }
}

impl Command {
    pub fn parse(line: &str) -> Command {
        let words: Vec<&str> = line.split(' ').collect();
        let unknown = || Command::Unknown(line.to_string());
        let flag = |w: &str, make: fn(bool) -> Command| on_off(w).map_or_else(unknown, make);
        match words.as_slice() {
            ["WINLINK", "SESSION"] => Command::WinlinkSession,
            ["P2P", "SESSION"] => Command::P2pSession,
            ["ABORT"] => Command::Abort,
            ["DISCONNECT"] => Command::Disconnect,
            ["VERSION"] => Command::Version,
            ["CONNECT", from, to] if is_callsign(from) && is_callsign(to) => {
                Command::Connect { from: from.to_string(), to: to.to_string() }
            }
            ["LISTEN", w] => flag(w, Command::Listen),
            ["CHAT", w] => flag(w, Command::Chat),
            ["PUBLIC", w] => flag(w, Command::Public),
            ["CWID", w] => flag(w, Command::Cwid),
            ["COMPRESSION", "OFF"] => Command::Compression(Compression::Off),
            ["COMPRESSION", "TEXT"] => Command::Compression(Compression::Text),
            ["COMPRESSION", "FILES"] => Command::Compression(Compression::Files),
            ["MYCALL", calls @ ..] if (1..=MAX_MYCALLS).contains(&calls.len()) && calls.iter().all(|c| is_callsign(c)) => {
                Command::MyCall(calls.iter().map(|c| c.to_string()).collect())
            }
            ["CQFRAME", from] if is_callsign(from) => Command::CqFrame { from: from.to_string(), bandwidth: None },
            ["CQFRAME", from, bw] if is_callsign(from) => match parse_bandwidth(bw) {
                Some(bw) => Command::CqFrame { from: from.to_string(), bandwidth: Some(bw) },
                None => unknown(),
            },
            [bw] if bw.starts_with("BW") => parse_bandwidth(&bw[2..]).map_or_else(unknown, Command::Bandwidth),
            _ => unknown(),
        }
    }

    pub fn to_wire(&self) -> Vec<u8> {
        let onoff = |b: bool| if b { "ON" } else { "OFF" };
        let line = match self {
            Command::WinlinkSession => "WINLINK SESSION".to_string(),
            Command::P2pSession => "P2P SESSION".to_string(),
            Command::Connect { from, to } => format!("CONNECT {from} {to}"),
            Command::Disconnect => "DISCONNECT".to_string(),
            Command::Abort => "ABORT".to_string(),
            Command::Bandwidth(bw) => format!("BW{}", bandwidth_name(*bw)),
            Command::Listen(b) => format!("LISTEN {}", onoff(*b)),
            Command::MyCall(calls) => format!("MYCALL {}", calls.join(" ")),
            Command::Compression(c) => format!(
                "COMPRESSION {}",
                match c {
                    Compression::Off => "OFF",
                    Compression::Text => "TEXT",
                    Compression::Files => "FILES",
                }
            ),
            Command::Chat(b) => format!("CHAT {}", onoff(*b)),
            Command::Public(b) => format!("PUBLIC {}", onoff(*b)),
            Command::Cwid(b) => format!("CWID {}", onoff(*b)),
            Command::CqFrame { from, bandwidth: None } => format!("CQFRAME {from}"),
            Command::CqFrame { from, bandwidth: Some(bw) } => format!("CQFRAME {from} {}", bandwidth_name(*bw)),
            Command::Version => "VERSION".to_string(),
            Command::Unknown(s) => s.clone(),
        };
        terminated(&line)
    }
}

impl Event {
    pub fn parse(line: &str) -> Event {
        match line {
            "OK" => return Event::Ok,
            "WRONG" => return Event::Wrong,
            "PTT ON" => return Event::PttOn,
            "PTT OFF" => return Event::PttOff,
            "BUSY ON" => return Event::BusyOn,
            "BUSY OFF" => return Event::BusyOff,
            "DISCONNECTED" => return Event::Disconnected,
            "PENDING" => return Event::Pending,
            "CANCELPENDING" => return Event::CancelPending,
            "IAMALIVE" => return Event::IAmAlive,
            _ => {}
        }
        let words: Vec<&str> = line.split(' ').collect();
        match words.as_slice() {
            ["CONNECTED", from, to, bw] => match parse_bandwidth(bw) {
                Some(bandwidth) => Event::Connected { from: from.to_string(), to: to.to_string(), bandwidth },
                None => Event::Unknown(line.to_string()),
            },
            ["BUFFER", n] => n.parse().map_or_else(|_| Event::Unknown(line.to_string()), Event::Buffer),
            ["VERSION", ..] => Event::Version(line["VERSION ".len().min(line.len())..].to_string()),
            _ => Event::Unknown(line.to_string()),
        }
    }

    fn line(&self) -> String {
        match self {
            Event::Ok => "OK".into(),
            Event::Wrong => "WRONG".into(),
            Event::PttOn => "PTT ON".into(),
            Event::PttOff => "PTT OFF".into(),
            Event::BusyOn => "BUSY ON".into(),
            Event::BusyOff => "BUSY OFF".into(),
            Event::Connected { from, to, bandwidth } => format!("CONNECTED {from} {to} {}", bandwidth_name(*bandwidth)),
            Event::Disconnected => "DISCONNECTED".into(),
            Event::Buffer(n) => format!("BUFFER {n}"),
            Event::Pending => "PENDING".into(),
            Event::CancelPending => "CANCELPENDING".into(),
            Event::Version(v) => format!("VERSION {v}"),
            Event::IAmAlive => "IAMALIVE".into(),
            Event::Unknown(s) => s.clone(),
        }
    }

    /// Several events sent as one segment.
    pub fn encode(events: &[Event]) -> Vec<u8> {
        events.iter().flat_map(|e| terminated(&e.line())).collect()
    }
}

fn terminated(line: &str) -> Vec<u8> {
    let mut v = line.as_bytes().to_vec();
    v.push(CR);
    v
}

/// A line exceeded `MAX_LINE` bytes without a terminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineTooLong;

/// Splits an incoming byte stream into lines.
#[derive(Debug, Default)]
pub struct LineReader {
    buf: Vec<u8>,
}

impl LineReader {
    /// Each byte is looked at once, and the unfinished line never exceeds `MAX_LINE`.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, LineTooLong> {
        let mut lines = Vec::new();
        for &b in bytes {
            if b == CR {
                if !self.buf.is_empty() {
                    lines.push(String::from_utf8_lossy(&self.buf).into_owned());
                    self.buf.clear();
                }
            } else if self.buf.len() == MAX_LINE {
                return Err(LineTooLong);
            } else {
                self.buf.push(b);
            }
        }
        Ok(lines)
    }
}
