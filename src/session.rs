//! Command channel behaviour on a caller-supplied clock: no I/O, no threads.
//!
//! The caller feeds commands with `on_command` and application data with `on_data`, sleeps until
//! `next_deadline`, then calls `on_timer`. Every returned batch of events is meant to go out as one
//! TCP segment.

use crate::control::{Command, Compression, Event};
use crate::dat::Bandwidth;
use std::collections::VecDeque;
use std::time::Duration;

/// What `VERSION` reports. PAT only strips the `VERSION ` prefix and logs the rest.
pub const VERSION: &str = concat!("vara-native ", env!("CARGO_PKG_VERSION"));

/// Call timing, fitted to captured traffic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timings {
    /// First call frame, PTT on to PTT off.
    pub first_tx: Duration,
    /// First PTT on to second PTT on.
    pub first_period: Duration,
    /// Later call frames, PTT on to PTT off.
    pub tx: Duration,
    /// Listening for an answer between later frames.
    pub listen: Duration,
    /// Extra listening time per retry in a `P2P SESSION`.
    pub p2p_extra: Duration,
    /// Last PTT off to DISCONNECTED.
    pub hangup: Duration,
    pub attempts: u8,
    pub keepalive: Duration,
}

impl Timings {
    /// Fitted to a 15-attempt unanswered call: every event within 38 ms of the capture.
    ///
    /// `p2p_extra` is not from a capture: the command list gives a 4.0 s retry cycle for
    /// `WINLINK SESSION` and 4.6 s for `P2P SESSION`, so a P2P call listens 0.6 s longer.
    pub fn observed() -> Timings {
        Timings {
            first_tx: Duration::from_millis(1786),
            first_period: Duration::from_millis(3110),
            tx: Duration::from_millis(1431),
            listen: Duration::from_millis(1295),
            p2p_extra: Duration::from_millis(600),
            hangup: Duration::from_millis(1320),
            attempts: 15,
            keepalive: Duration::from_secs(60),
        }
    }

    /// Same behaviour on a faster clock, for tests over real sockets.
    pub fn scaled(self, factor: f64) -> Timings {
        let s = |d: Duration| d.mul_f64(factor);
        Timings {
            first_tx: s(self.first_tx),
            first_period: s(self.first_period),
            tx: s(self.tx),
            listen: s(self.listen),
            p2p_extra: s(self.p2p_extra),
            hangup: s(self.hangup),
            attempts: self.attempts,
            keepalive: s(self.keepalive),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingsError {
    ZeroKeepalive,
    ZeroAttempts,
}

/// Which retry cycle a call uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Winlink,
    P2p,
}

/// Settings the application has made; they shape later calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub mycalls: Vec<String>,
    pub listen: bool,
    pub bandwidth: Bandwidth,
    pub kind: SessionKind,
    pub compression: Compression,
    pub chat: bool,
    pub public: bool,
    pub cwid: bool,
}

impl Default for Settings {
    /// Defaults from the command list.
    fn default() -> Settings {
        Settings {
            mycalls: Vec::new(),
            listen: false,
            bandwidth: Bandwidth::Hz2300,
            kind: SessionKind::Winlink,
            compression: Compression::Text,
            chat: false,
            public: false,
            cwid: false,
        }
    }
}

impl Settings {
    /// Applies a command that only changes settings. Returns false for any other command
    /// (calls, data, queries), which the caller handles.
    pub fn apply(&mut self, command: &Command) -> bool {
        match command {
            Command::WinlinkSession => self.kind = SessionKind::Winlink,
            Command::P2pSession => self.kind = SessionKind::P2p,
            Command::Bandwidth(bw) => self.bandwidth = *bw,
            Command::Listen(on) => self.listen = *on,
            Command::MyCall(calls) => self.mycalls = calls.clone(),
            Command::Compression(c) => self.compression = *c,
            Command::Chat(on) => {
                self.chat = *on;
                // The command list: CHAT ON includes LISTEN ON.
                if *on {
                    self.listen = true;
                }
            }
            Command::Public(on) => self.public = *on,
            Command::Cwid(on) => self.cwid = *on,
            _ => return false,
        }
        true
    }

    /// Whether `call` is one of this station's callsigns (case does not matter).
    pub fn is_mine(&self, call: &str) -> bool {
        self.mycalls.iter().any(|c| c.eq_ignore_ascii_case(call))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Idle,
    /// PTT on, frame ends at `until`.
    Transmitting { attempt: u8, until: Duration, aborted: bool },
    /// PTT off, next frame starts at `until`.
    Listening { attempt: u8, until: Duration },
    HangingUp { until: Duration },
}

#[derive(Debug)]
pub struct Session {
    timings: Timings,
    state: State,
    next_keepalive: Duration,
    settings: Settings,
    /// Bytes from the data port not yet sent and acknowledged.
    tx_queue: VecDeque<u8>,
}

impl Session {
    /// Rejects timings that could not make progress: the keepalive timer must advance and a call
    /// must end after a finite number of frames.
    pub fn new(timings: Timings, now: Duration) -> Result<Session, TimingsError> {
        if timings.keepalive.is_zero() {
            return Err(TimingsError::ZeroKeepalive);
        }
        if timings.attempts == 0 {
            return Err(TimingsError::ZeroAttempts);
        }
        Ok(Session {
            timings,
            state: State::Idle,
            next_keepalive: now + timings.keepalive,
            settings: Settings::default(),
            tx_queue: VecDeque::new(),
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    /// Bytes waiting to go out.
    pub fn buffered(&self) -> usize {
        self.tx_queue.len()
    }

    pub fn on_command(&mut self, now: Duration, command: Command) -> Vec<Event> {
        if self.settings.apply(&command) {
            return vec![Event::Ok];
        }
        match command {
            // There is no transmitter here, so a CQ frame is accepted and not sent.
            Command::CqFrame { .. } => {}
            Command::Version => return vec![Event::Version(VERSION.to_string())],
            Command::Connect { .. } if self.state == State::Idle => {
                self.state = State::Transmitting { attempt: 1, until: now + self.timings.first_tx, aborted: false };
                return vec![Event::Ok, Event::PttOn, Event::BusyOn];
            }
            Command::Connect { .. } => return vec![Event::Wrong],
            // DISCONNECT during a call that is not answered yet behaves like ABORT: PAT sends it
            // to cancel a dial.
            Command::Abort | Command::Disconnect => match self.state {
                State::Transmitting { attempt, until, .. } => {
                    self.state = State::Transmitting { attempt, until, aborted: true };
                }
                // Not in the captures; hanging up as after the last frame.
                State::Listening { .. } => self.state = State::HangingUp { until: now + self.timings.hangup },
                State::Idle | State::HangingUp { .. } => {}
            },
            Command::Unknown(_) => return vec![Event::Wrong],
            // Settings were handled above.
            _ => {}
        }
        vec![Event::Ok]
    }

    /// Bytes the application wrote to the data port. They wait in the transmit queue, and the
    /// new queue length is reported as `BUFFER`.
    pub fn on_data(&mut self, _now: Duration, bytes: &[u8]) -> Vec<Event> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.tx_queue.extend(bytes);
        vec![Event::Buffer(self.tx_queue.len())]
    }

    pub fn next_deadline(&self) -> Option<Duration> {
        let state = match self.state {
            State::Idle => None,
            State::Transmitting { until, .. } | State::Listening { until, .. } | State::HangingUp { until } => Some(until),
        };
        Some(state.map_or(self.next_keepalive, |s| s.min(self.next_keepalive)))
    }

    pub fn on_timer(&mut self, now: Duration) -> Vec<Event> {
        let mut out = Vec::new();
        while self.next_keepalive <= now {
            if self.state == State::Idle {
                out.push(Event::IAmAlive);
            }
            self.next_keepalive += self.timings.keepalive;
        }
        let t = self.timings;
        let listen = match self.settings.kind {
            SessionKind::Winlink => t.listen,
            SessionKind::P2p => t.listen + t.p2p_extra,
        };
        match self.state {
            State::Transmitting { attempt, until, aborted } if until <= now => {
                out.push(Event::PttOff);
                self.state = if aborted || attempt == t.attempts {
                    State::HangingUp { until: until + t.hangup }
                } else if attempt == 1 {
                    State::Listening { attempt, until: until - t.first_tx + t.first_period + (listen - t.listen) }
                } else {
                    State::Listening { attempt, until: until + listen }
                };
            }
            State::Listening { attempt, until } if until <= now => {
                out.push(Event::PttOn);
                self.state = State::Transmitting { attempt: attempt + 1, until: until + t.tx, aborted: false };
            }
            State::HangingUp { until } if until <= now => {
                out.extend([Event::Disconnected, Event::BusyOff]);
                // Nothing was sent, so anything queued for this link is dropped.
                if !self.tx_queue.is_empty() {
                    self.tx_queue.clear();
                    out.push(Event::Buffer(0));
                }
                self.state = State::Idle;
            }
            _ => {}
        }
        out
    }
}
