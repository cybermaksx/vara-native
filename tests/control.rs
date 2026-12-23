//! Command channel (TCP 8300). Every byte string below was observed on the wire between
//! Winlink Express and VARA HF 4.9.0; callsigns are replaced with placeholders.

use vara_native::control::{is_callsign, Command, Compression, Event, LineReader, LineTooLong, MAX_LINE};
use vara_native::dat::Bandwidth;

#[test]
fn parses_app_commands() {
    assert_eq!(Command::parse("WINLINK SESSION"), Command::WinlinkSession);
    assert_eq!(Command::parse("CONNECT N0CALL N1CALL"), Command::Connect { from: "N0CALL".into(), to: "N1CALL".into() });
    assert_eq!(Command::parse("ABORT"), Command::Abort);
    assert_eq!(Command::parse("BW2300"), Command::Bandwidth(Bandwidth::Hz2300));
    assert_eq!(Command::parse("BW500"), Command::Bandwidth(Bandwidth::Hz500));
    assert_eq!(Command::parse("BW2750"), Command::Bandwidth(Bandwidth::Hz2750));
}

// The rest of the published command list, and what PAT sends at startup.
#[test]
fn parses_the_published_command_list() {
    assert_eq!(Command::parse("P2P SESSION"), Command::P2pSession);
    assert_eq!(Command::parse("DISCONNECT"), Command::Disconnect);
    assert_eq!(Command::parse("VERSION"), Command::Version);
    assert_eq!(Command::parse("LISTEN ON"), Command::Listen(true));
    assert_eq!(Command::parse("LISTEN OFF"), Command::Listen(false));
    assert_eq!(Command::parse("CHAT ON"), Command::Chat(true));
    assert_eq!(Command::parse("PUBLIC ON"), Command::Public(true));
    assert_eq!(Command::parse("CWID OFF"), Command::Cwid(false));
    assert_eq!(Command::parse("COMPRESSION TEXT"), Command::Compression(Compression::Text));
    assert_eq!(Command::parse("COMPRESSION FILES"), Command::Compression(Compression::Files));
    assert_eq!(Command::parse("COMPRESSION OFF"), Command::Compression(Compression::Off));
    assert_eq!(Command::parse("MYCALL N0CALL"), Command::MyCall(vec!["N0CALL".into()]));
    assert_eq!(
        Command::parse("MYCALL N0CALL N0CALL-1 N0CALL-15 N0CALL-T N0CALL-R"),
        Command::MyCall(["N0CALL", "N0CALL-1", "N0CALL-15", "N0CALL-T", "N0CALL-R"].map(String::from).to_vec())
    );
    assert_eq!(Command::parse("CQFRAME N0CALL 2300"), Command::CqFrame { from: "N0CALL".into(), bandwidth: Some(Bandwidth::Hz2300) });
}

#[test]
fn unknown_commands_are_kept_verbatim() {
    for line in [
        "CONNECT N0CALL",
        "BW1000",
        "BW",
        "LISTEN MAYBE",
        "COMPRESSION",
        "MYCALL",
        "MYCALL A B C D E F",
        "MYCALL N0CALL-16",
        "MYCALL N0CALL-0",
        "MYCALL N0CALL-01",
        "MYCALL NO_CALL",
        "CONNECT N0CALL TOOLONGCALL",
        "HELLO",
    ] {
        assert_eq!(Command::parse(line), Command::Unknown(line.into()), "{line}");
    }
}

#[test]
fn callsign_rule() {
    for ok in ["AB1", "N0CALL", "ABCDEF1", "N0CALL-9", "n0call", "N0CALL-t"] {
        assert!(is_callsign(ok), "{ok}");
    }
    for bad in ["AB", "ABCDEFGH", "N0CALL-", "N0CALL-16", "N0-CALL-1", "N0 CALL", ""] {
        assert!(!is_callsign(bad), "{bad}");
    }
}

#[test]
fn new_commands_round_trip() {
    for line in [
        "P2P SESSION",
        "DISCONNECT",
        "VERSION",
        "LISTEN ON",
        "CHAT OFF",
        "PUBLIC ON",
        "CWID ON",
        "COMPRESSION FILES",
        "MYCALL N0CALL N0CALL-1",
        "CQFRAME N0CALL",
        "CQFRAME N0CALL 500",
        "BW2750",
    ] {
        let wire = Command::parse(line).to_wire();
        assert_eq!(wire, format!("{line}\r").into_bytes(), "{line}");
    }
}

#[test]
fn commands_encode_to_observed_bytes() {
    assert_eq!(Command::WinlinkSession.to_wire(), b"WINLINK SESSION\r");
    assert_eq!(Command::Connect { from: "N0CALL".into(), to: "N1CALL".into() }.to_wire(), b"CONNECT N0CALL N1CALL\r");
    assert_eq!(Command::Abort.to_wire(), b"ABORT\r");
    assert_eq!(Command::Bandwidth(Bandwidth::Hz2300).to_wire(), b"BW2300\r");
}

#[test]
fn events_encode_to_observed_bytes() {
    assert_eq!(Event::encode(&[Event::Ok]), b"OK\r");
    assert_eq!(Event::encode(&[Event::PttOn]), b"PTT ON\r");
    assert_eq!(Event::encode(&[Event::PttOff]), b"PTT OFF\r");
    assert_eq!(Event::encode(&[Event::BusyOn]), b"BUSY ON\r");
    assert_eq!(Event::encode(&[Event::BusyOff]), b"BUSY OFF\r");
    assert_eq!(Event::encode(&[Event::IAmAlive]), b"IAMALIVE\r");
}

// From the published command list; PAT parses these exact forms.
#[test]
fn listed_events_encode() {
    assert_eq!(Event::encode(&[Event::Wrong]), b"WRONG\r");
    assert_eq!(
        Event::encode(&[Event::Connected { from: "N0CALL".into(), to: "N1CALL".into(), bandwidth: Bandwidth::Hz2300 }]),
        b"CONNECTED N0CALL N1CALL 2300\r"
    );
    assert_eq!(Event::encode(&[Event::Buffer(1234)]), b"BUFFER 1234\r");
    assert_eq!(Event::encode(&[Event::Pending, Event::CancelPending]), b"PENDING\rCANCELPENDING\r");
    assert_eq!(Event::encode(&[Event::Version("vara-native 0.1.0".into())]), b"VERSION vara-native 0.1.0\r");
}

// VARA answers CONNECT with three messages in a single TCP segment, and ends a call with two.
#[test]
fn grouped_events_encode_to_observed_segments() {
    assert_eq!(Event::encode(&[Event::Ok, Event::PttOn, Event::BusyOn]), b"OK\rPTT ON\rBUSY ON\r");
    assert_eq!(Event::encode(&[Event::Disconnected, Event::BusyOff]), b"DISCONNECTED\rBUSY OFF\r");
}

#[test]
fn parses_modem_events() {
    for (line, ev) in [
        ("OK", Event::Ok),
        ("PTT ON", Event::PttOn),
        ("PTT OFF", Event::PttOff),
        ("BUSY ON", Event::BusyOn),
        ("BUSY OFF", Event::BusyOff),
        ("DISCONNECTED", Event::Disconnected),
        ("IAMALIVE", Event::IAmAlive),
        ("WRONG", Event::Wrong),
        ("PENDING", Event::Pending),
        ("BUFFER 0", Event::Buffer(0)),
        ("VERSION 4.9.0", Event::Version("4.9.0".into())),
    ] {
        assert_eq!(Event::parse(line), ev);
    }
    assert_eq!(
        Event::parse("CONNECTED N0CALL N1CALL 2300"),
        Event::Connected { from: "N0CALL".into(), to: "N1CALL".into(), bandwidth: Bandwidth::Hz2300 }
    );
    assert_eq!(Event::parse("BUFFER x"), Event::Unknown("BUFFER x".into()));
    assert_eq!(Event::parse("REGISTERED N0CALL"), Event::Unknown("REGISTERED N0CALL".into()));
}

// Messages end with CR only; one segment may carry several, and one message may span segments.
#[test]
fn line_reader_splits_on_cr() {
    let mut r = LineReader::default();
    assert_eq!(r.push(b"OK\rPTT ON\rBUSY ON\r").unwrap(), ["OK", "PTT ON", "BUSY ON"]);
    assert!(r.push(b"PTT O").unwrap().is_empty());
    assert_eq!(r.push(b"FF\rDISCONN").unwrap(), ["PTT OFF"]);
    assert_eq!(r.push(b"ECTED\r").unwrap(), ["DISCONNECTED"]);
}

#[test]
fn line_reader_does_not_treat_lf_as_terminator() {
    let mut r = LineReader::default();
    assert!(r.push(b"OK\n").unwrap().is_empty());
    assert_eq!(r.push(b"\r").unwrap(), ["OK\n"]);
}

#[test]
fn line_reader_skips_empty_lines() {
    let mut r = LineReader::default();
    assert_eq!(r.push(b"\r\rOK\r\r").unwrap(), ["OK"]);
}

// A client that never sends CR must not grow the buffer without bound.
#[test]
fn line_reader_rejects_overlong_line() {
    let mut r = LineReader::default();
    assert_eq!(r.push(&vec![b'A'; MAX_LINE + 1]), Err(LineTooLong));
}

#[test]
fn line_reader_accepts_a_line_at_the_limit() {
    let mut r = LineReader::default();
    let mut line = vec![b'A'; MAX_LINE];
    line.push(b'\r');
    assert_eq!(r.push(&line).unwrap(), [String::from_utf8(vec![b'A'; MAX_LINE]).unwrap()]);
}

#[test]
fn line_reader_limit_holds_across_pushes() {
    let mut r = LineReader::default();
    for _ in 0..MAX_LINE {
        assert!(r.push(b"A").unwrap().is_empty());
    }
    assert_eq!(r.push(b"A"), Err(LineTooLong));
}

// Completed lines free their space: the limit is per line, not per connection.
#[test]
fn line_reader_limit_is_per_line() {
    let mut r = LineReader::default();
    let mut chunk = vec![b'A'; MAX_LINE];
    chunk.push(b'\r');
    for _ in 0..100 {
        assert_eq!(r.push(&chunk).unwrap().len(), 1);
    }
}

// VARA's own commands are far below the limit; checked at compile time.
const _: () = assert!(MAX_LINE >= 256);
