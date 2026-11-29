//! Left sidebar of `nulix up`: spaces (one per tab, with its git branch),
//! coding agents running in any pane (each with its logo), and the
//! saved vaults of shellux (`odd/tasks/nulix-sidebar.md`).
//!
//! Layout is pure so it can be unit tested without a GPU: [`layout`] returns
//! the rectangles, text runs and click rows of one frame, and [`hit`] maps a
//! click to the row under it. The probes at the end ([`scan_agents`],
//! [`git_branch`]) read `/proc` and `.git/HEAD` and run on a slow timer, never
//! per frame.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

use nulix::layout::PaneId;

use crate::chrome::{ACCENT, BORDER, CHROME, MUTED, OverlayRect, OverlayText, SURFACE, TEXT};

/// Sidebar width in cell columns.
pub const SIDEBAR_COLS: u32 = 30;
/// Row height as a multiple of the cell height.
pub const ROW_SCALE: f32 = 1.5;
/// Left and right text padding in pixels.
const PAD_X: f32 = 12.0;
/// Space above the first section and below the hide row.
const PAD_Y: f32 = 8.0;
/// Git branch colour of the active space.
const BRANCH: [u8; 3] = [0xC3, 0x9F, 0xEE];

/// Sidebar width in pixels: zero when hidden, or when the window is so
/// narrow that the sidebar would take more than a third of it.
pub fn sidebar_width(visible: bool, cell_width: f32, window_width: u32) -> u32 {
    if !visible {
        return 0;
    }
    let width = (SIDEBAR_COLS as f32 * cell_width).ceil() as u32;
    if width > window_width / 3 { 0 } else { width }
}

/// A coding agent recognised by its process name.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum AgentKind {
    Claude,
    Agy,
    Codex,
    Gemini,
    OpenCode,
}

impl AgentKind {
    /// The agent behind a process name (`/proc/PID/comm`).
    pub fn from_comm(comm: &str) -> Option<Self> {
        match comm {
            "claude" => Some(Self::Claude),
            "agy" | "antigravity" => Some(Self::Agy),
            "codex" => Some(Self::Codex),
            "gemini" => Some(Self::Gemini),
            "opencode" => Some(Self::OpenCode),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Agy => "AGY",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
            Self::OpenCode => "OpenCode",
        }
    }

    #[cfg(test)]
    pub const ALL: [Self; 5] = [
        Self::Claude,
        Self::Agy,
        Self::Codex,
        Self::Gemini,
        Self::OpenCode,
    ];

    /// The tool's logo, a 128x128 RGBA PNG (`assets/agents`, see its NOTICE).
    fn logo_png(self) -> &'static [u8] {
        match self {
            Self::Claude => include_bytes!("../assets/agents/claude.png"),
            Self::Agy => include_bytes!("../assets/agents/agy.png"),
            Self::Codex => include_bytes!("../assets/agents/codex.png"),
            Self::Gemini => include_bytes!("../assets/agents/gemini.png"),
            Self::OpenCode => include_bytes!("../assets/agents/opencode.png"),
        }
    }
}

/// The logo of `kind` as `size`x`size` straight-alpha RGBA, averaged down
/// from the embedded PNG so it stays smooth at any font size.
pub fn logo_rgba(kind: AgentKind, size: u32) -> Option<Vec<u8>> {
    if size == 0 {
        return None;
    }
    let mut reader = png::Decoder::new(std::io::Cursor::new(kind.logo_png()))
        .read_info()
        .ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let (sw, sh) = (info.width as usize, info.height as usize);
    let size = size as usize;
    let mut out = vec![0; size * size * 4];
    for y in 0..size {
        let (y0, y1) = (y * sh / size, ((y + 1) * sh / size).max(y * sh / size + 1));
        for x in 0..size {
            let (x0, x1) = (x * sw / size, ((x + 1) * sw / size).max(x * sw / size + 1));
            // Premultiplied box filter, so transparent pixels add no dark fringe.
            let mut sum = [0u64; 4];
            for sy in y0..y1.min(sh) {
                for sx in x0..x1.min(sw) {
                    let p = &buffer[(sy * sw + sx) * 4..][..4];
                    let a = p[3] as u64;
                    for c in 0..3 {
                        sum[c] += p[c] as u64 * a;
                    }
                    sum[3] += a;
                }
            }
            let count = ((y1.min(sh) - y0) * (x1.min(sw) - x0)).max(1) as u64;
            let o = &mut out[(y * size + x) * 4..][..4];
            for c in 0..3 {
                o[c] = sum[c].checked_div(sum[3]).unwrap_or(0) as u8;
            }
            o[3] = (sum[3] / count) as u8;
        }
    }
    Some(out)
}

/// An agent logo drawn as a `size`-pixel square at (`x`, `y`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayIcon {
    pub kind: AgentKind,
    pub x: f32,
    pub y: f32,
    pub size: f32,
}

/// One space (a tab): its label, git branch and whether it is selected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Space {
    pub label: String,
    pub branch: Option<String>,
    pub active: bool,
}

/// An agent running in pane `pane` of tab `tab`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Agent {
    pub kind: AgentKind,
    pub space: String,
    pub tab: usize,
    pub pane: PaneId,
}

/// One saved vault and its commands, in file order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultGroup {
    pub shortcut: String,
    pub name: String,
    pub commands: Vec<String>,
}

/// What a click on a sidebar row does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SidebarHit {
    Space(usize),
    NewSpace,
    Agent {
        tab: usize,
        pane: PaneId,
    },
    /// Types the saved command into the focused pane without running it.
    Command(String),
    /// Folds or unfolds the whole VAULTS section.
    ToggleVaults,
    /// Opens or closes one vault (by shortcut) to show its commands.
    ToggleVault(String),
    Hide,
}

/// Everything the sidebar draws in one frame.
pub struct Sidebar<'a> {
    pub spaces: &'a [Space],
    pub agents: &'a [Agent],
    pub vaults: &'a [VaultGroup],
    /// The VAULTS section is unfolded.
    pub vaults_open: bool,
    /// Shortcuts of the vaults whose commands are shown; the rest are closed.
    pub open_vaults: &'a BTreeSet<String>,
    /// Sidebar width in pixels (see [`sidebar_width`]).
    pub width: u32,
    pub height: u32,
    pub cell_width: f32,
    pub cell_height: f32,
}

/// Rectangles, text runs and clickable rows (`y0..y1`) of one frame.
#[derive(Debug, Default)]
pub struct SidebarLayout {
    pub rects: Vec<OverlayRect>,
    pub texts: Vec<OverlayText>,
    pub icons: Vec<OverlayIcon>,
    pub hits: Vec<(f32, f32, SidebarHit)>,
}

/// The row under a click at `y`.
pub fn hit(layout: &SidebarLayout, y: f32) -> Option<SidebarHit> {
    layout
        .hits
        .iter()
        .find(|(y0, y1, _)| (*y0..*y1).contains(&y))
        .map(|(_, _, hit)| hit.clone())
}

/// Shortens `text` to `max` characters, ending in `…` when cut.
fn fit(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut short: String = text.chars().take(max - 1).collect();
    short.push('…');
    short
}

struct Painter<'a> {
    out: SidebarLayout,
    width: f32,
    cw: f32,
    line: f32,
    row: f32,
    y: f32,
    /// Rows stop above this line (the hide row lives below it).
    limit: f32,
    view: &'a Sidebar<'a>,
}

impl Painter<'_> {
    fn columns(&self, left: f32) -> usize {
        if self.cw <= 0.0 {
            return 0;
        }
        // The small slack keeps fractional cell widths from losing a column
        // to rounding (a 1-column count at the right edge measures 0.99).
        ((self.width - PAD_X - left) / self.cw + 0.01)
            .max(0.0)
            .floor() as usize
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
        self.out.rects.push(OverlayRect {
            x0,
            y0,
            x1: x1.min(self.width),
            y1,
            color,
        });
    }

    /// Text at pixel `left` in the row starting at `top`, cut to the sidebar.
    fn text(&mut self, left: f32, top: f32, text: &str, color: [u8; 3]) -> f32 {
        let text = fit(text, self.columns(left));
        if text.is_empty() {
            return left;
        }
        let chars = text.chars().count() as f32;
        self.out.texts.push(OverlayText {
            left,
            top: top + ((self.row - self.line) / 2.0).max(0.0).floor(),
            width: (chars + 1.0) * self.cw,
            height: self.line.min(self.row),
            clip: [0, top as i32, self.width as i32, (top + self.row) as i32],
            text,
            color,
        });
        left + chars * self.cw
    }

    /// Starts a new row when it still fits above the limit.
    fn next_row(&mut self) -> Option<f32> {
        (self.y + self.row <= self.limit).then(|| {
            let top = self.y;
            self.y += self.row;
            top
        })
    }

    fn header(&mut self, title: &str) -> bool {
        let Some(top) = self.next_row() else {
            return false;
        };
        self.text(PAD_X, top, title, MUTED);
        true
    }

    fn separator(&mut self) {
        let mid = self.y + (self.row / 2.0).floor();
        if mid + self.row > self.limit {
            return;
        }
        self.rect(PAD_X, mid, self.width - PAD_X, mid + 1.0, BORDER);
        self.y += self.row;
    }

    fn spaces(&mut self) {
        if !self.header("ESPACIOS") {
            return;
        }
        let indent = PAD_X + 2.0 * self.cw;
        for (index, space) in self.view.spaces.iter().enumerate() {
            let rows = if space.branch.is_some() { 2.0 } else { 1.0 };
            if self.y + rows * self.row > self.limit {
                return;
            }
            let top = self.y;
            let bottom = top + rows * self.row;
            if space.active {
                self.rect(0.0, top, self.width, bottom, SURFACE);
                self.rect(0.0, top, 2.0, bottom, ACCENT);
            }
            let (dot, dot_color, label_color) = if space.active {
                ("●", ACCENT, TEXT)
            } else {
                ("·", MUTED, TEXT)
            };
            self.text(PAD_X, top, dot, dot_color);
            self.text(indent, top, &space.label, label_color);
            if let Some(branch) = &space.branch {
                let color = if space.active { BRANCH } else { MUTED };
                self.text(indent, top + self.row, branch, color);
            }
            self.y = bottom;
            self.out.hits.push((top, bottom, SidebarHit::Space(index)));
        }
        if let Some(top) = self.next_row() {
            self.text(PAD_X, top, "+", ACCENT);
            self.text(indent, top, "nuevo espacio", MUTED);
            self.out
                .hits
                .push((top, top + self.row, SidebarHit::NewSpace));
        }
    }

    fn agents(&mut self) {
        if !self.header("AGENTES") {
            return;
        }
        if self.view.agents.is_empty() {
            if let Some(top) = self.next_row() {
                self.text(PAD_X, top, "ninguno abierto", MUTED);
            }
            return;
        }
        for agent in self.view.agents {
            let Some(top) = self.next_row() else { return };
            // The logo, one text line square, centred in the row.
            let size = self.line.min(self.row - 2.0).max(1.0).floor();
            self.out.icons.push(OverlayIcon {
                kind: agent.kind,
                x: PAD_X,
                y: top + ((self.row - size) / 2.0).floor(),
                size,
            });
            let left = PAD_X + (2.0 * self.cw).max(size) + self.cw;
            let end = self.text(left, top, agent.kind.name(), TEXT);
            self.text(end, top, &format!(" · {}", agent.space), MUTED);
            self.out.hits.push((
                top,
                top + self.row,
                SidebarHit::Agent {
                    tab: agent.tab,
                    pane: agent.pane,
                },
            ));
        }
    }

    /// `▾ VAULTS` / `▸ VAULTS  N`, then one foldable row per vault
    /// (`▸ gt Git  3`); only opened vaults list their commands.
    fn vaults(&mut self) {
        let Some(top) = self.next_row() else { return };
        let open = self.view.vaults_open;
        let end = self.text(
            PAD_X,
            top,
            if open { "▾ VAULTS" } else { "▸ VAULTS" },
            MUTED,
        );
        if !open && !self.view.vaults.is_empty() {
            let count = self.view.vaults.len().to_string();
            self.text(end + 2.0 * self.cw, top, &count, BORDER);
        }
        self.out
            .hits
            .push((top, top + self.row, SidebarHit::ToggleVaults));
        if !open {
            return;
        }
        if self.view.vaults.is_empty() {
            if let Some(top) = self.next_row() {
                self.text(PAD_X, top, "sin vaults · vt new", MUTED);
            }
            return;
        }
        let indent = PAD_X + 4.0 * self.cw;
        for vault in self.view.vaults {
            let Some(top) = self.next_row() else { return };
            let expanded = self.view.open_vaults.contains(&vault.shortcut);
            if expanded {
                self.rect(0.0, top, self.width, top + self.row, SURFACE);
            }
            self.text(PAD_X, top, if expanded { "▾" } else { "▸" }, MUTED);
            let end = self.text(PAD_X + 2.0 * self.cw, top, &vault.shortcut, ACCENT);
            // The name is cut with `…` so the right-aligned count always fits.
            let count = vault.commands.len().to_string();
            let count_left = self.width - PAD_X - count.len() as f32 * self.cw;
            let name_left = end + self.cw;
            let room = ((count_left - self.cw - name_left) / self.cw + 0.01).floor();
            if room >= 1.0 {
                self.text(name_left, top, &fit(&vault.name, room as usize), TEXT);
                self.text(count_left, top, &count, MUTED);
            }
            self.out.hits.push((
                top,
                top + self.row,
                SidebarHit::ToggleVault(vault.shortcut.clone()),
            ));
            if !expanded {
                continue;
            }
            for command in &vault.commands {
                let Some(top) = self.next_row() else { return };
                self.text(indent, top, command, MUTED);
                self.out
                    .hits
                    .push((top, top + self.row, SidebarHit::Command(command.clone())));
            }
        }
    }
}

/// Lays the sidebar out: background, the three sections from the top, and
/// the hide row at the bottom. Rows that do not fit are left out.
pub fn layout(view: &Sidebar<'_>) -> SidebarLayout {
    let width = view.width as f32;
    let height = view.height as f32;
    let line = view.cell_height.ceil();
    let row = (view.cell_height * ROW_SCALE).ceil();
    let mut painter = Painter {
        out: SidebarLayout::default(),
        width,
        cw: view.cell_width,
        line,
        row,
        y: PAD_Y,
        limit: (height - PAD_Y - row).max(0.0),
        view,
    };
    if view.width == 0 || view.height == 0 {
        return painter.out;
    }
    painter.rect(0.0, 0.0, width, height, CHROME);
    painter.rect(width - 1.0, 0.0, width, height, BORDER);
    painter.spaces();
    painter.separator();
    painter.agents();
    painter.separator();
    painter.vaults();
    let hide_top = height - PAD_Y - row;
    if hide_top >= PAD_Y {
        painter.text(PAD_X, hide_top, "« ocultar", MUTED);
        let shortcut = if cfg!(target_os = "macos") {
            "Cmd+Shift+B"
        } else {
            "Ctrl+Shift+B"
        };
        let left = width - PAD_X - (shortcut.chars().count() as f32) * view.cell_width;
        if left > PAD_X + 10.0 * view.cell_width {
            painter.text(left, hide_top, shortcut, BORDER);
        }
        painter
            .out
            .hits
            .push((hide_top, hide_top + row, SidebarHit::Hide));
    }
    painter.out
}

/// Agents running in each session, keyed by session id, from `/proc`.
/// Each kind is listed once per session, in [`AgentKind`] order.
#[cfg(target_os = "linux")]
pub fn scan_agents() -> HashMap<i32, Vec<AgentKind>> {
    let mut sessions: HashMap<i32, Vec<AgentKind>> = HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return sessions;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some((comm, session)) = parse_stat(&stat)
            && let Some(kind) = AgentKind::from_comm(comm)
        {
            let kinds = sessions.entry(session).or_default();
            if !kinds.contains(&kind) {
                kinds.push(kind);
                kinds.sort();
            }
        }
    }
    sessions
}

#[cfg(not(target_os = "linux"))]
pub fn scan_agents() -> HashMap<i32, Vec<AgentKind>> {
    HashMap::new()
}

/// `(comm, session)` from a `/proc/PID/stat` line:
/// `pid (comm) state ppid pgrp session ...`; comm may hold spaces or `)`.
pub fn parse_stat(stat: &str) -> Option<(&str, i32)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?;
    let mut fields = stat.get(close + 1..)?.split_whitespace();
    let session = fields.nth(3)?.parse().ok()?;
    Some((comm, session))
}

/// The git branch of `cwd` or its nearest ancestor repository: the branch
/// name, or the first 7 hex digits of a detached HEAD. A `.git` file
/// (worktree or submodule) is followed through its `gitdir:` line.
pub fn git_branch(cwd: &Path) -> Option<String> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            let text = read_small(&dot_git)?;
            let first_line = text.lines().next()?;
            let target_str = first_line.strip_prefix("gitdir:")?.trim();
            if target_str.is_empty() {
                return None;
            }
            let target = PathBuf::from(target_str);
            if target.is_absolute() {
                target
            } else {
                dir.join(target)
            }
        } else {
            continue;
        };
        let head = read_small(&git_dir.join("HEAD"))?;
        return branch_from_head(&head);
    }
    None
}

/// Read at most 4 KiB of a git metadata file (`.git` or `HEAD`), matching
/// `crates/shell/src/prompt.rs`, and keep only its first line.
fn read_small(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_end(&mut bytes)
        .ok()?;
    let first_line = bytes.split(|&b| b == b'\n').next()?;
    let first_line = first_line.strip_suffix(b"\r").unwrap_or(first_line);
    std::str::from_utf8(first_line).ok().map(str::to_owned)
}

fn branch_from_head(head: &str) -> Option<String> {
    let head = head.lines().next()?.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (!branch.is_empty()).then(|| branch.to_owned());
    }
    (head.len() >= 7 && head.bytes().all(|b| b.is_ascii_hexdigit())).then(|| head[..7].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    static NONE_OPEN: BTreeSet<String> = BTreeSet::new();

    fn view<'a>(spaces: &'a [Space], agents: &'a [Agent], vaults: &'a [VaultGroup]) -> Sidebar<'a> {
        Sidebar {
            spaces,
            agents,
            vaults,
            vaults_open: true,
            open_vaults: &NONE_OPEN,
            width: 300,
            height: 800,
            cell_width: 10.0,
            cell_height: 20.0,
        }
    }

    fn texts(layout: &SidebarLayout) -> Vec<&str> {
        layout.texts.iter().map(|t| t.text.as_str()).collect()
    }

    #[test]
    fn sidebar_is_thirty_columns_and_hides_on_narrow_windows() {
        assert_eq!(sidebar_width(true, 10.0, 1200), 300);
        assert_eq!(sidebar_width(false, 10.0, 1200), 0);
        assert_eq!(sidebar_width(true, 10.0, 899), 0);
    }

    #[test]
    fn agents_are_recognised_by_process_name() {
        assert_eq!(AgentKind::from_comm("claude"), Some(AgentKind::Claude));
        assert_eq!(AgentKind::from_comm("agy"), Some(AgentKind::Agy));
        assert_eq!(AgentKind::from_comm("codex"), Some(AgentKind::Codex));
        assert_eq!(AgentKind::from_comm("gemini"), Some(AgentKind::Gemini));
        assert_eq!(AgentKind::from_comm("opencode"), Some(AgentKind::OpenCode));
        assert_eq!(AgentKind::from_comm("bash"), None);
        assert_eq!(AgentKind::from_comm("claude-helper"), None);
    }

    #[test]
    fn proc_stat_yields_comm_and_session_even_with_odd_names() {
        assert_eq!(
            parse_stat("4242 (claude) S 4000 4242 3900 34816 4242 4194560"),
            Some(("claude", 3900))
        );
        assert_eq!(parse_stat("7 (a) b) R 1 7 77 0"), Some(("a) b", 77)));
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn head_gives_the_branch_or_a_short_detached_hash() {
        assert_eq!(
            branch_from_head("ref: refs/heads/feat/x\n"),
            Some("feat/x".into())
        );
        assert_eq!(
            branch_from_head("0123456789abcdef0123456789abcdef01234567\n"),
            Some("0123456".into())
        );
        assert_eq!(branch_from_head("nonsense"), None);
    }

    #[test]
    fn head_rejects_empty_branch_names() {
        assert_eq!(branch_from_head("ref:"), None);
        assert_eq!(branch_from_head("ref:   \n"), None);
        assert_eq!(branch_from_head("ref: refs/heads/\n"), None);
    }

    #[test]
    fn head_uses_only_the_first_line() {
        assert_eq!(
            branch_from_head("ref: refs/heads/main\ngarbage"),
            Some("main".into())
        );
        assert_eq!(
            branch_from_head("0123456789abcdef\ngarbage"),
            Some("0123456".into())
        );
        assert_eq!(branch_from_head("\nref: refs/heads/main\n"), None);
    }

    #[test]
    fn git_branch_uses_first_line_of_git_file_and_bounds_reads() {
        let root =
            std::env::temp_dir().join(format!("nulix-sidebar-git-adv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("worktrees/wt")).unwrap();
        std::fs::create_dir_all(root.join("wt")).unwrap();
        std::fs::write(root.join("worktrees/wt/HEAD"), "ref: refs/heads/feat/y\n").unwrap();
        std::fs::write(
            root.join("wt/.git"),
            "gitdir: ../worktrees/wt\nextra: line\n",
        )
        .unwrap();
        assert_eq!(git_branch(&root.join("wt")), Some("feat/y".into()));

        // A single-line HEAD larger than 4 KiB must be bounded to 4096 bytes.
        std::fs::create_dir_all(root.join("huge/.git")).unwrap();
        let long_head = format!("ref: refs/heads/{}\n", "a".repeat(8192));
        std::fs::write(root.join("huge/.git/HEAD"), long_head).unwrap();
        let bounded = git_branch(&root.join("huge")).unwrap();
        assert!(
            bounded.len() <= 4096,
            "HEAD read was not bounded to 4 KiB: got {} bytes",
            bounded.len()
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn git_branch_walks_up_and_follows_gitdir_files() {
        let root = std::env::temp_dir().join(format!("nulix-sidebar-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("repo/.git")).unwrap();
        std::fs::create_dir_all(root.join("repo/src/deep")).unwrap();
        std::fs::write(root.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(git_branch(&root.join("repo/src/deep")), Some("main".into()));
        std::fs::create_dir_all(root.join("worktrees/wt")).unwrap();
        std::fs::create_dir_all(root.join("wt")).unwrap();
        std::fs::write(root.join("worktrees/wt/HEAD"), "ref: refs/heads/feat/y\n").unwrap();
        std::fs::write(root.join("wt/.git"), "gitdir: ../worktrees/wt\n").unwrap();
        assert_eq!(git_branch(&root.join("wt")), Some("feat/y".into()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn spaces_list_tabs_with_branches_and_a_new_space_row() {
        let spaces = [
            Space {
                label: "so1Shell".into(),
                branch: Some("main".into()),
                active: true,
            },
            Space {
                label: "docs".into(),
                branch: None,
                active: false,
            },
        ];
        let out = layout(&view(&spaces, &[], &[]));
        let t = texts(&out);
        assert_eq!(
            &t[..9],
            [
                "ESPACIOS",
                "●",
                "so1Shell",
                "main",
                "·",
                "docs",
                "+",
                "nuevo espacio",
                "AGENTES"
            ]
        );
        // Row 0 is the header (8..38); the active space takes two rows.
        assert_eq!(hit(&out, 40.0), Some(SidebarHit::Space(0)));
        assert_eq!(hit(&out, 97.0), Some(SidebarHit::Space(0)));
        assert_eq!(hit(&out, 99.0), Some(SidebarHit::Space(1)));
        assert_eq!(hit(&out, 129.0), Some(SidebarHit::NewSpace));
        assert_eq!(hit(&out, 10.0), None);
        // Active space: highlight plus a 2 px accent bar.
        assert!(out.rects.iter().any(|r| r.color == ACCENT && r.x1 == 2.0));
    }

    #[test]
    fn every_agent_logo_decodes_and_scales_to_the_icon_size() {
        for kind in AgentKind::ALL {
            let rgba = logo_rgba(kind, 20).unwrap();
            assert_eq!(rgba.len(), 20 * 20 * 4, "{kind:?}");
            let alpha = |x: usize, y: usize| rgba[(y * 20 + x) * 4 + 3];
            // Corners are transparent and the logo covers part of the square.
            assert_eq!(alpha(0, 0), 0, "{kind:?}");
            assert!(rgba.chunks(4).any(|p| p[3] > 200), "{kind:?}");
        }
        assert_eq!(logo_rgba(AgentKind::Claude, 0), None);
    }

    #[test]
    fn agents_show_logos_or_a_quiet_empty_line() {
        let none = layout(&view(&[], &[], &[]));
        assert!(texts(&none).contains(&"ninguno abierto"));
        let agents = [Agent {
            kind: AgentKind::Claude,
            space: "so1Shell".into(),
            tab: 1,
            pane: PaneId(9),
        }];
        let out = layout(&view(&[], &agents, &[]));
        let t = texts(&out);
        assert!(t.contains(&"Claude") && t.contains(&" · so1Shell"));
        // The logo is an image, one text line square, left of the name.
        let claude = out.texts.iter().find(|t| t.text == "Claude").unwrap();
        assert_eq!(out.icons.len(), 1);
        let icon = out.icons[0];
        assert_eq!(icon.kind, AgentKind::Claude);
        assert_eq!(icon.size, 20.0);
        assert!(icon.x + icon.size < claude.left);
        assert!(icon.y >= claude.top - 1.0 && icon.y + icon.size <= claude.top + 30.0);
        assert_eq!(
            hit(&out, claude.top),
            Some(SidebarHit::Agent {
                tab: 1,
                pane: PaneId(9)
            })
        );
    }

    #[test]
    fn vault_commands_are_clickable_rows_cut_to_the_width() {
        let vaults = [VaultGroup {
            shortcut: "gt".into(),
            name: "Git".into(),
            commands: vec![
                "git status -sb".into(),
                "git log --oneline --graph --decorate --all -50".into(),
            ],
        }];
        let open = BTreeSet::from(["gt".to_owned()]);
        let out = layout(&Sidebar {
            open_vaults: &open,
            ..view(&[], &[], &vaults)
        });
        let t = texts(&out);
        assert!(t.contains(&"gt") && t.contains(&"Git") && t.contains(&"git status -sb"));
        // 300 px less 12 px padding each side and a 4-cell indent: 23 columns.
        assert!(t.contains(&"git log --oneline --gr…"));
        let row = out
            .texts
            .iter()
            .find(|t| t.text == "git status -sb")
            .unwrap();
        assert_eq!(
            hit(&out, row.top),
            Some(SidebarHit::Command("git status -sb".into()))
        );
        let empty = layout(&view(&[], &[], &[]));
        assert!(texts(&empty).contains(&"sin vaults · vt new"));
    }

    #[test]
    fn rows_stop_above_the_hide_row_and_nothing_overflows() {
        let vaults = [VaultGroup {
            shortcut: "gt".into(),
            name: "Git".into(),
            commands: (0..100).map(|i| format!("cmd {i}")).collect(),
        }];
        let open = BTreeSet::from(["gt".to_owned()]);
        let out = layout(&Sidebar {
            open_vaults: &open,
            ..view(&[], &[], &vaults)
        });
        let hide_top = 800.0 - 8.0 - 30.0;
        assert_eq!(hit(&out, hide_top + 1.0), Some(SidebarHit::Hide));
        for (y0, y1, hit) in &out.hits {
            if *hit != SidebarHit::Hide {
                assert!(*y1 <= hide_top, "{y0}..{y1} {hit:?}");
            }
        }
        for text in &out.texts {
            assert!(text.clip[2] <= 300);
        }
        assert!(
            layout(&Sidebar {
                width: 0,
                ..view(&[], &[], &vaults)
            })
            .texts
            .is_empty()
        );
    }

    #[test]
    fn vaults_start_closed_and_open_one_at_a_time() {
        let vaults = [
            VaultGroup {
                shortcut: "gt".into(),
                name: "Git".into(),
                commands: vec!["git status".into(), "git log".into()],
            },
            VaultGroup {
                shortcut: "dk".into(),
                name: "Docker".into(),
                commands: vec!["docker ps".into()],
            },
        ];
        let closed = layout(&view(&[], &[], &vaults));
        let t = texts(&closed);
        assert!(t.contains(&"▾ VAULTS") && t.contains(&"Git") && t.contains(&"Docker"));
        assert!(!t.contains(&"git status") && !t.contains(&"docker ps"));
        // Closed vaults show their command count.
        assert!(t.contains(&"2") && t.contains(&"1"));
        let git = closed.texts.iter().find(|t| t.text == "Git").unwrap();
        assert_eq!(
            hit(&closed, git.top),
            Some(SidebarHit::ToggleVault("gt".into()))
        );
        let open = BTreeSet::from(["dk".to_owned()]);
        let one = layout(&Sidebar {
            open_vaults: &open,
            ..view(&[], &[], &vaults)
        });
        let t = texts(&one);
        assert!(t.contains(&"docker ps") && !t.contains(&"git status"));
        assert!(t.contains(&"▸") && t.contains(&"▾"));
        // A fractional cell width still fits the right-aligned count.
        let fractional = layout(&Sidebar {
            cell_width: 6.2,
            width: sidebar_width(true, 6.2, 4000),
            ..view(&[], &[], &vaults)
        });
        assert!(texts(&fractional).contains(&"2"));
        // A long name is cut so its count still shows.
        let long = [VaultGroup {
            shortcut: "srv".into(),
            name: "Server administration and monitoring".into(),
            commands: vec!["df -h".into(); 3],
        }];
        let t = layout(&view(&[], &[], &long));
        let t = texts(&t);
        assert!(t.contains(&"3"), "{t:?}");
        assert!(
            t.iter()
                .any(|text| text.starts_with("Server") && text.ends_with('…'))
        );
    }

    #[test]
    fn the_vaults_section_folds_to_its_header_with_a_count() {
        let vaults = [VaultGroup {
            shortcut: "gt".into(),
            name: "Git".into(),
            commands: vec!["git status".into()],
        }];
        let folded = layout(&Sidebar {
            vaults_open: false,
            ..view(&[], &[], &vaults)
        });
        let t = texts(&folded);
        assert!(t.contains(&"▸ VAULTS") && t.contains(&"1"));
        assert!(!t.contains(&"Git"));
        let header = folded.texts.iter().find(|t| t.text == "▸ VAULTS").unwrap();
        assert_eq!(hit(&folded, header.top), Some(SidebarHit::ToggleVaults));
    }
}
