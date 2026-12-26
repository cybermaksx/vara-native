//! TCP front end: the command port (8300) and the data port (8301).
//!
//! One thread owns the session and both client sockets and is driven by the session clock.
//! Small reader threads only copy bytes from the sockets into its queue, so the owner never blocks
//! on a socket and timers fire on time. One application is served at a time, like the original:
//! a new connection on either port replaces the previous one on that port.
//!
//! The data port carries the application's payload as a plain byte stream in both directions,
//! with no framing; the transmit queue length is reported on the command port as `BUFFER n`.

use crate::audio::{Audio, Ptt};
use crate::control::{Command, Event, LineReader};
use crate::link::Link;
use crate::session::{Session, Timings};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// Everything the owning thread reacts to.
enum Input {
    CmdClient(TcpStream),
    DataClient(TcpStream),
    Cmd(u64, Vec<u8>),
    Data(u64, Vec<u8>),
    /// A reader saw its socket close (`Ok`) or fail.
    Closed(u64, io::Result<()>),
    /// One block of sound card input.
    Audio(Vec<f64>),
    /// The sound card input ended or failed.
    AudioEnd(io::Result<()>),
}

/// Samples per block of sound card input: 10 ms.
pub const AUDIO_BLOCK: usize = 480;

/// Copies a socket into the queue until it closes.
fn spawn_reader(id: u64, mut stream: TcpStream, tx: Sender<Input>, data: bool) {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let end = loop {
            match stream.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    let bytes = buf[..n].to_vec();
                    let msg = if data { Input::Data(id, bytes) } else { Input::Cmd(id, bytes) };
                    if tx.send(msg).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        let _ = tx.send(Input::Closed(id, end));
    });
}

fn spawn_acceptor(listener: TcpListener, tx: Sender<Input>, data: bool) {
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let msg = if data { Input::DataClient(stream) } else { Input::CmdClient(stream) };
            if tx.send(msg).is_err() {
                return;
            }
        }
    });
}

struct CmdClient {
    id: u64,
    stream: TcpStream,
    lines: LineReader,
}

/// What answers the application.
enum Engine {
    /// No radio: the command channel alone, one fresh session per command client, on the wall
    /// clock (the unanswered call of the captures).
    Bench { timings: Timings, session: Option<Session> },
    /// A radio: the open link on the sound card's clock. It outlives command clients, as a
    /// modem does.
    Radio { link: Box<Link>, audio_out: crate::audio::AudioOut, ptt: Ptt, latency: Duration },
}

struct Core {
    tx: Sender<Input>,
    rx: Receiver<Input>,
    clock: Instant,
    next_id: u64,
    cmd: Option<CmdClient>,
    data: Option<(u64, TcpStream)>,
    engine: Engine,
}

/// Why `Core::step` stopped: the command client left, with the result it left with.
type ClientEnd = io::Result<()>;

impl Core {
    fn new(engine: Engine) -> Core {
        let (tx, rx) = mpsc::channel();
        Core { tx, rx, clock: Instant::now(), next_id: 0, cmd: None, data: None, engine }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn attach_cmd(&mut self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        if let Engine::Bench { timings, session } = &mut self.engine {
            *session = Some(
                Session::new(*timings, self.clock.elapsed())
                    .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("invalid timings: {e:?}")))?,
            );
        }
        if let Some(old) = self.cmd.take() {
            let _ = old.stream.shutdown(Shutdown::Both);
        }
        let id = self.id();
        spawn_reader(id, stream.try_clone()?, self.tx.clone(), false);
        self.cmd = Some(CmdClient { id, stream, lines: LineReader::default() });
        Ok(())
    }

    fn attach_data(&mut self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        if let Some((_, old)) = self.data.take() {
            let _ = old.shutdown(Shutdown::Both);
        }
        let id = self.id();
        spawn_reader(id, stream.try_clone()?, self.tx.clone(), true);
        self.data = Some((id, stream));
        Ok(())
    }

    /// Waits for one input or the next timer and handles it. Returns `Some` when the command
    /// client has gone.
    fn step(&mut self) -> Option<ClientEnd> {
        let deadline = match &self.engine {
            Engine::Bench { session: Some(s), .. } => s.next_deadline(),
            _ => None,
        };
        let wait = deadline.map_or(Duration::from_secs(3600), |d| d.saturating_sub(self.clock.elapsed()));
        let end = match self.rx.recv_timeout(wait) {
            Ok(input) => self.handle(input),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Ok(())),
        };
        if end.is_some() {
            return end;
        }
        self.fire_timers()
    }

    fn handle(&mut self, input: Input) -> Option<ClientEnd> {
        match input {
            Input::CmdClient(s) => {
                if let Err(e) = self.attach_cmd(s) {
                    eprintln!("command client refused: {e}");
                }
                None
            }
            Input::DataClient(s) => {
                if let Err(e) = self.attach_data(s) {
                    eprintln!("data client refused: {e}");
                }
                None
            }
            Input::Cmd(id, bytes) => self.on_cmd_bytes(id, &bytes),
            Input::Data(id, bytes) => {
                if self.data.as_ref().is_some_and(|(d, _)| *d == id) {
                    let now = self.clock.elapsed();
                    let events = match &mut self.engine {
                        Engine::Bench { session: Some(s), .. } => s.on_data(now, &bytes),
                        Engine::Bench { session: None, .. } => Vec::new(),
                        Engine::Radio { link, .. } => link.on_data(&bytes),
                    };
                    return self.send(&events);
                }
                None
            }
            Input::Audio(block) => self.on_audio(&block),
            Input::AudioEnd(result) => {
                // No more samples will arrive to finish the burst and release PTT.
                let Engine::Radio { link, ptt, .. } = &mut self.engine else { return None };
                if link.is_transmitting() {
                    drive_ptt(ptt, &[Event::PttOff]);
                }
                match result {
                    Err(e) => {
                        eprintln!("sound card input failed: {e}");
                        std::process::exit(1);
                    }
                    Ok(()) => {
                        eprintln!("sound card input ended");
                        std::process::exit(0);
                    }
                }
            }
            Input::Closed(id, result) => {
                if self.cmd.as_ref().is_some_and(|c| c.id == id) {
                    self.cmd = None;
                    return Some(result);
                }
                if self.data.as_ref().is_some_and(|(d, _)| *d == id) {
                    self.data = None;
                }
                None
            }
        }
    }

    fn on_cmd_bytes(&mut self, id: u64, bytes: &[u8]) -> Option<ClientEnd> {
        let now = self.clock.elapsed();
        let c = self.cmd.as_mut().filter(|c| c.id == id)?;
        let lines = match c.lines.push(bytes) {
            Ok(lines) => lines,
            Err(_) => {
                let _ = c.stream.shutdown(Shutdown::Both);
                self.cmd = None;
                return Some(Err(io::Error::new(ErrorKind::InvalidData, "command line too long")));
            }
        };
        for line in lines {
            let command = Command::parse(&line);
            let events = match &mut self.engine {
                Engine::Bench { session: Some(s), .. } => s.on_command(now, command),
                Engine::Bench { session: None, .. } => Vec::new(),
                Engine::Radio { link, ptt, .. } => {
                    let ev = link.on_command(command);
                    drive_ptt(ptt, &ev);
                    ev
                }
            };
            if let Some(end) = self.send(&events) {
                return Some(end);
            }
        }
        None
    }

    /// One block through the modem: sound out, PTT, received bytes to the data port, then events.
    fn on_audio(&mut self, block: &[f64]) -> Option<ClientEnd> {
        let Engine::Radio { link, audio_out, ptt, latency } = &mut self.engine else { return None };
        let out = link.process(block);
        // PTT goes on before the burst's sound and off after it, so keying comes first here
        // only when switching on.
        if out.events.contains(&Event::PttOn) {
            drive_ptt(ptt, &[Event::PttOn]);
        }
        if let Err(e) = audio_out.write_block(&out.audio) {
            // The failed block may itself contain the pending PTT OFF event.
            drive_ptt(ptt, &[Event::PttOff]);
            eprintln!("sound card output failed: {e}");
            std::process::exit(1);
        }
        if out.events.contains(&Event::PttOff) {
            // Let the playback buffer drain before unkeying.
            thread::sleep(*latency);
            drive_ptt(ptt, &[Event::PttOff]);
        }
        if !out.received.is_empty() {
            if let Some((_, d)) = self.data.as_mut() {
                if let Err(e) = d.write_all(&out.received) {
                    eprintln!("data client write failed: {e}");
                    self.data = None;
                }
            }
        }
        self.send(&out.events)
    }

    /// Fires timers at their scheduled times, not at the wake-up time, so the schedule never drifts.
    fn fire_timers(&mut self) -> Option<ClientEnd> {
        loop {
            let now = self.clock.elapsed();
            let Engine::Bench { session: Some(s), .. } = &mut self.engine else { return None };
            let due = s.next_deadline().filter(|&d| d <= now)?;
            let events = s.on_timer(due);
            if let Some(end) = self.send(&events) {
                return Some(end);
            }
        }
    }

    /// One batch of events goes out as one write, so it travels as one segment like VARA's.
    fn send(&mut self, events: &[Event]) -> Option<ClientEnd> {
        if events.is_empty() {
            return None;
        }
        let c = self.cmd.as_mut()?;
        if let Err(e) = c.stream.write_all(&Event::encode(events)) {
            self.cmd = None;
            return Some(Err(e));
        }
        None
    }
}

/// Keys the transmitter for PTT events; a failure is reported and the modem carries on.
fn drive_ptt(ptt: &mut Ptt, events: &[Event]) {
    for e in events {
        let on = match e {
            Event::PttOn => true,
            Event::PttOff => false,
            _ => continue,
        };
        if let Err(err) = ptt.set(on) {
            eprintln!("PTT {} failed: {err}", if on { "on" } else { "off" });
        }
    }
}

/// Copies sound card input into the queue in 10 ms blocks.
fn spawn_audio_reader(mut input: crate::audio::AudioIn, tx: Sender<Input>) {
    thread::spawn(move || {
        let mut block = Vec::with_capacity(AUDIO_BLOCK);
        loop {
            match input.read_block(&mut block, AUDIO_BLOCK) {
                Ok(()) if block.is_empty() => {
                    let _ = tx.send(Input::AudioEnd(Ok(())));
                    return;
                }
                Ok(()) => {
                    if tx.send(Input::Audio(block.clone())).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Input::AudioEnd(Err(e)));
                    return;
                }
            }
        }
    });
}

/// Serves applications with a radio: the open link on a sound card, until the sound card or the
/// command listener stops.
pub fn serve_radio(cmd: TcpListener, data: Option<TcpListener>, link: Link, audio: Audio, ptt: Ptt) -> io::Result<()> {
    let Audio { input, output, children: _children, latency } = audio;
    let mut core = Core::new(Engine::Radio { link: Box::new(link), audio_out: output, ptt, latency });
    spawn_acceptor(cmd, core.tx.clone(), false);
    if let Some(data) = data {
        spawn_acceptor(data, core.tx.clone(), true);
    }
    spawn_audio_reader(input, core.tx.clone());
    loop {
        if let Some(Err(e)) = core.step() {
            eprintln!("client error: {e}");
        }
    }
}

/// Serves applications on the command port, and on the data port if one is given, until the
/// command listener fails.
pub fn serve(cmd: TcpListener, data: Option<TcpListener>, timings: Timings) -> io::Result<()> {
    // Fail early on timings that could never run, as `serve_client` does.
    Session::new(timings, Duration::ZERO)
        .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("invalid timings: {e:?}")))?;
    let mut core = Core::new(Engine::Bench { timings, session: None });
    spawn_acceptor(cmd, core.tx.clone(), false);
    if let Some(data) = data {
        spawn_acceptor(data, core.tx.clone(), true);
    }
    loop {
        if let Some(Err(e)) = core.step() {
            eprintln!("client error: {e}");
        }
    }
}

/// Runs one command connection, without a data port, until the client closes it.
pub fn serve_client(stream: TcpStream, timings: Timings) -> io::Result<()> {
    serve_pair(stream, None, timings)
}

/// Runs one command connection and, if given, one data connection, until the command client
/// closes its connection.
pub fn serve_pair(cmd: TcpStream, data: Option<TcpStream>, timings: Timings) -> io::Result<()> {
    let mut core = Core::new(Engine::Bench { timings, session: None });
    core.attach_cmd(cmd)?;
    if let Some(d) = data {
        core.attach_data(d)?;
    }
    loop {
        if let Some(end) = core.step() {
            return end;
        }
    }
}
