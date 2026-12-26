//! Sound card and transmitter keying on Linux, without external crates.
//!
//! Audio is 48 kHz, mono, signed 16-bit little-endian. It comes and goes as raw byte streams:
//! standard input and output, files, or ALSA through the `arecord` and `aplay` tools of
//! alsa-utils, which every Linux distribution packages. The modem is paced by its input: every
//! block of samples read produces one block written, so no clock of its own is needed.
//!
//! PTT can be left to VOX, sent to hamlib's `rigctld` over TCP, or set on a serial port's RTS or
//! DTR line.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 48_000;

/// Reads samples from a byte stream of s16le.
pub struct AudioIn {
    inner: Box<dyn Read + Send>,
    bytes: Vec<u8>,
}

impl AudioIn {
    pub fn new(inner: Box<dyn Read + Send>) -> AudioIn {
        AudioIn { inner, bytes: Vec::new() }
    }

    /// Fills `out` completely, or returns fewer samples only at the end of the stream.
    pub fn read_block(&mut self, out: &mut Vec<f64>, samples: usize) -> io::Result<()> {
        out.clear();
        self.bytes.resize(samples * 2, 0);
        let mut got = 0;
        while got < self.bytes.len() {
            match self.inner.read(&mut self.bytes[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        out.extend(self.bytes[..got - got % 2].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0));
        Ok(())
    }
}

/// Writes samples as s16le, clipped to full scale.
pub struct AudioOut {
    inner: Box<dyn Write + Send>,
}

impl AudioOut {
    pub fn new(inner: Box<dyn Write + Send>) -> AudioOut {
        AudioOut { inner }
    }

    pub fn write_block(&mut self, samples: &[f64]) -> io::Result<()> {
        let bytes: Vec<u8> = samples.iter().flat_map(|&v| ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect();
        self.inner.write_all(&bytes)?;
        self.inner.flush()
    }
}

/// Where audio comes from or goes to, as given on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSpec {
    /// `-`: standard input (capture) or standard output (playback).
    Std,
    /// `alsa:DEVICE`, such as `alsa:hw:1,0` or `alsa:plughw:CARD=CODEC`.
    Alsa(String),
    /// Any other value: a file or a named pipe.
    Path(String),
}

impl AudioSpec {
    pub fn parse(s: &str) -> AudioSpec {
        match s {
            "-" => AudioSpec::Std,
            s => match s.strip_prefix("alsa:") {
                Some(dev) => AudioSpec::Alsa(dev.to_string()),
                None => AudioSpec::Path(s.to_string()),
            },
        }
    }
}

/// Playback buffer asked of aplay: small, so PTT and sound stay close together.
pub const APLAY_BUFFER: Duration = Duration::from_millis(100);

fn alsa_args(device: &str) -> Vec<String> {
    ["-D", device, "-q", "-t", "raw", "-f", "S16_LE", "-c", "1", "-r", "48000"].iter().map(|s| s.to_string()).collect()
}

/// Opened audio: the streams, and any helper processes to stop at the end.
pub struct Audio {
    pub input: AudioIn,
    pub output: AudioOut,
    pub children: Vec<Child>,
    /// How long sound written now still takes to reach the radio: PTT is released this much
    /// after a burst's last sample is written.
    pub latency: Duration,
}

pub fn open(capture: &AudioSpec, playback: &AudioSpec) -> io::Result<Audio> {
    let mut children = Vec::new();
    let input: Box<dyn Read + Send> = match capture {
        AudioSpec::Std => Box::new(io::stdin()),
        AudioSpec::Path(p) => Box::new(File::open(p)?),
        AudioSpec::Alsa(dev) => {
            let mut child = Command::new("arecord").args(alsa_args(dev)).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().map_err(|e| {
                io::Error::new(e.kind(), format!("cannot start arecord (package alsa-utils): {e}"))
            })?;
            let out = child.stdout.take().ok_or_else(|| io::Error::other("arecord has no output"))?;
            children.push(child);
            Box::new(out)
        }
    };
    let output: Box<dyn Write + Send> = match playback {
        AudioSpec::Std => Box::new(io::stdout()),
        AudioSpec::Path(p) => Box::new(OpenOptions::new().create(true).write(true).truncate(true).open(p)?),
        AudioSpec::Alsa(dev) => {
            let mut args = alsa_args(dev);
            args.push(format!("--buffer-time={}", APLAY_BUFFER.as_micros()));
            let mut child = Command::new("aplay").args(args).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(|e| {
                io::Error::new(e.kind(), format!("cannot start aplay (package alsa-utils): {e}"))
            })?;
            let inp = child.stdin.take().ok_or_else(|| io::Error::other("aplay has no input"))?;
            children.push(child);
            Box::new(inp)
        }
    };
    let latency = if matches!(playback, AudioSpec::Alsa(_)) { APLAY_BUFFER } else { Duration::ZERO };
    Ok(Audio { input: AudioIn::new(input), output: AudioOut::new(output), children, latency })
}

/// How the transmitter is keyed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttSpec {
    /// VOX, or the application keys the radio itself from PTT ON/PTT OFF.
    None,
    /// `rigctld:HOST:PORT`: hamlib's network daemon (`rigctld -m <model> -r /dev/ttyUSB0`).
    Rigctld(String),
    /// `rts:/dev/ttyUSB0` or `dtr:/dev/ttyUSB0`: a serial line, as on most interfaces.
    Rts(String),
    Dtr(String),
}

impl PttSpec {
    pub fn parse(s: &str) -> Option<PttSpec> {
        if s == "none" || s == "vox" {
            return Some(PttSpec::None);
        }
        let (kind, rest) = s.split_once(':')?;
        match kind {
            "rigctld" => Some(PttSpec::Rigctld(rest.to_string())),
            "rts" => Some(PttSpec::Rts(rest.to_string())),
            "dtr" => Some(PttSpec::Dtr(rest.to_string())),
            _ => None,
        }
    }
}

// Linux serial modem-control ioctls and line bits (asm-generic/ioctls.h, termios.h).
const TIOCMBIS: u64 = 0x5416;
const TIOCMBIC: u64 = 0x5417;
const TIOCM_DTR: i32 = 0x002;
const TIOCM_RTS: i32 = 0x004;

unsafe extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}

pub enum Ptt {
    None,
    Rigctld { stream: TcpStream, reader: BufReader<TcpStream> },
    Serial { file: File, line: i32 },
}

impl Ptt {
    pub fn open(spec: &PttSpec) -> io::Result<Ptt> {
        let ptt = match spec {
            PttSpec::None => Ptt::None,
            PttSpec::Rigctld(addr) => {
                let stream = TcpStream::connect(addr)?;
                stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                let reader = BufReader::new(stream.try_clone()?);
                Ptt::Rigctld { stream, reader }
            }
            PttSpec::Rts(dev) => Ptt::Serial { file: OpenOptions::new().read(true).write(true).open(dev)?, line: TIOCM_RTS },
            PttSpec::Dtr(dev) => Ptt::Serial { file: OpenOptions::new().read(true).write(true).open(dev)?, line: TIOCM_DTR },
        };
        let mut ptt = ptt;
        ptt.set(false)?;
        Ok(ptt)
    }

    pub fn set(&mut self, on: bool) -> io::Result<()> {
        match self {
            Ptt::None => Ok(()),
            Ptt::Rigctld { stream, reader } => {
                stream.write_all(if on { b"T 1\n" } else { b"T 0\n" })?;
                let mut line = String::new();
                reader.read_line(&mut line)?;
                if line.trim() == "RPRT 0" { Ok(()) } else { Err(io::Error::other(format!("rigctld answered {:?}", line.trim()))) }
            }
            Ptt::Serial { file, line } => {
                let bits: i32 = *line;
                // SAFETY: a valid open descriptor and a pointer to an int, as TIOCMBIS/TIOCMBIC take.
                let r = unsafe { ioctl(file.as_raw_fd(), if on { TIOCMBIS } else { TIOCMBIC }, &bits as *const i32) };
                if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
            }
        }
    }
}
