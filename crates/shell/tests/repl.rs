use std::process::Command;

use rexpect::process::WaitStatus;
use rexpect::session::{PtySession, ReadUntil, spawn_command};
use std::sync::{Mutex, MutexGuard};
use tempfile::TempDir;

#[test]
fn pty_timeout_override_is_respected() {
    let _pty_test_guard = serialize_pty_test();
    assert_eq!(
        pty_timeout_from_override(Some("17")),
        std::time::Duration::from_secs(17)
    );
    for value in [Some("invalid"), Some("0"), None] {
        assert_eq!(
            pty_timeout_from_override(value),
            std::time::Duration::from_secs(DEFAULT_PTY_TIMEOUT_SECS)
        );
    }
}

const DEFAULT_PTY_TIMEOUT_SECS: u64 = 20;
static PTY_TEST_LOCK: Mutex<()> = Mutex::new(());

fn pty_timeout_from_override(value: Option<&str>) -> std::time::Duration {
    value
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&seconds| seconds > 0)
        .map(std::time::Duration::from_secs)
        .unwrap_or_else(|| std::time::Duration::from_secs(DEFAULT_PTY_TIMEOUT_SECS))
}

fn pty_test_timeout() -> std::time::Duration {
    pty_timeout_from_override(std::env::var("SHELLUX_TEST_TIMEOUT_SECS").ok().as_deref())
}

fn pty_deadline() -> std::time::Instant {
    std::time::Instant::now() + pty_test_timeout()
}

fn serialize_pty_test() -> MutexGuard<'static, ()> {
    PTY_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn spawn_pty(command: Command) -> PtySession {
    let timeout = pty_test_timeout();
    let millis = timeout.as_millis().min(u64::MAX as u128) as u64;
    let mut session = spawn_command(command, Some(millis)).unwrap();
    session.process_mut().set_kill_timeout(Some(millis));
    session
}

struct ProcessGroupCleanup(Option<libc::pid_t>);

impl ProcessGroupCleanup {
    fn new(pgid: libc::pid_t) -> Self {
        Self(Some(pgid))
    }

    fn terminate(&self) {
        if let Some(pgid) = self.0 {
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
        }
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

fn background_pgid(launch: &[u8]) -> libc::pid_t {
    let plain = String::from_utf8(strip_ansi_escapes::strip(launch)).unwrap();
    plain
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .find_map(|pair| {
            (pair[0] == "[1]")
                .then(|| pair[1].parse::<libc::pid_t>().ok())
                .flatten()
        })
        .expect("background launch should report job number and process group")
}

impl Drop for ProcessGroupCleanup {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn wait_for_process_group(pids: &[i32], pgid: i32) {
    let deadline = pty_deadline();
    loop {
        let joined = pids
            .iter()
            .all(|&pid| unsafe { libc::getpgid(pid) } == pgid);
        if joined {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pipeline members {pids:?} did not join process group {pgid}"
        );
        std::thread::yield_now();
    }
}

fn wait_for_job_state(session: &mut PtySession, expected: &str) -> String {
    let deadline = pty_deadline();
    loop {
        submit(session, "jobs");
        let output = session.exp_string("$ ").unwrap();
        let listing = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
        if listing.contains(expected) {
            return listing;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "job never reached {expected:?}; last listing: {listing:?}"
        );
        std::thread::yield_now();
    }
}

fn session() -> (PtySession, TempDir) {
    session_with(&[], None)
}

fn session_with(args: &[&str], prompt: Option<&str>) -> (PtySession, TempDir) {
    session_with_term(args, prompt, "dumb")
}

fn session_with_term(args: &[&str], prompt: Option<&str>, term: &str) -> (PtySession, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        // Keep the historical literal prompt; default-prompt tests unset PS1.
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", term)
        .env("SHELLUX_SHELL_INTEGRATION", "0")
        .env("SHELLUX_KITTY_KEYBOARD", "0")
        .env("SHELLUX_HIGHLIGHT", "0")
        .env("HOME", dir.path())
        .current_dir(dir.path());
    command.args(args);
    if let Some(prompt) = prompt {
        command.env("PS1", prompt);
    }
    // rexpect disables terminal echo, so output assertions cannot match typed input.
    let session = spawn_pty(command);
    (session, dir)
}

fn session_with_shell_integration(value: Option<&str>) -> (PtySession, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        // Keep the historical literal prompt; default-prompt tests unset PS1.
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("HOME", dir.path())
        .env("SHELLUX_HIGHLIGHT", "0")
        .current_dir(dir.path());
    if let Some(value) = value {
        command.env("SHELLUX_SHELL_INTEGRATION", value);
    }
    (spawn_pty(command), dir)
}

const OSC133_A: &str = "\x1b]133;A\x1b\\";
const OSC133_B: &str = "\x1b]133;B\x1b\\";
const OSC133_C: &str = "\x1b]133;C\x1b\\";
const OSC133_D0: &str = "\x1b]133;D;0\x1b\\";
const OSC133_D1: &str = "\x1b]133;D;1\x1b\\";

fn expect_sequence(session: &mut PtySession, sequence: &str) -> String {
    let (_, matched) = session
        .exp_any(vec![ReadUntil::String(sequence.to_owned())])
        .unwrap();
    assert_eq!(matched, sequence);
    matched
}

fn capture_primary_prompt(session: &mut PtySession) -> String {
    let (before_prompt, matched) = session
        .exp_any(vec![ReadUntil::String(OSC133_A.to_owned())])
        .unwrap();
    assert_eq!(matched, OSC133_A);
    let visible_prompt = session.exp_string("$ ").unwrap();
    let matched_input = expect_sequence(session, OSC133_B);
    format!("{before_prompt}{matched}{visible_prompt}{matched_input}")
}

fn assert_sequences_in_order(output: &str, sequences: &[&str]) {
    let mut offset = 0;
    for sequence in sequences {
        let next = output[offset..]
            .find(sequence)
            .unwrap_or_else(|| panic!("missing {sequence:?} after byte {offset}: {output:?}"));
        offset += next + sequence.len();
    }
}

// Consume the editor's echoed submission before checking real command output.
fn submit(session: &mut PtySession, line: &str) {
    session.send_line(line).unwrap();
    session.exp_string("\r\n").unwrap();
}

fn assert_no_output(output: &str) {
    assert!(strip_ansi_escapes::strip(output).is_empty(), "{output:?}");
}

fn encoded_local_hostname() -> String {
    let mut hostname = [0u8; 256];
    assert_eq!(
        unsafe { libc::gethostname(hostname.as_mut_ptr().cast(), hostname.len()) },
        0
    );
    let hostname = &hostname[..hostname.iter().position(|&byte| byte == 0).unwrap_or(256)];
    let mut encoded = String::new();
    for &byte in hostname {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn exited(session: &mut PtySession, code: i32) {
    session.exp_eof().unwrap();
    assert!(
        matches!(session.process().wait().unwrap(), WaitStatus::Exited(_, actual) if actual == code)
    );
}

fn kitty_test_session(enabled: bool) -> (PtySession, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        // Keep the historical literal prompt; default-prompt tests unset PS1.
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("HOME", dir.path())
        .env("SHELLUX_HIGHLIGHT", "0")
        .env("SHELLUX_KITTY_KEYBOARD", if enabled { "1" } else { "0" })
        .current_dir(dir.path());
    let mut session = spawn_command(command, Some(5_000)).unwrap();
    session.process_mut().set_kill_timeout(Some(5_000));
    (session, dir)
}

fn answer_kitty_probe(session: &mut PtySession) -> String {
    let query = session.exp_string("\x1b[?u").unwrap();
    send_raw(session, "\x1b[?1u\x1b[?1;2c");
    query
}

fn send_raw(session: &mut PtySession, bytes: &str) {
    session.send(bytes).unwrap();
    session.flush().unwrap();
}

fn expect_kitty_output(session: &mut PtySession, expected: &str) -> String {
    loop {
        let (before, matched) = session
            .exp_any(vec![
                ReadUntil::String(expected.to_owned()),
                ReadUntil::String("\x1b[6n".to_owned()),
            ])
            .unwrap();
        if matched == "\x1b[6n" {
            send_raw(session, "\x1b[1;1R");
        } else {
            return format!("{before}{matched}");
        }
    }
}

#[test]
fn echo_then_prompt() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo hi");
    assert_no_output(&session.exp_string("hi\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn failed_exec_keeps_status_127_and_the_session() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(
        &mut session,
        "exec shellux-no-such-command; echo not-reached",
    );
    session
        .exp_string("exec: shellux-no-such-command: ")
        .unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo status=$?");
    let output = session.exp_string("status=127\r\n").unwrap();
    assert!(!output.contains("not-reached"), "{output:?}");
    session.exp_string("$ ").unwrap();
    // Other special-builtin errors keep reporting 2.
    submit(&mut session, ". ./shellux-no-such-file");
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo status=$?");
    session.exp_string("status=2\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn variables_persist_across_lines() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "x=5");
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo $x");
    assert_no_output(&session.exp_string("5\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn exit_with_explicit_status() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit 3");
    exited(&mut session, 3);
}

#[test]
fn control_d_exits_successfully() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    session.send_control('d').unwrap();
    exited(&mut session, 0);
}

#[test]
fn cwd_and_functions_persist_across_lines() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    session.exp_string("$ ").unwrap();
    session
        .send_line("cd sub; f() { echo persistent; }")
        .unwrap();
    session.exp_string("$ ").unwrap();
    session.send_line("pwd; f").unwrap();
    session
        .exp_string(&format!("{}/sub\r\npersistent\r\n", dir.path().display()))
        .unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn previous_status_and_implicit_exit() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "false");
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo $?");
    assert_no_output(&session.exp_string("1\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "false");
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 1);
}

#[test]
fn eof_preserves_status_and_defers_exit_trap() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "trap 'echo goodbye' EXIT");
    let before_prompt = session.exp_string("$ ").unwrap();
    assert_no_output(&before_prompt);
    submit(&mut session, "false");
    session.exp_string("$ ").unwrap();
    session.send_control('d').unwrap();
    session.exp_string("goodbye\r\n").unwrap();
    exited(&mut session, 1);
}

#[test]
fn syntax_error_updates_status_and_keeps_prompt() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "fi");
    session.exp_string("epsh: ").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo $?");
    assert_no_output(&session.exp_string("2\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn prompt_can_change_and_nested_exit_is_honored() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "PS1='custom> '");
    session.exp_string("custom> ").unwrap();
    session
        .send_line("f() { exit 7; }; f; echo unreachable")
        .unwrap();
    let output = session.exp_eof().unwrap();
    assert!(!output.contains("\r\nunreachable\r\n"));
    assert!(matches!(
        session.process().wait().unwrap(),
        WaitStatus::Exited(_, 7)
    ));
}

#[test]
fn inherited_ps1_is_used() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with(&[], Some("inherited> "));
    session.exp_string("inherited> ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn command_string_on_tty_does_not_enter_repl() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with(&["-c", "echo hi; exit 3"], None);
    assert_no_output(&session.exp_string("hi\r\n").unwrap());
    exited(&mut session, 3);
}

#[test]
fn explicit_exit_defers_exit_trap_and_preserves_requested_status() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    session
        .send_line("trap 'echo goodbye; false' EXIT")
        .unwrap();
    let output = session.exp_string("$ ").unwrap();
    assert_no_output(&output);
    submit(&mut session, "exit 3");
    session.exp_string("goodbye\r\n").unwrap();
    exited(&mut session, 3);
}

#[test]
fn explicit_exit_after_caught_special_builtin_failure_terminates_repl() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "{ command break foo; exit 5; }");
    exited(&mut session, 5);
}

fn recover_after_error(script: &str, diagnostic: &str) {
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, script);
    session.exp_string(diagnostic).unwrap();
    let rest = session.exp_string("$ ").unwrap();
    assert!(!rest.contains("\r\nunreachable\r\n"));
    submit(&mut session, "echo $?");
    assert_no_output(&session.exp_string("2\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo after");
    assert_no_output(&session.exp_string("after\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn expansion_error_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    recover_after_error("echo ${nope?missing}; echo unreachable", "missing");
}

#[test]
fn special_builtin_redirection_error_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    // The session has a private cwd; this parent directory cannot exist.
    recover_after_error(": > absent/dir/x; echo unreachable", "epsh: ");
}

#[test]
fn invalid_break_operand_outside_loop_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    recover_after_error("break foo; echo unreachable", "break: ");
}

#[test]
fn invalid_break_operand_inside_loop_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    recover_after_error("while :; do break foo; echo unreachable; done", "break: ");
}

#[test]
fn invalid_continue_operand_inside_loop_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    recover_after_error(
        "while :; do continue foo; echo unreachable; done",
        "continue: ",
    );
}

#[test]
fn dot_missing_file_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    recover_after_error(". ./missing-script; echo unreachable", ".: ");
}

#[test]
fn dot_missing_argument_returns_to_prompt() {
    let _pty_test_guard = serialize_pty_test();
    recover_after_error(".; echo unreachable", ".: ");
}

#[test]
fn errexit_still_ends_session_on_false() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "set -e");
    session.exp_string("$ ").unwrap();
    session.send_line("false; echo unreachable").unwrap();
    let output = session.exp_eof().unwrap();
    assert!(!output.contains("\r\nunreachable\r\n"));
    assert!(matches!(
        session.process().wait().unwrap(),
        WaitStatus::Exited(_, 1)
    ));
}

fn history_session(dir: &TempDir, explicit: bool) -> PtySession {
    let path = explicit.then(|| dir.path().join("private-history"));
    history_session_with_file(dir, path.as_deref())
}

fn history_session_with_file(dir: &TempDir, path: Option<&std::path::Path>) -> PtySession {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        // Keep the historical literal prompt; default-prompt tests unset PS1.
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("SHELLUX_HIGHLIGHT", "0")
        .env("HOME", dir.path())
        .current_dir(dir.path());
    if let Some(path) = path {
        command.env("SHELLUX_HISTFILE", path);
    }
    let mut session = spawn_pty(command);
    session.process_mut().set_kill_timeout(Some(1000));
    session
}

#[test]
fn history_survives_sessions_and_ctrl_r_searches_it() {
    let _pty_test_guard = serialize_pty_test();
    for explicit in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut first = history_session(&dir, explicit);
        first.exp_string("$ ").unwrap();
        let recalled = "echo persisted-history-marker; echo executed >> executions";
        submit(&mut first, recalled);
        first.exp_string("persisted-history-marker\r\n").unwrap();
        first.exp_string("$ ").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("executions")).unwrap(),
            "executed\n"
        );
        submit(&mut first, "exit");
        exited(&mut first, 0);
        let path = dir.path().join(if explicit {
            "private-history"
        } else {
            ".shellux_history"
        });
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .contains("echo persisted-history-marker")
        );
        let mut second = history_session(&dir, explicit);
        second.exp_string("$ ").unwrap();
        second.send_control('r').unwrap();
        second.send("persisted-history-marker").unwrap();
        second.send_line("").unwrap();
        second.exp_string(&format!("$ {recalled}")).unwrap();
        // Search acceptance must not execute; the next Enter executes exactly once.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("executions")).unwrap(),
            "executed\n"
        );
        submit(&mut second, "");
        assert_no_output(&second.exp_string("persisted-history-marker\r\n").unwrap());
        second.exp_string("$ ").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("executions")).unwrap(),
            "executed\nexecuted\n"
        );
        submit(&mut second, "exit");
        exited(&mut second, 0);
    }
}

#[test]
fn missing_redirection_target_is_reported_without_continuation() {
    let _pty_test_guard = serialize_pty_test();
    for input in ["echo >", "cat <<"] {
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        session.send_line(input).unwrap();
        session.exp_string("syntax error").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo $?");
        session.exp_string("2\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo after");
        assert_no_output(&session.exp_string("after\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }
}

#[test]
fn empty_heredoc_delimiter_finishes_with_one_enter() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    session.send_line("cat <<''").unwrap();
    session.exp_string("> ").unwrap();
    session.send_line("body").unwrap();
    session.exp_string("> ").unwrap();
    // One Enter terminates the empty delimiter line, without a second blank line.
    session.send_line("").unwrap();
    session.exp_string("\r\nbody\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn backslash_newline_uses_continuation_prompt() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    session.send_line("echo joined\\").unwrap();
    session.exp_string("> ").unwrap();
    session.send_line("-word").unwrap();
    session.exp_string("\r\njoined-word\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

fn history_error_keeps_session_working(mut session: PtySession) {
    session.exp_string("shellux: history:").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo after");
    assert_no_output(&session.exp_string("after\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn history_directory_reports_error_and_keeps_session_working() {
    let _pty_test_guard = serialize_pty_test();
    let dir = tempfile::tempdir().unwrap();
    history_error_keeps_session_working(history_session_with_file(&dir, Some(dir.path())));
}

#[test]
fn history_sync_error_keeps_session_working() {
    let _pty_test_guard = serialize_pty_test();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history");
    let mut session = history_session_with_file(&dir, Some(&path));
    session.exp_string("$ ").unwrap();
    // Initialization succeeded; make only the subsequent sync fail.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    submit(&mut session, "echo after");
    session.exp_string("shellux: history:").unwrap();
    session.exp_string("\r\n").unwrap();
    assert_no_output(&session.exp_string("after\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    // Later submissions (including exit) must remain non-fatal as well.
    submit(&mut session, "exit");
    session.exp_string("shellux: history:").unwrap();
    exited(&mut session, 0);
}

#[test]
fn history_unwritable_path_reports_error_and_keeps_session_working() {
    let _pty_test_guard = serialize_pty_test();
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("read-only-history");
    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    // Root bypasses mode bits: an uncreatable descendant is the root-safe oracle.
    let path = if unsafe { libc::geteuid() } == 0 {
        file.join("history")
    } else {
        file
    };
    assert!(
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .is_err()
    );
    history_error_keeps_session_working(history_session_with_file(&dir, Some(&path)));
}

#[test]
fn multiline_if_uses_continuation_prompt() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    session.send_line("if true; then").unwrap();
    session.exp_string("> ").unwrap();
    submit(&mut session, "echo yes");
    session.exp_string("> ").unwrap();
    submit(&mut session, "fi");
    session.exp_string("\r\nyes\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn unterminated_quote_continues_on_next_line() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo 'first");
    session.exp_string("> ").unwrap();
    submit(&mut session, "second'");
    session.exp_string("\r\nfirst\r\nsecond\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn trailing_operators_and_heredoc_need_more_input() {
    let _pty_test_guard = serialize_pty_test();
    for (start, lines, output) in [
        ("echo pipeline |", vec!["cat"], "pipeline"),
        ("true &&", vec!["echo and-list"], "and-list"),
        ("cat <<EOF", vec!["heredoc-body", "EOF"], "heredoc-body"),
    ] {
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "PS2='more> '");
        session.exp_string("$ ").unwrap();
        submit(&mut session, start);
        for line in lines {
            session.exp_string("more> ").unwrap();
            submit(&mut session, line);
        }
        session.exp_string(&format!("\r\n{output}\r\n")).unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }
}

#[test]
fn ctrl_c_discards_prompt_input_without_exiting() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    session.send("echo discarded-input").unwrap();
    session.send_control('c').unwrap();
    session.exp_string("\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo alive");
    assert_no_output(&session.exp_string("alive\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

// Always clean up test jobs, including baseline failures before shell recovery.
struct TestJobs(Vec<i32>);
impl Drop for TestJobs {
    fn drop(&mut self) {
        for &pid in &self.0 {
            // SAFETY: only PIDs created by this test's private shell are targeted.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

fn foreground_signal(pipeline: bool, signal: u8, status: i32) {
    let (mut session, dir) = session();
    session.exp_string("$ ").unwrap();
    let command = if pipeline {
        "sh -c 'echo $$ > first; echo first-ready >&2; exec sleep 100' | sh -c 'echo $$ > last; echo last-ready >&2; exec cat'"
    } else {
        "sh -c 'echo $$ > first; echo first-ready >&2; exec sleep 100'"
    };
    submit(&mut session, command);
    if pipeline {
        session.exp_regex("(?:first|last)-ready\\r\\n").unwrap();
        session.exp_regex("(?:first|last)-ready\\r\\n").unwrap();
    } else {
        session.exp_string("first-ready\r\n").unwrap();
    }
    let names = if pipeline {
        vec!["first", "last"]
    } else {
        vec!["first"]
    };
    let mut jobs = TestJobs(
        names
            .iter()
            .map(|name| {
                std::fs::read_to_string(dir.path().join(name))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap()
            })
            .collect(),
    );
    wait_for_process_group(&jobs.0, jobs.0[0]);
    let mut cleanup = (status == 148).then(|| ProcessGroupCleanup::new(jobs.0[0]));
    let tty = session.process().get_file_handle().unwrap();
    use std::os::fd::AsRawFd;
    assert_eq!(unsafe { libc::tcgetpgrp(tty.as_raw_fd()) }, jobs.0[0]);
    session
        .send(std::str::from_utf8(&[signal]).unwrap())
        .unwrap();
    session.flush().unwrap();
    if status == 148 {
        let stopped = session.exp_string("$ ").unwrap();
        let stopped = String::from_utf8(strip_ansi_escapes::strip(stopped)).unwrap();
        assert!(stopped.contains("Stopped"), "{stopped:?}");
    } else {
        session.exp_string("$ ").unwrap();
    }
    submit(&mut session, "echo $?");
    let status_output = session.exp_string(&format!("{status}\r\n")).unwrap();
    if status != 148 {
        assert_no_output(&status_output);
    }
    session.exp_string("$ ").unwrap();
    if let Some(cleanup) = &cleanup {
        for &pid in &jobs.0 {
            assert_eq!(
                unsafe { libc::kill(pid, 0) },
                0,
                "stopped job {pid} vanished"
            );
        }
        cleanup.terminate();
        wait_for_job_state(&mut session, "Killed");
    }
    // Interrupted jobs are terminated/reaped, and stopped-job fixtures are
    // explicitly killed and reaped below so tests cannot leak a child.
    for &pid in &jobs.0 {
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "job {pid} is still alive"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
    if let Some(cleanup) = &mut cleanup {
        cleanup.disarm();
    }
    jobs.0.clear(); // Never signal an already reaped PID that could be reused.
    let after = if status == 148 {
        // A job notification is asynchronous stderr output; avoid treating its
        // newline as the command editor's submission boundary.
        session.send_line("echo after").unwrap();
        session.exp_string("after\r\n").unwrap()
    } else {
        submit(&mut session, "echo after");
        session.exp_string("after\r\n").unwrap()
    };
    if status != 148 {
        assert_no_output(&after);
    }
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn foreground_ctrl_c_returns_status_130() {
    let _pty_test_guard = serialize_pty_test();
    foreground_signal(false, 0x03, 130);
}
#[test]
fn foreground_ctrl_backslash_returns_status_131() {
    let _pty_test_guard = serialize_pty_test();
    foreground_signal(false, 0x1c, 131);
}
#[test]
fn foreground_ctrl_z_is_reported_and_cleaned_up_by_test() {
    let _pty_test_guard = serialize_pty_test();
    foreground_signal(false, 0x1a, 148);
}

#[test]
fn foreground_ctrl_z_retains_stopped_job_for_jobs() {
    let _pty_test_guard = serialize_pty_test();
    use std::os::fd::AsRawFd;

    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let pgid = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if pgid != shell_group {
            break pgid;
        }
        assert!(std::time::Instant::now() < deadline, "no foreground job");
        std::thread::yield_now();
    };
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    let stopped = session.exp_string("$ ").unwrap();
    let stopped = String::from_utf8(strip_ansi_escapes::strip(stopped)).unwrap();
    assert!(stopped.contains("[1]+  Stopped  sleep 100"), "{stopped:?}");

    submit(&mut session, "jobs");
    let listing = session.exp_string("$ ").unwrap();
    let listing = String::from_utf8(strip_ansi_escapes::strip(listing)).unwrap();
    assert!(listing.contains("[1]+ Stopped  sleep 100"), "{listing:?}");

    cleanup.terminate();
    wait_for_job_state(&mut session, "Killed");
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn background_job_is_registered_and_listed_as_running() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sleep 100 &");
    let launch = session.exp_string("$ ").unwrap();
    let pgid = background_pgid(launch.as_bytes());
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    let launch = String::from_utf8(strip_ansi_escapes::strip(launch)).unwrap();
    assert!(launch.contains(&format!("[1] {pgid}")), "{launch:?}");

    submit(&mut session, "jobs -l");
    let listing = session.exp_string("$ ").unwrap();
    let listing = String::from_utf8(strip_ansi_escapes::strip(listing)).unwrap();
    assert!(
        listing.contains(&format!("[1]+ {pgid} Running  sleep 100")),
        "{listing:?}"
    );

    cleanup.terminate();
    wait_for_job_state(&mut session, "Killed");
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn finished_background_job_is_reported_done() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sleep 0.1 &");
    let launch = session.exp_string("$ ").unwrap();
    let mut cleanup = ProcessGroupCleanup::new(background_pgid(launch.as_bytes()));
    let notification = wait_for_job_state(&mut session, "Done");
    assert!(
        notification.contains("[1]+  Done  sleep 0.1 &"),
        "{notification:?}"
    );
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn wait_job_number_stops_resolving_after_job_notification_prunes_it() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sh -c 'exit 7' &");
    let launch = session.exp_string("$ ").unwrap();
    let mut cleanup = ProcessGroupCleanup::new(background_pgid(launch.as_bytes()));
    let notification = wait_for_job_state(&mut session, "Done");
    assert!(notification.contains("[1]+  Done"), "{notification:?}");
    cleanup.disarm();

    submit(&mut session, "wait %1; echo $?");
    let output = session.exp_string("127\r\n").unwrap();
    assert_no_output(&output);
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn fg_rejects_a_job_that_finished_before_terminal_handoff() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();

    submit(&mut session, "sleep 0.1 & sleep 0.3; fg %1; echo $?");
    let output =
        String::from_utf8(strip_ansi_escapes::strip(session.exp_string("$ ").unwrap())).unwrap();
    let lines = output.lines().collect::<Vec<_>>();
    assert!(
        lines.contains(&"fg: job is already completed"),
        "{output:?}"
    );
    assert!(lines.contains(&"1"), "{output:?}");
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn wait_dollar_bang_keeps_status_after_done_notification() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sh -c \"exit 7\" &");
    let mut output = session.exp_string("$ ").unwrap();
    let pgid = background_pgid(output.as_bytes());
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    let deadline = pty_deadline();
    while !output.contains("Exit 7") {
        submit(&mut session, "");
        output = session.exp_string("$ ").unwrap();
        assert!(
            std::time::Instant::now() < deadline,
            "Done notification did not arrive: {output:?}"
        );
    }
    assert!(output.contains("[1]+  Done"), "{output:?}");
    cleanup.disarm();

    submit(&mut session, "wait $!; echo $?");
    let status = session.exp_string("7\r\n").unwrap();
    assert_no_output(&status);
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn jobs_resolves_prefix_job_spec() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sleep 100 &");
    let launch = session.exp_string("$ ").unwrap();
    let mut cleanup = ProcessGroupCleanup::new(background_pgid(launch.as_bytes()));

    submit(&mut session, "jobs %sleep");
    let listing = session.exp_string("$ ").unwrap();
    let listing = String::from_utf8(strip_ansi_escapes::strip(listing)).unwrap();
    assert!(listing.contains("[1]+ Running  sleep 100"), "{listing:?}");

    cleanup.terminate();
    wait_for_job_state(&mut session, "Killed");
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}
#[test]
fn pipeline_ctrl_c_terminates_every_stage() {
    let _pty_test_guard = serialize_pty_test();
    foreground_signal(true, 0x03, 130);
}
#[test]
fn pipeline_ctrl_z_is_retained_and_cleaned_up_by_test() {
    let _pty_test_guard = serialize_pty_test();
    foreground_signal(true, 0x1a, 148);
}

#[test]
fn children_see_cooked_modes_and_job_mode_changes_are_restored() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    for command in ["stty -a", "stty -icanon -isig; stty -a"] {
        submit(&mut session, command);
        let output = session.exp_string("$ ").unwrap();
        let plain = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
        if command == "stty -a" {
            assert!(plain.contains("icanon"));
            assert!(!plain.contains("-icanon"), "{plain}");
            assert!(!plain.contains("-isig"), "{plain}");
        }
    }
    submit(&mut session, "stty -a");
    let output = session.exp_string("$ ").unwrap();
    assert!(!output.contains("-icanon"), "{output}");
    assert!(!output.contains("-isig"), "{output}");
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn terminal_control_does_not_reopen_redirected_closed_stdin() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(
        &mut session,
        "sh -c 'test -t 0 && echo reopened-tty || echo stdin-closed' 0<&-",
    );
    session.exp_string("stdin-closed\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

fn interrupt_loop(builtin_only: bool, signal: u8, status: i32) {
    use std::os::fd::AsRawFd;
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    let line = if builtin_only {
        "echo running; while true; do :; done; echo forbidden"
    } else {
        "i=0; while true; do i=$((i+1)); echo running; sleep 0.3; done; echo forbidden"
    };
    submit(&mut session, line);
    session.exp_string("running\r\n").unwrap();
    if !builtin_only {
        let deadline = pty_deadline();
        while unsafe { libc::tcgetpgrp(tty.as_raw_fd()) } == shell_group {
            assert!(std::time::Instant::now() < deadline, "no foreground child");
            std::thread::yield_now();
        }
    }
    session
        .send(std::str::from_utf8(&[signal]).unwrap())
        .unwrap();
    session.flush().unwrap();
    let before_prompt = session.exp_string("$ ").unwrap();
    assert!(!before_prompt.contains("forbidden"), "{before_prompt}");
    assert!(
        !before_prompt.contains("running"),
        "loop continued: {before_prompt}"
    );
    submit(&mut session, "echo $?");
    assert_no_output(&session.exp_string(&format!("{status}\r\n")).unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo alive");
    assert_no_output(&session.exp_string("alive\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn interactive_ctrl_c_aborts_sleep_loop() {
    let _pty_test_guard = serialize_pty_test();
    interrupt_loop(false, 0x03, 130);
}
#[test]
fn interactive_ctrl_quit_aborts_sleep_loop() {
    let _pty_test_guard = serialize_pty_test();
    interrupt_loop(false, 0x1c, 131);
}
#[test]
fn interactive_ctrl_c_aborts_builtin_loop() {
    let _pty_test_guard = serialize_pty_test();
    interrupt_loop(true, 0x03, 130);
}
#[test]
fn interactive_ctrl_quit_aborts_builtin_loop() {
    let _pty_test_guard = serialize_pty_test();
    interrupt_loop(true, 0x1c, 131);
}

#[test]
fn background_start_waits_for_foreground_and_restores_parent_terminal() {
    let _pty_test_guard = serialize_pty_test();
    use std::os::fd::AsRawFd;
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new("/bin/sh");
    command
        .arg("-i")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("SHELLUX_HIGHLIGHT", "0")
        .env("HOME", dir.path())
        .env("PS1", "parent> ")
        .env("SHELLUX_BIN", env!("CARGO_BIN_EXE_shellux"))
        .env("SHELLUX_HISTFILE", dir.path().join("history"))
        .current_dir(dir.path());
    let mut session = spawn_pty(command);
    session.process_mut().set_kill_timeout(Some(1000));
    session.exp_string("parent> ").unwrap();
    let tty = session.process().get_file_handle().unwrap();
    let parent_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    session
        .send_line(
            "PS1='$ ' \"$SHELLUX_BIN\" & child=$!; echo $child > child; wait $child; echo waited:$?",
        )
        .unwrap();
    let deadline = pty_deadline();
    while !std::fs::read_to_string(dir.path().join("child"))
        .is_ok_and(|raw| raw.trim().parse::<i32>().is_ok())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "parent never started child"
        );
        std::thread::yield_now();
    }
    let pid = std::fs::read_to_string(dir.path().join("child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut child = TestJobs(vec![pid]);
    // A background child must stop on SIGTTIN instead of printing its own prompt.
    session.exp_string("waited:").unwrap();
    session
        .exp_string(&format!("{}\r\n", 128 + libc::SIGTTIN))
        .unwrap();
    session.exp_string("parent> ").unwrap();
    assert_eq!(unsafe { libc::tcgetpgrp(tty.as_raw_fd()) }, parent_group);
    session.send_line("fg").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo inside");
    session.exp_string("inside\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    session.exp_string("parent> ").unwrap();
    assert_eq!(unsafe { libc::tcgetpgrp(tty.as_raw_fd()) }, parent_group);
    child.0.clear();
    session.send_line("exit").unwrap();
    exited(&mut session, 0);
}

#[test]
fn missing_controlling_terminal_reports_once_and_keeps_repl_working() {
    let _pty_test_guard = serialize_pty_test();
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        // Keep the historical literal prompt; default-prompt tests unset PS1.
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("SHELLUX_HIGHLIGHT", "0")
        .env("HOME", dir.path())
        .current_dir(dir.path());
    // SAFETY: child-only async-signal-safe detachment; keep stdin's tty fd open.
    unsafe {
        command.pre_exec(|| {
            let mut ignore: libc::sigaction = std::mem::zeroed();
            let mut old = std::mem::zeroed();
            ignore.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut ignore.sa_mask);
            if libc::sigaction(libc::SIGHUP, &ignore, &mut old) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let result = libc::ioctl(0, libc::TIOCNOTTY);
            libc::sigaction(libc::SIGHUP, &old, std::ptr::null_mut());
            if result == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut session = spawn_pty(command);
    session.process_mut().set_kill_timeout(Some(1000));
    session.exp_string("shellux: terminal:").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo after");
    assert_no_output(&session.exp_string("after\r\n").unwrap());
    let output = session.exp_string("$ ").unwrap();
    assert!(!output.contains("terminal:"), "{output}");
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn background_startup_saves_modes_after_foreground_permission() {
    let _pty_test_guard = serialize_pty_test();
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new("/bin/sh");
    command
        .arg("-i")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("HOME", dir.path())
        .env("PS1", "parent> ")
        .env("SHELLUX_BIN", env!("CARGO_BIN_EXE_shellux"))
        .current_dir(dir.path());
    let mut session = spawn_pty(command);
    session.process_mut().set_kill_timeout(Some(1000));
    session.exp_string("parent> ").unwrap();
    session.send_line("stty -icanon; PS1='$ ' \"$SHELLUX_BIN\" & child=$!; echo $child > child; wait $child; stty icanon; echo ready-for-fg").unwrap();
    let deadline = pty_deadline();
    let pid = loop {
        if let Ok(raw) = std::fs::read_to_string(dir.path().join("child"))
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            break pid;
        }
        assert!(std::time::Instant::now() < deadline, "job did not start");
        std::thread::yield_now();
    };
    let mut child = TestJobs(vec![pid]);
    session.exp_string("ready-for-fg\r\n").unwrap();
    session.exp_string("parent> ").unwrap();
    // The parent changed modes while shellux was stopped in its acquisition loop.
    session.send_line("fg").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "stty -a");
    let output = session.exp_string("$ ").unwrap();
    let output = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
    assert!(
        output
            .split(|c: char| c.is_whitespace() || c == ';')
            .any(|flag| flag == "icanon"),
        "child inherited stale background modes: {output}"
    );
    submit(&mut session, "exit");
    session.exp_string("parent> ").unwrap();
    child.0.clear();
    session.send_line("exit").unwrap();
    exited(&mut session, 0);
}

#[cfg(target_os = "linux")]
#[test]
fn orphaned_background_startup_falls_back_without_spinning() {
    let _pty_test_guard = serialize_pty_test();
    use std::os::fd::AsRawFd;
    const NAME: &str = "orphaned_background_startup_falls_back_without_spinning";
    if std::env::var("SHELLUX_ORPHAN_TEST").as_deref() != Ok(NAME) {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("SHELLUX_ORPHAN_TEST", NAME)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(stdout.lines().any(|line| line == "running 1 test"));
        assert!(stdout.contains("test result: ok. 1 passed; 0 failed;"));
        return;
    }
    // Isolated Linux subreaper: reap the deliberately orphaned job, not PID 1.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
    struct Orphan(i32);
    impl Drop for Orphan {
        fn drop(&mut self) {
            if self.0 > 0 {
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                    libc::waitpid(self.0, std::ptr::null_mut(), 0);
                }
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rc"),
        "/bin/sh -c 'owner=$(/bin/ps -o tpgid= -p $$); test \"$owner\" -eq \"$SHELLUX_PARENT_PGID\"' || exit 9\nexit 3\n",
    )
    .unwrap();
    let mut command = Command::new("/bin/sh");
    command
        .arg("-i")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("HOME", dir.path())
        .env("PS1", "parent> ")
        .env("SHELLUX_BIN", env!("CARGO_BIN_EXE_shellux"))
        .env("SHELLUX_RC", dir.path().join("rc"))
        .current_dir(dir.path());
    let mut session = spawn_pty(command);
    session.process_mut().set_kill_timeout(Some(1000));
    session.exp_string("parent> ").unwrap();
    let tty = session.process().get_file_handle().unwrap();
    let owner = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    session
        .send_line(&format!("export SHELLUX_PARENT_PGID={owner}"))
        .unwrap();
    session.exp_string("parent> ").unwrap();
    let started = std::time::Instant::now();
    // The subshell exits before the background job starts shellux. Its new parent
    // (this subreaper) belongs to another session, making its group orphaned.
    session.send_line("( /bin/sh -c 'while [ ! -e ready ]; do /bin/sleep 0.01; done; exec \"$SHELLUX_BIN\"' </dev/tty >/dev/tty 2>&1 & echo $! > child ); : > ready").unwrap();
    let deadline = started + pty_test_timeout();
    let pid = loop {
        if let Ok(raw) = std::fs::read_to_string(dir.path().join("child"))
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            break pid;
        }
        assert!(std::time::Instant::now() < deadline, "job did not start");
        std::thread::yield_now();
    };
    let mut orphan = Orphan(pid);
    assert_ne!(unsafe { libc::getpgid(pid) }, owner);
    if let Err(error) = session.exp_string("shellux: terminal:") {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::kill(pid, libc::SIGKILL) };
        assert_eq!(
            unsafe { libc::wait4(pid, std::ptr::null_mut(), 0, &mut usage) },
            pid
        );
        orphan.0 = 0;
        let cpu_micros = (usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) * 1_000_000
            + usage.ru_utime.tv_usec
            + usage.ru_stime.tv_usec;
        panic!("orphan startup used {cpu_micros}us CPU without fallback: {error:?}");
    }
    session
        .exp_string("continuing without terminal job control\r\n")
        .unwrap();
    assert_eq!(unsafe { libc::tcgetpgrp(tty.as_raw_fd()) }, owner);
    let mut status = 0;
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::wait4(pid, &mut status, 0, &mut usage) }, pid);
    orphan.0 = 0;
    assert!(libc::WIFEXITED(status));
    assert_eq!(
        libc::WEXITSTATUS(status),
        3,
        "rc failed after fallback (9 means command stole tty)"
    );
    assert!(started.elapsed() < std::time::Duration::from_millis(2500));
    let cpu_micros = (usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) * 1_000_000
        + usage.ru_utime.tv_usec
        + usage.ru_stime.tv_usec;
    assert!(cpu_micros < 250_000, "startup consumed {cpu_micros}us CPU");
    session.send_line("exit").unwrap();
    exited(&mut session, 0);
}

mod startup_rc {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    fn session(dir: &TempDir, rc: Option<&OsStr>, home: Option<&OsStr>) -> PtySession {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
        command
            .env_clear()
            // Keep the historical literal prompt; default-prompt tests unset PS1.
            .env("PS1", "$ ")
            .env("SHELLUX_BANNER", "0")
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "dumb")
            .env("SHELLUX_SHELL_INTEGRATION", "0")
            .env("SHELLUX_HIGHLIGHT", "0")
            .env("SHELLUX_HISTFILE", dir.path().join("history"))
            .current_dir(dir.path());
        if let Some(rc) = rc {
            command.env("SHELLUX_RC", rc);
        }
        if let Some(home) = home {
            command.env("HOME", home);
        }
        let mut session = spawn_pty(command);
        session.process_mut().set_kill_timeout(Some(1000));
        session
    }

    #[test]
    fn default_file_configures_prompts_variables_and_cwd() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join(".shelluxrc"),
            "PS1='rc> '; PS2='rc-more> '; x=5; cd sub\n",
        )
        .unwrap();
        // An empty override falls back to the default file.
        let mut session = session(&dir, Some(OsStr::new("")), Some(dir.path().as_os_str()));
        session.exp_string("rc> ").unwrap();
        submit(&mut session, "echo $x; pwd");
        assert_no_output(&session.exp_string("5\r\n").unwrap());
        session
            .exp_string(&format!("{}/sub\r\n", dir.path().display()))
            .unwrap();
        session.exp_string("rc> ").unwrap();
        session.send_line("if true; then").unwrap();
        session.exp_string("rc-more> ").unwrap();
        session.send_line("echo continued").unwrap();
        session.exp_string("rc-more> ").unwrap();
        submit(&mut session, "fi");
        session.exp_string("\r\ncontinued\r\n").unwrap();
        session.exp_string("rc> ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn explicit_file_preserves_path_bytes_and_defines_function() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let rc = dir
            .path()
            .join(OsStr::from_bytes(b"rc '; echo injected; # \xff"));
        std::fs::write(&rc, "greet() { echo from-rc; }\n").unwrap();
        // The explicit file overrides the default, even with shell metacharacters.
        std::fs::write(dir.path().join(".shelluxrc"), "echo wrong-file; exit 9\n").unwrap();
        let mut session = session(&dir, Some(rc.as_os_str()), Some(dir.path().as_os_str()));
        assert_no_output(&session.exp_string("$ ").unwrap());
        submit(&mut session, "greet");
        assert_no_output(&session.exp_string("from-rc\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn relative_rc_without_slash_is_loaded_from_current_directory() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rcfile"), "PS1='cwd> '; echo cwd-rc\n").unwrap();
        let path_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            path_dir.path().join("rcfile"),
            "PS1='path> '; echo path-rc\n",
        )
        .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
        command
            .env_clear()
            // Keep the historical literal prompt; default-prompt tests unset PS1.
            .env("PS1", "$ ")
            .env("SHELLUX_BANNER", "0")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", path_dir.path().display()),
            )
            .env("TERM", "dumb")
            .env("SHELLUX_HIGHLIGHT", "0")
            .env("HOME", dir.path())
            .env("SHELLUX_RC", "rcfile")
            .current_dir(&dir);
        let mut session = spawn_pty(command);
        session.process_mut().set_kill_timeout(Some(1000));
        session.exp_string("cwd-rc\r\n").unwrap();
        session.exp_regex("cwd> ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    fn error_then_prompt(mut session: PtySession, diagnostic: &str) {
        session.exp_string(diagnostic).unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo $?");
        assert_no_output(&session.exp_string("2\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo after");
        assert_no_output(&session.exp_string("after\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    fn rc_error(source: &str, diagnostic: &str) {
        let dir = tempfile::tempdir().unwrap();
        let rc = dir.path().join("rc");
        std::fs::write(&rc, source).unwrap();
        error_then_prompt(session(&dir, Some(rc.as_os_str()), None), diagnostic);
    }

    #[test]
    fn syntax_error_keeps_session_working() {
        let _pty_test_guard = serialize_pty_test();
        rc_error("if true; then\n", "syntax error");
    }

    #[test]
    fn runtime_error_keeps_session_working() {
        let _pty_test_guard = serialize_pty_test();
        rc_error("echo ${nope?rc-missing}; echo forbidden\n", "rc-missing");
    }

    #[test]
    fn missing_explicit_file_reports_error_without_default_fallback() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let rc = dir.path().join("missing-rc");
        std::fs::write(dir.path().join(".shelluxrc"), "exit 9\n").unwrap();
        error_then_prompt(
            session(&dir, Some(rc.as_os_str()), Some(dir.path().as_os_str())),
            ".:",
        );
    }

    #[test]
    fn exit_in_file_ends_session_before_first_prompt() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let rc = dir.path().join("rc");
        std::fs::write(&rc, "exit 3\n").unwrap();
        let mut session = session(&dir, Some(rc.as_os_str()), None);
        exited(&mut session, 3);
    }

    #[test]
    fn return_in_file_keeps_session_and_skips_rest_of_file() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let rc = dir.path().join("rc");
        std::fs::write(&rc, "x=before; return 7; x=forbidden\n").unwrap();
        let mut session = session(&dir, Some(rc.as_os_str()), None);
        assert_no_output(&session.exp_string("$ ").unwrap());
        submit(&mut session, "echo $? $x");
        assert_no_output(&session.exp_string("7 before\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn missing_default_and_unset_or_empty_home_are_silent() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let mut absent = session(&dir, None, Some(dir.path().as_os_str()));
        assert_no_output(&absent.exp_string("$ ").unwrap());
        submit(&mut absent, "exit");
        exited(&mut absent, 0);
        // A local dotfile must not be sourced through a relative empty HOME.
        std::fs::write(dir.path().join(".shelluxrc"), "exit 9\n").unwrap();
        for home in [None, Some(OsStr::new(""))] {
            let mut session = session(&dir, Some(OsStr::new("")), home);
            assert_no_output(&session.exp_string("$ ").unwrap());
            submit(&mut session, "exit");
            exited(&mut session, 0);
        }
    }

    #[test]
    fn foreground_without_jobs_returns_failure_status() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let mut session = session(&dir, None, Some(dir.path().as_os_str()));
        assert_no_output(&session.exp_string("$ ").unwrap());
        submit(&mut session, "fg; echo $?");
        session.exp_string("fg: no current job\r\n").unwrap();
        assert_no_output(&session.exp_string("1\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }
}

#[test]
fn stopped_job_can_be_foregrounded_and_interrupted() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if group != shell_group {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "foreground sleep did not start"
        );
        std::thread::yield_now();
    };
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    let stopped = session.exp_string("$ ").unwrap();
    assert!(
        String::from_utf8(strip_ansi_escapes::strip(stopped))
            .unwrap()
            .contains("Stopped")
    );
    submit(&mut session, "fg");
    let deadline = pty_deadline();
    while unsafe { libc::tcgetpgrp(tty.as_raw_fd()) } != pgid {
        assert!(
            std::time::Instant::now() < deadline,
            "fg did not transfer terminal ownership to {pgid}"
        );
        std::thread::yield_now();
    }
    assert!(unsafe { libc::tcgetpgrp(tty.as_raw_fd()) } == pgid);
    session.send("\x03").unwrap();
    session.flush().unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo $?");
    assert_no_output(&session.exp_string("130\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    assert_eq!(unsafe { libc::kill(pgid, 0) }, -1);
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn stopped_job_can_be_backgrounded_then_waited_by_job_spec() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sh -c 'sleep 1.5'");
    let deadline = pty_deadline();
    while unsafe { libc::tcgetpgrp(tty.as_raw_fd()) } == shell_group {
        assert!(
            std::time::Instant::now() < deadline,
            "foreground child did not start"
        );
        std::thread::yield_now();
    }
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "bg");
    session.exp_string("[1]+ sh -c 'sleep 1.5' &\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "jobs");
    let listing = session.exp_string("$ ").unwrap();
    let listing = String::from_utf8(strip_ansi_escapes::strip(listing)).unwrap();
    assert!(listing.contains("Running"), "{listing:?}");
    submit(&mut session, "wait %1; echo $?");
    assert_no_output(&session.exp_string("0\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn interactive_wait_preserves_background_exit_statuses() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sleep 0.2 & wait $!; echo $?");
    let output = session.exp_string("0\r\n").unwrap();
    let output = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
    assert!(output.contains("[1] "), "launch notice missing: {output:?}");
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sh -c 'exit 7' & wait $!; echo $?");
    let output = session.exp_string("7\r\n").unwrap();
    let output = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
    assert!(output.contains("[2] "), "launch notice missing: {output:?}");
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn backgrounded_shellux_can_acquire_tty_after_sigttin_timeout_window() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(
        &mut session,
        &format!("{} &", env!("CARGO_BIN_EXE_shellux")),
    );
    let launch = session.exp_string("$ ").unwrap();
    let pgid = background_pgid(launch.as_bytes());
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    let deadline = pty_deadline();
    loop {
        submit(&mut session, "jobs");
        let listing = session.exp_string("$ ").unwrap();
        let listing = String::from_utf8(strip_ansi_escapes::strip(listing)).unwrap();
        if listing.contains("Stopped") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "nested shellux did not stop for SIGTTIN: {listing:?}"
        );
        std::thread::yield_now();
    }
    // Keep the nested shell stopped beyond its one-second active wait budget
    // while synchronizing on observable prompt/job-table round trips.
    let resumed_at = std::time::Instant::now() + std::time::Duration::from_millis(1100);
    while std::time::Instant::now() < resumed_at {
        submit(&mut session, "jobs");
        session.exp_string("$ ").unwrap();
        std::thread::yield_now();
    }
    submit(&mut session, "bg %1");
    session.exp_string("$ ").unwrap();
    let listing = wait_for_job_state(&mut session, "Running");
    assert!(listing.contains("Running"), "{listing:?}");
    cleanup.terminate();
    wait_for_job_state(&mut session, "Killed");
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn background_launch_notice_precedes_later_commands_on_same_line() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sleep 100 & echo tail");
    let output = session.exp_string("$ ").unwrap();
    let output = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
    let pgid = background_pgid(output.as_bytes());
    let cleanup = ProcessGroupCleanup::new(pgid);
    let launch = output.find(&format!("[1] {pgid}")).unwrap();
    let tail = output.find("tail").unwrap();
    assert!(
        launch < tail,
        "launch notice came after later command: {output:?}"
    );
    cleanup.terminate();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn background_done_notification_includes_nonzero_exit_and_is_removed() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sh -c 'exit 3' &");
    let launch = session.exp_string("$ ").unwrap();
    let pgid = background_pgid(launch.as_bytes());
    let mut cleanup = ProcessGroupCleanup::new(pgid);

    let deadline = pty_deadline();
    let mut observed = String::new();
    while !observed.contains("Done") {
        submit(&mut session, "jobs");
        let output = session.exp_string("$ ").unwrap();
        observed.push_str(&String::from_utf8(strip_ansi_escapes::strip(output)).unwrap());
        assert!(
            std::time::Instant::now() < deadline,
            "completion notification not reported: {observed:?}"
        );
    }
    assert!(
        observed.contains("[1]+  Done  (Exit 3) sh -c 'exit 3'"),
        "{observed:?}"
    );
    submit(&mut session, "jobs");
    let after_report = session.exp_string("$ ").unwrap();
    let after_report = String::from_utf8(strip_ansi_escapes::strip(after_report)).unwrap();
    assert!(
        !after_report.contains("exit 3"),
        "reported job remained listed: {after_report:?}"
    );
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn killed_background_job_notifies_before_removal() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "sleep 100 &");
    let launch = session.exp_string("$ ").unwrap();
    let pgid = background_pgid(launch.as_bytes());
    let cleanup = ProcessGroupCleanup::new(pgid);
    cleanup.terminate();
    let deadline = pty_deadline();
    let mut notification = String::new();
    while !notification.contains("Killed") {
        submit(&mut session, "jobs");
        notification =
            String::from_utf8(strip_ansi_escapes::strip(session.exp_string("$ ").unwrap()))
                .unwrap();
        assert!(
            std::time::Instant::now() < deadline,
            "kill notification was not reported"
        );
    }
    assert!(
        notification.contains("[1]+  Killed  sleep 100"),
        "{notification:?}"
    );
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn ctrl_z_reports_only_the_shell_job_notification() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if group != shell_group {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sleep did not become foreground"
        );
        std::thread::yield_now();
    };
    let cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    let output = session.exp_string("$ ").unwrap();
    let output = String::from_utf8(strip_ansi_escapes::strip(output)).unwrap();
    assert!(
        !output.contains("epsh: stopped"),
        "internal diagnostic leaked: {output:?}"
    );
    assert!(output.contains("[1]+  Stopped  sleep 100"), "{output:?}");
    cleanup.terminate();
    let deadline = pty_deadline();
    loop {
        submit(&mut session, "jobs");
        let output = session.exp_string("$ ").unwrap();
        if String::from_utf8(strip_ansi_escapes::strip(output))
            .unwrap()
            .contains("Killed")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cleanup kill was not reaped"
        );
    }
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn first_exit_with_stopped_jobs_warns_and_second_exits() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if group != shell_group {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sleep did not become foreground"
        );
        std::thread::yield_now();
    };
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    session.exp_string("$ ").unwrap();

    submit(&mut session, "exit");
    session.exp_string("There are stopped jobs.\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 148);
    let deadline = pty_deadline();
    while unsafe { libc::kill(pgid, 0) } == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "stopped job survived confirmed exit"
        );
        std::thread::yield_now();
    }
    cleanup.disarm();
}

#[test]
fn ctrl_d_with_stopped_jobs_requires_confirmation() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if group != shell_group {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sleep did not become foreground"
        );
        std::thread::yield_now();
    };
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    session.exp_string("$ ").unwrap();

    session.send_control('d').unwrap();
    session.exp_string("There are stopped jobs.\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    session.send_control('d').unwrap();
    exited(&mut session, 148);
    let deadline = pty_deadline();
    while unsafe { libc::kill(pgid, 0) } == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "stopped job survived confirmed EOF"
        );
        std::thread::yield_now();
    }
    cleanup.disarm();
}

#[test]
fn background_launch_notice_bypasses_compound_stdout_redirection() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session();
    session.exp_string("$ ").unwrap();
    let output_file = dir.path().join("launch-output");
    submit(
        &mut session,
        &format!("{{ sleep 100 & }} > {}", output_file.display()),
    );
    let output = session.exp_string("$ ").unwrap();
    let file_output = std::fs::read(&output_file).unwrap();
    let pgid = background_pgid(&[output.as_bytes(), &file_output].concat());
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    assert!(
        file_output.is_empty(),
        "job-control notice leaked into redirected stdout: {file_output:?}"
    );
    assert!(
        String::from_utf8(strip_ansi_escapes::strip(output.clone()))
            .unwrap()
            .contains(&format!("[1] {pgid}")),
        "launch notice was not written to the terminal: {output:?}"
    );
    cleanup.terminate();
    wait_for_job_state(&mut session, "Killed");
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn foregrounded_job_stopped_again_is_reported_stopped() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if group != shell_group {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sleep did not become foreground"
        );
        std::thread::yield_now();
    };
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    let first_stop = session.exp_string("$ ").unwrap();
    assert!(
        first_stop.contains("[1]+  Stopped  sleep 100"),
        "{first_stop:?}"
    );

    submit(&mut session, "fg");
    let deadline = pty_deadline();
    while unsafe { libc::tcgetpgrp(tty.as_raw_fd()) } != pgid {
        assert!(
            std::time::Instant::now() < deadline,
            "fg did not foreground {pgid}"
        );
        std::thread::yield_now();
    }
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    let second_stop = session.exp_string("$ ").unwrap();
    assert!(
        second_stop.contains("[1]+  Stopped  sleep 100"),
        "second stop was not reported: {second_stop:?}"
    );
    cleanup.terminate();
    wait_for_job_state(&mut session, "Killed");
    cleanup.disarm();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn stopped_job_exit_warning_resets_after_a_non_exit_command() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();
    session.exp_string("$ ").unwrap();
    use std::os::fd::AsRawFd;
    let tty = session.process().get_file_handle().unwrap();
    let shell_group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
    submit(&mut session, "sleep 100");
    let deadline = pty_deadline();
    let pgid = loop {
        let group = unsafe { libc::tcgetpgrp(tty.as_raw_fd()) };
        if group != shell_group {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "sleep did not become foreground"
        );
        std::thread::yield_now();
    };
    let mut cleanup = ProcessGroupCleanup::new(pgid);
    session.send("\x1a").unwrap();
    session.flush().unwrap();
    session.exp_string("$ ").unwrap();

    submit(&mut session, "exit 7");
    session.exp_string("There are stopped jobs.\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "echo still-here");
    session.exp_string("still-here\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit 7");
    session.exp_string("There are stopped jobs.\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit 7");
    exited(&mut session, 7);
    let deadline = pty_deadline();
    while unsafe { libc::kill(pgid, 0) } == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "stopped job survived confirmed exit"
        );
        std::thread::yield_now();
    }
    cleanup.disarm();
}

#[test]
fn shell_integration_starts_primary_prompt_with_osc133() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(None);
    let prompt = session.exp_string("$ ").unwrap();
    assert!(
        prompt
            .as_bytes()
            .windows(b"\x1b]133;A\x1b\\".len())
            .any(|window| window == b"\x1b]133;A\x1b\\"),
        "primary prompt is missing OSC 133;A: {prompt:?}"
    );
    session.send_line("exit").unwrap();
    session.exp_eof().unwrap();
    assert!(matches!(
        session.process().wait().unwrap(),
        WaitStatus::Exited(_, 0)
    ));
}

fn submit_until_sequence(session: &mut PtySession, line: &str, end: &str) -> String {
    session.send_line(line).unwrap();
    let accepted = session.exp_string("\r\n").unwrap();
    let (output, matched) = session
        .exp_any(vec![ReadUntil::String(end.to_owned())])
        .unwrap();
    assert_eq!(matched, end);
    format!("{accepted}{output}{matched}")
}

#[test]
fn shell_integration_marks_echo_false_and_empty_lines() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(None);
    let prompt = capture_primary_prompt(&mut session);
    assert_sequences_in_order(&prompt, &["\x1b]7;file://", OSC133_A, OSC133_B]);

    let echo = submit_until_sequence(&mut session, "echo hi", OSC133_D0);
    assert_sequences_in_order(&echo, &[OSC133_C, "hi\r\n", OSC133_D0]);
    capture_primary_prompt(&mut session);

    let redirected = submit_until_sequence(&mut session, "echo file-only > output", OSC133_D0);
    assert_sequences_in_order(&redirected, &[OSC133_C, OSC133_D0]);
    assert_eq!(
        std::fs::read_to_string(_dir.path().join("output")).unwrap(),
        "file-only\n"
    );
    capture_primary_prompt(&mut session);

    let false_line = submit_until_sequence(&mut session, "false", OSC133_D1);
    assert_sequences_in_order(&false_line, &[OSC133_C, OSC133_D1]);
    capture_primary_prompt(&mut session);

    let empty_line = submit_until_sequence(&mut session, "", OSC133_D1);
    assert_sequences_in_order(&empty_line, &[OSC133_C, OSC133_D1]);
    capture_primary_prompt(&mut session);
    submit_until_sequence(&mut session, "exit", OSC133_D1);
    exited(&mut session, 1);
}

#[test]
fn shell_integration_reports_cwd_after_cd() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(None);
    capture_primary_prompt(&mut session);
    let cd = submit_until_sequence(&mut session, "cd /tmp", OSC133_D0);
    assert_sequences_in_order(&cd, &[OSC133_C, OSC133_D0]);
    let prompt = capture_primary_prompt(&mut session);
    assert!(prompt.contains("\x1b]7;file://"), "{prompt:?}");
    let expected_url = format!("\x1b]7;file://{}/tmp\x1b\\", encoded_local_hostname());
    assert!(
        prompt.contains(&expected_url),
        "OSC 7 did not report the system hostname and /tmp ({expected_url:?}): {prompt:?}"
    );
    assert_sequences_in_order(&prompt, &["/tmp\x1b\\", OSC133_A, OSC133_B]);
    submit_until_sequence(&mut session, "exit", OSC133_D0);
    exited(&mut session, 0);
}

#[test]
fn shell_integration_multiline_input_has_one_prompt_and_command_block() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(None);
    let prompt = capture_primary_prompt(&mut session);
    assert_eq!(prompt.matches(OSC133_A).count(), 1);
    assert_eq!(prompt.matches(OSC133_B).count(), 1);

    session.send_line("if true; then").unwrap();
    let first_continuation = session.exp_string("> ").unwrap();
    assert!(!first_continuation.contains(OSC133_A));
    assert!(!first_continuation.contains(OSC133_B));
    session.send_line("echo multiline-ok").unwrap();
    let second_continuation = session.exp_string("> ").unwrap();
    assert!(!second_continuation.contains(OSC133_A));
    assert!(!second_continuation.contains(OSC133_B));
    let output = submit_until_sequence(&mut session, "fi", "\x1b]133;D;0\x1b\\");
    assert_sequences_in_order(&output, &[OSC133_C, "multiline-ok\r\n", OSC133_D0]);
    assert_eq!(output.matches(OSC133_C).count(), 1);
    assert_eq!(output.matches(OSC133_D0).count(), 1);
    capture_primary_prompt(&mut session);
    submit_until_sequence(&mut session, "exit", OSC133_D0);
    exited(&mut session, 0);
}

#[test]
fn shell_integration_ctrl_c_discards_input_without_command_marks() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(None);
    capture_primary_prompt(&mut session);
    session.send("echo should-not-run").unwrap();
    session.flush().unwrap();
    session.send_control('c').unwrap();
    let cancelled = session.exp_string("$ ").unwrap();
    assert!(!cancelled.contains(OSC133_C), "{cancelled:?}");
    assert!(!cancelled.contains("\x1b]133;D;"), "{cancelled:?}");
    expect_sequence(&mut session, OSC133_B);
    submit_until_sequence(&mut session, "exit", OSC133_D0);
    exited(&mut session, 0);
}

#[test]
fn shell_integration_can_be_disabled() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(Some("0"));
    let first = session.exp_string("$ ").unwrap();
    submit(&mut session, "echo integration-disabled");
    let output = session.exp_string("integration-disabled\r\n").unwrap();
    let next = session.exp_string("$ ").unwrap();
    session.send_line("exit").unwrap();
    let tail = session.exp_eof().unwrap();
    let combined = format!("{first}{output}{next}{tail}");
    for marker in ["\x1b]7;", "\x1b]133;"] {
        assert!(
            !combined.contains(marker),
            "opt-out leaked {marker:?}: {combined:?}"
        );
    }
    assert!(matches!(
        session.process().wait().unwrap(),
        WaitStatus::Exited(_, 0)
    ));
}

#[test]
fn shell_integration_prompt_markers_do_not_break_wrapped_input() {
    use std::os::fd::AsRawFd;

    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_shell_integration(None);
    let tty = session.process().get_file_handle().unwrap();
    let size = libc::winsize {
        ws_row: 24,
        ws_col: 18,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(
        unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCSWINSZ, &size) },
        0
    );
    capture_primary_prompt(&mut session);
    let output = submit_until_sequence(&mut session, "printf '%s\\n' wrapped-input-ok", OSC133_D0);
    assert_sequences_in_order(&output, &[OSC133_C, "wrapped-input-ok\r\n", OSC133_D0]);
    capture_primary_prompt(&mut session);
    submit_until_sequence(&mut session, "exit", OSC133_D0);
    exited(&mut session, 0);
}

#[test]
fn tab_completes_a_unique_builtin_command() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session();

    session.exp_string("$ ").unwrap();
    session.send("ech").unwrap();
    session.send("\t").unwrap();
    session.send("tab-completed").unwrap();
    session.flush().unwrap();
    session.send_line("").unwrap();
    session.exp_string("\r\n").unwrap();
    assert_no_output(&session.exp_string("tab-completed\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn tab_completes_executable_relative_path_command() {
    use std::os::unix::fs::PermissionsExt;

    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session();
    let executable = dir.path().join("t6c-path-command");
    std::fs::write(&executable, "#!/bin/sh\nprintf 'path-completion-ok\\n'\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.path().join("t6c-path-command-data"), "").unwrap();

    session.exp_string("$ ").unwrap();
    session.send("./t6c-path-com").unwrap();
    session.send("\t").unwrap();
    submit(&mut session, "");
    assert_no_output(&session.exp_string("path-completion-ok\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn tab_on_a_vault_shortcut_inserts_its_saved_command() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session();

    session.exp_string("$ ").unwrap();
    // The default vault file is reloaded before the next prompt.
    std::fs::write(
        dir.path().join(".shellux_vault"),
        "[gt] Git\nprintf 'vault-%s\\n' inserted\n",
    )
    .unwrap();
    submit(&mut session, ":");
    session.exp_string("$ ").unwrap();
    session.send("gt").unwrap();
    session.send("\t").unwrap();
    submit(&mut session, "");
    assert_no_output(&session.exp_string("vault-inserted\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn tab_on_a_vault_shortcut_lists_commands_and_bad_lines_are_reported() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session_with_term(&[], None, "xterm-256color");
    let vault = dir.path().join(".shellux_vault");

    session.exp_string("$ ").unwrap();
    std::fs::write(
        &vault,
        "echo orphan\n[dk] Docker\n## list containers\ndocker ps -a\ndocker images\n",
    )
    .unwrap();
    submit(&mut session, ":");
    session
        .exp_string(&format!(
            "shellux: vault {}:1: command outside a vault; start one with [SHORTCUT] NAME",
            vault.display()
        ))
        .unwrap();
    session.exp_string("$ ").unwrap();
    session.send("dk").unwrap();
    session.send("\t").unwrap();
    session.flush().unwrap();
    let mut menu_output = session.exp_string("docker images").unwrap();
    menu_output.push_str("docker images");
    let menu = String::from_utf8(strip_ansi_escapes::strip(menu_output)).unwrap();
    assert!(menu.contains("docker ps -a"), "menu: {menu:?}");
    assert!(menu.contains("Docker: list containers"), "menu: {menu:?}");
    session.send_control('c').unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn vt_builtin_creates_fills_lists_and_removes_vaults() {
    use std::os::unix::fs::PermissionsExt;

    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session();
    let vault = dir.path().join(".shellux_vault");

    session.exp_string("$ ").unwrap();
    submit(&mut session, "vt new gt Git");
    session
        .exp_string("created vault gt; save commands with vt add gt COMMAND\r\n")
        .unwrap();
    session.exp_string("$ ").unwrap();
    // Several words are re-quoted; one quoted argument is saved as typed.
    submit(
        &mut session,
        "vt add -d 'say hi' gt printf 'vt-%s\\n' saved",
    );
    session
        .exp_string("saved in gt: printf 'vt-%s\\n' saved\r\n")
        .unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "vt add gt 'echo one | tr a-z A-Z'");
    session
        .exp_string("saved in gt: echo one | tr a-z A-Z\r\n")
        .unwrap();
    session.exp_string("$ ").unwrap();
    assert_eq!(
        std::fs::read_to_string(&vault).unwrap(),
        "[gt] Git\n## say hi\nprintf 'vt-%s\\n' saved\necho one | tr a-z A-Z\n"
    );
    // Saved commands may hold secrets: a new vault file is private.
    assert_eq!(
        std::fs::metadata(&vault).unwrap().permissions().mode() & 0o777,
        0o600
    );
    submit(&mut session, "vt");
    session.exp_string("gt  Git (2 commands)\r\n").unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "vt rm gt 3; echo status=$?");
    session
        .exp_string("vt: gt: no command 3 (see vt show gt)\r\nstatus=1\r\n")
        .unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "vt rm gt 2");
    session
        .exp_string("removed from gt: echo one | tr a-z A-Z; backup: ")
        .unwrap();
    session.exp_string("$ ").unwrap();
    // The completer already sees the vault written by `vt`; one command is inserted.
    session.send("gt").unwrap();
    session.send("\t").unwrap();
    submit(&mut session, "");
    assert_no_output(&session.exp_string("vt-saved\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "vt rm gt");
    session
        .exp_string(&format!(
            "removed vault gt (Git, 1 command); backup: {}.bak\r\n",
            vault.display()
        ))
        .unwrap();
    session.exp_string("$ ").unwrap();
    assert_eq!(std::fs::read_to_string(&vault).unwrap(), "");
    assert!(
        std::fs::read_to_string(dir.path().join(".shellux_vault.bak"))
            .unwrap()
            .starts_with("[gt] Git\n")
    );
    submit(&mut session, "vt show gt; echo status=$?");
    session
        .exp_string("vt: gt: no such vault (create it with vt new gt NAME)\r\nstatus=1\r\n")
        .unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn tab_lists_multiple_file_matches() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, dir) = session_with_term(&[], None, "xterm-256color");
    std::fs::write(dir.path().join("multi-first.txt"), "").unwrap();
    std::fs::write(dir.path().join("multi-second.txt"), "").unwrap();

    session.exp_string("$ ").unwrap();
    session.send("cat multi-").unwrap();
    session.send("\t").unwrap();
    session.flush().unwrap();
    let mut menu_output = session.exp_string("second.txt").unwrap();
    menu_output.push_str("second.txt");
    let menu = String::from_utf8(strip_ansi_escapes::strip(menu_output)).unwrap();
    assert!(menu.contains("multi-first.txt"), "menu: {menu:?}");
    assert!(menu.contains("multi-second.txt"), "menu: {menu:?}");
    session.send_control('c').unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn history_hint_is_visible_and_right_arrow_accepts_it() {
    let _pty_test_guard = serialize_pty_test();
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        // Keep the historical literal prompt; default-prompt tests unset PS1.
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("SHELLUX_SHELL_INTEGRATION", "0")
        .env("SHELLUX_HIGHLIGHT", "1")
        .env("SHELLUX_HISTFILE", dir.path().join("history"))
        .env("HOME", dir.path())
        .current_dir(dir.path());
    let mut session = spawn_pty(command);
    session.process_mut().set_kill_timeout(Some(1000));

    session.exp_string("$ ").unwrap();
    session.send("echo t7-history-hint").unwrap();
    session.flush().unwrap();
    session.exp_string("echo t7-history-hint").unwrap();
    session.send_line("").unwrap();
    session.exp_string("\r\n").unwrap();
    assert_no_output(&session.exp_string("t7-history-hint\r\n").unwrap());
    session.exp_string("$ ").unwrap();

    session.send("echo t7-").unwrap();
    session.flush().unwrap();
    session.exp_string("history-hint").unwrap();
    session.send("\x1b[C").unwrap();
    session.flush().unwrap();
    session.send_line("").unwrap();
    session.exp_string("\r\n").unwrap();
    assert_no_output(&session.exp_string("t7-history-hint\r\n").unwrap());
    session.exp_string("$ ").unwrap();

    session.send("echo t7-").unwrap();
    session.flush().unwrap();
    session.exp_string("history-hint").unwrap();
    session.send("\x1b[F").unwrap();
    session.flush().unwrap();
    session.send_line("").unwrap();
    session.exp_string("\r\n").unwrap();
    assert_no_output(&session.exp_string("t7-history-hint\r\n").unwrap());
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn highlighting_opt_out_keeps_typed_input_unstyled() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = session_with_term(&[], None, "xterm-256color");

    session.exp_string("$ ").unwrap();
    session.exp_string("\x1b[?25h").unwrap();
    session.send("echo t8b-unstyled-input").unwrap();
    session.flush().unwrap();
    let input_render = session.exp_string("\x1b[?25h").unwrap();
    assert!(
        input_render.contains("echo t8b-unstyled-input"),
        "typed input was not rendered: {input_render:?}"
    );
    let input_start = input_render.find("echo t8b-unstyled-input").unwrap();
    assert!(
        last_sgr_before(&input_render, input_start) == Some("\x1b[0m"),
        "typed input is preceded by a non-reset SGR style: {input_render:?}"
    );
    let input_end = input_start + "echo t8b-unstyled-input".len();
    assert!(
        first_sgr_after(&input_render, input_end).is_none(),
        "typed input is followed by an SGR style reset: {input_render:?}"
    );

    session.send_control('c').unwrap();
    session.exp_string("$ ").unwrap();
    submit(&mut session, "exit");
    exited(&mut session, 0);
}

#[test]
fn kitty_keyboard_probe_brackets_only_the_repl_and_handles_control_keys() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = kitty_test_session(true);
    answer_kitty_probe(&mut session);
    assert!(expect_kitty_output(&mut session, "\x1b[>1u").contains("\x1b[>1u"));
    send_raw(&mut session, "\x1b[1;1Runfinished");
    assert!(expect_kitty_output(&mut session, "unfinished").contains("unfinished"));
    send_raw(&mut session, "\x1b[99;5u");
    assert!(expect_kitty_output(&mut session, "\x1b[>1u").contains("\x1b[<1u"));
    send_raw(&mut session, "\x1b[1;1R\x1b[27uagain");
    assert!(expect_kitty_output(&mut session, "again").contains("again"));
    send_raw(&mut session, "\x1b[99;5u");
    assert!(expect_kitty_output(&mut session, "\x1b[>1u").contains("\x1b[<1u"));
    send_raw(&mut session, "\x1b[1;1R\x1b[100;5u");
    assert!(expect_kitty_output(&mut session, "\x1b[<1u").contains("\x1b[<1u"));
    exited(&mut session, 0);
}

#[test]
fn kitty_keyboard_ctrl_c_and_command_errors_restore_protocol_state() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = kitty_test_session(true);
    answer_kitty_probe(&mut session);
    expect_kitty_output(&mut session, "\x1b[>1u");

    send_raw(&mut session, "\x1b[1;1Runfinished\x03");
    let restored = expect_kitty_output(&mut session, "\x1b[<1u");
    assert!(restored.contains("\x1b[<1u"));
    expect_kitty_output(&mut session, "\x1b[>1u");
    expect_kitty_output(&mut session, "$ ");

    send_raw(&mut session, "\x1b[1;1Rfalse\r");
    let restored_after_error = expect_kitty_output(&mut session, "\x1b[<1u");
    assert!(restored_after_error.contains("\x1b[<1u"));
    expect_kitty_output(&mut session, "\x1b[>1u");
    expect_kitty_output(&mut session, "$ ");
    send_raw(&mut session, "\x1b[1;1Rexit\r");
    exited(&mut session, 1);
}

#[test]
fn kitty_keyboard_opt_out_and_unanswered_probe_are_bounded() {
    let _pty_test_guard = serialize_pty_test();
    let (mut disabled, _dir) = kitty_test_session(false);
    let startup = expect_kitty_output(&mut disabled, "$ ");
    assert!(!startup.contains("\x1b[?u"));
    submit(&mut disabled, "echo legacy");
    disabled.exp_string("legacy\r\n").unwrap();
    submit(&mut disabled, "exit");
    exited(&mut disabled, 0);

    let (mut unsupported, _dir) = kitty_test_session(true);
    let started = std::time::Instant::now();
    unsupported.exp_string("\x1b[?u").unwrap();
    expect_kitty_output(&mut unsupported, "$ ");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    submit(&mut unsupported, "exit");
    exited(&mut unsupported, 0);
}

#[test]
fn kitty_ctrl_d_exits_after_popping_flags() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = kitty_test_session(true);
    answer_kitty_probe(&mut session);
    expect_kitty_output(&mut session, "\x1b[>1u");
    send_raw(&mut session, "\x1b[1;1R\x1b[100;5u");
    assert!(expect_kitty_output(&mut session, "\x1b[<1u").contains("\x1b[<1u"));
    exited(&mut session, 0);
}

#[test]
fn kitty_enter_pops_flags_before_returning_from_read_line() {
    let _pty_test_guard = serialize_pty_test();
    let (mut session, _dir) = kitty_test_session(true);
    answer_kitty_probe(&mut session);
    expect_kitty_output(&mut session, "\x1b[>1u");
    expect_kitty_output(&mut session, "$ ");
    send_raw(&mut session, "\x1b[1;1Rcat -v");
    expect_kitty_output(&mut session, "cat -v");
    send_raw(&mut session, "\r");
    assert!(expect_kitty_output(&mut session, "\x1b[<1u").contains("\x1b[<1u"));
    send_raw(&mut session, "\x1b\r");
    let legacy_key = expect_kitty_output(&mut session, "^[\r\n");
    assert!(!legacy_key.contains("[27u"));
    send_raw(&mut session, "\x04");
    expect_kitty_output(&mut session, "\x1b[>1u");
    send_raw(&mut session, "\x1b[1;1R\x1b[100;5u");
    assert!(expect_kitty_output(&mut session, "\x1b[<1u").contains("\x1b[<1u"));
    exited(&mut session, 0);
}

fn last_sgr_before(text: &str, offset: usize) -> Option<&str> {
    let prefix = &text[..offset];
    let start = prefix.rfind("\x1b[")?;
    let end = start + prefix[start..].find('m')? + 1;
    let sequence = &prefix[start..end];
    sequence[2..sequence.len() - 1]
        .chars()
        .all(|character| character.is_ascii_digit() || character == ';')
        .then_some(sequence)
}

fn first_sgr_after(text: &str, offset: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    for start in offset..bytes.len().saturating_sub(1) {
        if bytes.get(start..start + 2) != Some(b"\x1b[") {
            continue;
        }
        let mut end = start + 2;
        while bytes
            .get(end)
            .is_some_and(|byte| byte.is_ascii_digit() || *byte == b';')
        {
            end += 1;
        }
        if end > start + 2 && bytes.get(end) == Some(&b'm') {
            return Some(&text[start..=end]);
        }
    }
    None
}

mod prompt_expansion {
    use super::*;

    fn short_hostname() -> String {
        let output = Command::new("uname").arg("-n").output().unwrap();
        let name = String::from_utf8(output.stdout).unwrap();
        name.trim().split('.').next().unwrap().to_owned()
    }

    fn user_name() -> String {
        let output = Command::new("id").arg("-un").output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A session whose PS1 is unset, so the default prompt is shown uncolored.
    fn default_prompt_session(dir: &TempDir) -> PtySession {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("SHELLUX_BANNER", "0")
            .env("SHELLUX_SHELL_INTEGRATION", "0")
            .env("SHELLUX_KITTY_KEYBOARD", "0")
            .env("SHELLUX_HIGHLIGHT", "0")
            .env("HOME", dir.path())
            .current_dir(dir.path());
        let mut session = spawn_pty(command);
        session.process_mut().set_kill_timeout(Some(1000));
        session
    }

    #[test]
    fn ps1_parameter_expansion_follows_cd() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "PS1='[$PWD]> '");
        submit(&mut session, "cd /usr");
        session.exp_string("[/usr]> ").unwrap();
        submit(&mut session, "cd /");
        session.exp_string("[/]> ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn ps1_without_expansions_renders_exactly() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "PS1='\"q\" * ~ plain> '");
        session.exp_string("\"q\" * ~ plain> ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn ps1_expansion_error_shows_literal_prompt_and_session_continues() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "PS1='${x?boom}> '");
        session.exp_string("${x?boom}> ").unwrap();
        submit(&mut session, "echo still-alive");
        session.exp_string("still-alive\r\n").unwrap();
        session.exp_string("${x?boom}> ").unwrap();
        submit(&mut session, "exit 3");
        exited(&mut session, 3);
    }

    #[test]
    fn unset_ps1_shows_user_host_cwd_and_git_branch() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("repo/.git")).unwrap();
        std::fs::write(dir.path().join("repo/.git/HEAD"), "ref: refs/heads/topic\n").unwrap();
        let mut session = default_prompt_session(&dir);
        let identity = format!("{}@{}", user_name(), short_hostname());
        // SAFETY: geteuid has no preconditions.
        let marker = if unsafe { libc::geteuid() } == 0 {
            "#"
        } else {
            "$"
        };
        session
            .exp_string(&format!("{identity} ~ {marker} "))
            .unwrap();
        submit(&mut session, "cd repo");
        session
            .exp_string(&format!("{identity} ~/repo (topic) {marker} "))
            .unwrap();
        submit(&mut session, "cd /");
        session
            .exp_string(&format!("{identity} / {marker} "))
            .unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }
}

mod startup_banner {
    use super::*;

    /// A session with `SHELLUX_BANNER` left unset unless `banner` is given.
    fn banner_session(dir: &TempDir, banner: Option<&str>, rc: Option<&str>) -> PtySession {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("PS1", "$ ")
            .env("SHELLUX_SHELL_INTEGRATION", "0")
            .env("SHELLUX_KITTY_KEYBOARD", "0")
            .env("SHELLUX_HIGHLIGHT", "0")
            .env("HOME", dir.path())
            .current_dir(dir.path());
        if let Some(value) = banner {
            command.env("SHELLUX_BANNER", value);
        }
        if let Some(text) = rc {
            let path = dir.path().join("banner.rc");
            std::fs::write(&path, text).unwrap();
            command.env("SHELLUX_RC", path);
        }
        let mut session = spawn_pty(command);
        session.process_mut().set_kill_timeout(Some(1000));
        session
    }

    #[test]
    fn interactive_startup_prints_the_system_banner_before_the_first_prompt() {
        let _pty_test_guard = serialize_pty_test();
        let dir = TempDir::new().unwrap();
        let mut session = banner_session(&dir, None, None);
        let before = session.exp_string("Shell:  shellux").unwrap();
        assert!(
            !before.contains("$ "),
            "banner precedes the prompt: {before:?}"
        );
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn shellux_banner_zero_from_the_environment_or_rc_suppresses_the_banner() {
        let _pty_test_guard = serialize_pty_test();
        for (env, rc) in [(Some("0"), None), (None, Some("SHELLUX_BANNER=0\n"))] {
            let dir = TempDir::new().unwrap();
            let mut session = banner_session(&dir, env, rc);
            submit(&mut session, "echo banner-check");
            let before = session.exp_string("banner-check\r\n").unwrap();
            assert!(!before.contains("Shell:"), "no banner expected: {before:?}");
            submit(&mut session, "exit");
            exited(&mut session, 0);
        }
    }

    #[test]
    fn sysinfo_builtin_prints_the_banner_on_demand() {
        let _pty_test_guard = serialize_pty_test();
        let dir = TempDir::new().unwrap();
        let mut session = banner_session(&dir, Some("0"), None);
        session.exp_string("$ ").unwrap();
        submit(&mut session, "sysinfo; echo status=$?");
        session.exp_string("Shell:  shellux").unwrap();
        session.exp_string("status=0").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }
}

mod command_policy {
    use super::*;

    /// Start shellux with `SHELLUX_POLICY` pointing at `policy_path`.
    fn session_with_policy_path(
        dir: &TempDir,
        policy_path: &std::path::Path,
        rc: Option<&str>,
    ) -> PtySession {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
        command
            .env_clear()
            .env("PS1", "$ ")
            .env("SHELLUX_BANNER", "0")
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "dumb")
            .env("SHELLUX_SHELL_INTEGRATION", "0")
            .env("SHELLUX_KITTY_KEYBOARD", "0")
            .env("SHELLUX_HIGHLIGHT", "0")
            .env("HOME", dir.path())
            .env("SHELLUX_POLICY", policy_path)
            .current_dir(dir.path());
        if let Some(rc) = rc {
            std::fs::write(dir.path().join("rc"), rc).unwrap();
            command.env("SHELLUX_RC", dir.path().join("rc"));
        }
        let mut session = spawn_pty(command);
        session.process_mut().set_kill_timeout(Some(1000));
        session
    }

    fn policy_session(dir: &TempDir, policy: &str, rc: Option<&str>) -> PtySession {
        let policy_path = dir.path().join("policy");
        std::fs::write(&policy_path, policy).unwrap();
        session_with_policy_path(dir, &policy_path, rc)
    }

    #[test]
    fn denied_command_reports_and_the_prompt_continues() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let mut session = policy_session(&dir, "default allow\ndeny command touch\n", None);
        session.exp_string("$ ").unwrap();
        submit(&mut session, "/usr/bin/touch made");
        session
            .exp_string("/usr/bin/touch: denied by policy\r\n")
            .unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo status=$?");
        session.exp_string("status=126\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        assert!(!dir.path().join("made").exists());
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn denied_exec_target_keeps_stdout_on_the_terminal() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("t5"), "keep\n").unwrap();
        let mut session = policy_session(&dir, "default allow\ndeny command rm cat\n", None);
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exec rm victim > t5; echo A$?");
        session.exp_string("rm: denied by policy\r\n").unwrap();
        session.exp_string("A126\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo after");
        session.exp_string("after\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("t5")).unwrap(),
            "keep\n"
        );
        submit(&mut session, "exit 0");
        exited(&mut session, 0);
    }

    #[test]
    fn relative_write_targets_resolve_against_the_shell_cwd() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().canonicalize().unwrap().join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        // shellux starts in `dir`; after `cd work` only shell-cwd resolution
        // (with `..` normalization) turns `sub/../blocked` into this target.
        let policy = format!("default allow\ndeny write {}/blocked\n", work.display());
        let mut session = policy_session(&dir, &policy, None);
        session.exp_string("$ ").unwrap();
        submit(&mut session, "cd work");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo no > sub/../blocked");
        session
            .exp_string("sub/../blocked: denied by policy")
            .unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo yes > sub/allowed; echo done");
        session.exp_string("done\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        assert!(!work.join("blocked").exists());
        assert!(!dir.path().join("blocked").exists());
        assert_eq!(
            std::fs::read_to_string(work.join("sub/allowed")).unwrap(),
            "yes\n"
        );
        submit(&mut session, "exit 0");
        exited(&mut session, 0);
    }

    #[test]
    fn denied_write_redirection_creates_nothing() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let mut session = policy_session(&dir, "default allow\ndeny write */blocked\n", None);
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo hi > sub/../blocked");
        session
            .exp_string("sub/../blocked: denied by policy")
            .unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo ok > allowed; echo done");
        session.exp_string("done\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        assert!(!dir.path().join("blocked").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("allowed")).unwrap(),
            "ok\n"
        );
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn policy_applies_before_the_rc_file() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let mut session = policy_session(
            &dir,
            "default allow\ndeny command touch\n",
            Some("touch fromrc\n"),
        );
        session.exp_string("touch: denied by policy").unwrap();
        session.exp_string("$ ").unwrap();
        assert!(!dir.path().join("fromrc").exists());
        submit(&mut session, "echo status=$?");
        session.exp_string("status=126\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit 0");
        exited(&mut session, 0);
    }

    #[test]
    fn invalid_policy_file_exits_with_status_2() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let mut session = policy_session(
            &dir,
            "default deny\nallow everything\n",
            Some("touch fromrc\n"),
        );
        let path = dir.path().join("policy");
        session
            .exp_string(&format!(
                "shellux: policy {}:2: unknown rule kind `everything`; expected `command` or `write`",
                path.display()
            ))
            .unwrap();
        exited(&mut session, 2);
        assert!(!dir.path().join("fromrc").exists());
    }

    #[test]
    fn missing_policy_file_exits_with_status_2() {
        let _pty_test_guard = serialize_pty_test();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let mut session = session_with_policy_path(&dir, &missing, None);
        session
            .exp_string(&format!("shellux: policy {}: ", missing.display()))
            .unwrap();
        exited(&mut session, 2);
    }
}

mod aliases {
    use super::*;

    #[test]
    fn alias_defined_at_the_prompt_expands_only_typed_command_names() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, dir) = session();
        std::fs::write(dir.path().join("sourced"), "greet from-dot\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "alias greet='echo hello'");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "greet world; echo greet");
        assert_no_output(&session.exp_string("hello world\r\n").unwrap());
        session.exp_string("greet\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        // Files sourced with '.' are never alias-expanded.
        submit(&mut session, ". ./sourced; echo status=$?");
        let output = session.exp_string("status=127\r\n").unwrap();
        assert!(!output.contains("hello"), "{output:?}");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "unalias greet");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "greet; echo status=$?");
        session.exp_string("status=127\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
        // History keeps the line as typed, not its expansion.
        let history = std::fs::read_to_string(dir.path().join(".shellux_history")).unwrap();
        assert!(history.contains("greet world; echo greet"), "{history:?}");
        assert!(!history.contains("echo hello world"), "{history:?}");
    }

    #[test]
    fn alias_listing_is_sorted_and_quoted() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "alias b=\"it's\" a='echo a'");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "alias");
        assert_no_output(
            &session
                .exp_string("alias a='echo a'\r\nalias b='it'\\''s'\r\n")
                .unwrap(),
        );
        session.exp_string("$ ").unwrap();
        submit(&mut session, "alias nope; echo status=$?");
        session.exp_string("alias: nope: not found\r\n").unwrap();
        session.exp_string("status=1\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn alias_from_the_rc_file_works_at_the_prompt() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, dir) = {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join(".shelluxrc"),
                "alias rcgreet='echo from-rc'\n",
            )
            .unwrap();
            let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
            command
                .env_clear()
                .env("PS1", "$ ")
                .env("SHELLUX_BANNER", "0")
                .env("PATH", "/usr/bin:/bin")
                .env("TERM", "dumb")
                .env("SHELLUX_SHELL_INTEGRATION", "0")
                .env("SHELLUX_KITTY_KEYBOARD", "0")
                .env("SHELLUX_HIGHLIGHT", "0")
                .env("HOME", dir.path())
                .current_dir(dir.path());
            (spawn_pty(command), dir)
        };
        session.exp_string("$ ").unwrap();
        submit(&mut session, "rcgreet ok");
        assert_no_output(&session.exp_string("from-rc ok\r\n").unwrap());
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
        drop(dir);
    }

    #[test]
    fn alias_expands_in_multiline_continuation_input() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "alias greet='echo hello'");
        session.exp_string("$ ").unwrap();
        session.send_line("if true; then").unwrap();
        session.exp_string("> ").unwrap();
        submit(&mut session, "greet multiline");
        session.exp_string("> ").unwrap();
        submit(&mut session, "fi");
        session.exp_string("\r\nhello multiline\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }

    #[test]
    fn syntax_errors_without_aliases_keep_epsh_diagnostics() {
        let _pty_test_guard = serialize_pty_test();
        let (mut session, _dir) = session();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "alias greet='echo hello'");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "fi");
        session.exp_string("$ ").unwrap();
        submit(&mut session, "echo status=$?");
        session.exp_string("status=2\r\n").unwrap();
        session.exp_string("$ ").unwrap();
        submit(&mut session, "exit");
        exited(&mut session, 0);
    }
}

fn text_between_command_end_and_next_prompt(nulix_ui: Option<&str>) -> String {
    let envs: Vec<(&str, &str)> = nulix_ui
        .map(|value| ("NULIX_UI", value))
        .into_iter()
        .collect();
    prompt_gaps(&envs).1
}

/// Runs `true` at the first prompt and returns the text written before the
/// first primary prompt and between that command's end and the next prompt.
fn prompt_gaps(envs: &[(&str, &str)]) -> (String, String) {
    let _guard = serialize_pty_test();
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellux"));
    command
        .env_clear()
        .env("PS1", "$ ")
        .env("SHELLUX_BANNER", "0")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "dumb")
        .env("HOME", dir.path())
        .env("SHELLUX_HIGHLIGHT", "0")
        .env("SHELLUX_KITTY_KEYBOARD", "0")
        .current_dir(dir.path());
    for (name, value) in envs {
        command.env(name, value);
    }
    let mut session = spawn_pty(command);
    let (before_first, _) = session
        .exp_any(vec![ReadUntil::String(OSC133_A.to_owned())])
        .unwrap();
    expect_sequence(&mut session, OSC133_B);
    session.send_line("true").unwrap();
    expect_sequence(&mut session, OSC133_D0);
    let (between, _) = session
        .exp_any(vec![ReadUntil::String(OSC133_A.to_owned())])
        .unwrap();
    session.send_line("exit").unwrap();
    session.exp_eof().unwrap();
    (before_first, between)
}

/// A fake nulix window control socket: the n-th `ui` query is answered with
/// `modes[n]` (the last mode repeats). Returns the received request lines.
fn fake_nulix_ui_socket(
    path: &std::path::Path,
    modes: &'static [&'static str],
) -> std::sync::Arc<Mutex<Vec<String>>> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let requests = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&requests);
    std::thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { continue };
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            seen.lock().unwrap().push(line);
            let mode = modes[index.min(modes.len() - 1)];
            let reply =
                format!("{{\"v\":1,\"id\":1,\"ok\":true,\"result\":{{\"mode\":\"{mode}\"}}}}\n");
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    requests
}

#[test]
fn nulix_ui_query_lets_the_blank_line_follow_a_runtime_switch() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nulix.sock");
    let requests = fake_nulix_ui_socket(&socket, &["classic", "up"]);
    let socket = socket.to_str().unwrap();
    let (before_first, between) = prompt_gaps(&[("NULIX_SOCKET", socket)]);
    assert!(!before_first.contains('\n'), "{before_first:?}");
    assert!(between.contains('\n'), "{between:?}");
    let requests = requests.lock().unwrap();
    assert!(requests.len() >= 2, "{requests:?}");
    for request in requests.iter() {
        assert_eq!(request, "{\"v\":1,\"id\":1,\"cmd\":\"ui\"}\n");
    }
}

#[test]
fn nulix_ui_query_falls_back_to_nulix_ui_when_the_socket_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("missing.sock");
    let socket = socket.to_str().unwrap();
    let (_, up) = prompt_gaps(&[("NULIX_SOCKET", socket), ("NULIX_UI", "up")]);
    assert!(up.contains('\n'), "{up:?}");
    let (_, plain) = prompt_gaps(&[("NULIX_SOCKET", socket)]);
    assert!(!plain.contains('\n'), "{plain:?}");
}

#[test]
fn nulix_up_mode_prints_a_blank_line_before_each_prompt() {
    let up = text_between_command_end_and_next_prompt(Some("up"));
    assert!(up.contains('\n'), "{up:?}");
    let plain = text_between_command_end_and_next_prompt(None);
    assert!(!plain.contains('\n'), "{plain:?}");
    let other = text_between_command_end_and_next_prompt(Some("classic"));
    assert!(!other.contains('\n'), "{other:?}");
}
