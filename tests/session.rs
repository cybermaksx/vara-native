//! Call behaviour of the command channel, replayed on a virtual clock against captured traffic
//! (Winlink Express <-> VARA HF 4.9.0). Times are seconds after VARA's reply to CONNECT.

use std::time::Duration;
use vara_native::control::{Command, Compression, Event};
use vara_native::dat::Bandwidth;
use vara_native::session::{Session, SessionKind, Settings, Timings, TimingsError, VERSION};

/// TCP and OS scheduling jitter in the captures; not a model parameter.
const TOLERANCE: f64 = 0.050;

// Call to a gateway that never answers (capture 2).
const PTT_ON: [f64; 15] = [
    0.000, 3.110, 5.820, 8.550, 11.261, 14.014, 16.719, 19.483, 22.198, 24.940, 27.671, 30.380, 33.134, 35.849, 38.547,
];
const PTT_OFF: [f64; 15] = [
    1.786, 4.540, 7.243, 9.985, 12.699, 15.437, 18.155, 20.912, 23.635, 26.380, 29.100, 31.801, 34.561, 37.284, 39.980,
];
const DISCONNECTED: f64 = 41.317;

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

fn at(t: f64) -> Duration {
    Duration::from_secs_f64(t)
}

/// Fires every timer up to `until`, collecting (time, events) per firing.
fn run_until(s: &mut Session, until: f64) -> Vec<(f64, Vec<Event>)> {
    let mut out = Vec::new();
    while let Some(d) = s.next_deadline() {
        if secs(d) > until {
            break;
        }
        let ev = s.on_timer(d);
        if !ev.is_empty() {
            out.push((secs(d), ev));
        }
    }
    out
}

fn connect() -> Command {
    Command::Connect { from: "N0CALL".into(), to: "N1CALL".into() }
}

fn assert_near(got: f64, want: f64, what: &str) {
    assert!((got - want).abs() <= TOLERANCE, "{what}: {got:.3} s, captured {want:.3} s");
}

#[test]
fn idle_commands_are_acknowledged() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    assert_eq!(s.on_command(at(0.0), Command::WinlinkSession), [Event::Ok]);
    assert_eq!(s.on_command(at(0.0), Command::Bandwidth(vara_native::dat::Bandwidth::Hz2300)), [Event::Ok]);
}

#[test]
fn connect_answers_in_one_segment() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    assert_eq!(s.on_command(at(0.0), connect()), [Event::Ok, Event::PttOn, Event::BusyOn]);
}

#[test]
fn unanswered_call_matches_capture() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    let fired = run_until(&mut s, 50.0);

    let ptt_on: Vec<f64> = fired.iter().filter(|(_, e)| e.contains(&Event::PttOn)).map(|(t, _)| *t).collect();
    let ptt_off: Vec<f64> = fired.iter().filter(|(_, e)| e.contains(&Event::PttOff)).map(|(t, _)| *t).collect();
    assert_eq!(ptt_on.len() + 1, 15, "15 attempts: the first PTT ON comes with OK");
    assert_eq!(ptt_off.len(), 15);
    for (i, (&got, &want)) in ptt_on.iter().zip(&PTT_ON[1..]).enumerate() {
        assert_near(got, want, &format!("PTT ON #{}", i + 2));
    }
    for (i, (&got, &want)) in ptt_off.iter().zip(&PTT_OFF).enumerate() {
        assert_near(got, want, &format!("PTT OFF #{}", i + 1));
    }

    let (t, last) = fired.last().unwrap();
    assert_eq!(last, &[Event::Disconnected, Event::BusyOff], "both in one segment");
    assert_near(*t, DISCONNECTED, "DISCONNECTED");
}

#[test]
fn call_events_alternate_strictly() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    let seq: Vec<Event> = run_until(&mut s, 50.0).into_iter().flat_map(|(_, e)| e).collect();
    let mut expected = vec![Event::PttOff];
    for _ in 0..14 {
        expected.extend([Event::PttOn, Event::PttOff]);
    }
    expected.extend([Event::Disconnected, Event::BusyOff]);
    assert_eq!(seq, expected);
}

// Capture 1: ABORT 0.503 s into a transmission. OK at once; the frame plays to its end; then hang up.
#[test]
fn abort_during_transmission_matches_capture() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    // Into attempt 4: fire timers until its PTT ON.
    let mut ptt_on_at = 0.0;
    for _ in 0..3 {
        loop {
            let d = s.next_deadline().unwrap();
            if s.on_timer(d).contains(&Event::PttOn) {
                ptt_on_at = secs(d);
                break;
            }
        }
    }
    assert_near(ptt_on_at, PTT_ON[3], "PTT ON #4");
    assert_eq!(s.on_command(at(ptt_on_at + 0.503), Command::Abort), [Event::Ok]);

    let fired = run_until(&mut s, ptt_on_at + 10.0);
    assert_eq!(fired.len(), 2, "{fired:?}");
    assert_eq!(fired[0].1, [Event::PttOff]);
    assert_near(fired[0].0 - ptt_on_at, 1.438, "frame length after ABORT");
    assert_eq!(fired[1].1, [Event::Disconnected, Event::BusyOff]);
    assert_near(fired[1].0 - fired[0].0, 1.305, "hang-up delay after ABORT");
}

#[test]
fn idle_after_call_accepts_a_new_call() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    run_until(&mut s, 50.0);
    assert_eq!(s.on_command(at(50.0), connect()), [Event::Ok, Event::PttOn, Event::BusyOn]);
}

// Capture 1: IAMALIVE every 60.0 s (59.985 .. 60.015) while idle.
#[test]
fn keepalive_every_60_s_when_idle() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    let fired = run_until(&mut s, 300.0);
    let t: Vec<f64> = fired.iter().filter(|(_, e)| e == &[Event::IAmAlive]).map(|(t, _)| *t).collect();
    assert_eq!(t.len(), 5);
    assert!(t.windows(2).all(|w| (w[1] - w[0] - 60.0).abs() < 1e-9), "{t:?}");
}

// Assumption, not in the captures: none of the calls there overlapped a keepalive slot.
#[test]
fn no_keepalive_during_a_call() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    run_until(&mut s, 59.0);
    s.on_command(at(59.0), connect());
    let fired = run_until(&mut s, 59.0 + DISCONNECTED - 0.5);
    assert!(fired.iter().all(|(_, e)| !e.contains(&Event::IAmAlive)), "{fired:?}");
}

// The published command list: "WRONG<cr> Wrong command".
#[test]
fn unknown_commands_are_answered_wrong() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    assert_eq!(s.on_command(at(0.0), Command::Unknown("HELLO".into())), [Event::Wrong]);
}

// What PAT sends after opening both ports, then its VERSION query. PAT waits for the VERSION
// line (or WRONG) forever, so it must come.
#[test]
fn pat_startup_sequence_is_answered() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    for line in ["PUBLIC ON", "CWID ON", "COMPRESSION TEXT", "MYCALL N0CALL", "LISTEN OFF", "BW2300"] {
        assert_eq!(s.on_command(at(0.0), Command::parse(line)), [Event::Ok], "{line}");
    }
    assert_eq!(s.on_command(at(0.0), Command::Version), [Event::Version(VERSION.into())]);
    let set = s.settings();
    assert_eq!(set.mycalls, ["N0CALL"]);
    assert!(set.public && set.cwid && !set.listen);
    assert_eq!(set.compression, Compression::Text);
}

#[test]
fn settings_follow_commands() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    assert_eq!(*s.settings(), Settings::default());
    s.on_command(at(0.0), Command::P2pSession);
    s.on_command(at(0.0), Command::Bandwidth(Bandwidth::Hz500));
    s.on_command(at(0.0), Command::Chat(true));
    let set = s.settings();
    assert_eq!(set.kind, SessionKind::P2p);
    assert_eq!(set.bandwidth, Bandwidth::Hz500);
    assert!(set.chat && set.listen, "CHAT ON includes LISTEN ON");
    s.on_command(at(0.0), Command::WinlinkSession);
    assert_eq!(s.settings().kind, SessionKind::Winlink);
}

#[test]
fn second_connect_during_a_call_is_wrong() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    assert_eq!(s.on_command(at(0.5), connect()), [Event::Wrong]);
}

// PAT cancels a dial with DISCONNECT; it ends the call like ABORT.
#[test]
fn disconnect_cancels_a_call() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    assert_eq!(s.on_command(at(0.5), Command::Disconnect), [Event::Ok]);
    let seq: Vec<Event> = run_until(&mut s, 10.0).into_iter().flat_map(|(_, e)| e).collect();
    assert_eq!(seq, [Event::PttOff, Event::Disconnected, Event::BusyOff]);
}

#[test]
fn disconnect_when_idle_is_ok() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    assert_eq!(s.on_command(at(0.0), Command::Disconnect), [Event::Ok]);
    assert!(s.is_idle());
}

// The P2P retry cycle is 0.6 s longer than the Winlink one (4.6 s against 4.0 s in the list).
#[test]
fn p2p_session_listens_longer_between_attempts() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    s.on_command(at(0.0), Command::P2pSession);
    s.on_command(at(0.0), connect());
    let ons: Vec<f64> =
        run_until(&mut s, DISCONNECTED + 20.0).into_iter().filter(|(_, e)| e.contains(&Event::PttOn)).map(|(t, _)| t).collect();
    assert_eq!(ons.len(), 14);
    assert_near(ons[0], PTT_ON[1] + 0.6, "second PTT ON");
    for (i, &t) in ons.iter().enumerate() {
        assert_near(t, PTT_ON[i + 1] + 0.6 * (i + 1) as f64, &format!("PTT ON {}", i + 2));
    }
}

#[test]
fn data_is_queued_and_reported() {
    let mut s = Session::new(Timings::observed(), at(0.0)).unwrap();
    assert_eq!(s.on_data(at(0.0), b"hello"), [Event::Buffer(5)]);
    assert_eq!(s.on_data(at(0.0), b" world"), [Event::Buffer(11)]);
    assert!(s.on_data(at(0.0), b"").is_empty());
    assert_eq!(s.buffered(), 11);
}

// Nothing reached the far end, so the queue is dropped when the call gives up.
#[test]
fn unanswered_call_drops_queued_data() {
    let t = Timings { attempts: 1, ..Timings::observed() };
    let mut s = Session::new(t, at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    s.on_data(at(0.1), b"queued");
    let seq: Vec<Event> = run_until(&mut s, 10.0).into_iter().flat_map(|(_, e)| e).collect();
    assert_eq!(seq, [Event::PttOff, Event::Disconnected, Event::BusyOff, Event::Buffer(0)]);
    assert_eq!(s.buffered(), 0);
}

#[test]
fn timings_scale_for_fast_tests() {
    let t = Timings::observed().scaled(0.01);
    let mut s = Session::new(t, at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    let fired = run_until(&mut s, 1.0);
    let (t, _) = fired.iter().find(|(_, e)| e.contains(&Event::Disconnected)).unwrap();
    assert_near(*t, DISCONNECTED * 0.01, "scaled DISCONNECTED");
}

// A zero keepalive interval would never advance the keepalive timer.
#[test]
fn zero_keepalive_is_rejected() {
    let t = Timings { keepalive: Duration::ZERO, ..Timings::observed() };
    assert_eq!(Session::new(t, at(0.0)).unwrap_err(), TimingsError::ZeroKeepalive);
    assert_eq!(Session::new(Timings::observed().scaled(0.0), at(0.0)).unwrap_err(), TimingsError::ZeroKeepalive);
}

// Zero attempts would never match the attempt counter and overflow it.
#[test]
fn zero_attempts_is_rejected() {
    let t = Timings { attempts: 0, ..Timings::observed() };
    assert_eq!(Session::new(t, at(0.0)).unwrap_err(), TimingsError::ZeroAttempts);
}

#[test]
fn single_attempt_call_ends_after_one_frame() {
    let t = Timings { attempts: 1, ..Timings::observed() };
    let mut s = Session::new(t, at(0.0)).unwrap();
    s.on_command(at(0.0), connect());
    let seq: Vec<Event> = run_until(&mut s, 10.0).into_iter().flat_map(|(_, e)| e).collect();
    assert_eq!(seq, [Event::PttOff, Event::Disconnected, Event::BusyOff]);
}
