//! Command line of the `nulix` binary (`up`, `down`, `--session`), the
//! in-place UI switch request, and the startup of each window kind.

use super::*;

pub(super) const USAGE: &str = "\
Usage: nulix [--session NAME]
       nulix up
       nulix down

Opens a nulix window running a local shell.

Commands:
  up              Inside a nulix window: switch this window to the friendly
                  UI mode for newcomers and demos. Elsewhere: open a new
                  window in that mode (its pane shells see NULIX_UI=up).
                  F1 shows the shortcut help (Esc or F1 closes it); inside
                  full-screen apps F1 goes to the app.
  down            Inside a nulix window: switch this window back to the
                  classic look. Fails outside a nulix window.

Options:
  --session NAME  Attach the window to the persistent nulix-server session
                  NAME, starting the server when it is not running. NAME is
                  1-64 ASCII letters, digits, '-' or '_'. Closing the window
                  detaches and leaves the session running.
  -h, --help      Print this help.

Configuration is read at startup from $NULIX_CONFIG, else
$XDG_CONFIG_HOME/nulix/nulix.conf (default ~/.config/nulix/nulix.conf):
`key = value` lines for font, font_size, shell, scrollback, foreground,
background, cursor and color0..color15 (#rrggbb). NULIX_FONT,
NULIX_FONT_SIZE and NULIX_SHELL override the file.
";

/// What the command line asks the window to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WindowArgs {
    Standalone,
    Session(String),
    /// `nulix up`: switch the enclosing window to the friendly UI mode, or
    /// open a new standalone window in it.
    Up,
    /// `nulix down`: switch the enclosing window back to classic.
    Down,
    Help,
}

/// How the enclosing window (`NULIX_SOCKET`) answered a `ui` switch request.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SwitchReply {
    Switched,
    /// The window or server answered with an error (its message).
    Refused(String),
    /// No socket, or nothing answers on it (missing or stale socket).
    Unreachable,
}

/// What `nulix up` / `nulix down` do after asking the enclosing window.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SwitchAction {
    /// The enclosing window switched; exit 0 silently.
    Done,
    /// Not inside a reachable window: open a new up-mode window.
    OpenUpWindow,
    /// Print `nulix: MESSAGE` and exit 1.
    Fail(String),
}

pub(super) fn switch_action(target: UiMode, reply: SwitchReply) -> SwitchAction {
    match (target, reply) {
        (_, SwitchReply::Switched) => SwitchAction::Done,
        (_, SwitchReply::Refused(message)) => SwitchAction::Fail(message),
        (UiMode::Up, SwitchReply::Unreachable) => SwitchAction::OpenUpWindow,
        (UiMode::Classic, SwitchReply::Unreachable) => {
            SwitchAction::Fail("down only works inside a nulix window".into())
        }
    }
}

/// The enclosing window's control socket: `NULIX_SOCKET` when non-empty.
pub(super) fn enclosing_socket(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Upper bound of the `ui` request of `nulix up` / `nulix down`.
#[cfg(unix)]
pub(super) const UI_SWITCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Asks the window behind `socket` to switch to `mode` through the shared
/// control client. Transport failures count as not being inside a window.
pub(super) fn request_ui_switch(socket: Option<&std::path::Path>, mode: UiMode) -> SwitchReply {
    let Some(socket) = socket else {
        return SwitchReply::Unreachable;
    };
    #[cfg(unix)]
    {
        let request = ControlRequest {
            id: 1,
            command: ControlCommand::Ui {
                mode: Some(chrome::control_ui_mode(mode)),
            },
        };
        match control::send_request_with_timeout(socket, &request, UI_SWITCH_TIMEOUT) {
            Ok(response) => match response.outcome {
                ControlOutcome::Success(_) => SwitchReply::Switched,
                ControlOutcome::Failure(error) => SwitchReply::Refused(error.message),
            },
            Err(_) => SwitchReply::Unreachable,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, mode);
        SwitchReply::Unreachable
    }
}

/// The `NULIX_UI` value pane shells inherit; `None` removes an inherited one,
/// so a plain window opened from an up-mode pane does not stay in up mode.
pub(super) fn nulix_ui_env(args: &WindowArgs) -> Option<&'static str> {
    matches!(args, WindowArgs::Up).then_some("up")
}

pub(super) fn parse_window_args(
    args: impl IntoIterator<Item = OsString>,
) -> Result<WindowArgs, String> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(WindowArgs::Standalone);
    };
    // Only `up`, `down`, --session and --help are recognised; anything else is
    // ignored, as the standalone window always did.
    let Ok(first) = first.into_string() else {
        return Ok(WindowArgs::Standalone);
    };
    let session = match first.as_str() {
        "-h" | "--help" => return Ok(WindowArgs::Help),
        "up" | "down" => {
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument {extra:?}"));
            }
            return Ok(if first == "up" {
                WindowArgs::Up
            } else {
                WindowArgs::Down
            });
        }
        "--session" => args
            .next()
            .ok_or_else(|| "--session requires a session NAME".to_owned())?
            .into_string()
            .map_err(|name| format!("invalid session name {name:?}"))?,
        other => match other.strip_prefix("--session=") {
            Some(name) => name.to_owned(),
            None => return Ok(WindowArgs::Standalone),
        },
    };
    if let Some(extra) = args.next() {
        return Err(format!("unexpected argument {extra:?}"));
    }
    control::validate_session_name(&session)?;
    Ok(WindowArgs::Session(session))
}

/// `nulix up` / `nulix down`: switch the enclosing window in place, or (up
/// only) open a new up-mode window when not inside a reachable one.
pub(super) fn run_ui_switch(mode: UiMode) -> i32 {
    let socket = enclosing_socket(std::env::var_os("NULIX_SOCKET"));
    match switch_action(mode, request_ui_switch(socket.as_deref(), mode)) {
        SwitchAction::Done => 0,
        SwitchAction::OpenUpWindow => {
            nulix::config::init();
            run_terminal(None, UiMode::Up)
        }
        SwitchAction::Fail(message) => {
            eprintln!("nulix: {message}");
            1
        }
    }
}

/// `nulix --session NAME`: make sure the session server runs, then open the
/// window as its attached client.
pub(super) fn run_session_client(session: &str) -> i32 {
    if cfg!(not(unix)) {
        eprintln!("nulix: persistent sessions are unsupported on this platform");
        return 1;
    }
    match nulix::remote::ensure_server(session) {
        Ok(socket) => run_terminal(Some(socket), UiMode::Classic),
        Err(error) => {
            eprintln!("nulix: could not reach session {session}: {error}");
            1
        }
    }
}

pub(super) fn run_terminal(session_socket: Option<PathBuf>, ui_mode: UiMode) -> i32 {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("nulix: could not initialize the window event loop: {e}");
            return 1;
        }
    };
    let mut app = TerminalWindow::new(event_loop.create_proxy(), session_socket, ui_mode);
    if let Err(error) = event_loop.run_app(&mut app) {
        eprintln!("nulix: window event loop failed: {error}");
        return 1;
    }
    if app.failed {
        return 1;
    }
    0
}

pub(super) fn start_control_server(proxy: EventLoopProxy<UserEvent>) -> Option<ControlServer> {
    #[cfg(unix)]
    {
        if std::env::var_os("NULIX_CONTROL").as_deref() == Some(std::ffi::OsStr::new("0")) {
            return None;
        }
        let directory = match control::runtime_directory() {
            Ok(path) => path,
            Err(error) => {
                eprintln!("nulix: unable to resolve control runtime directory: {error}");
                return None;
            }
        };
        let listener_proxy = proxy;
        match ControlServer::start_at(&directory, std::process::id(), move |request| {
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let timeout = ControlResponse {
                id: Some(request.id),
                outcome: ControlOutcome::Failure(ControlError::for_request(
                    Some(request.id),
                    ControlErrorCode::Timeout,
                    "event loop did not answer within 30 seconds",
                )),
            };
            if listener_proxy
                .send_event(UserEvent::Control(request, sender))
                .is_err()
            {
                return ControlResponse {
                    id: timeout.id,
                    outcome: ControlOutcome::Failure(ControlError::for_request(
                        timeout.id,
                        ControlErrorCode::Unavailable,
                        "terminal event loop is unavailable",
                    )),
                };
            }
            receiver
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap_or(timeout)
        }) {
            Ok(server) => Some(server),
            Err(error) => {
                eprintln!("nulix: unable to start local control socket: {error}");
                None
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = proxy;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window_args(args: &[&str]) -> Result<super::WindowArgs, String> {
        super::parse_window_args(args.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn window_args_select_standalone_session_client_or_help() {
        use super::WindowArgs;
        assert_eq!(window_args(&[]), Ok(super::WindowArgs::Standalone));
        assert_eq!(window_args(&["--help"]), Ok(WindowArgs::Help));
        assert_eq!(window_args(&["-h"]), Ok(WindowArgs::Help));
        assert_eq!(
            window_args(&["--session", "work-1"]),
            Ok(WindowArgs::Session("work-1".into()))
        );
        assert_eq!(
            window_args(&["--session=dev_2"]),
            Ok(WindowArgs::Session("dev_2".into()))
        );
        assert!(super::USAGE.contains("--session NAME"));
    }

    #[test]
    fn window_args_select_up_mode_and_reject_extra_arguments() {
        use super::WindowArgs;
        assert_eq!(window_args(&["up"]), Ok(WindowArgs::Up));
        assert!(
            window_args(&["up", "--session", "demo"])
                .unwrap_err()
                .contains("unexpected argument")
        );
        // Only the exact word selects up mode; other words stay ignored.
        assert_eq!(window_args(&["upx"]), Ok(WindowArgs::Standalone));
        assert!(super::USAGE.contains("nulix up"));
    }

    #[test]
    fn window_args_select_down_and_reject_extra_arguments() {
        use super::WindowArgs;
        assert_eq!(window_args(&["down"]), Ok(WindowArgs::Down));
        assert!(
            window_args(&["down", "now"])
                .unwrap_err()
                .contains("unexpected argument")
        );
        assert_eq!(window_args(&["downx"]), Ok(WindowArgs::Standalone));
        assert!(super::USAGE.contains("nulix down"));
        assert!(super::USAGE.contains("Inside a nulix window"));
    }

    #[test]
    fn in_place_switch_decides_between_done_new_window_and_error() {
        use super::{SwitchAction, SwitchReply, UiMode, switch_action};
        for mode in [UiMode::Up, UiMode::Classic] {
            assert_eq!(
                switch_action(mode, SwitchReply::Switched),
                SwitchAction::Done
            );
            assert_eq!(
                switch_action(mode, SwitchReply::Refused("no".into())),
                SwitchAction::Fail("no".into())
            );
        }
        assert_eq!(
            switch_action(UiMode::Up, SwitchReply::Unreachable),
            SwitchAction::OpenUpWindow
        );
        assert_eq!(
            switch_action(UiMode::Classic, SwitchReply::Unreachable),
            SwitchAction::Fail("down only works inside a nulix window".into())
        );
    }

    #[test]
    fn only_a_non_empty_nulix_socket_names_the_enclosing_window() {
        use std::ffi::OsString;
        assert_eq!(super::enclosing_socket(None), None);
        assert_eq!(super::enclosing_socket(Some(OsString::new())), None);
        assert_eq!(
            super::enclosing_socket(Some(OsString::from("/run/nulix/nulix-1.sock"))),
            Some(std::path::PathBuf::from("/run/nulix/nulix-1.sock"))
        );
        // Without a socket there is nothing to ask.
        assert_eq!(
            super::request_ui_switch(None, UiMode::Up),
            super::SwitchReply::Unreachable
        );
    }

    #[test]
    fn only_up_mode_exports_nulix_ui_to_pane_shells() {
        use super::WindowArgs;
        assert_eq!(super::nulix_ui_env(&WindowArgs::Up), Some("up"));
        assert_eq!(super::nulix_ui_env(&WindowArgs::Standalone), None);
        assert_eq!(
            super::nulix_ui_env(&WindowArgs::Session("demo".into())),
            None
        );
    }

    #[test]
    fn window_args_reject_invalid_session_names_and_ignore_unknown_arguments() {
        let invalid = window_args(&["--session", "bad name"]).unwrap_err();
        assert!(invalid.contains("invalid session name"), "{invalid}");
        assert!(window_args(&["--session", ""]).is_err());
        assert!(window_args(&["--session", &"x".repeat(65)]).is_err());
        assert!(
            window_args(&["--session"])
                .unwrap_err()
                .contains("requires a session NAME")
        );
        // Arguments other than --session/--help were always ignored by the
        // standalone window; keep that behaviour.
        assert_eq!(window_args(&["--bogus"]), Ok(super::WindowArgs::Standalone));
        assert_eq!(
            window_args(&["file.txt", "-x"]),
            Ok(super::WindowArgs::Standalone)
        );
        assert!(
            window_args(&["--session", "a", "b"])
                .unwrap_err()
                .contains("unexpected argument")
        );
    }
}
