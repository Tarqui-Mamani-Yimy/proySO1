//! Adversarial parser and path-resolution tests for `shellux-vault`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use shellux_vault::{default_path, is_valid_shortcut, parse, vault_header};

// ============================================================================
// Findings (known failures — ignored so default `cargo test` stays green)
// ============================================================================

#[test]
#[ignore = "finding: ### comment lines are misparsed as ## descriptions instead of comments"]
fn triple_hash_comment_misparsed_as_description() {
    let input = "[gt] Git\n### section divider\ngit status\n";
    let (vaults, diagnostics) = parse(input);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    let cmd = &vaults.find("gt").unwrap().commands[0];
    assert_eq!(
        cmd.description, None,
        "a ### comment line should not become a command description"
    );
    assert!(
        cmd.description_lines.is_empty(),
        "a ### comment line should not be recorded in description_lines"
    );
}

#[test]
#[ignore = "finding: [[ ... ]] command is misparsed as an invalid header and drops rest of vault"]
fn double_bracket_command_aborts_rest_of_vault() {
    let input = "[gt] Git\ngit status\n[[ -d .git ]] && git pull\ngit push\n";
    let (vaults, diagnostics) = parse(input);
    let gt = vaults.find("gt").unwrap();
    let runs: Vec<&str> = gt.commands.iter().map(|c| c.run.as_str()).collect();
    assert_eq!(
        runs,
        vec!["git status", "[[ -d .git ]] && git pull", "git push"],
        "diagnostics: {diagnostics:?}"
    );
}

#[test]
#[ignore = "finding: UTF-8 BOM on line 1 breaks the first vault header"]
fn utf8_bom_breaks_first_vault_header() {
    let input = "\u{feff}[gt] Git\ngit status\n";
    let (vaults, diagnostics) = parse(input);
    assert!(
        diagnostics.is_empty(),
        "UTF-8 BOM should be stripped rather than causing diagnostics: {diagnostics:?}"
    );
    let gt = vaults
        .find("gt")
        .expect("first vault should be recognized after a UTF-8 BOM");
    assert_eq!(gt.commands.len(), 1);
    assert_eq!(gt.commands[0].run, "git status");
}

#[test]
#[ignore = "finding: empty ## line erases prior description while retaining its line in description_lines"]
fn empty_double_hash_wipes_previous_description_while_keeping_line() {
    let input = "[gt] Git\n## real description\n##\ngit status\n";
    let (vaults, diagnostics) = parse(input);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    let cmd = &vaults.find("gt").unwrap().commands[0];
    assert!(
        cmd.description.is_some() || cmd.description_lines.is_empty(),
        "description is {:?} but description_lines still claims {:?}",
        cmd.description,
        cmd.description_lines
    );
}

#[test]
#[ignore = "finding: bracket glob command [ab]cmd (no space after ]) is parsed as a new vault header"]
fn glob_command_starting_with_bracket_hijacks_as_vault_header() {
    let input = "[gt] Git\n[ab]cmd --flag\n";
    let (vaults, diagnostics) = parse(input);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    assert!(
        vaults.find("ab").is_none(),
        "[ab]cmd should not create a new vault named 'cmd --flag'"
    );
    assert_eq!(vaults.find("gt").unwrap().commands.len(), 1);
}

// ============================================================================
// Adversarial tests that currently pass (areas attacked that held up)
// ============================================================================

#[test]
fn single_bracket_test_command_and_bare_bracket_preserved() {
    let input = "[srv] Server\n[ -f /etc/hosts ] && echo yes\n[\n";
    let (vaults, diagnostics) = parse(input);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    let runs: Vec<&str> = vaults
        .find("srv")
        .unwrap()
        .commands
        .iter()
        .map(|c| c.run.as_str())
        .collect();
    assert_eq!(runs, vec!["[ -f /etc/hosts ] && echo yes", "["]);
    assert_eq!(vault_header("[ -f x ]"), None);
    assert_eq!(vault_header("["), None);
}

#[test]
fn duplicate_and_invalid_headers_skip_only_their_section() {
    let input = "\
[a] First
cmd1
[a] Duplicate
dropped1
[-bad] Leading dash
dropped2
[] Empty
dropped3
[unclosed
dropped4
[b] Second
cmd2
";
    let (vaults, diagnostics) = parse(input);
    assert_eq!(diagnostics.len(), 4);
    assert_eq!(vaults.iter().count(), 2);
    assert_eq!(vaults.find("a").unwrap().commands.len(), 1);
    assert_eq!(vaults.find("b").unwrap().commands.len(), 1);
    assert_eq!(vaults.find("b").unwrap().commands[0].run, "cmd2");
}

#[test]
fn crlf_unicode_and_shortcut_validation_boundaries() {
    let input = "[a_1.,@%+-] Café 🚀\r\n## descripción café\r\necho 'hola'\r\n";
    let (vaults, diagnostics) = parse(input);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    let v = vaults.find("a_1.,@%+-").unwrap();
    assert_eq!(v.name, "Café 🚀");
    assert_eq!(
        v.commands[0].description.as_deref(),
        Some("descripción café")
    );
    assert_eq!(v.commands[0].run, "echo 'hola'");

    assert!(!is_valid_shortcut(""));
    assert!(!is_valid_shortcut("-"));
    assert!(!is_valid_shortcut("-a"));
    assert!(!is_valid_shortcut("a/b"));
    assert!(!is_valid_shortcut("a b"));
    assert!(!is_valid_shortcut("é"));
    assert!(is_valid_shortcut("a-b_c.d,e@f%g+h"));
}

#[test]
fn default_path_handles_empty_relative_and_missing_vars() {
    let cwd = Path::new("/work");
    assert_eq!(default_path(None, None, cwd), None);
    assert_eq!(
        default_path(Some(OsStr::new("")), Some(OsStr::new("")), cwd),
        None
    );
    assert_eq!(
        default_path(Some(OsStr::new("sub/v")), None, cwd),
        Some((PathBuf::from("/work/sub/v"), true))
    );
    assert_eq!(
        default_path(Some(OsStr::new("")), Some(OsStr::new("relhome")), cwd),
        Some((PathBuf::from("/work/relhome/.shellux_vault"), false))
    );
}

#[test]
fn large_vault_file_parses_quickly() {
    let mut input = String::from("[big] Big\n");
    for i in 0..10_000 {
        input.push_str(&format!("## cmd {i}\necho {i}\n"));
    }
    let (vaults, diagnostics) = parse(&input);
    assert!(diagnostics.is_empty());
    assert_eq!(vaults.find("big").unwrap().commands.len(), 10_000);
}
