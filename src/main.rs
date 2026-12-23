use std::net::{SocketAddr, TcpListener};
use std::process::ExitCode;
use vara_native::server::serve;
use vara_native::session::Timings;

const USAGE: &str = "usage: vara-native [--bind ADDR:PORT] [--data-bind ADDR:PORT | --no-data]
  --bind       command port (default 127.0.0.1:8300)
  --data-bind  data port (default: the command port's address, port + 1)
  --no-data    do not open a data port";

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
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => bind = args.next().ok_or(Fail::Usage)?,
            "--data-bind" => data_bind = Some(args.next().ok_or(Fail::Usage)?),
            "--no-data" => no_data = true,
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
                Ok(a) if a.port() != 0 && bind.ends_with(":0") => SocketAddr::new(a.ip(), 0).to_string(),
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
    serve(cmd, data, Timings::observed()).map_err(|e| {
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
