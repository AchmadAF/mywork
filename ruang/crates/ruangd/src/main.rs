use std::{env, io, process::ExitCode, thread, time::Duration};

use ruang_proto::{Request, Response};

const USAGE: &str = "\
Holds the sessions of a host for the Ruang app.

Usage: ruangd <command>

  serve            Run the daemon
  bridge           Connect standard input and output to the daemon, starting it
  status           List the sessions
  stop             Stop the daemon and everything it runs
  keepalive        Wait until no session runs any more
  install-service  Start with the system, through systemd
  hook             Report an agent's state; agents run this themselves
  --version        Print the version
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("serve") => ruangd::server::serve(),
        Some("bridge") => bridge(),
        Some("status") => status(),
        Some("stop") => ruang_ipc::request(Request::Shutdown).map(|_| ()).map_err(Into::into),
        Some("keepalive") => keepalive(),
        Some("install-service") => ruangd::service::install(),
        // An agent must never be held up or stopped by a failing report.
        Some("hook") => {
            let _ = ruangd::hook::run(&args[1..]);
            Ok(())
        }
        Some("--version") => {
            println!("ruangd {}", ruangd::VERSION);
            Ok(())
        }
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ruangd: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn bridge() -> anyhow::Result<()> {
    let stream = std::sync::Arc::new(ruang_ipc::connect_or_start(&env::current_exe()?)?);
    let input = stream.clone();
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut &*input);
        // The app is gone; the daemon notices when this process closes.
        std::process::exit(0);
    });
    copy_unbuffered(&mut &*stream, &mut io::stdout().lock())?;
    Ok(())
}

/// Like `io::copy`, but passes every piece on at once.
fn copy_unbuffered(from: &mut impl io::Read, to: &mut impl io::Write) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer)? {
            0 => return Ok(()),
            read => {
                to.write_all(&buffer[..read])?;
                to.flush()?;
            }
        }
    }
}

fn status() -> anyhow::Result<()> {
    if let Response::Sessions(sessions) = ruang_ipc::request(Request::ListSessions)? {
        for session in sessions {
            println!("{}\t{:?}\t{}\t{}", session.id, session.status, session.title, session.cwd);
        }
    }
    Ok(())
}

/// WSL stops its machine when nothing started from Windows is left in it, so
/// the app leaves this running there.
fn keepalive() -> anyhow::Result<()> {
    let lock = std::fs::File::create(ruang_ipc::create_state_dir()?.join("keepalive.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    loop {
        thread::sleep(Duration::from_secs(30));
        match ruang_ipc::request(Request::ListSessions) {
            Ok(Response::Sessions(sessions))
                if sessions.iter().any(|session| session.status.is_running()) => {}
            _ => return Ok(()),
        }
    }
}
