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

impl TerminalWindow {
    /// Up-mode sidebar width in pixels for the current window (0 when hidden).
    pub(super) fn sidebar_width(&self) -> u32 {
        self.gpu.as_ref().map_or(0, |gpu| {
            sidebar_px(
                self.ui_mode,
                self.sidebar.visible,
                gpu.cell_width,
                gpu.config.width,
                self.remote.is_some(),
            )
        })
    }

    /// The window area right of the sidebar, where the bars and panes live.
    pub(super) fn chrome_window(&self, width: u32, height: u32, cell_width: f32) -> Rect {
        let left = sidebar_px(
            self.ui_mode,
            self.sidebar.visible,
            cell_width,
            width,
            self.remote.is_some(),
        );
        Rect::new(left, 0, width - left, height)
    }

    /// The sidebar of this frame from the tabs and the last probe results.
    pub(super) fn sidebar_layout(&self) -> sidebar::SidebarLayout {
        let width = self.sidebar_width();
        let (Some(gpu), Some(tabs)) = (self.gpu.as_ref(), self.tabs.as_ref()) else {
            return sidebar::SidebarLayout::default();
        };
        if width == 0 {
            return sidebar::SidebarLayout::default();
        }
        let labels = self.local_tab_labels();
        let active = tabs.active_index();
        let mut spaces = Vec::new();
        let mut agents = Vec::new();
        for (index, tab) in tabs.tabs().iter().enumerate() {
            let label = labels.get(index).cloned().unwrap_or_default();
            let branch = self
                .panes
                .get(&tab.active_pane())
                .and_then(|pane| self.sidebar.branches.get(&pane.cwd).cloned().flatten());
            for layout in tab.layout() {
                for kind in self.sidebar.agents.get(&layout.pane).into_iter().flatten() {
                    agents.push(sidebar::Agent {
                        kind: *kind,
                        space: label.clone(),
                        tab: index,
                        pane: layout.pane,
                    });
                }
            }
            spaces.push(sidebar::Space {
                label,
                branch,
                active: active == Some(index),
            });
        }
        sidebar::layout(&sidebar::Sidebar {
            spaces: &spaces,
            agents: &agents,
            vaults: &self.sidebar.vaults,
            vaults_open: self.sidebar.vaults_open,
            open_vaults: &self.sidebar.open_vaults,
            width,
            height: gpu.config.height,
            cell_width: gpu.cell_width,
            cell_height: gpu.cell_height,
        })
    }

    /// Probes agents per pane, git branches per cwd and the saved vaults;
    /// returns whether anything the sidebar shows changed.
    pub(super) fn refresh_sidebar(&mut self) -> bool {
        let sessions = sidebar::scan_agents();
        let mut agents = BTreeMap::new();
        let mut branches = HashMap::new();
        for (id, pane) in &self.panes {
            if let Some(pid) = pane.pty.process_id() {
                #[cfg(unix)]
                let session = unsafe { libc::getsid(pid as libc::pid_t) };
                #[cfg(not(unix))]
                let session = pid as i32;
                if let Some(kinds) = sessions.get(&session) {
                    agents.insert(*id, kinds.clone());
                }
            }
            branches
                .entry(pane.cwd.clone())
                .or_insert_with(|| sidebar::git_branch(&pane.cwd));
        }
        let vaults = load_vault_groups();
        let changed = agents != self.sidebar.agents
            || branches != self.sidebar.branches
            || vaults != self.sidebar.vaults;
        self.sidebar.agents = agents;
        self.sidebar.branches = branches;
        self.sidebar.vaults = vaults;
        changed
    }

    /// Shows or hides the up-mode sidebar; panes are laid out again.
    pub(super) fn toggle_sidebar(&mut self) {
        self.sidebar.visible = !self.sidebar.visible;
        self.sidebar.refresh_at = None;
        if let Some(gpu) = self.gpu.as_ref() {
            self.resize(gpu.config.width, gpu.config.height);
        }
        self.request_redraw();
    }

    /// Handles a primary press on the sidebar; returns whether it landed there.
    pub(super) fn sidebar_click(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let width = self.sidebar_width();
        let x = self.cursor_position.x;
        if width == 0 || !(0.0..f64::from(width)).contains(&x) {
            return false;
        }
        let layout = self.sidebar_layout();
        match sidebar::hit(&layout, self.cursor_position.y as f32) {
            Some(sidebar::SidebarHit::Space(index)) => {
                self.apply_tab_action(TabAction::Select(index), event_loop);
            }
            Some(sidebar::SidebarHit::NewSpace) => {
                self.apply_tab_action(TabAction::New, event_loop);
            }
            Some(sidebar::SidebarHit::Agent { tab, pane }) => {
                self.apply_tab_action(TabAction::Select(tab), event_loop);
                self.focus_pane_id(pane);
                self.request_redraw();
            }
            Some(sidebar::SidebarHit::Command(text)) => {
                if self.write_focused(text.as_bytes()).is_ok() {
                    self.scroll_focused_to_bottom();
                }
                self.request_redraw();
            }
            Some(sidebar::SidebarHit::ToggleVaults) => {
                self.sidebar.vaults_open = !self.sidebar.vaults_open;
                self.request_redraw();
            }
            Some(sidebar::SidebarHit::ToggleVault(shortcut)) => {
                if !self.sidebar.open_vaults.remove(&shortcut) {
                    self.sidebar.open_vaults.insert(shortcut);
                }
                self.request_redraw();
            }
            Some(sidebar::SidebarHit::Hide) => self.toggle_sidebar(),
            None => {}
        }
        true
    }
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
