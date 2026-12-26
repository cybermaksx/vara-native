//! The binary with a radio: two vara-native processes whose sound cards are pipes, joined
//! sample for sample by this test, driven over their command and data ports like PAT drives them.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use vara_native::audio::{AudioSpec, PttSpec};
use vara_native::control::LineReader;

const BLOCK_BYTES: usize = 960;

struct Modem {
    child: Child,
    cmd: TcpStream,
    data: TcpStream,
    lines: LineReader,
    seen: Vec<String>,
}

fn start() -> (Modem, ChildStdin, ChildStdout) {
    start_with_ptt("vox")
}

fn start_with_ptt(ptt: &str) -> (Modem, ChildStdin, ChildStdout) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vara-native"))
        .args(["--bind", "127.0.0.1:0", "--capture", "-", "--playback", "-"])
        .args(["--ptt", ptt])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut addr = |prefix: &str| {
        let mut line = String::new();
        err.read_line(&mut line).unwrap();
        line.trim().strip_prefix(prefix).unwrap_or_else(|| panic!("unexpected: {line:?}")).to_string()
    };
    let cmd_addr = addr("listening on ");
    let data_addr = addr("data port on ");
    // Keep draining stderr so the child never blocks on it.
    thread::spawn(move || for _ in err.lines() {});
    let cmd = TcpStream::connect(cmd_addr).unwrap();
    cmd.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let data = TcpStream::connect(data_addr).unwrap();
    data.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    (Modem { child, cmd, data, lines: LineReader::default(), seen: Vec::new() }, stdin, stdout)
}

impl Modem {
    fn send(&mut self, line: &str) {
        self.cmd.write_all(format!("{line}\r").as_bytes()).unwrap();
    }

    /// Waits up to 60 s for a command-port line starting with `prefix`.
    fn wait_for(&mut self, prefix: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(l) = self.seen.iter().find(|l| l.starts_with(prefix)) {
                return l.clone();
            }
            assert!(Instant::now() < deadline, "no {prefix:?}; saw {:?}", self.seen);
            let mut buf = [0u8; 512];
            match self.cmd.read(&mut buf) {
                Ok(0) => panic!("modem closed the command port"),
                Ok(n) => self.seen.extend(self.lines.push(&buf[..n]).unwrap()),
                Err(_) => {}
            }
        }
    }

    fn read_data(&mut self, n: usize) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while out.len() < n {
            assert!(Instant::now() < deadline, "only {} of {n} bytes arrived", out.len());
            if let Ok(k) = self.data.read(&mut buf) {
                assert!(k > 0, "data port closed");
                out.extend_from_slice(&buf[..k]);
            }
        }
        out
    }
}

impl Drop for Modem {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Carries each modem's output to the other's input, one 10 ms block at a time, as fast as they go.
fn relay(mut a_in: ChildStdin, mut a_out: ChildStdout, mut b_in: ChildStdin, mut b_out: ChildStdout, stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        let (mut to_a, mut to_b) = (vec![0u8; BLOCK_BYTES], vec![0u8; BLOCK_BYTES]);
        let (mut buf_a, mut buf_b) = (vec![0u8; BLOCK_BYTES], vec![0u8; BLOCK_BYTES]);
        while !stop.load(Ordering::Relaxed) {
            if a_in.write_all(&to_a).is_err() || b_in.write_all(&to_b).is_err() {
                return;
            }
            if a_out.read_exact(&mut buf_a).is_err() || b_out.read_exact(&mut buf_b).is_err() {
                return;
            }
            std::mem::swap(&mut to_b, &mut buf_a);
            std::mem::swap(&mut to_a, &mut buf_b);
        }
    });
}

#[test]
fn two_modems_connect_and_carry_data_over_their_sound_cards() {
    let (mut a, a_in, a_out) = start();
    let (mut b, b_in, b_out) = start();
    let stop = Arc::new(AtomicBool::new(false));
    relay(a_in, a_out, b_in, b_out, stop.clone());

    for (m, call, listen) in [(&mut a, "N0CALL", "OFF"), (&mut b, "N1CALL", "ON")] {
        m.send(&format!("MYCALL {call}"));
        m.send(&format!("LISTEN {listen}"));
        m.send("VERSION");
        m.wait_for("VERSION vara-native");
    }
    a.send("CONNECT N0CALL N1CALL");
    assert_eq!(a.wait_for("CONNECTED"), "CONNECTED N0CALL N1CALL 2300");
    assert_eq!(b.wait_for("CONNECTED"), "CONNECTED N0CALL N1CALL 2300");
    assert!(a.seen.contains(&"PTT ON".to_string()));

    let payload: Vec<u8> = (0..3000u32).map(|i| (i * 7 + 3) as u8).collect();
    a.data.write_all(&payload).unwrap();
    b.data.write_all(b"reply from N1CALL\r").unwrap();
    assert_eq!(b.read_data(payload.len()), payload);
    assert_eq!(a.read_data(18), b"reply from N1CALL\r");

    a.send("DISCONNECT");
    a.wait_for("DISCONNECTED");
    b.wait_for("DISCONNECTED");
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn audio_and_ptt_options_parse() {
    assert_eq!(AudioSpec::parse("-"), AudioSpec::Std);
    assert_eq!(AudioSpec::parse("alsa:plughw:1,0"), AudioSpec::Alsa("plughw:1,0".into()));
    assert_eq!(AudioSpec::parse("/tmp/x.raw"), AudioSpec::Path("/tmp/x.raw".into()));
    assert_eq!(PttSpec::parse("vox"), Some(PttSpec::None));
    assert_eq!(PttSpec::parse("rigctld:localhost:4532"), Some(PttSpec::Rigctld("localhost:4532".into())));
    assert_eq!(PttSpec::parse("rts:/dev/ttyUSB0"), Some(PttSpec::Rts("/dev/ttyUSB0".into())));
    assert_eq!(PttSpec::parse("dtr:/dev/ttyUSB1"), Some(PttSpec::Dtr("/dev/ttyUSB1".into())));
    assert_eq!(PttSpec::parse("gpio:17"), None);
}

// rigctld's PTT protocol: "T 1" / "T 0", answered "RPRT 0".
fn mock_rigctld() -> (String, thread::JoinHandle<Vec<String>>) {
    use std::net::TcpListener;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let server = thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let r = BufReader::new(s.try_clone().unwrap());
        let mut w = s;
        let mut got = Vec::new();
        for line in r.lines() {
            let line = line.unwrap();
            got.push(line.trim().to_string());
            w.write_all(b"RPRT 0\n").unwrap();
        }
        got
    });
    (addr, server)
}

#[test]
fn keys_rigctld() {
    let (addr, server) = mock_rigctld();
    let mut ptt = vara_native::audio::Ptt::open(&PttSpec::Rigctld(addr)).unwrap();
    ptt.set(true).unwrap();
    ptt.set(false).unwrap();
    drop(ptt);
    assert_eq!(server.join().unwrap(), ["T 0", "T 1", "T 0"]);
}

fn interrupt_transmission(break_playback: bool) {
    let (addr, server) = mock_rigctld();
    let (mut modem, mut input, mut output) = start_with_ptt(&format!("rigctld:{addr}"));
    modem.send("CONNECT N0CALL N1CALL");
    modem.wait_for("OK");
    // The first block schedules the call. The next block keys the transmitter.
    input.write_all(&[0; BLOCK_BYTES]).unwrap();
    output.read_exact(&mut [0; BLOCK_BYTES]).unwrap();
    if break_playback {
        drop(output);
        input.write_all(&[0; BLOCK_BYTES]).unwrap();
    } else {
        input.write_all(&[0; BLOCK_BYTES]).unwrap();
        modem.wait_for("PTT ON");
    }
    drop(input);
    assert_eq!(modem.child.wait().unwrap().success(), !break_playback);
    assert_eq!(server.join().unwrap(), ["T 0", "T 1", "T 0"]);
}

#[test]
fn unkeys_on_capture_eof() {
    interrupt_transmission(false);
}

#[test]
fn unkeys_on_playback_failure() {
    interrupt_transmission(true);
}

#[test]
fn audio_samples_round_trip_as_s16le() {
    use vara_native::audio::{AudioIn, AudioOut};
    let samples = [0.0, 0.5, -0.5, 0.999, -1.0, 2.0];
    let shared = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    AudioOut::new(Box::new(Sink(shared.clone()))).write_block(&samples).unwrap();
    let bytes = shared.lock().unwrap().clone();
    assert_eq!(bytes.len(), 12);
    assert_eq!(&bytes[2..4], &16384i16.to_le_bytes());
    let mut input = AudioIn::new(Box::new(std::io::Cursor::new(bytes)));
    let mut out = Vec::new();
    input.read_block(&mut out, 6).unwrap();
    for (got, want) in out.iter().zip(samples) {
        assert!((got - want.clamp(-1.0, 1.0)).abs() < 1e-3, "{got} vs {want}");
    }
}
