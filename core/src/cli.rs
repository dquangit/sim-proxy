//! The `sim-proxy` command.
use crate::{
    ca::Ca,
    devices::ios::restore_system_proxy,
    server::{self, ServerOptions},
};

const HELP: &str = "sim-proxy — inspect and edit HTTP(S) traffic from iOS simulators, Android emulators and phones

Usage:
  sim-proxy start [--port 8080] [--ui-port 8899] [--no-open]
  sim-proxy restore      Put the Mac proxy settings back (if sim-proxy crashed while they were on)
  sim-proxy ca           Print the path of the CA certificate
";

struct Args {
    command: String,
    port: u16,
    ui_port: u16,
    open: bool,
    help: bool,
}

fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut out = Args { command: "start".into(), port: 8080, ui_port: 8899, open: true, help: false };
    let mut command = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if a.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = |name: &str| inline.clone().or_else(|| it.next()).ok_or(format!("{name} needs a value"));
        match flag.as_str() {
            "--port" => out.port = value("--port")?.parse().map_err(|_| "--port must be a number")?,
            "--ui-port" => out.ui_port = value("--ui-port")?.parse().map_err(|_| "--ui-port must be a number")?,
            "--no-open" => out.open = false,
            "--help" | "-h" => out.help = true,
            s if s.starts_with('-') => return Err(format!("Unknown option {s}")),
            _ if command.is_none() => command = Some(a),
            _ => return Err(format!("Unexpected argument {a}")),
        }
    }
    if let Some(c) = command {
        out.command = c;
    }
    Ok(out)
}

/// Run the command; returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n\n{HELP}");
            return 1;
        }
    };
    if args.help {
        print!("{HELP}");
        return 0;
    }
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match args.command.as_str() {
        "start" => rt.block_on(start(args.port, args.ui_port, args.open)),
        "restore" => rt.block_on(async {
            match restore_system_proxy().await {
                Ok(c) if c.is_empty() => println!("Nothing to restore."),
                Ok(c) => println!("{}", c.join("\n")),
                Err(e) => {
                    eprintln!("{e}");
                    return 1;
                }
            }
            0
        }),
        "ca" => match Ca::load_or_create() {
            Ok(ca) => {
                println!("{}", ca.cert_path.display());
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        _ => {
            eprint!("{HELP}");
            1
        }
    }
}

async fn start(port: u16, ui_port: u16, open: bool) -> i32 {
    let server = match server::start(ServerOptions { port, ui_port, ui_port_fallback: false }).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!("sim-proxy\n  proxy   127.0.0.1:{}\n  ui      {}\n  ca      {}", server.proxy.port(), server.url, server.proxy.ca.cert_path.display());
    if open {
        let _ = std::process::Command::new("open").arg(&server.url).spawn();
    }
    wait_for_signal().await;
    println!("\nStopping…");
    match restore_system_proxy().await {
        Ok(c) if !c.is_empty() => println!("Restored the Mac proxy settings."),
        Ok(_) => {}
        Err(e) => eprintln!("Could not restore the Mac proxy settings; run `sim-proxy restore`. {e}"),
    }
    server.stop();
    0
}

async fn wait_for_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut hup = signal(SignalKind::hangup()).expect("SIGHUP handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        _ = hup.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arguments() {
        let a = parse(vec!["start".into(), "--port".into(), "18080".into(), "--ui-port=18899".into(), "--no-open".into()]).unwrap();
        assert_eq!((a.command.as_str(), a.port, a.ui_port, a.open), ("start", 18080, 18899, false));
        assert_eq!(parse(vec![]).unwrap().command, "start");
        assert!(parse(vec!["--port".into(), "x".into()]).is_err());
        assert!(parse(vec!["--bogus".into()]).is_err());
    }
}
