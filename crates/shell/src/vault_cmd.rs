//! The `vt` builtin: list, create, fill and remove saved-command vaults.
//!
//! `vt` edits the vault file described in `crate::vault` line by line, so
//! comments, blank lines and the order of everything it does not touch are
//! kept. Writes go to a temporary file that replaces the vault file (through
//! a symlink, its target); removals first copy the file to `FILE.bak`. The
//! completer reloads the file before the next prompt, so changes are live.
//! It is registered by the interactive REPL only. The name is not `vault`
//! because that is HashiCorp Vault's command.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use epsh::error::ExitStatus;
use epsh::eval::Shell;
use epsh::shell_bytes::ShellBytes;

use crate::vault::{Vault, Vaults, is_shortcut_char, parse, vault_header};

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
            let command = command_text(words);
            let edited = add_command(&text, find(&vaults, shortcut)?, &command, description)?;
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

/// A word the shell reads back unchanged: bare when safe, else single-quoted.
fn quote_word(word: &str) -> String {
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
    if shortcut.is_empty() || !shortcut.chars().all(is_shortcut_char) {
        return Err(failure(format!(
            "invalid shortcut: {shortcut} (use letters, digits and _ - . , @ % +)"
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

/// Drop command `index` (1-based) and its `##` description line.
fn remove_command(text: &str, vault: &Vault, index: usize) -> String {
    let command = &vault.commands[index - 1];
    lines(text)
        .into_iter()
        .enumerate()
        .filter(|(n, _)| {
            let line = n + 1;
            line != command.line && Some(line) != command.description_line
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

/// Replace the vault file (its symlink target) through a temporary file,
/// keeping its permissions; a new file is private (0600) since saved
/// commands may hold secrets. `backup` first copies the old file to `.bak`.
fn write(path: &Path, text: &str, backup: bool) -> Result<(), Failure> {
    let fail = |error: io::Error| failure(format!("{}: {error}", path.display()));
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => path.to_path_buf(),
        Err(error) => return Err(fail(error)),
    };
    let mode = fs::metadata(&target).map_or(0o600, |metadata| metadata.permissions().mode());
    if backup && target.exists() {
        fs::copy(&target, backup_path(path)).map_err(fail)?;
    }
    let mut temporary = target.as_os_str().to_owned();
    temporary.push(format!(".vt-{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let result = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, &target));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::{add_command, command_text, new_vault, remove_command, remove_vault, show};
    use crate::vault::parse;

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
}
