//! Two vara-native modems talking to each other through a simulated radio path: calls, data both
//! ways, disconnects, lost bursts. Each side is driven exactly as the server drives it: commands,
//! data-port bytes and 10 ms blocks of audio.

use std::f64::consts::PI;
use vara_native::control::{Command, Event};
use vara_native::link::{Link, LinkTimings, Output};
use vara_native::tables::Rng;

const BLOCK: usize = 480;

fn gauss(rng: &mut Rng) -> f64 {
    let u1 = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64 + 1e-300;
    let u2 = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
    (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
}

struct Station {
    link: Link,
    events: Vec<Event>,
    received: Vec<u8>,
    /// Audio on its way to the other station.
    out: Vec<f64>,
}

impl Station {
    fn new(seed: u64, calls: &str, listen: bool) -> Station {
        let mut link = Link::new(LinkTimings::default(), seed).unwrap();
        for c in [format!("MYCALL {calls}"), format!("LISTEN {}", if listen { "ON" } else { "OFF" })] {
            assert_eq!(link.on_command(Command::parse(&c)), [Event::Ok]);
        }
        Station { link, events: Vec::new(), received: Vec::new(), out: vec![0.0; BLOCK] }
    }

    fn cmd(&mut self, line: &str) -> Vec<Event> {
        self.link.on_command(Command::parse(line))
    }

    fn take(&mut self, o: Output) {
        self.events.extend(o.events);
        self.received.extend(o.received);
        self.out = o.audio;
    }

    fn saw(&self, e: &Event) -> bool {
        self.events.contains(e)
    }
}

/// What the path does to one block of audio.
struct Path {
    noise_rms: f64,
    /// Bursts to wipe out completely, by count of bursts started on this path.
    drop_bursts: Vec<u32>,
    bursts: u32,
    in_burst: bool,
    rng: Rng,
}

impl Path {
    fn new(noise_rms: f64, seed: u64) -> Path {
        Path { noise_rms, drop_bursts: Vec::new(), bursts: 0, in_burst: false, rng: Rng::new(seed) }
    }

    fn carry(&mut self, block: &[f64]) -> Vec<f64> {
        let active = block.iter().any(|&v| v != 0.0);
        if active && !self.in_burst {
            self.bursts += 1;
        }
        self.in_burst = active;
        let drop = active && self.drop_bursts.contains(&self.bursts);
        block.iter().map(|&v| if drop { 0.0 } else { v } + self.noise_rms * gauss(&mut self.rng)).collect()
    }
}

/// Runs both stations for up to `secs` of audio, or until `done` holds.
fn run(a: &mut Station, b: &mut Station, ab: &mut Path, ba: &mut Path, secs: f64, done: impl Fn(&Station, &Station) -> bool) -> f64 {
    let blocks = (secs * 48_000.0 / BLOCK as f64) as usize;
    for i in 0..blocks {
        let to_a = ba.carry(&b.out);
        let to_b = ab.carry(&a.out);
        let oa = a.link.process(&to_a);
        let ob = b.link.process(&to_b);
        a.take(oa);
        b.take(ob);
        if done(a, b) {
            return (i + 1) as f64 * BLOCK as f64 / 48_000.0;
        }
    }
    panic!("not done after {secs} s of audio; A saw {:?}\nB saw {:?}", a.events, b.events);
}

fn pattern(n: usize, seed: u64) -> Vec<u8> {
    let mut r = Rng::new(seed);
    (0..n).map(|_| r.next_u64() as u8).collect()
}

fn connected(a: &Station, b: &Station) -> bool {
    a.events.iter().any(|e| matches!(e, Event::Connected { .. })) && b.events.iter().any(|e| matches!(e, Event::Connected { .. }))
}

#[test]
fn call_connect_exchange_and_disconnect() {
    let mut a = Station::new(1, "N0CALL", false);
    let mut b = Station::new(2, "N1CALL", true);
    let (mut ab, mut ba) = (Path::new(0.02, 10), Path::new(0.02, 11));

    assert_eq!(a.cmd("CONNECT N0CALL N1CALL"), [Event::Ok]);
    run(&mut a, &mut b, &mut ab, &mut ba, 20.0, connected);
    let bw = vara_native::dat::Bandwidth::Hz2300;
    assert!(a.saw(&Event::Connected { from: "N0CALL".into(), to: "N1CALL".into(), bandwidth: bw }), "{:?}", a.events);
    assert!(b.saw(&Event::Connected { from: "N0CALL".into(), to: "N1CALL".into(), bandwidth: bw }), "{:?}", b.events);
    assert!(b.saw(&Event::Pending));
    assert!(a.saw(&Event::PttOn) && a.saw(&Event::PttOff));

    // Data both ways, larger than one frame.
    let (to_b, to_a) = (pattern(5000, 1), pattern(2500, 2));
    assert_eq!(a.link.on_data(&to_b), [Event::Buffer(5000)]);
    assert_eq!(b.link.on_data(&to_a), [Event::Buffer(2500)]);
    let t = run(&mut a, &mut b, &mut ab, &mut ba, 120.0, |a, b| a.received.len() >= 2500 && b.received.len() >= 5000 && a.link.buffered() == 0);
    assert_eq!(b.received, to_b);
    assert_eq!(a.received, to_a);
    assert!(a.saw(&Event::Buffer(0)) && b.saw(&Event::Buffer(0)));
    eprintln!("7500 bytes exchanged in {t:.1} s of audio, A now at level {:?}", a.link.level());

    assert_eq!(a.cmd("DISCONNECT"), [Event::Ok]);
    run(&mut a, &mut b, &mut ab, &mut ba, 30.0, |a, b| a.saw(&Event::Disconnected) && b.saw(&Event::Disconnected));
    assert!(!a.link.is_connected() && !b.link.is_connected());
}

// The called side can close the link too.
#[test]
fn called_station_disconnects() {
    let mut a = Station::new(3, "N0CALL", false);
    let mut b = Station::new(4, "N1CALL", true);
    let (mut ab, mut ba) = (Path::new(0.01, 12), Path::new(0.01, 13));
    a.cmd("CONNECT N0CALL N1CALL");
    run(&mut a, &mut b, &mut ab, &mut ba, 20.0, connected);
    b.cmd("DISCONNECT");
    run(&mut a, &mut b, &mut ab, &mut ba, 40.0, |a, b| a.saw(&Event::Disconnected) && b.saw(&Event::Disconnected));
}

#[test]
fn unanswered_call_gives_up_after_15_attempts() {
    let mut a = Station::new(5, "N0CALL", false);
    let mut b = Station::new(6, "N1CALL", false); // not listening
    let (mut ab, mut ba) = (Path::new(0.01, 14), Path::new(0.01, 15));
    a.cmd("CONNECT N0CALL N1CALL");
    let t = run(&mut a, &mut b, &mut ab, &mut ba, 80.0, |a, _| a.saw(&Event::Disconnected));
    assert_eq!(a.events.iter().filter(|e| **e == Event::PttOn).count(), 15);
    assert!((t - 60.0).abs() < 1.0, "gave up after {t:.1} s");
    assert!(b.events.iter().all(|e| !matches!(e, Event::Connected { .. })));
}

// Calls to another station's callsign are ignored.
#[test]
fn ignores_calls_for_others() {
    let mut a = Station::new(7, "N0CALL", false);
    let mut b = Station::new(8, "N1CALL", true);
    let (mut ab, mut ba) = (Path::new(0.01, 16), Path::new(0.01, 17));
    a.cmd("CONNECT N0CALL N9CALL");
    a.cmd("ABORT");
    a.cmd("CONNECT N0CALL N9CALL");
    run(&mut a, &mut b, &mut ab, &mut ba, 10.0, |a, _| a.events.iter().filter(|e| **e == Event::PttOff).count() >= 2);
    assert!(b.events.iter().all(|e| !matches!(e, Event::Connected { .. } | Event::Pending)));
}

// Whole bursts lost in both directions, the first answer to the call included: the protocol
// sends again and the data still arrives complete and in order.
#[test]
fn recovers_from_lost_bursts() {
    let mut a = Station::new(9, "N0CALL", false);
    let mut b = Station::new(10, "N1CALL", true);
    let mut ab = Path::new(0.02, 18);
    let mut ba = Path::new(0.02, 19);
    ab.drop_bursts = vec![3, 5];
    ba.drop_bursts = vec![1, 4];
    a.cmd("CONNECT N0CALL N1CALL");
    run(&mut a, &mut b, &mut ab, &mut ba, 30.0, connected);
    let (to_b, to_a) = (pattern(3000, 3), pattern(1500, 4));
    a.link.on_data(&to_b);
    b.link.on_data(&to_a);
    run(&mut a, &mut b, &mut ab, &mut ba, 200.0, |a, b| a.received.len() >= 1500 && b.received.len() >= 3000);
    assert_eq!(b.received, to_b);
    assert_eq!(a.received, to_a);
}

#[test]
fn lost_ack_after_speedup_does_not_duplicate_bytes() {
    let mut a = Station::new(1, "N0CALL", false);
    let mut b = Station::new(2, "N1CALL", true);
    let (mut ab, mut ba) = (Path::new(0.0, 10), Path::new(0.0, 11));
    // Accept, two ACKs at level 10, then lose the ACK of a full level 11 frame.
    ba.drop_bursts = vec![4];
    a.cmd("CONNECT N0CALL N1CALL");
    run(&mut a, &mut b, &mut ab, &mut ba, 20.0, connected);
    let data = pattern(5000, 10);
    a.link.on_data(&data);
    run(&mut a, &mut b, &mut ab, &mut ba, 30.0, |a, _| a.link.level() == Some(11));
    run(&mut a, &mut b, &mut ab, &mut ba, 120.0, |a, _| a.link.buffered() == 0);
    assert!(a.link.is_connected());
    assert_eq!(b.received.len(), data.len());
    assert_eq!(b.received, data);
}

#[test]
fn rejects_zero_keepalive() {
    let timings = LinkTimings { keepalive: 0, ..LinkTimings::default() };
    assert!(matches!(Link::new(timings, 1), Err(vara_native::link::LinkError::ZeroKeepalive)));
}

// Noise heavy enough to break the faster levels: the link slows down and still delivers.
#[test]
fn delivers_through_heavy_noise() {
    let mut a = Station::new(11, "N0CALL", false);
    let mut b = Station::new(12, "N1CALL", true);
    // Burst RMS 0.125; noise 0.17 over 24 kHz is about 6 dB below the signal in 3 kHz.
    let (mut ab, mut ba) = (Path::new(0.17, 20), Path::new(0.17, 21));
    a.cmd("CONNECT N0CALL N1CALL");
    run(&mut a, &mut b, &mut ab, &mut ba, 40.0, connected);
    let to_b = pattern(4000, 5);
    a.link.on_data(&to_b);
    run(&mut a, &mut b, &mut ab, &mut ba, 200.0, |_, b| b.received.len() >= 4000);
    assert_eq!(b.received, to_b);
}

#[test]
fn abort_ends_a_link_at_once() {
    let mut a = Station::new(13, "N0CALL", false);
    let mut b = Station::new(14, "N1CALL", true);
    let (mut ab, mut ba) = (Path::new(0.01, 22), Path::new(0.01, 23));
    a.cmd("CONNECT N0CALL N1CALL");
    run(&mut a, &mut b, &mut ab, &mut ba, 20.0, connected);
    a.link.on_data(b"pending bytes");
    let ev = a.cmd("ABORT");
    assert_eq!(ev[0], Event::Ok);
    assert!(ev.contains(&Event::Disconnected) && ev.contains(&Event::Buffer(0)), "{ev:?}");
    assert!(!a.link.is_connected());
    // The other side notices the silence and drops the link on its own.
    run(&mut a, &mut b, &mut ab, &mut ba, 120.0, |_, b| b.saw(&Event::Disconnected));
}

#[test]
fn answers_version_and_wrong() {
    let mut a = Station::new(15, "N0CALL", false);
    assert!(matches!(a.cmd("VERSION")[..], [Event::Version(_)]));
    assert_eq!(a.cmd("NONSENSE"), [Event::Wrong]);
    assert_eq!(a.cmd("CONNECT N0CALL N1CALL"), [Event::Ok]);
    assert_eq!(a.cmd("CONNECT N0CALL N1CALL"), [Event::Wrong]);
}
