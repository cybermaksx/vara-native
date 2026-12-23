use std::net::{SocketAddr, TcpListener};
use std::process::ExitCode;
use vara_native::audio::{self, AudioSpec, Ptt, PttSpec};
use vara_native::link::{Link, LinkTimings};
use vara_native::server::{serve, serve_radio};
use vara_native::session::Timings;

const USAGE: &str = "usage: vara-native [options]
  --bind ADDR:PORT       command port (default 127.0.0.1:8300)
  --data-bind ADDR:PORT  data port (default: the command port's address, port + 1)
  --no-data              do not open a data port

  Radio (without these, only the command and data ports run, and calls go unanswered):
  --audio alsa:DEVICE    sound card for both directions, e.g. alsa:plughw:1,0
  --capture SPEC         input only:  alsa:DEVICE, a file, or - for standard input
  --playback SPEC        output only: alsa:DEVICE, a file, or - for standard output
                         audio is 48 kHz mono S16_LE
  --ptt SPEC             vox (default), rigctld:HOST:PORT, rts:/dev/ttyUSB0, dtr:/dev/ttyUSB0
  --tx-level DB          transmit RMS in dB below full scale (default 18)

The radio link is vara-native's own open protocol: two vara-native stations talk to each
other; it does not interoperate with the original VARA on the air.";

/// Why the program stops early.
enum Fail {
    /// Arguments not understood: print the usage.
    Usage,
    /// Already reported.
    Reported,
}

fn listen(what: &str, addr: &str) -> Result<TcpListener, Fail> {
    TcpListener::bind(addr).map_err(|e| {
        eprintln!("cannot listen on {addr} ({what}): {e}");
        Fail::Reported
    })
}

fn local(l: &TcpListener) -> String {
    l.local_addr().map_or_else(|e| format!("(address unknown: {e})"), |a| a.to_string())
}

fn run() -> Result<(), Fail> {
    let mut bind = String::from("127.0.0.1:8300");
    let mut data_bind: Option<String> = None;
    let mut no_data = false;
    let (mut capture, mut playback): (Option<AudioSpec>, Option<AudioSpec>) = (None, None);
    let mut ptt_spec = PttSpec::None;
    let mut tx_level_db = 18.0f64;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(Fail::Usage);
        match arg.as_str() {
            "--bind" => bind = value()?,
            "--data-bind" => data_bind = Some(value()?),
            "--no-data" => no_data = true,
            "--audio" => {
                let spec = AudioSpec::parse(&value()?);
                capture = Some(spec.clone());
                playback = Some(spec);
            }
            "--capture" => capture = Some(AudioSpec::parse(&value()?)),
            "--playback" => playback = Some(AudioSpec::parse(&value()?)),
            "--ptt" => ptt_spec = PttSpec::parse(&value()?).ok_or(Fail::Usage)?,
            "--tx-level" => tx_level_db = value()?.parse().map_err(|_| Fail::Usage)?,
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(Fail::Usage),
        }
    }

    let cmd = listen("command port", &bind)?;
    let data = if no_data {
        None
    } else {
        let addr = match data_bind {
            Some(a) => a,
            // Port 0 asks the system for any free port; the data port then gets its own.
            None => match cmd.local_addr() {
                Ok(a) if bind.ends_with(":0") => SocketAddr::new(a.ip(), 0).to_string(),
                Ok(a) => SocketAddr::new(a.ip(), a.port().wrapping_add(1)).to_string(),
                Err(_) => return Err(Fail::Reported),
            },
        };
        Some(listen("data port", &addr)?)
    };

    eprintln!("listening on {}", local(&cmd));
    if let Some(d) = &data {
        eprintln!("data port on {}", local(d));
    }

    let result = match (capture, playback) {
        (None, None) => serve(cmd, data, Timings::observed()),
        (Some(c), Some(p)) => {
            let audio = audio::open(&c, &p).map_err(|e| {
                eprintln!("cannot open audio: {e}");
                Fail::Reported
            })?;
            let ptt = Ptt::open(&ptt_spec).map_err(|e| {
                eprintln!("cannot open PTT {ptt_spec:?}: {e}");
                Fail::Reported
            })?;
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
            let mut link = Link::new(LinkTimings::default(), seed).map_err(|e| {
                eprintln!("cannot build the modem tables: {e:?}");
                Fail::Reported
            })?;
            link.set_tx_rms(10f64.powf(-tx_level_db / 20.0));
            eprintln!("radio: open link, PTT {ptt_spec:?}");
            serve_radio(cmd, data, link, audio, ptt)
        }
        _ => {
            eprintln!("--capture and --playback go together (or use --audio)");
            return Err(Fail::Usage);
        }
    };
    result.map_err(|e| {
        eprintln!("server stopped: {e}");
        Fail::Reported
    })
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail::Usage) => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
        Err(Fail::Reported) => ExitCode::FAILURE,
    }
}
