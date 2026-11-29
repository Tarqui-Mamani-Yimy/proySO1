//! What the up-mode sidebar shows between probes (agents, branches, vaults),
//! and the vault file loading it uses; the layout lives in `sidebar.rs`.

use super::*;

/// Up-mode sidebar state: whether it is shown, and what the probes found at
/// the last refresh (agents per pane, branch per cwd, saved vaults).
pub(super) struct SidebarState {
    pub(super) visible: bool,
    pub(super) agents: BTreeMap<PaneId, Vec<sidebar::AgentKind>>,
    pub(super) branches: HashMap<PathBuf, Option<String>>,
    pub(super) vaults: Vec<sidebar::VaultGroup>,
    /// The VAULTS section is unfolded (vaults themselves start closed).
    pub(super) vaults_open: bool,
    /// Shortcuts of the vaults opened by a click.
    pub(super) open_vaults: BTreeSet<String>,
    pub(super) refresh_at: Option<Instant>,
}

impl Default for SidebarState {
    fn default() -> Self {
        Self {
            visible: true,
            agents: BTreeMap::new(),
            branches: HashMap::new(),
            vaults: Vec::new(),
            vaults_open: true,
            open_vaults: BTreeSet::new(),
            refresh_at: None,
        }
    }
}

/// How often the sidebar probes `/proc`, `.git/HEAD` and the vault file.
pub(super) const SIDEBAR_REFRESH: Duration = Duration::from_secs(2);

/// Up-mode sidebar width in pixels: `nulix up` in the standalone window only.
pub(super) fn sidebar_px(
    mode: UiMode,
    visible: bool,
    cell_width: f32,
    width: u32,
    remote: bool,
) -> u32 {
    if mode != UiMode::Up || remote {
        return 0;
    }
    sidebar::sidebar_width(visible, cell_width, width)
}

/// The saved vaults shown in the sidebar: the file shellux uses
/// (`$SHELLUX_VAULT`, else `$HOME/.shellux_vault`), parsed by the shared
/// `shellux-vault` crate. A missing or unreadable file shows no vaults; its
/// diagnostics are shellux's to report.
pub(super) fn load_vault_groups() -> Vec<sidebar::VaultGroup> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let vault_env = std::env::var_os("SHELLUX_VAULT");
    let home = std::env::var_os("HOME");
    let Some((path, _)) = shellux_vault::default_path(vault_env.as_deref(), home.as_deref(), &cwd)
    else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .map(|text| vault_groups(&text))
        .unwrap_or_default()
}

pub(super) fn vault_groups(text: &str) -> Vec<sidebar::VaultGroup> {
    let (vaults, _) = shellux_vault::parse(text);
    vaults
        .iter()
        .map(|vault| sidebar::VaultGroup {
            shortcut: vault.shortcut.clone(),
            name: vault.name.clone(),
            commands: vault
                .commands
                .iter()
                .map(|command| command.run.clone())
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_vaults_follow_the_shared_parser_in_file_order() {
        let groups = super::vault_groups(
            "[gt] Git\n## undo\ngit reset --soft HEAD~1\ngit status\n[srv]\nbad [\n[ -f x ] && ls\n",
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(
            (groups[0].shortcut.as_str(), groups[0].name.as_str()),
            ("gt", "Git")
        );
        assert_eq!(
            groups[0].commands,
            ["git reset --soft HEAD~1", "git status"]
        );
        assert_eq!(
            (groups[1].shortcut.as_str(), groups[1].name.as_str()),
            ("srv", "srv")
        );
        assert_eq!(groups[1].commands, ["bad [", "[ -f x ] && ls"]);
    }

    #[test]
    fn sidebar_takes_width_only_in_standalone_up_mode() {
        assert_eq!(super::sidebar_px(UiMode::Up, true, 10.0, 1200, false), 300);
        assert_eq!(super::sidebar_px(UiMode::Up, false, 10.0, 1200, false), 0);
        assert_eq!(super::sidebar_px(UiMode::Up, true, 10.0, 1200, true), 0);
        assert_eq!(
            super::sidebar_px(UiMode::Classic, true, 10.0, 1200, false),
            0
        );
    }
}
