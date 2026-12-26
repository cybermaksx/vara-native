//! TCP front end: the command port (8300) and the data port (8301).
//!
//! One thread owns the session and both client sockets and is driven by the session clock.
//! Small reader threads only copy bytes from the sockets into its queue, so the owner never blocks
//! on a socket and timers fire on time. One application is served at a time, like the original:
//! a new connection on either port replaces the previous one on that port.
//!
//! The data port carries the application's payload as a plain byte stream in both directions,
//! with no framing; the transmit queue length is reported on the command port as `BUFFER n`.

use crate::control::{Command, Event, LineReader};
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
}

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
    session: Session,
}

struct Core {
    tx: Sender<Input>,
    rx: Receiver<Input>,
    clock: Instant,
    timings: Timings,
    next_id: u64,
    cmd: Option<CmdClient>,
    data: Option<(u64, TcpStream)>,
}

/// Why `Core::step` stopped: the command client left, with the result it left with.
type ClientEnd = io::Result<()>;

impl Core {
    fn new(timings: Timings) -> Core {
        let (tx, rx) = mpsc::channel();
        Core { tx, rx, clock: Instant::now(), timings, next_id: 0, cmd: None, data: None }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn attach_cmd(&mut self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let session = Session::new(self.timings, self.clock.elapsed())
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("invalid timings: {e:?}")))?;
        if let Some(old) = self.cmd.take() {
            let _ = old.stream.shutdown(Shutdown::Both);
        }
        let id = self.id();
        spawn_reader(id, stream.try_clone()?, self.tx.clone(), false);
        self.cmd = Some(CmdClient { id, stream, lines: LineReader::default(), session });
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
        let wait = self
            .cmd
            .as_ref()
            .and_then(|c| c.session.next_deadline())
            .map_or(Duration::from_secs(3600), |d| d.saturating_sub(self.clock.elapsed()));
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
                    if let Some(c) = self.cmd.as_mut() {
                        let events = c.session.on_data(now, &bytes);
                        return self.send(&events);
                    }
                }
                None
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
            let events = self.cmd.as_mut()?.session.on_command(now, Command::parse(&line));
            if let Some(end) = self.send(&events) {
                return Some(end);
            }
        }
        None
    }

    /// Fires timers at their scheduled times, not at the wake-up time, so the schedule never drifts.
    fn fire_timers(&mut self) -> Option<ClientEnd> {
        loop {
            let now = self.clock.elapsed();
            let c = self.cmd.as_mut()?;
            let due = c.session.next_deadline().filter(|&d| d <= now)?;
            let events = c.session.on_timer(due);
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

/// Serves applications on the command port, and on the data port if one is given, until the
/// command listener fails.
pub fn serve(cmd: TcpListener, data: Option<TcpListener>, timings: Timings) -> io::Result<()> {
    let mut core = Core::new(timings);
    // Fail early on timings that could never run, as `serve_client` does.
    Session::new(timings, Duration::ZERO)
        .map_err(|e| io::Error::new(ErrorKind::InvalidInput, format!("invalid timings: {e:?}")))?;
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
    let mut core = Core::new(timings);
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
