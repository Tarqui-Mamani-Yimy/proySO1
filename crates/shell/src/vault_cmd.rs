//! The `vt` builtin: list, create, fill and remove saved-command vaults.
//!
//! `vt` edits the vault file described in `crate::vault` line by line, so
//! comments, blank lines and the order of everything it does not touch are
//! kept. Writes go to a temporary file that replaces the vault file (through
//! a symlink, its target); removals first copy the file to `FILE.bak`. The
//! completer reloads the file before the next prompt, so changes are live.
//! It is registered by the interactive REPL only. The name is not `vault`
//! because that is HashiCorp Vault's command.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use epsh::error::ExitStatus;
use epsh::eval::Shell;
use epsh::shell_bytes::ShellBytes;

use shellux_vault::{Vault, Vaults, is_valid_shortcut, parse, vault_header};

const USAGE: &str = "\
usage: vt [list]                       list vaults and their shortcuts
       vt show SHORTCUT                list a vault's numbered commands
       vt new SHORTCUT [NAME...]       create a vault
       vt add [-d TEXT] SHORTCUT COMMAND...
                                       save a command (TEXT describes it)
       vt rm SHORTCUT [N]              remove a vault, or its command N
Type SHORTCUT and press Tab to insert one of its commands.
Quote a COMMAND with pipes or redirections as one argument: vt add gt 'git log | head'
";

/// Register `vt` as a shellux embedder builtin.
pub(crate) fn register(shell: &mut Shell) -> Result<(), String> {
    shell.register_embedder_builtin("vt", |shell, argv| {
        let args = argv
            .iter()
            .skip(1)
            .map(ShellBytes::to_shell_string)
            .collect::<Vec<_>>();
        Ok(vt_builtin(shell, &args))
    })
}

fn write_out(shell: &mut Shell, text: &str) {
    shell.write_stdout(ShellBytes::from_str_lossless(text).as_bytes());
}

fn write_err(shell: &mut Shell, text: &str) {
    shell.write_stderr(ShellBytes::from_str_lossless(text).as_bytes());
}

/// A `vt` failure: the message (without `vt: `) and its exit status.
#[derive(Debug)]
struct Failure {
    status: ExitStatus,
    message: String,
}

fn failure(message: impl Into<String>) -> Failure {
    Failure {
        status: ExitStatus::FAILURE,
        message: message.into(),
    }
}

fn usage_error(message: &str) -> Failure {
    Failure {
        status: ExitStatus::MISUSE,
        message: format!("{message}\n{USAGE}"),
    }
}

fn vt_builtin(shell: &mut Shell, args: &[String]) -> ExitStatus {
    match run(shell, args) {
        Ok(output) => {
            write_out(shell, &output);
            ExitStatus::SUCCESS
        }
        Err(failure) => {
            let message = failure.message.trim_end();
            write_err(shell, &format!("vt: {message}\n"));
            failure.status
        }
    }
}

fn run(shell: &Shell, args: &[String]) -> Result<String, Failure> {
    let (command, rest) = match args.split_first() {
        None => ("list", &[][..]),
        Some((command, rest)) => (command.as_str(), rest),
    };
    if matches!(command, "-h" | "--help" | "help") {
        return Ok(USAGE.to_owned());
    }
    let location = crate::vault::location(shell)
        .ok_or_else(|| failure("no vault file: set SHELLUX_VAULT or HOME"))?;
    let path = location.path();
    let text = read(path)?;
    let vaults = parse(&text).0;
    match command {
        "list" | "ls" => {
            no_more(rest)?;
            Ok(list(&vaults, path))
        }
        "show" => {
            let [shortcut] = rest else {
                return Err(usage_error("show needs one SHORTCUT"));
            };
            Ok(show(find(&vaults, shortcut)?))
        }
        "new" => {
            let Some((shortcut, name)) = rest.split_first() else {
                return Err(usage_error("new needs a SHORTCUT"));
            };
            let edited = new_vault(&text, &vaults, shortcut, &name.join(" "))?;
            write(path, &edited, false)?;
            Ok(format!(
                "created vault {shortcut}; save commands with vt add {shortcut} COMMAND\n"
            ))
        }
        "add" => {
            let (description, rest) = match rest {
                [flag, text, rest @ ..] if flag == "-d" => (Some(text.as_str()), rest),
                [flag] if flag == "-d" => return Err(usage_error("-d needs a TEXT")),
                _ => (None, rest),
            };
            let Some((shortcut, words)) = rest.split_first().filter(|(_, words)| !words.is_empty())
            else {
                return Err(usage_error("add needs a SHORTCUT and a COMMAND"));
            };
            let vault = find(&vaults, shortcut)?;
            reject_duplicate_headers(&text, shortcut, path)?;
            let command = command_text(words);
            let edited = add_command(&text, vault, &command, description)?;
            write(path, &edited, false)?;
            Ok(format!("saved in {shortcut}: {}\n", command.trim()))
        }
        "rm" => {
            let (shortcut, number) = match rest {
                [shortcut] => (shortcut, None),
                [shortcut, number] => (shortcut, Some(number)),
                _ => return Err(usage_error("rm needs a SHORTCUT and an optional N")),
            };
            let vault = find(&vaults, shortcut)?;
            reject_duplicate_headers(&text, shortcut, path)?;
            let (edited, removed) = match number {
                None => (
                    remove_vault(&text, vault),
                    format!(
                        "removed vault {shortcut} ({}, {})",
                        vault.name,
                        count(vault.commands.len())
                    ),
                ),
                Some(number) => {
                    let index = number
                        .parse::<usize>()
                        .ok()
                        .filter(|&n| (1..=vault.commands.len()).contains(&n))
                        .ok_or_else(|| {
                            failure(format!(
                                "{shortcut}: no command {number} (see vt show {shortcut})"
                            ))
                        })?;
                    let command = &vault.commands[index - 1];
                    (
                        remove_command(&text, vault, index),
                        format!("removed from {shortcut}: {}", command.run),
                    )
                }
            };
            write(path, &edited, true)?;
            Ok(format!(
                "{removed}; backup: {}\n",
                backup_path(path).display()
            ))
        }
        other => Err(usage_error(&format!("unknown subcommand: {other}"))),
    }
}

fn no_more(rest: &[String]) -> Result<(), Failure> {
    match rest.first() {
        Some(extra) => Err(usage_error(&format!("unexpected argument: {extra}"))),
        None => Ok(()),
    }
}

fn find<'a>(vaults: &'a Vaults, shortcut: &str) -> Result<&'a Vault, Failure> {
    vaults.find(shortcut).ok_or_else(|| {
        failure(format!(
            "{shortcut}: no such vault (create it with vt new {shortcut} NAME)"
        ))
    })
}

fn reject_duplicate_headers(text: &str, shortcut: &str, path: &Path) -> Result<(), Failure> {
    let has_duplicate = text
        .lines()
        .filter_map(|raw| {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            match vault_header(line) {
                Some(Ok((header_shortcut, _))) if header_shortcut == shortcut => Some(()),
                _ => None,
            }
        })
        .nth(1)
        .is_some();
    if has_duplicate {
        Err(failure(format!(
            "{shortcut}: duplicate vault headers in {}; fix the file first",
            path.display()
        )))
    } else {
        Ok(())
    }
}

/// One argument is saved as typed (so `'a | b'` keeps its pipe); several
/// arguments are joined with each word quoted as needed, so
/// `git commit -m "fix bug"` is saved as `git commit -m 'fix bug'`.
fn command_text(words: &[String]) -> String {
    match words {
        [command] => command.clone(),
        words => words
            .iter()
            .map(|word| quote_word(word))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn is_shell_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn quote_plain(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_-.,/:=@%+^".contains(ch));
    if safe {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// A word the shell reads back unchanged: bare when safe, else single-quoted.
/// `NAME=VALUE` with a valid shell identifier quotes only `VALUE` so prefix
/// assignments keep working.
fn quote_word(word: &str) -> String {
    if let Some((name, value)) = word.split_once('=')
        && is_shell_identifier(name)
    {
        if value.is_empty() {
            return word.to_owned();
        }
        return format!("{name}={}", quote_plain(value));
    }
    quote_plain(word)
}

fn count(commands: usize) -> String {
    match commands {
        1 => String::from("1 command"),
        n => format!("{n} commands"),
    }
}

fn list(vaults: &Vaults, path: &Path) -> String {
    let width = vaults
        .iter()
        .map(|vault| vault.shortcut.chars().count())
        .max()
        .unwrap_or(0);
    let listing = vaults
        .iter()
        .map(|vault| {
            format!(
                "{:<width$}  {} ({})\n",
                vault.shortcut,
                vault.name,
                count(vault.commands.len())
            )
        })
        .collect::<String>();
    if listing.is_empty() {
        format!(
            "no vaults in {}; create one with vt new SHORTCUT NAME\n",
            path.display()
        )
    } else {
        listing
    }
}

fn show(vault: &Vault) -> String {
    let mut out = format!("{} [{}]\n", vault.name, vault.shortcut);
    for (index, command) in vault.commands.iter().enumerate() {
        out.push_str(&format!("{:>3}  {}", index + 1, command.run));
        if let Some(description) = &command.description {
            out.push_str(&format!("  ## {description}"));
        }
        out.push('\n');
    }
    out
}

/// The file as lines that each end in `\n`.
fn lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n')
        .map(|line| {
            if line.ends_with('\n') {
                line.to_owned()
            } else {
                format!("{line}\n")
            }
        })
        .collect()
}

/// Append `[SHORTCUT] NAME`, separated from earlier content by a blank line.
fn new_vault(text: &str, vaults: &Vaults, shortcut: &str, name: &str) -> Result<String, Failure> {
    if !is_valid_shortcut(shortcut) {
        return Err(failure(format!(
            "invalid shortcut: {shortcut} (use letters, digits and _ - . , @ % +; cannot start with -)"
        )));
    }
    if vaults.find(shortcut).is_some() {
        return Err(failure(format!("{shortcut}: vault already exists")));
    }
    let name = name.trim();
    if name.contains('\n') {
        return Err(failure("NAME must be one line"));
    }
    let mut lines = lines(text);
    if lines.last().is_some_and(|line| !line.trim().is_empty()) {
        lines.push(String::from("\n"));
    }
    lines.push(if name.is_empty() || name == shortcut {
        format!("[{shortcut}]\n")
    } else {
        format!("[{shortcut}] {name}\n")
    });
    Ok(lines.concat())
}

/// Insert COMMAND (and its `## TEXT`) after the vault's last command.
fn add_command(
    text: &str,
    vault: &Vault,
    command: &str,
    description: Option<&str>,
) -> Result<String, Failure> {
    let command = command.trim();
    if command.is_empty() {
        return Err(failure("COMMAND is empty"));
    }
    if command.contains('\n') || description.is_some_and(|text| text.contains('\n')) {
        return Err(failure("COMMAND and TEXT must be one line"));
    }
    if command.starts_with('#') || vault_header(command).is_some() {
        return Err(failure(format!(
            "{command}: would be read as a comment or a vault header"
        )));
    }
    let mut lines = lines(text);
    let mut added = Vec::new();
    if let Some(description) = description.map(str::trim).filter(|text| !text.is_empty()) {
        added.push(format!("## {description}\n"));
    }
    added.push(format!("{command}\n"));
    let after = vault.last_line();
    lines.splice(after..after, added);
    Ok(lines.concat())
}

/// Drop the vault's header and every line through its last command.
fn remove_vault(text: &str, vault: &Vault) -> String {
    let mut lines = lines(text);
    lines.drain(vault.line - 1..vault.last_line());
    lines.concat()
}

/// Drop command `index` (1-based) and all `##` description lines before it.
fn remove_command(text: &str, vault: &Vault, index: usize) -> String {
    let command = &vault.commands[index - 1];
    lines(text)
        .into_iter()
        .enumerate()
        .filter(|(n, _)| {
            let line = n + 1;
            line != command.line && !command.description_lines.contains(&line)
        })
        .map(|(_, line)| line)
        .collect()
}

fn read(path: &Path) -> Result<String, Failure> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(failure(format!("{}: {error}", path.display()))),
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut backup = path.as_os_str().to_owned();
    backup.push(".bak");
    PathBuf::from(backup)
}

const MAX_SYMLINK_HOPS: usize = 40;
const MAX_TEMP_ATTEMPTS: u64 = 1024;

/// Follow symlinks up to 40 hops so a dangling symlink yields its final target
/// path; non-symlink paths are returned as is.
fn resolve_target(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for hops in 0..=MAX_SYMLINK_HOPS {
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(error) => return Err(error),
        };
        if !metadata.file_type().is_symlink() {
            return Ok(current);
        }
        if hops == MAX_SYMLINK_HOPS {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        let link = fs::read_link(&current)?;
        current = if link.is_absolute() {
            link
        } else {
            current
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map_or(link.clone(), |parent| parent.join(&link))
        };
    }
    unreachable!("loop returns at hops == MAX_SYMLINK_HOPS")
}

fn temp_path(dest: &Path, counter: u64) -> io::Result<PathBuf> {
    let file_name = dest
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(format!(".vt-{}-{counter}", std::process::id()));
    Ok(match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    })
}

fn create_temp(dest: &Path) -> io::Result<(PathBuf, fs::File)> {
    for counter in 0..MAX_TEMP_ATTEMPTS {
        let path = temp_path(dest, counter)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate temporary file",
    ))
}

fn write_atomic(dest: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let (temporary, mut file) = create_temp(dest)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, dest)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Replace the vault file (its symlink target) through a temporary file,
/// keeping its permission bits; a new file is private (0600) since saved
/// commands may hold secrets. `backup` first writes the old file to `FILE.bak`
/// atomically with mode 0600 (replacing any symlink at `FILE.bak`).
fn write(path: &Path, text: &str, backup: bool) -> Result<(), Failure> {
    let fail = |error: io::Error| failure(format!("{}: {error}", path.display()));
    let target = resolve_target(path).map_err(fail)?;
    let existing_mode = match fs::metadata(&target) {
        Ok(metadata) => Some(metadata.permissions().mode() & 0o7777),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(fail(error)),
    };
    if backup && existing_mode.is_some() {
        let old_bytes = fs::read(&target).map_err(fail)?;
        write_atomic(&backup_path(path), &old_bytes, 0o600).map_err(fail)?;
    }
    let mode = existing_mode.unwrap_or(0o600);
    write_atomic(&target, text.as_bytes(), mode).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::{add_command, command_text, new_vault, remove_command, remove_vault, show};
    use shellux_vault::parse;

    const FILE: &str = "# saved commands\n\
                        [gt] Git\n\
                        ## undo the last commit\n\
                        git reset --soft HEAD~1\n\
                        git status\n\
                        \n\
                        # containers\n\
                        [dk] Docker\n\
                        docker ps -a\n";

    #[test]
    fn new_vault_appends_a_header_and_rejects_bad_or_taken_shortcuts() {
        let vaults = parse(FILE).0;
        let edited = new_vault(FILE, &vaults, "srv", "Servidores").unwrap();
        assert_eq!(edited, format!("{FILE}\n[srv] Servidores\n"));
        assert_eq!(parse(&edited).0.find("srv").unwrap().name, "Servidores");

        assert_eq!(new_vault("", &vaults, "x", "").unwrap(), "[x]\n");
        // A file without a final newline still gets a separate header line.
        assert_eq!(
            new_vault("[a]\necho a", &parse("[a]\necho a").0, "b", "B").unwrap(),
            "[a]\necho a\n\n[b] B\n"
        );
        assert!(new_vault(FILE, &vaults, "gt", "Again").is_err());
        assert!(new_vault(FILE, &vaults, "a/b", "").is_err());
        assert!(new_vault(FILE, &vaults, "", "").is_err());
    }

    #[test]
    fn add_command_goes_after_the_vaults_last_command_with_its_description() {
        let vaults = parse(FILE).0;
        let edited = add_command(
            FILE,
            vaults.find("gt").unwrap(),
            "git log --oneline -20",
            Some("recent history"),
        )
        .unwrap();
        let vaults = parse(&edited).0;
        let git = vaults.find("gt").unwrap();
        let runs = git
            .commands
            .iter()
            .map(|command| command.run.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            runs,
            [
                "git reset --soft HEAD~1",
                "git status",
                "git log --oneline -20"
            ]
        );
        assert_eq!(
            git.commands[2].description.as_deref(),
            Some("recent history")
        );
        assert_eq!(vaults.find("dk").unwrap().commands.len(), 1);
        assert!(edited.contains("# containers\n[dk] Docker\n"));

        // An empty vault takes the command right after its header.
        let empty = "[a] A\n[b] B\n";
        let edited = add_command(empty, parse(empty).0.find("a").unwrap(), "true", None).unwrap();
        assert_eq!(edited, "[a] A\ntrue\n[b] B\n");
    }

    #[test]
    fn add_command_refuses_lines_the_parser_would_not_read_back() {
        let vaults = parse(FILE).0;
        let git = vaults.find("gt").unwrap();
        for command in ["", "   ", "# note", "[x] header", "echo a\necho b"] {
            assert!(
                add_command(FILE, git, command, None).is_err(),
                "{command:?}"
            );
        }
        assert!(add_command(FILE, git, "true", Some("two\nlines")).is_err());
        // `[` followed by a blank is a test command, not a header.
        assert!(add_command(FILE, git, "[ -d .git ] && git status", None).is_ok());
    }

    #[test]
    fn remove_vault_drops_header_through_last_command_and_keeps_the_rest() {
        let vaults = parse(FILE).0;
        let edited = remove_vault(FILE, vaults.find("gt").unwrap());
        assert_eq!(
            edited,
            "# saved commands\n\n# containers\n[dk] Docker\ndocker ps -a\n"
        );
        let edited = remove_vault(FILE, vaults.find("dk").unwrap());
        assert!(parse(&edited).0.find("dk").is_none());
        assert_eq!(parse(&edited).0.find("gt").unwrap().commands.len(), 2);
    }

    #[test]
    fn remove_command_drops_the_command_and_its_description() {
        let vaults = parse(FILE).0;
        let git = vaults.find("gt").unwrap();
        let edited = remove_command(FILE, git, 1);
        assert!(!edited.contains("undo the last commit"));
        let vaults = parse(&edited).0;
        let runs = vaults
            .find("gt")
            .unwrap()
            .commands
            .iter()
            .map(|c| c.run.clone())
            .collect::<Vec<_>>();
        assert_eq!(runs, ["git status"]);
        assert_eq!(
            remove_command(FILE, git, 2).matches("git status").count(),
            0
        );
    }

    #[test]
    fn show_numbers_commands_with_their_descriptions() {
        let vaults = parse(FILE).0;
        assert_eq!(
            show(vaults.find("gt").unwrap()),
            "Git [gt]\n  1  git reset --soft HEAD~1  ## undo the last commit\n  2  git status\n"
        );
    }

    #[test]
    fn several_words_are_quoted_so_the_shell_reads_them_back_unchanged() {
        use epsh::eval::Shell;
        use std::sync::{Arc, Mutex};

        let words = [
            "git", "commit", "-m", "fix bug", "it's", "$HOME", "a*b", "~/x", "",
        ]
        .map(str::to_owned);
        let saved = command_text(&words);
        assert_eq!(
            saved,
            "git commit -m 'fix bug' 'it'\\''s' '$HOME' 'a*b' '~/x' ''"
        );
        let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut shell = Shell::builder()
            .env_clear()
            .stdout_sink(stdout.clone())
            .build();
        shell.run_script(&format!("printf '%s|' {saved}"));
        let printed = String::from_utf8(stdout.lock().unwrap().clone()).unwrap();
        assert_eq!(printed, format!("{}|", words.join("|")));

        // One argument is kept as typed, pipes and quotes included.
        let one = [String::from("git log --oneline | head -5")];
        assert_eq!(command_text(&one), "git log --oneline | head -5");
    }

    #[test]
    fn write_follows_dangling_symlink_and_creates_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("real_vault");
        let mid = temp.path().join("mid_link");
        let link = temp.path().join("link_vault");
        symlink("real_vault", &mid).unwrap();
        symlink("mid_link", &link).unwrap();

        super::write(&link, "[gt] Git\n", false).unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::symlink_metadata(&mid)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "[gt] Git\n");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let loop_a = temp.path().join("loop_a");
        let loop_b = temp.path().join("loop_b");
        symlink(&loop_b, &loop_a).unwrap();
        symlink(&loop_a, &loop_b).unwrap();
        assert!(super::write(&loop_a, "[gt] Git\n", false).is_err());
    }

    #[test]
    fn write_backup_replaces_symlink_and_uses_0600_even_for_readonly_vault() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        let backup = super::backup_path(&vault);
        let victim = temp.path().join("victim");
        std::fs::write(&vault, "[gt] Git\ngit status\ngit diff\n").unwrap();
        std::fs::set_permissions(&vault, std::fs::Permissions::from_mode(0o400)).unwrap();
        std::fs::write(&victim, "keep me\n").unwrap();
        symlink(&victim, &backup).unwrap();

        super::write(&vault, "[gt] Git\ngit status\n", true).unwrap();

        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me\n");
        let backup_meta = std::fs::symlink_metadata(&backup).unwrap();
        assert!(!backup_meta.file_type().is_symlink());
        assert_eq!(backup_meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "[gt] Git\ngit status\ngit diff\n"
        );
        assert_eq!(
            std::fs::metadata(&vault).unwrap().permissions().mode() & 0o777,
            0o400
        );

        // A second removal on the 0400 vault succeeds because .bak is replaced atomically.
        super::write(&vault, "[gt] Git\n", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "[gt] Git\ngit status\n"
        );
    }

    #[test]
    fn write_retries_temp_collision_without_deleting_existing_file() {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        let colliding = super::temp_path(&vault, 0).unwrap();
        std::fs::write(&colliding, "precious\n").unwrap();

        super::write(&vault, "[gt] Git\n", false).unwrap();

        assert_eq!(std::fs::read_to_string(&vault).unwrap(), "[gt] Git\n");
        assert_eq!(std::fs::read_to_string(&colliding).unwrap(), "precious\n");
    }

    #[test]
    fn vt_add_and_rm_reject_shortcut_with_duplicate_headers() {
        use epsh::error::ExitStatus;
        use epsh::eval::Shell;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vault");
        let original = "[gt] Git\ngit status\n[gt] Dup\ngit push --force\n";
        std::fs::write(&path, original).unwrap();
        let mut shell = Shell::builder()
            .cwd(temp.path().to_path_buf())
            .env_clear()
            .build();
        shell
            .set_var("SHELLUX_VAULT", path.to_str().unwrap())
            .unwrap();
        let expected = format!(
            "gt: duplicate vault headers in {}; fix the file first",
            path.display()
        );

        for args in [
            vec!["add", "gt", "git", "diff"],
            vec!["rm", "gt"],
            vec!["rm", "gt", "1"],
        ] {
            let owned = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let err = super::run(&shell, &owned).unwrap_err();
            assert_eq!(err.status, ExitStatus::FAILURE);
            assert_eq!(err.message, expected);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(!super::backup_path(&path).exists());
    }

    #[test]
    fn quote_word_keeps_shell_identifier_prefix_assignments_working() {
        use epsh::eval::Shell;
        use std::sync::{Arc, Mutex};

        let saved = command_text(&["FOO=hello world".into(), "show_foo".into()]);
        assert_eq!(saved, "FOO='hello world' show_foo");
        assert_eq!(
            command_text(&["1FOO=a b".into(), "--opt=a b".into()]),
            "'1FOO=a b' '--opt=a b'"
        );

        let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut shell = Shell::builder()
            .env_clear()
            .stdout_sink(stdout.clone())
            .build();
        shell.run_script(&format!("show_foo() {{ printf '%s' \"$FOO\"; }}; {saved}"));
        let printed = String::from_utf8(stdout.lock().unwrap().clone()).unwrap();
        assert_eq!(printed, "hello world");
    }

    #[test]
    fn remove_command_drops_all_consecutive_description_lines() {
        let text = "[gt] Git\n## stale\n## real\ngit status\ngit diff\n";
        let vaults = parse(text).0;
        let edited = remove_command(text, vaults.find("gt").unwrap(), 1);
        assert_eq!(edited, "[gt] Git\ngit diff\n");
        let parsed = parse(&edited).0;
        let git = parsed.find("gt").unwrap();
        assert_eq!(git.commands.len(), 1);
        assert_eq!(git.commands[0].run, "git diff");
        assert_eq!(git.commands[0].description, None);
    }

    #[test]
    fn new_vault_rejects_leading_dash_shortcut() {
        let err = new_vault("", &shellux_vault::Vaults::default(), "-d", "Dash").unwrap_err();
        assert!(
            err.message.contains("invalid shortcut: -d"),
            "{}",
            err.message
        );
    }

    #[test]
    fn resolve_target_allows_40_symlink_hops_and_rejects_41() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        for i in 0..41 {
            symlink(format!("l{}", i + 1), temp.path().join(format!("l{i}"))).unwrap();
        }
        // l1 -> ... -> l40 -> l41 is 40 hops; l41 does not exist yet so it resolves.
        let forty = super::resolve_target(&temp.path().join("l1")).unwrap();
        assert_eq!(forty.file_name().unwrap(), "l41");

        // l0 -> ... -> l40 -> l41 is 41 hops; rejected with ELOOP.
        let err = super::resolve_target(&temp.path().join("l0")).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
    }
}
