//! Adversarial PTY and integration tests for `shellux` (`vt`, aliases, `SHELLUX_POLICY`, and `PS1`).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use rexpect::session::{PtySession, spawn_command};
use tempfile::TempDir;

const PTY_TIMEOUT_MS: u64 = 6_000;
static PTY_LOCK: Mutex<()> = Mutex::new(());

fn lock_pty() -> MutexGuard<'static, ()> {
    PTY_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn spawn_shellux(home: &Path, env_extra: &[(&str, &str)]) -> PtySession {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_shellux"));
    cmd.env("HOME", home)
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("SHELLUX_BANNER", "0")
        .env("SHELLUX_SHELL_INTEGRATION", "0")
        .env("SHELLUX_KITTY_KEYBOARD", "0")
        .env("SHELLUX_HIGHLIGHT", "0")
        .env_remove("SHELLUX_RC")
        .env_remove("SHELLUX_POLICY")
        .env_remove("SHELLUX_VAULT")
        .env_remove("NULIX_SOCKET")
        .env_remove("NULIX_UI");
    for &(k, v) in env_extra {
        cmd.env(k, v);
    }
    let mut session = spawn_command(cmd, Some(PTY_TIMEOUT_MS)).expect("failed to spawn shellux");
    session.process_mut().set_kill_timeout(Some(PTY_TIMEOUT_MS));
    session
}

fn plain(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&strip_ansi_escapes::strip(bytes)).into_owned()
}

fn run_line(session: &mut PtySession, prompt: &str, line: &str) -> String {
    session.send_line(line).expect("failed to send line");
    session.exp_string("\r\n").unwrap_or_else(|err| {
        panic!("timed out waiting for line acceptance after {line:?}: {err}")
    });
    let raw = session
        .exp_string(prompt)
        .unwrap_or_else(|err| panic!("timed out waiting for prompt after {line:?}: {err}"));
    plain(raw.as_bytes())
}

// ============================================================================
// Findings (known failures — ignored so default `cargo test` stays green)
// ============================================================================

#[test]
fn policy_path_command_deny_bypassed_by_non_normalized_paths() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();
    let policy = dir.path().join("policy");
    fs::write(&policy, "default allow\ndeny command /bin/echo\n").unwrap();

    let mut session = spawn_shellux(
        dir.path(),
        &[("PS1", "P> "), ("SHELLUX_POLICY", policy.to_str().unwrap())],
    );
    session.exp_string("P> ").unwrap();

    let direct = run_line(&mut session, "P> ", "/bin/echo BLOCKED_DIRECT");
    assert!(
        direct.contains("denied by policy"),
        "expected /bin/echo to be denied, got: {direct:?}"
    );

    let double_slash = run_line(&mut session, "P> ", "//bin/echo BYPASS_SLASH");
    let dot_segment = run_line(&mut session, "P> ", "/bin/./echo BYPASS_DOT");
    // A relative path resolves against the shell's directory, not the process's.
    let _ = run_line(&mut session, "P> ", "cd /usr");
    let relative = run_line(&mut session, "P> ", "../bin/echo BYPASS_RELATIVE");
    // Every way the policy checks a command sees the normalized path.
    let via_command = run_line(&mut session, "P> ", "command /bin/./echo BYPASS_COMMAND");
    let via_eval = run_line(&mut session, "P> ", "eval '/usr/../bin/echo BYPASS_EVAL'");
    let via_expansion = run_line(&mut session, "P> ", "c=/bin/./echo; $c BYPASS_EXPANSION");
    for (what, out) in [
        ("command", &via_command),
        ("eval", &via_eval),
        ("expansion", &via_expansion),
    ] {
        assert!(
            out.contains("denied by policy"),
            "{what} bypassed the rule: {out:?}"
        );
    }
    let allowed = run_line(&mut session, "P> ", "printf 'ALLOWED%s\\n' _OK");
    let _ = session.send_line("exit");

    assert!(
        relative.contains("denied by policy") && !relative.contains("BYPASS_RELATIVE\r\n"),
        "../bin/echo from /usr bypassed `deny command /bin/echo`: {relative:?}"
    );
    assert!(
        allowed.contains("ALLOWED_OK"),
        "other commands still run: {allowed:?}"
    );

    assert!(
        double_slash.contains("denied by policy"),
        "//bin/echo bypassed `deny command /bin/echo`: {double_slash:?}"
    );
    assert!(
        dot_segment.contains("denied by policy"),
        "/bin/./echo bypassed `deny command /bin/echo`: {dot_segment:?}"
    );
}

#[test]
fn ps1_trailing_backslash_leaks_synthetic_heredoc_delimiter() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();

    let mut session = spawn_shellux(dir.path(), &[("PS1", "PROMPT\\")]);
    let raw = session
        .exp_string("PROMPT")
        .expect("expected prompt prefix");
    let _ = session.send_line("exit");
    let rest = session.exp_eof().unwrap_or_default();
    let full = format!("{}{}", plain(raw.as_bytes()), plain(rest.as_bytes()));

    assert!(
        !full.contains("EPSH_PROMPT_EOF"),
        "internal heredoc delimiter leaked into rendered PS1: {full:?}"
    );
}

#[test]
fn vt_rm_deletes_triple_hash_comment_line() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();
    let vault = dir.path().join("vault");
    fs::write(
        &vault,
        "[gt] Git\n### keep this section comment\ngit status\ngit log\n",
    )
    .unwrap();

    let mut session = spawn_shellux(
        dir.path(),
        &[("PS1", "P> "), ("SHELLUX_VAULT", vault.to_str().unwrap())],
    );
    session.exp_string("P> ").unwrap();
    let out = run_line(&mut session, "P> ", "vt rm gt 1");
    let _ = session.send_line("exit");
    let _ = session.exp_eof();

    assert!(
        out.contains("removed from gt"),
        "unexpected output: {out:?}"
    );
    let contents = fs::read_to_string(&vault).unwrap();
    assert!(
        contents.contains("### keep this section comment"),
        "vt rm deleted a ### comment line; remaining file:\n{contents}"
    );
}

// ============================================================================
// Adversarial tests that currently pass (areas attacked that held up)
// ============================================================================

#[test]
fn ps1_never_executes_command_substitution_backticks_or_nested_subst() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();
    let sentinel = dir.path().join("should_not_exist");
    let ps1 = format!(
        "$(touch {}) `touch {}` ${{x:-$(touch {})}} P> ",
        sentinel.display(),
        sentinel.display(),
        sentinel.display()
    );

    let mut session = spawn_shellux(dir.path(), &[("PS1", &ps1)]);
    session.exp_string("P> ").unwrap();
    let _ = session.send_line("exit");
    let _ = session.exp_eof();

    assert!(
        !sentinel.exists(),
        "PS1 expansion must never execute commands"
    );
}

#[test]
fn policy_blocks_command_and_write_variants_without_creating_files() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();
    let policy = dir.path().join("policy");
    let denied_file = dir.path().join("denied.txt");
    let cmd_redir_file = dir.path().join("cmd_redir.txt");
    fs::write(
        &policy,
        format!(
            "default allow\ndeny command echo\ndeny write {}\n",
            denied_file.display()
        ),
    )
    .unwrap();

    let mut session = spawn_shellux(
        dir.path(),
        &[("PS1", "P> "), ("SHELLUX_POLICY", policy.to_str().unwrap())],
    );
    session.exp_string("P> ").unwrap();

    for cmd in [
        format!("echo hi > {}", cmd_redir_file.display()),
        format!("command echo hi > {}", cmd_redir_file.display()),
        format!("command -p echo hi > {}", cmd_redir_file.display()),
        format!("command -- echo hi > {}", cmd_redir_file.display()),
        "eval 'echo hi'".to_owned(),
        "$(echo hi)".to_owned(),
        "true | echo hi".to_owned(),
        "(echo hi)".to_owned(),
        format!("true > {}", denied_file.display()),
        format!("true >> {}", denied_file.display()),
        format!("true >| {}", denied_file.display()),
        format!("true <> {}", denied_file.display()),
        format!("{{ true; }} > {}", denied_file.display()),
        format!("(true) > {}", denied_file.display()),
        format!("exec 3> {}", denied_file.display()),
        format!("true > {}/./sub/../denied.txt", dir.path().display()),
    ] {
        let out = run_line(&mut session, "P> ", &cmd);
        assert!(
            out.contains("denied by policy"),
            "command {cmd:?} was not denied by policy: {out:?}"
        );
    }

    let _ = session.send_line("exit");
    let _ = session.exp_eof();

    assert!(
        !denied_file.exists(),
        "denied write target should not exist"
    );
    assert!(
        !cmd_redir_file.exists(),
        "denied command must not open its redirections"
    );
}

#[test]
fn alias_recursion_and_trailing_blank_chaining_do_not_loop() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();

    let mut session = spawn_shellux(dir.path(), &[("PS1", "P> ")]);
    session.exp_string("P> ").unwrap();

    run_line(&mut session, "P> ", "alias a='b '");
    run_line(&mut session, "P> ", "alias b='a '");
    let out = run_line(&mut session, "P> ", "a echo OK_REC");
    assert!(
        out.contains("not found"),
        "mutual recursive alias should terminate cleanly: {out:?}"
    );

    run_line(&mut session, "P> ", "alias p='echo '");
    run_line(&mut session, "P> ", "alias q='EXPANDED_ARG'");
    let out = run_line(&mut session, "P> ", "p q");
    assert!(
        out.contains("EXPANDED_ARG"),
        "trailing blank alias should expand next word: {out:?}"
    );

    run_line(&mut session, "P> ", "alias u='echo UNALIAS_STILL_RUNS'");
    let out = run_line(&mut session, "P> ", "unalias u; u");
    assert!(
        out.contains("UNALIAS_STILL_RUNS"),
        "whole line should expand aliases before running: {out:?}"
    );

    let _ = session.send_line("exit");
    let _ = session.exp_eof();
}

#[test]
fn vt_handles_symlinks_readonly_vault_and_duplicate_headers_safely() {
    let _guard = lock_pty();
    let dir = TempDir::new().unwrap();

    // 1. Symlink vault + symlink .bak pointing to a victim file.
    let real_vault = dir.path().join("real.vault");
    let link_vault = dir.path().join("link.vault");
    let victim = dir.path().join("victim.txt");
    let bak_path = dir.path().join("link.vault.bak");
    fs::write(&real_vault, "[gt] Git\ngit status\ngit log\n").unwrap();
    fs::set_permissions(&real_vault, fs::Permissions::from_mode(0o400)).unwrap();
    fs::write(&victim, "DO_NOT_OVERWRITE").unwrap();
    symlink(&real_vault, &link_vault).unwrap();
    symlink(&victim, &bak_path).unwrap();

    let mut session = spawn_shellux(
        dir.path(),
        &[
            ("PS1", "P> "),
            ("SHELLUX_VAULT", link_vault.to_str().unwrap()),
        ],
    );
    session.exp_string("P> ").unwrap();

    let out = run_line(&mut session, "P> ", "vt rm gt 1");
    assert!(out.contains("removed from gt"), "vt rm failed: {out:?}");
    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        "DO_NOT_OVERWRITE",
        "vt rm followed .bak symlink and clobbered victim"
    );
    assert!(
        !fs::symlink_metadata(&bak_path)
            .unwrap()
            .file_type()
            .is_symlink(),
        "vt rm should replace symlink at FILE.bak"
    );
    assert_eq!(
        fs::metadata(&real_vault).unwrap().permissions().mode() & 0o777,
        0o400,
        "vt should preserve 0400 permissions on target vault"
    );
    assert_eq!(
        fs::metadata(&bak_path).unwrap().permissions().mode() & 0o777,
        0o600,
        "backup file should stay writable (0600) even for 0400 vault"
    );

    // 2. Duplicate headers must refuse vt add and vt rm.
    let dup_vault = dir.path().join("dup.vault");
    let dup_orig = "[gt] First\ngit status\n[gt] Second\ngit log\n";
    fs::write(&dup_vault, dup_orig).unwrap();
    run_line(
        &mut session,
        "P> ",
        &format!("SHELLUX_VAULT={}", dup_vault.display()),
    );
    let add_out = run_line(&mut session, "P> ", "vt add gt 'git diff'");
    assert!(
        add_out.contains("duplicate vault headers"),
        "vt add should refuse duplicate headers: {add_out:?}"
    );
    let rm_out = run_line(&mut session, "P> ", "vt rm gt");
    assert!(
        rm_out.contains("duplicate vault headers"),
        "vt rm should refuse duplicate headers: {rm_out:?}"
    );
    assert_eq!(fs::read_to_string(&dup_vault).unwrap(), dup_orig);

    let _ = session.send_line("exit");
    let _ = session.exp_eof();
}
