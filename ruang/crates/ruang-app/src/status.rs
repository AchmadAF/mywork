//! How the state of sessions and hosts is shown everywhere.

use gpui_kit::{component::ActiveTheme as _, prelude::FluentBuilder as _, *};
use ruang_client::HostStatus;
use ruang_proto::{PermissionMode, SessionInfo, SessionStatus};

use crate::paths;

pub fn session_text(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "Siap",
        SessionStatus::Working => "Bekerja",
        SessionStatus::NeedsYou => "Butuh Anda",
        SessionStatus::Done => "Selesai",
        SessionStatus::Exited(_) => "Berhenti",
    }
}

pub fn session_color(status: SessionStatus, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        SessionStatus::Idle => theme.muted_foreground,
        SessionStatus::Working => theme.blue,
        SessionStatus::NeedsYou => theme.yellow,
        SessionStatus::Done => theme.green,
        SessionStatus::Exited(_) => theme.border,
    }
}

/// A dot in the colour of the status, with a ring while something is unseen.
pub fn session_dot(info: &SessionInfo, cx: &App) -> Div {
    let color = session_color(info.status, cx);
    dot(color).when(info.unseen, |this| this.border_2().border_color(cx.theme().foreground))
}

pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(8.)).rounded(px(4.)).bg(color)
}

pub fn host_text(status: &HostStatus) -> String {
    match status {
        HostStatus::Connecting => "Menyambung…".to_owned(),
        HostStatus::Installing => "Memasang ruangd…".to_owned(),
        HostStatus::Connected { outdated: false, .. } => "Terhubung".to_owned(),
        HostStatus::Connected { .. } => {
            "Terhubung; ruangd versi lama, diganti setelah sesinya selesai".to_owned()
        }
        HostStatus::Failed(error) => format!("Tidak terhubung: {error}"),
    }
}

pub fn host_color(status: &HostStatus, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        HostStatus::Connected { outdated: false, .. } => theme.green,
        HostStatus::Connected { .. } | HostStatus::Connecting | HostStatus::Installing => {
            theme.yellow
        }
        HostStatus::Failed(_) => theme.red,
    }
}

pub fn permission_text(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "Tanya dulu",
        PermissionMode::AcceptEdits => "Edit file tanpa tanya",
        PermissionMode::Bypass => "Tanpa tanya sama sekali",
    }
}

/// How long ago something was, in seconds, in words.
pub fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "baru saja".to_owned(),
        60..3600 => format!("{} menit lalu", seconds / 60),
        3600..86_400 => format!("{} jam lalu", seconds / 3600),
        86_400..2_592_000 => format!("{} hari lalu", seconds / 86_400),
        2_592_000..31_536_000 => format!("{} bulan lalu", seconds / 2_592_000),
        _ => format!("{} tahun lalu", seconds / 31_536_000),
    }
}

/// Shells put the user, the host and the whole path in the title, of which
/// only the folder tells one terminal from another.
pub fn terminal_title(title: &str) -> SharedString {
    let place = title.split_once(": ").filter(|(who, _)| who.contains('@'));
    match place {
        Some((_, path)) if path.starts_with(['/', '~']) => paths::name(path).to_owned().into(),
        _ => title.to_owned().into(),
    }
}

#[cfg(test)]
mod tests {
    // GPUI has a `test` of its own.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn says_how_long_ago() {
        assert_eq!(ago(59), "baru saja");
        assert_eq!(ago(3599), "59 menit lalu");
        assert_eq!(ago(2 * 86_400), "2 hari lalu");
        assert_eq!(ago(400 * 86_400), "1 tahun lalu");
    }

    #[test]
    fn shows_the_folder_of_a_shell() {
        assert_eq!(terminal_title("me@home: /srv/app"), "app");
        assert_eq!(terminal_title("me@home: ~"), "~");
        assert_eq!(terminal_title("vim: notes"), "vim: notes");
        assert_eq!(terminal_title("PowerShell"), "PowerShell");
    }
}
