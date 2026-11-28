//! Saved-command vaults for the interactive shell (`SHELLUX_VAULT`).
//!
//! A vault file groups saved commands into named vaults, each with a
//! user-chosen shortcut. Typing a shortcut in command position and pressing
//! Tab lists that vault's commands (see `crate::completion`); the chosen
//! command replaces the shortcut on the line and is never run automatically.
//!
//! The file is `$SHELLUX_VAULT` when non-empty, else `$HOME/.shellux_vault`.
//! Lines are trimmed, then:
//!
//! - blank lines are ignored;
//! - `[SHORTCUT] NAME` starts a vault (NAME defaults to SHORTCUT); a `[`
//!   followed by whitespace is a command, so `[ -f x ] && ...` can be saved;
//! - `## TEXT` describes the next command;
//! - any other line starting with `#` is a comment;
//! - every other line is a command of the current vault.
//!
//! Problems are reported as `shellux: vault FILE[:LINE]: MESSAGE`; the bad
//! line (or a whole rejected vault) is skipped and the session continues.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use epsh::eval::Shell;

/// One saved command and its optional `## description`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VaultCommand {
    pub(crate) run: String,
    pub(crate) description: Option<String>,
    /// 1-based line of the command.
    pub(crate) line: usize,
    /// 1-based lines of any `##` lines right before it.
    pub(crate) description_lines: Vec<usize>,
}

/// A named group of saved commands reached through its shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Vault {
    pub(crate) shortcut: String,
    pub(crate) name: String,
    /// 1-based line of the `[SHORTCUT] NAME` header.
    pub(crate) line: usize,
    pub(crate) commands: Vec<VaultCommand>,
}

impl Vault {
    /// 1-based line of the last command, or of the header when it has none.
    pub(crate) fn last_line(&self) -> usize {
        self.commands
            .last()
            .map_or(self.line, |command| command.line)
    }
}

/// Every vault of one file, in file order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Vaults {
    vaults: Vec<Vault>,
}

impl Vaults {
    /// The vault whose shortcut is exactly `shortcut`.
    pub(crate) fn find(&self, shortcut: &str) -> Option<&Vault> {
        self.vaults.iter().find(|vault| vault.shortcut == shortcut)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Vault> {
        self.vaults.iter()
    }
}

/// A vault file problem; `line` is 1-based.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Diagnostic {
    pub(crate) line: usize,
    pub(crate) message: String,
}

enum ParseState {
    BeforeAny,
    Open,
    /// Inside a rejected vault: its commands are skipped without diagnostics.
    Skipping,
}

/// Parse a vault file, keeping every valid vault and command.
pub(crate) fn parse(text: &str) -> (Vaults, Vec<Diagnostic>) {
    let mut vaults = Vaults::default();
    let mut diagnostics = Vec::new();
    let mut state = ParseState::BeforeAny;
    let mut description: Option<String> = None;
    let mut description_lines: Vec<usize> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let text = raw.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(rest) = text.strip_prefix("##") {
            description = Some(rest.trim().to_owned()).filter(|rest| !rest.is_empty());
            description_lines.push(line);
            continue;
        }
        if text.starts_with('#') {
            continue;
        }
        if let Some(header) = vault_header(text) {
            description = None;
            description_lines.clear();
            state = match header {
                Ok((shortcut, _)) if vaults.find(shortcut).is_some() => {
                    diagnostics.push(Diagnostic {
                        line,
                        message: format!("duplicate shortcut: {shortcut}"),
                    });
                    ParseState::Skipping
                }
                Ok((shortcut, name)) => {
                    vaults.vaults.push(Vault {
                        shortcut: shortcut.to_owned(),
                        name: name.to_owned(),
                        line,
                        commands: Vec::new(),
                    });
                    ParseState::Open
                }
                Err(message) => {
                    diagnostics.push(Diagnostic { line, message });
                    ParseState::Skipping
                }
            };
            continue;
        }
        let description = description.take();
        let description_lines = std::mem::take(&mut description_lines);
        match state {
            ParseState::Open => {
                let vault = vaults.vaults.last_mut().expect("an open vault exists");
                vault.commands.push(VaultCommand {
                    run: text.to_owned(),
                    description,
                    line,
                    description_lines,
                });
            }
            ParseState::Skipping => {}
            ParseState::BeforeAny => diagnostics.push(Diagnostic {
                line,
                message: String::from("command outside a vault; start one with [SHORTCUT] NAME"),
            }),
        }
    }
    (vaults, diagnostics)
}

/// `[SHORTCUT] NAME`: `None` when the line is a command, `Err` for a bad header.
pub(crate) fn vault_header(text: &str) -> Option<Result<(&str, &str), String>> {
    let rest = text.strip_prefix('[')?;
    if rest.chars().next().is_none_or(char::is_whitespace) {
        return None;
    }
    let Some(close) = rest.find(']') else {
        return Some(Err(String::from("unclosed [ in vault header")));
    };
    let shortcut = &rest[..close];
    if !is_valid_shortcut(shortcut) {
        return Some(Err(format!("invalid shortcut: {shortcut}")));
    }
    let name = rest[close + 1..].trim();
    Some(Ok((
        shortcut,
        if name.is_empty() { shortcut } else { name },
    )))
}

/// Characters that keep a shortcut a plain, unquoted command word.
pub(crate) fn is_shortcut_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ',' | '@' | '%' | '+')
}

/// Non-empty shortcut made of valid characters that does not start with `-`.
pub(crate) fn is_valid_shortcut(shortcut: &str) -> bool {
    !shortcut.is_empty() && !shortcut.starts_with('-') && shortcut.chars().all(is_shortcut_char)
}

/// Where the vault file lives and whether the user named it explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VaultLocation {
    path: PathBuf,
    explicit: bool,
}

impl VaultLocation {
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }
}

fn resolve_from_cwd(shell: &Shell, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        shell.cwd().join(path)
    }
}

/// `$SHELLUX_VAULT` when non-empty, else `$HOME/.shellux_vault` when HOME is non-empty.
/// Relative paths are resolved against the shell's current working directory.
pub(crate) fn location(shell: &Shell) -> Option<VaultLocation> {
    if let Some(path) = shell
        .get_var_bytes("SHELLUX_VAULT")
        .filter(|v| !v.is_empty())
    {
        return Some(VaultLocation {
            path: resolve_from_cwd(shell, path.to_path_buf()),
            explicit: true,
        });
    }
    let home = shell.get_var_bytes("HOME").filter(|v| !v.is_empty())?;
    Some(VaultLocation {
        path: resolve_from_cwd(shell, home.to_path_buf()).join(".shellux_vault"),
        explicit: false,
    })
}

/// File metadata used to notice that the vault file changed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stamp {
    Missing,
    Present {
        modified: Option<SystemTime>,
        len: u64,
        ino: u64,
        ctime: i64,
        ctime_nsec: i64,
    },
    Unreadable(String),
}

fn stamp(location: &VaultLocation) -> Stamp {
    match fs::metadata(&location.path) {
        Ok(metadata) => Stamp::Present {
            modified: metadata.modified().ok(),
            len: metadata.len(),
            ino: metadata.ino(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Stamp::Missing,
        Err(error) => Stamp::Unreadable(error.to_string()),
    }
}

/// The loaded vaults and what they were loaded from.
#[derive(Debug, Default)]
pub(crate) struct VaultFile {
    loaded: Option<(Option<VaultLocation>, Stamp)>,
    vaults: Arc<Vaults>,
}

impl VaultFile {
    pub(crate) fn vaults(&self) -> Arc<Vaults> {
        Arc::clone(&self.vaults)
    }

    /// Reload when the location or the file's metadata changed. Returns the
    /// diagnostics of a reload, ready to print; nothing when unchanged.
    /// `is_command` names shortcuts that are also commands (reported once).
    pub(crate) fn refresh(
        &mut self,
        location: Option<VaultLocation>,
        is_command: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let current = location.as_ref().map_or(Stamp::Missing, stamp);
        if self
            .loaded
            .as_ref()
            .is_some_and(|(loaded, stamp)| *loaded == location && *stamp == current)
        {
            return Vec::new();
        }
        let mut messages = Vec::new();
        let vaults = match &location {
            None => Vaults::default(),
            Some(location) => {
                let file = location.path.display();
                let text = match &current {
                    Stamp::Missing if !location.explicit => Ok(String::new()),
                    Stamp::Missing => Err(io::Error::from(io::ErrorKind::NotFound).to_string()),
                    Stamp::Unreadable(error) => Err(error.clone()),
                    Stamp::Present { .. } => {
                        fs::read_to_string(&location.path).map_err(|error| error.to_string())
                    }
                };
                match text {
                    Ok(text) => {
                        let (vaults, diagnostics) = parse(&text);
                        for diagnostic in diagnostics {
                            messages.push(format!(
                                "shellux: vault {file}:{}: {}",
                                diagnostic.line, diagnostic.message
                            ));
                        }
                        for vault in vaults.iter().filter(|vault| is_command(&vault.shortcut)) {
                            messages.push(format!(
                                "shellux: vault {file}:{}: shortcut {} is also a command; Tab after it lists the vault",
                                vault.line, vault.shortcut
                            ));
                        }
                        vaults
                    }
                    Err(error) => {
                        messages.push(format!("shellux: vault {file}: {error}"));
                        Vaults::default()
                    }
                }
            }
        };
        self.vaults = Arc::new(vaults);
        self.loaded = Some((location, current));
        messages
    }
}

#[cfg(test)]
mod tests {
    use super::{Diagnostic, VaultCommand, VaultFile, VaultLocation, parse};

    fn command(run: &str, description: Option<&str>) -> (String, Option<String>) {
        (run.to_owned(), description.map(str::to_owned))
    }

    fn commands(commands: &[VaultCommand]) -> Vec<(String, Option<String>)> {
        commands
            .iter()
            .map(|command| (command.run.clone(), command.description.clone()))
            .collect()
    }

    #[test]
    fn parses_vaults_shortcuts_descriptions_and_comments() {
        let (vaults, diagnostics) = parse(
            "# my saved commands\n\
             [gt] Git\n\
             ## undo the last commit\n\
             git reset --soft HEAD~1\n\
             \n\
             git log --oneline -20\n\
             [srv] Administracion de Servidores\n\
             [ -f /etc/os-release ] && cat /etc/os-release\n\
             [dk]\n\
             docker ps -a\n",
        );
        assert_eq!(diagnostics, vec![]);
        let git = vaults.find("gt").unwrap();
        assert_eq!(git.name, "Git");
        assert_eq!(git.line, 2);
        assert_eq!(
            commands(&git.commands),
            vec![
                command("git reset --soft HEAD~1", Some("undo the last commit")),
                command("git log --oneline -20", None),
            ]
        );
        let servers = vaults.find("srv").unwrap();
        assert_eq!(servers.name, "Administracion de Servidores");
        assert_eq!(
            commands(&servers.commands),
            vec![command(
                "[ -f /etc/os-release ] && cat /etc/os-release",
                None
            )]
        );
        assert_eq!(vaults.find("dk").unwrap().name, "dk");
        assert!(vaults.find("g").is_none());
    }

    #[test]
    fn bad_lines_are_reported_and_skipped() {
        let (vaults, diagnostics) = parse(
            "echo orphan\n\
             [gt] Git\n\
             git status\n\
             [gt] Again\n\
             git push --force\n\
             [bad/one] Bad\n\
             rm -rf /tmp/x\n\
             [open\n\
             [ok] Fine\n\
             true\n",
        );
        assert_eq!(
            diagnostics,
            vec![
                Diagnostic {
                    line: 1,
                    message: "command outside a vault; start one with [SHORTCUT] NAME".into()
                },
                Diagnostic {
                    line: 4,
                    message: "duplicate shortcut: gt".into()
                },
                Diagnostic {
                    line: 6,
                    message: "invalid shortcut: bad/one".into()
                },
                Diagnostic {
                    line: 8,
                    message: "unclosed [ in vault header".into()
                },
            ]
        );
        assert_eq!(
            commands(&vaults.find("gt").unwrap().commands),
            vec![command("git status", None)]
        );
        assert_eq!(
            commands(&vaults.find("ok").unwrap().commands),
            vec![command("true", None)]
        );
        assert_eq!(vaults.iter().count(), 2);
    }

    #[test]
    fn refresh_reloads_only_on_change_and_reports_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vault");
        let explicit = VaultLocation {
            path: path.clone(),
            explicit: true,
        };
        let default = VaultLocation {
            path: path.clone(),
            explicit: false,
        };
        let mut file = VaultFile::default();

        assert_eq!(
            file.refresh(Some(default.clone()), |_| false),
            Vec::<String>::new()
        );
        let missing = file.refresh(Some(explicit.clone()), |_| false);
        assert_eq!(missing.len(), 1);
        assert!(
            missing[0].starts_with(&format!("shellux: vault {}: ", path.display())),
            "{missing:?}"
        );
        // Unchanged: the missing explicit file is reported once, not per prompt.
        assert_eq!(
            file.refresh(Some(explicit.clone()), |_| false),
            Vec::<String>::new()
        );

        std::fs::write(&path, "[gt] Git\ngit status\n").unwrap();
        let shadow = file.refresh(Some(explicit.clone()), |name| name == "gt");
        assert_eq!(
            shadow,
            vec![format!(
                "shellux: vault {}:1: shortcut gt is also a command; Tab after it lists the vault",
                path.display()
            )]
        );
        assert_eq!(file.vaults().find("gt").unwrap().commands.len(), 1);
        assert_eq!(
            file.refresh(Some(explicit.clone()), |_| true),
            Vec::<String>::new()
        );

        std::fs::write(&path, "[gt] Git\ngit status\ngit diff --stat\n").unwrap();
        assert_eq!(
            file.refresh(Some(explicit), |_| false),
            Vec::<String>::new()
        );
        assert_eq!(file.vaults().find("gt").unwrap().commands.len(), 2);

        assert_eq!(file.refresh(None, |_| false), Vec::<String>::new());
        assert!(file.vaults().find("gt").is_none());
    }

    #[test]
    fn empty_shortcut_header_is_rejected_as_invalid() {
        let (vaults, diagnostics) = parse("[] Empty\necho hi\n");
        assert_eq!(
            diagnostics,
            vec![Diagnostic {
                line: 1,
                message: String::from("invalid shortcut: "),
            }]
        );
        assert_eq!(vaults.iter().count(), 0);
    }

    #[test]
    fn leading_dash_shortcut_header_is_rejected_as_invalid() {
        let (vaults, diagnostics) = parse("[-d] Dash\necho hi\n");
        assert_eq!(
            diagnostics,
            vec![Diagnostic {
                line: 1,
                message: String::from("invalid shortcut: -d"),
            }]
        );
        assert_eq!(vaults.iter().count(), 0);
    }

    #[test]
    fn relative_vault_and_home_paths_resolve_against_shell_cwd() {
        use epsh::eval::Shell;

        let temp = tempfile::tempdir().unwrap();
        let sub = temp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mut shell = Shell::builder().cwd(sub.clone()).env_clear().build();
        shell.set_var("SHELLUX_VAULT", "rel.vault").unwrap();
        assert_eq!(
            super::location(&shell).unwrap().path(),
            sub.join("rel.vault")
        );

        shell.set_var("SHELLUX_VAULT", "").unwrap();
        shell.set_var("HOME", "home_dir").unwrap();
        assert_eq!(
            super::location(&shell).unwrap().path(),
            sub.join("home_dir/.shellux_vault")
        );
    }

    #[test]
    fn refresh_reloads_when_inode_changes_with_identical_mtime_and_len() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vault");
        let loc = VaultLocation {
            path: path.clone(),
            explicit: true,
        };
        std::fs::write(&path, "[gt] Git\necho aaa\n").unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

        let mut file = VaultFile::default();
        assert_eq!(
            file.refresh(Some(loc.clone()), |_| false),
            Vec::<String>::new()
        );
        assert_eq!(
            file.vaults().find("gt").unwrap().commands[0].run,
            "echo aaa"
        );

        // Replace atomically (new inode) with identical byte length and mtime.
        let replacement = temp.path().join("vault.new");
        {
            let f = std::fs::File::create(&replacement).unwrap();
            std::io::Write::write_all(&mut &f, b"[gt] Git\necho bbb\n").unwrap();
            f.set_modified(mtime).unwrap();
        }
        std::fs::rename(&replacement, &path).unwrap();

        assert_eq!(file.refresh(Some(loc), |_| false), Vec::<String>::new());
        assert_eq!(
            file.vaults().find("gt").unwrap().commands[0].run,
            "echo bbb"
        );
    }
}
