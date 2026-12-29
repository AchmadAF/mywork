//! Hosts reached by running a program: WSL through `wsl.exe`, others through
//! the system's `ssh` with the user's own keys and configuration.

use std::{
    ffi::OsString,
    fs::{self, File},
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Where the app puts its daemon on another host. Written without quotes, as
/// it goes through shells that treat them differently.
pub const REMOTE_RUANGD: &str = "$HOME/.local/share/ruang/bin/ruangd";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSpec {
    /// This device itself.
    Local,
    Wsl {
        distribution: String,
    },
    /// Anything `ssh` accepts, such as `me@home` or a name from its config.
    Ssh {
        target: String,
    },
}

impl HostSpec {
    /// A host by SSH, or why the target can't be one.
    pub fn ssh(target: &str) -> Result<Self> {
        let target = target.trim();
        if target.is_empty() || target.starts_with('-') || target.contains(char::is_whitespace) {
            bail!("\"{target}\" is not a host");
        }
        Ok(Self::Ssh { target: target.to_owned() })
    }

    pub fn label(&self) -> String {
        match self {
            Self::Local => "Windows".to_owned(),
            Self::Wsl { distribution } => format!("WSL: {distribution}"),
            Self::Ssh { target } => target.clone(),
        }
    }

    pub fn remote(&self) -> Option<Remote> {
        match self {
            Self::Local => None,
            Self::Wsl { distribution } => {
                Some(Remote::new("wsl.exe", ["-d", distribution, "-e", "sh", "-c"]))
            }
            Self::Ssh { target } => Some(Remote::new(
                "ssh",
                [
                    "-T",
                    // There is nobody to type a password here.
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=10",
                    // Notices within a minute that the network is gone.
                    "-o",
                    "ServerAliveInterval=15",
                    "-o",
                    "ServerAliveCountMax=3",
                    "--",
                    target,
                ],
            )),
        }
    }
}

/// How to run a shell script on another host.
#[derive(Debug, Clone)]
pub struct Remote {
    program: OsString,
    args: Vec<OsString>,
}

impl Remote {
    /// A program that takes the script after `args`.
    pub fn new<'a>(program: &str, args: impl IntoIterator<Item = &'a str>) -> Self {
        Self { program: program.into(), args: args.into_iter().map(Into::into).collect() }
    }

    /// Runs `script`, which must do without quotes.
    pub fn command(&self, script: &str) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).arg(script);
        no_window(&mut command);
        command
    }

    fn run(&self, script: &str, input: Stdio) -> Result<String> {
        let output = self.command(script).stdin(input).output().context("could not run it")?;
        if !output.status.success() {
            bail!("{}", explain(&output.stderr, &output.stdout));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Puts the daemon that came with the app on the host. One that runs there
    /// keeps running, as its file is replaced and not changed.
    pub fn install(&self, assets: &Path) -> Result<()> {
        let machine = self.run("uname -sm", Stdio::null())?;
        let name = match machine.trim() {
            "Linux x86_64" => "ruangd-linux-x86_64",
            "Linux aarch64" => "ruangd-linux-aarch64",
            other => bail!("{other} is not supported; it has to be Linux on x86_64 or aarch64"),
        };
        let daemon = assets.join(name);
        let file = File::open(&daemon)
            .with_context(|| format!("{} is missing from the app", daemon.display()))?;
        let folder = REMOTE_RUANGD.strip_suffix("/ruangd").unwrap_or_default();
        let script = format!(
            "mkdir -p {folder} && cat > {REMOTE_RUANGD}.new && chmod 755 {REMOTE_RUANGD}.new \
             && {REMOTE_RUANGD}.new --version && mv {REMOTE_RUANGD}.new {REMOTE_RUANGD}"
        );
        self.run(&script, file.into())?;
        Ok(())
    }
}

/// What a failed program said, or that it said nothing.
pub(crate) fn explain(stderr: &[u8], stdout: &[u8]) -> String {
    let said = if stderr.iter().any(|byte| !byte.is_ascii_whitespace()) { stderr } else { stdout };
    // `wsl.exe` writes its own errors as UTF-16.
    let text = if said.iter().skip(1).step_by(2).filter(|byte| **byte == 0).count() * 3 > said.len()
    {
        decode_utf16(said)
    } else {
        String::from_utf8_lossy(said).into_owned()
    };
    let text = text.trim();
    if text.is_empty() { "it ended without saying why".to_owned() } else { text.to_owned() }
}

fn decode_utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> =
        bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    String::from_utf16_lossy(&units)
}

/// The Linux distributions installed in WSL, the default one first.
pub fn wsl_distributions() -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let mut command = Command::new("wsl.exe");
    command.args(["--list", "--quiet"]).stdin(Stdio::null());
    no_window(&mut command);
    let Ok(output) = command.output() else { return Vec::new() };
    if !output.status.success() {
        return Vec::new();
    }
    parse_distributions(&output.stdout)
}

fn parse_distributions(output: &[u8]) -> Vec<String> {
    decode_utf16(output)
        .lines()
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{feff}'))
        // Docker's own distributions have no shell to work in.
        .filter(|name| !name.is_empty() && !name.starts_with("docker-desktop"))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Copies this device's daemon to where it runs from, a file of its own for
/// each build, as Windows does not let a running program's file be replaced.
pub(crate) fn install_local(assets: &Path) -> Result<std::path::PathBuf> {
    let name = if cfg!(windows) { "ruangd.exe" } else { "ruangd" };
    let source = assets.join(name);
    let mut command = Command::new(&source);
    command.arg("--version").stdin(Stdio::null());
    no_window(&mut command);
    let output = command.output().with_context(|| format!("{} is missing", source.display()))?;
    let version = String::from_utf8_lossy(&output.stdout);
    let version = version.trim().rsplit(' ').next().unwrap_or_default().to_owned();

    let folder = ruang_ipc::create_state_dir()?.join("bin");
    let target = folder.join(name.replace("ruangd", &format!("ruangd-{version}")));
    if !target.exists() {
        fs::create_dir_all(&folder)?;
        // Older builds, except one that still runs, which can't be removed.
        for entry in fs::read_dir(&folder)?.flatten() {
            let _ = fs::remove_file(entry.path());
        }
        let temporary = folder.join("new");
        fs::copy(&source, &temporary)?;
        fs::rename(&temporary, &target)?;
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn a_target_is_never_an_option() {
        assert!(HostSpec::ssh("-oProxyCommand=calc").is_err());
        assert!(HostSpec::ssh("a b").is_err());
        assert!(HostSpec::ssh("").is_err());
        assert_eq!(HostSpec::ssh(" me@home ").unwrap(), HostSpec::Ssh { target: "me@home".into() });
    }

    #[test]
    fn reads_what_wsl_prints() {
        let list = utf16("Ubuntu\r\ndocker-desktop\r\ndebian\r\n\r\n");
        assert_eq!(parse_distributions(&list), ["Ubuntu", "debian"]);
        assert_eq!(
            explain(&utf16("There is no distribution\r\n"), b""),
            "There is no distribution"
        );
        assert_eq!(
            explain(b"Permission denied (publickey).\n", b""),
            "Permission denied (publickey)."
        );
        assert_eq!(explain(b"", b""), "it ended without saying why");
    }
}
