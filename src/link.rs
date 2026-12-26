//! The open link: a whole modem on a sample clock, with no I/O and no threads.
//!
//! The caller passes commands (`on_command`), application data (`on_data`) and blocks of sound
//! card input (`process`); `process` returns as many output samples as it was given, plus the
//! events for the command port and the bytes for the data port. Time is the number of input
//! samples so far, so the modem runs the same at real time on a sound card and as fast as
//! possible in a simulation.
//!
//! The protocol is half duplex, stop and wait, and driven by the calling station (master):
//! every master burst is answered by one burst from the other station (slave). Each burst carries
//! a header and, when there is data, one payload frame; headers acknowledge the other side's last
//! payload. See doc/link.md. This is vara-native's own protocol: it does not interoperate with
//! the original.

use crate::airframe::{payload_capacity, Header, Kind, FLAG_DISC, FLAG_MORE, FLAG_PAYLOAD};
use crate::burst::{BurstRx, BurstTx, Frames, Received};
use crate::control::{Command, Event};
use crate::dat::Bandwidth;
use crate::session::{SessionKind, Settings, VERSION};
use std::collections::VecDeque;

pub const RATE: u64 = 48_000;

const fn ms(n: u64) -> u64 {
    n * RATE / 1000
}

/// Protocol timing, in samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkTimings {
    /// Pause between hearing a burst and keying up: time for the other radio to switch to receive.
    pub turnaround: u64,
    /// Start of one call burst to the next.
    pub call_cycle_winlink: u64,
    pub call_cycle_p2p: u64,
    pub call_attempts: u8,
    /// A master burst left unanswered is sent again this many times before the link is given up.
    pub retries: u8,
    /// Wait for an answer after the end of a burst, on top of the longest burst there can be.
    pub answer_margin: u64,
    /// Poll interval while neither side has data: starts at `poll_min`, doubles up to `poll_max`.
    pub poll_min: u64,
    pub poll_max: u64,
    /// A slave that hears nothing for this long drops the link.
    pub slave_timeout: u64,
    pub keepalive: u64,
}

impl Default for LinkTimings {
    /// Call cycles from the command list (4.0 s and 4.6 s), 15 attempts as the original.
    fn default() -> LinkTimings {
        LinkTimings {
            turnaround: ms(200),
            call_cycle_winlink: ms(4000),
            call_cycle_p2p: ms(4600),
            call_attempts: 15,
            retries: 10,
            answer_margin: ms(1000),
            poll_min: ms(500),
            poll_max: ms(8000),
            slave_timeout: ms(90_000),
            keepalive: ms(60_000),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Master,
    Slave,
}

/// The payload frame in flight: not yet acknowledged.
#[derive(Debug, Clone)]
struct Outstanding {
    seq: u8,
    len: usize,
    level: u8,
    sends: u32,
}

#[derive(Debug, Clone)]
struct Connection {
    my: String,
    peer: String,
    role: Role,
    bw: Bandwidth,
    next_seq: u8,
    outstanding: Option<Outstanding>,
    /// Next payload sequence number expected from the peer.
    rx_expected: u8,
    /// Index into the bandwidth's payload levels.
    level: usize,
    clean_streak: u32,
    retries: u8,
    /// Master: when an unanswered burst counts as lost. Slave: when the link counts as lost.
    deadline: Option<u64>,
    /// Master: when to send the next burst if nothing else happens first.
    send_at: Option<u64>,
    poll_gap: u64,
    disc_requested: bool,
    disc_sent: bool,
    /// The peer asked to close; our answer is being sent, then the link ends.
    closing: bool,
}

#[derive(Debug, Clone)]
struct Calling {
    my: String,
    target: String,
    attempt: u8,
    next_at: u64,
}

/// What one block of processing produced.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Output {
    pub audio: Vec<f64>,
    pub events: Vec<Event>,
    /// Bytes received from the other station, for the data port.
    pub received: Vec<u8>,
}

pub struct Link {
    timings: LinkTimings,
    settings: Settings,
    seed: u64,
    tx_rms: f64,
    frames: Vec<(Bandwidth, Frames)>,
    tx: BurstTx,
    rx: BurstRx,
    now: u64,
    /// Samples still to play, and whether PTT is on.
    playing: VecDeque<f64>,
    ptt: bool,
    /// A burst waiting for its start time: (start, audio, what to do after it).
    scheduled: Option<(u64, Vec<f64>, After)>,
    after_play: After,
    tx_queue: VecDeque<u8>,
    calling: Option<Calling>,
    conn: Option<Connection>,
    next_keepalive: u64,
    events: Vec<Event>,
    received: Vec<u8>,
    /// Statistics.
    pub bursts_sent: u64,
    pub bursts_heard: u64,
}

/// Something to do once a burst has finished playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    Nothing,
    /// Start waiting for the master's or slave's answer.
    AwaitAnswer,
    /// The link is over: report it.
    Disconnect,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LinkError {
    Tables,
    ZeroKeepalive,
}

fn bw_tenths(bw: Bandwidth) -> u16 {
    match bw {
        Bandwidth::Hz500 => 50,
        Bandwidth::Hz2300 => 230,
        Bandwidth::Hz2750 => 275,
    }
}

fn bw_from_tenths(t: u16) -> Option<Bandwidth> {
    match t {
        50 => Some(Bandwidth::Hz500),
        230 => Some(Bandwidth::Hz2300),
        275 => Some(Bandwidth::Hz2750),
        _ => None,
    }
}

impl Link {
    pub fn new(timings: LinkTimings, seed: u64) -> Result<Link, LinkError> {
        if timings.keepalive == 0 {
            return Err(LinkError::ZeroKeepalive);
        }
        let mut frames = Vec::new();
        for bw in [Bandwidth::Hz500, Bandwidth::Hz2300, Bandwidth::Hz2750] {
            frames.push((bw, Frames::new(bw).map_err(|_| LinkError::Tables)?));
        }
        let settings = Settings::default();
        let f = frames.iter().find(|(b, _)| *b == settings.bandwidth).map(|(_, f)| f.clone()).ok_or(LinkError::Tables)?;
        Ok(Link {
            timings,
            settings,
            seed,
            tx_rms: crate::burst::DEFAULT_TX_RMS,
            tx: BurstTx::new(f.clone(), seed),
            rx: BurstRx::new(f),
            frames,
            now: 0,
            playing: VecDeque::new(),
            ptt: false,
            scheduled: None,
            after_play: After::Nothing,
            tx_queue: VecDeque::new(),
            calling: None,
            conn: None,
            next_keepalive: timings.keepalive,
            events: Vec::new(),
            received: Vec::new(),
            bursts_sent: 0,
            bursts_heard: 0,
        })
    }

    /// Transmit level: RMS of a burst, full scale being 1.
    pub fn set_tx_rms(&mut self, rms: f64) {
        self.tx_rms = rms;
        self.tx.rms = rms;
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn is_connected(&self) -> bool {
        self.conn.is_some()
    }

    pub(crate) fn is_transmitting(&self) -> bool {
        self.ptt
    }

    pub fn buffered(&self) -> usize {
        self.tx_queue.len()
    }

    /// Target payload level towards the peer, if connected. A timeout retry
    /// can still use the previous level to fit the entire outstanding payload.
    pub fn level(&self) -> Option<u8> {
        let c = self.conn.as_ref()?;
        Some(self.frames_for(c.bw).levels()[c.level])
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    fn frames_for(&self, bw: Bandwidth) -> &Frames {
        &self.frames.iter().find(|(b, _)| *b == bw).expect("all bandwidths built").1
    }

    /// Point transmitter and receiver at a bandwidth.
    fn tune(&mut self, bw: Bandwidth) {
        if self.tx.frames().bw != bw {
            let f = self.frames_for(bw).clone();
            self.tx = BurstTx::new(f.clone(), self.seed ^ bw_tenths(bw) as u64);
            self.tx.rms = self.tx_rms;
            let mut rx = BurstRx::new(f);
            rx.skip(self.now);
            self.rx = rx;
        }
    }

    pub fn on_command(&mut self, command: Command) -> Vec<Event> {
        if self.settings.apply(&command) {
            if self.conn.is_none() && self.calling.is_none() {
                self.tune(self.settings.bandwidth);
            }
            return vec![Event::Ok];
        }
        match command {
            Command::Version => vec![Event::Version(VERSION.to_string())],
            Command::Connect { from, to } => {
                if self.conn.is_some() || self.calling.is_some() {
                    return vec![Event::Wrong];
                }
                self.tune(self.settings.bandwidth);
                self.calling = Some(Calling { my: from, target: to, attempt: 0, next_at: self.now });
                vec![Event::Ok]
            }
            Command::Disconnect => {
                if self.calling.is_some() {
                    self.end_call();
                } else if let Some(c) = self.conn.as_mut() {
                    c.disc_requested = true;
                    // A master with nothing to say sends its DISC at once rather than at the next poll.
                    if c.role == Role::Master && c.deadline.is_none() && self.scheduled.is_none() && !self.ptt {
                        c.send_at = Some(self.now);
                    }
                }
                vec![Event::Ok]
            }
            Command::Abort => {
                let mut out = vec![Event::Ok];
                if self.calling.is_some() || self.conn.is_some() {
                    self.calling = None;
                    self.conn = None;
                    self.scheduled = None;
                    self.playing.clear();
                    if self.ptt {
                        self.ptt = false;
                        out.push(Event::PttOff);
                    }
                    out.extend(self.disconnected());
                }
                out
            }
            // A CQ frame is a call to nobody in particular; not part of this protocol yet.
            Command::CqFrame { .. } => vec![Event::Ok],
            Command::Unknown(_) => vec![Event::Wrong],
            _ => vec![Event::Ok],
        }
    }

    pub fn on_data(&mut self, bytes: &[u8]) -> Vec<Event> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.tx_queue.extend(bytes);
        if let Some(c) = self.conn.as_mut() {
            // A master that is polling slowly speaks up now that it has data.
            if c.role == Role::Master && c.deadline.is_none() && self.scheduled.is_none() && !self.ptt {
                let soon = self.now + self.timings.turnaround;
                c.send_at = Some(c.send_at.map_or(soon, |t| t.min(soon)));
                c.poll_gap = self.timings.poll_min;
            }
        }
        vec![Event::Buffer(self.tx_queue.len())]
    }

    /// Events when a link or call ends: DISCONNECTED, and the dropped queue.
    fn disconnected(&mut self) -> Vec<Event> {
        let mut out = vec![Event::Disconnected];
        if !self.tx_queue.is_empty() {
            self.tx_queue.clear();
            out.push(Event::Buffer(0));
        }
        self.tune(self.settings.bandwidth);
        out
    }

    fn end_call(&mut self) {
        self.calling = None;
        self.scheduled = None;
        let ev = self.disconnected();
        self.events.extend(ev);
    }

    fn end_link(&mut self) {
        self.conn = None;
        let ev = self.disconnected();
        self.events.extend(ev);
    }

    fn schedule(&mut self, at: u64, header: &Header, payload: Option<Vec<u8>>, after: After) {
        match self.tx.burst(header, payload.as_deref()) {
            Ok(audio) => self.scheduled = Some((at, audio, after)),
            Err(e) => eprintln!("burst not built: {e:?}"),
        }
    }

    /// Next burst of a connection, built from its state: payload, acknowledgement, flags.
    fn send_exchange(&mut self, at: u64) {
        let Some(c) = self.conn.as_mut() else { return };
        let levels = self.frames.iter().find(|(b, _)| *b == c.bw).map(|(_, f)| f.levels()).unwrap_or_default();
        let level = levels[c.level.min(levels.len() - 1)];
        if c.outstanding.is_none() && !self.tx_queue.is_empty() {
            let cap = self.frames.iter().find(|(b, _)| *b == c.bw).and_then(|(_, f)| f.payload_frame(level)).map_or(0, |f| payload_capacity(f.info_bits()));
            let len = self.tx_queue.len().min(cap);
            c.outstanding = Some(Outstanding { seq: c.next_seq, len, level, sends: 0 });
        }
        let mut flags = 0;
        let mut payload = None;
        let mut seq = c.next_seq;
        let mut hdr_level = 0;
        if let Some(o) = c.outstanding.as_mut() {
            // On timeout the peer may already have delivered the entire frame. Its
            // ACK identifies only the sequence number, so keep the same byte range
            // until a reply explicitly says the peer still expects this sequence.
            if o.level != level {
                let cap = self.frames.iter().find(|(b, _)| *b == c.bw).and_then(|(_, f)| f.payload_frame(level)).map_or(0, |f| payload_capacity(f.info_bits()));
                if c.retries == 0 || o.len <= cap {
                    o.len = o.len.min(cap);
                    o.level = level;
                }
            }
            o.sends += 1;
            seq = o.seq;
            hdr_level = o.level;
            payload = Some(self.tx_queue.iter().take(o.len).copied().collect::<Vec<u8>>());
            flags |= FLAG_PAYLOAD;
            if self.tx_queue.len() > o.len {
                flags |= FLAG_MORE;
            }
        }
        if c.disc_requested && c.outstanding.is_none() && self.tx_queue.is_empty() {
            flags |= FLAG_DISC;
            c.disc_sent = true;
        }
        let header = Header {
            kind: Kind::Data,
            from: c.my.clone(),
            to: c.peer.clone(),
            seq,
            ack: c.rx_expected,
            flags,
            level: hdr_level,
            bw_tenths: bw_tenths(c.bw),
        };
        c.send_at = None;
        let after = After::AwaitAnswer;
        self.schedule(at, &header, payload, after);
    }

    fn answer_wait(&self, bw: Bandwidth) -> u64 {
        self.timings.turnaround + self.frames_for(bw).max_burst_len() as u64 + self.timings.answer_margin
    }

    /// One block of sound card input in; the same number of output samples out.
    pub fn process(&mut self, input: &[f64]) -> Output {
        let n = input.len() as u64;
        let mut audio = Vec::with_capacity(input.len());
        let block_end = self.now + n;

        // Start a scheduled burst if its time falls in this block.
        if !self.ptt {
            if let Some((at, _, _)) = &self.scheduled {
                if *at < block_end {
                    let (at, burst, after) = self.scheduled.take().unwrap();
                    let lead = at.saturating_sub(self.now).min(n) as usize;
                    // Listen up to the start, then key up.
                    let bursts = self.rx.push(&input[..lead]);
                    self.handle_bursts(bursts);
                    audio.extend(std::iter::repeat_n(0.0, lead));
                    self.playing.extend(burst);
                    self.ptt = true;
                    self.after_play = after;
                    self.bursts_sent += 1;
                    self.events.push(Event::PttOn);
                    let rest = n as usize - lead;
                    self.play(rest, &mut audio);
                    self.now = block_end;
                    self.timers();
                    return self.output(audio);
                }
            }
        }

        if self.ptt {
            self.play(n as usize, &mut audio);
        } else {
            let bursts = self.rx.push(input);
            self.handle_bursts(bursts);
            audio.extend(std::iter::repeat_n(0.0, n as usize));
        }
        self.now = block_end;
        self.timers();
        self.output(audio)
    }

    fn output(&mut self, audio: Vec<f64>) -> Output {
        Output { audio, events: std::mem::take(&mut self.events), received: std::mem::take(&mut self.received) }
    }

    /// Plays up to `n` samples of the burst; the rest of the block is silence. Input heard while
    /// transmitting is discarded.
    fn play(&mut self, n: usize, audio: &mut Vec<f64>) {
        let take = n.min(self.playing.len());
        audio.extend(self.playing.drain(..take));
        if self.playing.is_empty() && self.ptt {
            self.ptt = false;
            self.events.push(Event::PttOff);
            let finished_at = self.now + audio.len() as u64;
            self.burst_done(finished_at);
        }
        audio.extend(std::iter::repeat_n(0.0, n - take));
        self.rx.skip(n as u64);
    }

    fn burst_done(&mut self, at: u64) {
        match std::mem::replace(&mut self.after_play, After::Nothing) {
            After::Nothing => {}
            After::Disconnect => self.end_link(),
            After::AwaitAnswer => {
                let wait = self.conn.as_ref().map(|c| c.bw).map(|bw| self.answer_wait(bw));
                if let (Some(c), Some(wait)) = (self.conn.as_mut(), wait) {
                    c.deadline = Some(match c.role {
                        Role::Master => at + wait,
                        // A slave that has sent its DISC waits one answer's time for the DISC-ACK.
                        Role::Slave if c.disc_sent => at + wait,
                        Role::Slave => at + self.timings.slave_timeout,
                    });
                }
            }
        }
    }

    fn timers(&mut self) {
        let now = self.now;
        while self.next_keepalive <= now {
            if self.conn.is_none() && self.calling.is_none() {
                self.events.push(Event::IAmAlive);
            }
            self.next_keepalive += self.timings.keepalive;
        }
        if self.ptt || self.scheduled.is_some() {
            return;
        }
        // Calling: one call burst per cycle until answered or out of attempts.
        if let Some(call) = self.calling.clone() {
            if call.next_at <= now {
                if call.attempt >= self.timings.call_attempts {
                    self.end_call();
                    return;
                }
                let cycle = match self.settings.kind {
                    SessionKind::Winlink => self.timings.call_cycle_winlink,
                    SessionKind::P2p => self.timings.call_cycle_p2p,
                };
                let header = Header {
                    kind: Kind::Call,
                    from: call.my.clone(),
                    to: call.target.clone(),
                    seq: 0,
                    ack: 0,
                    flags: 0,
                    level: 0,
                    bw_tenths: bw_tenths(self.settings.bandwidth),
                };
                self.calling = Some(Calling { attempt: call.attempt + 1, next_at: call.next_at + cycle, ..call });
                self.schedule(now, &header, None, After::Nothing);
            }
            return;
        }
        let Some(c) = self.conn.as_mut() else { return };
        if let Some(d) = c.deadline {
            if d <= now {
                c.deadline = None;
                match c.role {
                    Role::Slave => {
                        self.end_link();
                        return;
                    }
                    Role::Master => {
                        c.retries += 1;
                        if c.retries > self.timings.retries {
                            self.end_link();
                            return;
                        }
                        // Nothing came back: try again, more robustly.
                        c.level = c.level.saturating_sub(1);
                        c.clean_streak = 0;
                        c.send_at = Some(now);
                    }
                }
            }
        }
        let c = self.conn.as_ref().unwrap();
        if c.role == Role::Master && c.deadline.is_none() {
            if let Some(t) = c.send_at {
                if t <= now {
                    self.send_exchange(now);
                }
            }
        }
    }

    fn handle_bursts(&mut self, bursts: Vec<Received>) {
        for b in bursts {
            self.bursts_heard += 1;
            self.handle(b);
        }
    }

    fn handle(&mut self, b: Received) {
        let h = &b.header;
        let reply_at = b.end + self.timings.turnaround;
        match h.kind {
            Kind::Call => {
                if !self.settings.listen || !self.settings.is_mine(&h.to) || self.calling.is_some() {
                    return;
                }
                let Some(bw) = bw_from_tenths(h.bw_tenths) else { return };
                match &self.conn {
                    // Our answer was lost: answer again.
                    Some(c) if c.role == Role::Slave && c.peer == h.from && c.rx_expected == 0 => {}
                    Some(_) => return,
                    None => {
                        self.events.push(Event::Pending);
                        self.events.push(Event::Connected { from: h.from.clone(), to: h.to.clone(), bandwidth: bw });
                        self.conn = Some(Connection {
                            my: h.to.clone(),
                            peer: h.from.clone(),
                            role: Role::Slave,
                            bw,
                            next_seq: 0,
                            outstanding: None,
                            rx_expected: 0,
                            level: 0,
                            clean_streak: 0,
                            retries: 0,
                            deadline: None,
                            send_at: None,
                            poll_gap: self.timings.poll_min,
                            disc_requested: false,
                            disc_sent: false,
                            closing: false,
                        });
                    }
                }
                let accept = Header { kind: Kind::Accept, from: h.to.clone(), to: h.from.clone(), seq: 0, ack: 0, flags: 0, level: 0, bw_tenths: h.bw_tenths };
                self.schedule(reply_at, &accept, None, After::AwaitAnswer);
            }
            Kind::Accept => {
                let Some(call) = &self.calling else { return };
                if !h.from.eq_ignore_ascii_case(&call.target) || !h.to.eq_ignore_ascii_case(&call.my) {
                    return;
                }
                let bw = bw_from_tenths(h.bw_tenths).unwrap_or(self.settings.bandwidth);
                self.events.push(Event::Connected { from: call.my.clone(), to: call.target.clone(), bandwidth: bw });
                self.conn = Some(Connection {
                    my: call.my.clone(),
                    peer: call.target.clone(),
                    role: Role::Master,
                    bw,
                    next_seq: 0,
                    outstanding: None,
                    rx_expected: 0,
                    level: 0,
                    clean_streak: 0,
                    retries: 0,
                    deadline: None,
                    send_at: Some(reply_at),
                    poll_gap: self.timings.poll_min,
                    disc_requested: false,
                    disc_sent: false,
                    closing: false,
                });
                self.calling = None;
            }
            Kind::Data | Kind::DiscAck => self.handle_exchange(b, reply_at),
        }
    }

    fn handle_exchange(&mut self, b: Received, reply_at: u64) {
        let h = b.header;
        let Some(c) = self.conn.as_mut() else { return };
        if !h.from.eq_ignore_ascii_case(&c.peer) || !h.to.eq_ignore_ascii_case(&c.my) {
            return;
        }
        c.deadline = None;
        c.retries = 0;
        let nlevels = self.frames.iter().find(|(bw, _)| *bw == c.bw).map_or(1, |(_, f)| f.levels().len());

        if h.kind == Kind::DiscAck {
            if c.disc_sent {
                self.end_link();
            }
            return;
        }

        // Their acknowledgement of our payload.
        let mut acked = false;
        let mut retransmit = false;
        if let Some(o) = &c.outstanding {
            if h.ack == o.seq.wrapping_add(1) {
                let first_try = o.sends == 1;
                self.tx_queue.drain(..o.len);
                c.next_seq = o.seq.wrapping_add(1);
                c.outstanding = None;
                acked = true;
                if first_try {
                    c.clean_streak += 1;
                    if c.clean_streak >= 2 && c.level + 1 < nlevels {
                        c.level += 1;
                        c.clean_streak = 0;
                    }
                } else {
                    c.clean_streak = 0;
                }
            } else {
                // They heard us but not our payload: more robust next time.
                retransmit = true;
                c.level = c.level.saturating_sub(1);
                c.clean_streak = 0;
            }
        }
        if acked {
            self.events.push(Event::Buffer(self.tx_queue.len()));
        }

        // Their payload.
        let mut got_payload = false;
        if h.has(FLAG_PAYLOAD) {
            if let Some(Ok(data)) = &b.payload {
                if h.seq == c.rx_expected {
                    self.received.extend_from_slice(data);
                    c.rx_expected = c.rx_expected.wrapping_add(1);
                    got_payload = true;
                }
            }
        }

        if h.has(FLAG_DISC) {
            // Answer, then close.
            let ack = Header { kind: Kind::DiscAck, from: c.my.clone(), to: c.peer.clone(), seq: 0, ack: c.rx_expected, flags: 0, level: 0, bw_tenths: bw_tenths(c.bw) };
            c.closing = true;
            self.schedule(reply_at, &ack, None, After::Disconnect);
            return;
        }

        match c.role {
            Role::Slave => self.send_exchange(reply_at),
            Role::Master => {
                let busy = !self.tx_queue.is_empty() || h.has(FLAG_MORE) || got_payload || retransmit || c.disc_requested;
                if busy {
                    c.poll_gap = self.timings.poll_min;
                    c.send_at = Some(reply_at);
                } else {
                    c.send_at = Some(reply_at + c.poll_gap);
                    c.poll_gap = (c.poll_gap * 2).min(self.timings.poll_max);
                }
            }
        }
    }
}
