//! Pure parser and path resolution for saved-command vault files (`SHELLUX_VAULT`).
//!
//! A vault file groups saved commands into named vaults, each with a
//! user-chosen shortcut. The file is `$SHELLUX_VAULT` when non-empty, else
//! `$HOME/.shellux_vault`. Lines are trimmed, then:
//!
//! - blank lines are ignored;
//! - `[SHORTCUT] NAME` starts a vault (NAME defaults to SHORTCUT); a `[`
//!   followed by whitespace is a command, so `[ -f x ] && ...` can be saved;
//! - `## TEXT` describes the next command;
//! - any other line starting with `#` is a comment;
//! - every other line is a command of the current vault.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// One saved command and its optional `## description`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultCommand {
    pub run: String,
    pub description: Option<String>,
    /// 1-based line of the command.
    pub line: usize,
    /// 1-based lines of any `##` lines right before it.
    pub description_lines: Vec<usize>,
}

/// A named group of saved commands reached through its shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vault {
    pub shortcut: String,
    pub name: String,
    /// 1-based line of the `[SHORTCUT] NAME` header.
    pub line: usize,
    pub commands: Vec<VaultCommand>,
}

impl Vault {
    /// 1-based line of the last command, or of the header when it has none.
    pub fn last_line(&self) -> usize {
        self.commands
            .last()
            .map_or(self.line, |command| command.line)
    }
}

/// Every vault of one file, in file order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vaults {
    vaults: Vec<Vault>,
}

impl Vaults {
    /// The vault whose shortcut is exactly `shortcut`.
    pub fn find(&self, shortcut: &str) -> Option<&Vault> {
        self.vaults.iter().find(|vault| vault.shortcut == shortcut)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Vault> {
        self.vaults.iter()
    }
}

/// A vault file problem; `line` is 1-based.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    pub message: String,
}

enum ParseState {
    BeforeAny,
    Open,
    /// Inside a rejected vault: its commands are skipped without diagnostics.
    Skipping,
}

/// Parse a vault file, keeping every valid vault and command.
pub fn parse(text: &str) -> (Vaults, Vec<Diagnostic>) {
    let mut vaults = Vaults::default();
    let mut diagnostics = Vec::new();
    let mut state = ParseState::BeforeAny;
    let mut description: Option<String> = None;
    let mut description_lines: Vec<usize> = Vec::new();
    // A UTF-8 byte order mark (some editors write one) is not part of line 1.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let text = raw.trim();
        if text.is_empty() {
            continue;
        }
        // Exactly `##` describes the next command; `###...` is a comment. An
        // empty `##` keeps the text so far but still belongs to the command.
        if let Some(rest) = text
            .strip_prefix("##")
            .filter(|rest| !rest.starts_with('#'))
        {
            let rest = rest.trim();
            if !rest.is_empty() {
                description = Some(rest.to_owned());
            }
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
///
/// Lines that start like shell commands are commands: `[ ` (the `test`
/// builtin), `[[`, and a `]` followed by more text (a glob such as `[ab]cmd`).
pub fn vault_header(text: &str) -> Option<Result<(&str, &str), String>> {
    let rest = text.strip_prefix('[')?;
    if rest
        .chars()
        .next()
        .is_none_or(|ch| ch.is_whitespace() || ch == '[')
    {
        return None;
    }
    let Some(close) = rest.find(']') else {
        return Some(Err(String::from("unclosed [ in vault header")));
    };
    if rest[close + 1..]
        .chars()
        .next()
        .is_some_and(|ch| !ch.is_whitespace())
    {
        return None;
    }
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
pub fn is_shortcut_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ',' | '@' | '%' | '+')
}

/// Non-empty shortcut made of valid characters that does not start with `-`.
pub fn is_valid_shortcut(shortcut: &str) -> bool {
    !shortcut.is_empty() && !shortcut.starts_with('-') && shortcut.chars().all(is_shortcut_char)
}

fn resolve_from_cwd(cwd: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

/// Resolve the vault file path and whether it was named explicitly:
/// non-empty `SHELLUX_VAULT` (relative to `cwd`), else non-empty `HOME/.shellux_vault`
/// (relative to `cwd`), else `None`.
pub fn default_path(
    vault_env: Option<&OsStr>,
    home: Option<&OsStr>,
    cwd: &Path,
) -> Option<(PathBuf, bool)> {
    if let Some(path) = vault_env.filter(|value| !value.is_empty()) {
        return Some((resolve_from_cwd(cwd, PathBuf::from(path)), true));
    }
    let home = home.filter(|value| !value.is_empty())?;
    Some((
        resolve_from_cwd(cwd, PathBuf::from(home)).join(".shellux_vault"),
        false,
    ))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    use super::{Diagnostic, VaultCommand, default_path, parse};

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
    fn default_path_prefers_explicit_vault_env_and_joins_relative_paths() {
        let cwd = Path::new("/work/sub");
        assert_eq!(
            default_path(
                Some(OsStr::new("/etc/vault")),
                Some(OsStr::new("/home/u")),
                cwd
            ),
            Some((PathBuf::from("/etc/vault"), true))
        );
        assert_eq!(
            default_path(
                Some(OsStr::new("rel.vault")),
                Some(OsStr::new("/home/u")),
                cwd
            ),
            Some((PathBuf::from("/work/sub/rel.vault"), true))
        );
        assert_eq!(
            default_path(Some(OsStr::new("")), Some(OsStr::new("/home/u")), cwd),
            Some((PathBuf::from("/home/u/.shellux_vault"), false))
        );
        assert_eq!(
            default_path(None, Some(OsStr::new("home_dir")), cwd),
            Some((PathBuf::from("/work/sub/home_dir/.shellux_vault"), false))
        );
        assert_eq!(
            default_path(Some(OsStr::new("")), Some(OsStr::new("")), cwd),
            None
        );
        assert_eq!(default_path(None, None, cwd), None);
    }
}
