//! Starts the daemon with the system.

use std::{env, fs, process::Command};

use anyhow::{Context, Result, bail};

pub fn install() -> Result<()> {
    let Some(unit) = ruang_ipc::service_file() else {
        bail!("only Linux with systemd is supported");
    };
    let program = env::current_exe()?;
    fs::create_dir_all(unit.parent().context("the unit has no folder")?)?;
    fs::write(&unit, unit_text(&program.display().to_string()))?;

    // Without lingering the service stops when the user logs out. It comes
    // first, as it also starts the user's systemd where none runs yet.
    if run(Command::new("loginctl").arg("enable-linger")).is_err() {
        eprintln!("ruangd: could not enable lingering; run: sudo loginctl enable-linger $USER");
    }
    run(&mut ruang_ipc::systemctl(&["daemon-reload"]))?;
    run(&mut ruang_ipc::systemctl(&["enable", "ruangd.service"]))?;
    // A daemon already running has sessions; the service takes over after it.
    if ruang_ipc::connect().is_err() {
        run(&mut ruang_ipc::systemctl(&["start", "ruangd.service"]))?;
    }
    Ok(())
}

fn unit_text(program: &str) -> String {
    let program = program.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    format!(
        "[Unit]\nDescription=Ruang sessions\n\n\
         [Service]\nExecStart=\"{program}\" serve\nRestart=on-failure\n\n\
         [Install]\nWantedBy=default.target\n"
    )
}

fn run(command: &mut Command) -> Result<()> {
    let name = format!("{command:?}").replace('"', "");
    let status = command.status().with_context(|| name.clone())?;
    if !status.success() {
        bail!("{name} failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_the_program() {
        let unit = super::unit_text("/home/a b/50%/ruangd");
        assert!(unit.contains("ExecStart=\"/home/a b/50%%/ruangd\" serve\n"));
    }
}
