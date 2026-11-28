//! Saved-command vaults for the interactive shell (`SHELLUX_VAULT`).
//!
//! Parsing and path resolution live in `shellux_vault` (shared with `nulix`);
//! this module owns shell-specific file reloading, metadata change detection,
//! and diagnostic formatting.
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
use shellux_vault::{Vaults, default_path, parse};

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

/// `$SHELLUX_VAULT` when non-empty, else `$HOME/.shellux_vault` when HOME is non-empty.
/// Relative paths are resolved against the shell's current working directory.
pub(crate) fn location(shell: &Shell) -> Option<VaultLocation> {
    let vault_env = shell
        .get_var_bytes("SHELLUX_VAULT")
        .map(|v| v.to_os_string());
    let home = shell.get_var_bytes("HOME").map(|v| v.to_os_string());
    let (path, explicit) = default_path(vault_env.as_deref(), home.as_deref(), shell.cwd())?;
    Some(VaultLocation { path, explicit })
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
    use super::{VaultFile, VaultLocation};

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
