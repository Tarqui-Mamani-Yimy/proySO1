//! Window chrome of the nulix window: the tab bar and, in up mode (`nulix up`),
//! the bottom hint bar.
//!
//! Everything here is pure geometry and text layout so it can be unit tested
//! without a GPU: bar heights per [`UiMode`], the pane content rectangle left
//! between the bars, the up-mode tab bar (tab slots with a `×` close button, a
//! `+` new-tab button and the right-aligned `◆ nulix` label), tab-bar
//! hit-testing, and the hint bar with the focused pane's state. Positions are
//! whole cell columns; the renderer multiplies them by the cell width.

use nulix::{
    blocks::PaneActivity,
    layout::{PaneLayout, Rect},
};

/// Which chrome the standalone window draws.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiMode {
    /// Plain `nulix` and `nulix --session`: tab bar only with several tabs.
    Classic,
    /// `nulix up`: always-visible tab bar plus the bottom hint bar.
    Up,
}

/// Up-mode bar background.
pub const CHROME: [u8; 3] = [0x0F, 0x11, 0x16];
/// Up-mode active tab background (the terminal background).
pub const ACTIVE_TAB: [u8; 3] = [0x14, 0x16, 0x1C];
/// Up-mode primary chrome text.
pub const TEXT: [u8; 3] = [0xDC, 0xDC, 0xDC];
/// Up-mode muted chrome text (inactive tabs, hint descriptions).
pub const MUTED: [u8; 3] = [0x8A, 0x90, 0xA0];
/// Up-mode borders and separators.
pub const BORDER: [u8; 3] = [0x2A, 0x2F, 0x3A];
/// Up-mode accent (active tab underline, running dot, brand mark).
pub const ACCENT: [u8; 3] = [0x69, 0xA5, 0xDC];
/// Up-mode block card fill.
pub const SURFACE: [u8; 3] = [0x1B, 0x1E, 0x26];
/// Up-mode border of a card whose command failed (red-tinted [`BORDER`]).
pub const FAILED_BORDER: [u8; 3] = [0x7A, 0x3A, 0x3E];
/// Up-mode success mark (`✓`).
pub const SUCCESS: [u8; 3] = [0x50, 0xC8, 0x78];
/// Up-mode failure mark and exit code (`✗ 1`).
pub const FAILURE: [u8; 3] = [0xF0, 0x6A, 0x6A];
/// Height in pixels of the accent line under the active tab.
pub const ACCENT_LINE_PX: f32 = 2.0;

/// Right-aligned label of the up-mode tab bar.
pub const BRAND_MARK: &str = "◆";
pub const BRAND_NAME: &str = "nulix";

/// Shortcut hints of the bottom bar, in display order: (Linux key, macOS key, description).
/// The macOS keys follow the existing macOS bindings (block output copy stays Ctrl+Shift+O).
// Spelled out (not ⌃⇧) because common monospace fonts lack U+21E7 and a
// first-time viewer reads "Ctrl+Shift" faster. F1 comes first so the help
// hint is the last one dropped on a narrow window.
// The rest of the bindings live in the F1 help, so the bar stays quiet.
const HINTS: [(&str, &str, &str); 3] = [
    ("F1", "F1", "ayuda"),
    ("Ctrl+Shift+D", "Cmd+Shift+D", "dividir"),
    ("Ctrl+Shift+T", "Cmd+Shift+T", "tab"),
];

/// Colour role of a chrome text segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tone {
    Text,
    Muted,
    Accent,
}

impl Tone {
    pub fn color(self) -> [u8; 3] {
        match self {
            Self::Text => TEXT,
            Self::Muted => MUTED,
            Self::Accent => ACCENT,
        }
    }
}

/// One piece of chrome text starting at cell column `col`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Segment {
    pub col: u32,
    pub text: String,
    pub tone: Tone,
}

fn bar_row(cell_height: f32) -> u32 {
    cell_height.ceil().max(1.0) as u32
}

/// Up-mode bar height as a multiple of the cell height, so bar text sits in
/// vertical breathing room instead of filling a bare text row.
pub const UP_BAR_SCALE: f32 = 1.8;
/// Up-mode padding in pixels between the window edges and the pane area.
pub const UP_PAD_X: u32 = 14;
/// Up-mode padding in pixels between each bar and the pane area.
pub const UP_PAD_Y: u32 = 8;

fn up_bar(cell_height: f32) -> u32 {
    (cell_height * UP_BAR_SCALE).ceil().max(1.0) as u32
}

/// Height of the top tab bar: classic shows it only with several tabs.
pub fn top_bar_height(mode: UiMode, tab_count: usize, cell_height: f32) -> u32 {
    match mode {
        UiMode::Classic if tab_count <= 1 => 0,
        UiMode::Classic => bar_row(cell_height),
        UiMode::Up => up_bar(cell_height),
    }
}

/// Height of the bottom hint bar (up mode only).
pub fn bottom_bar_height(mode: UiMode, cell_height: f32) -> u32 {
    match mode {
        UiMode::Classic => 0,
        UiMode::Up => up_bar(cell_height),
    }
}

/// The pane area left between the top and bottom bars. Up mode also keeps
/// [`UP_PAD_X`] pixels from the side edges and [`UP_PAD_Y`] from each bar.
pub fn content_rect(mode: UiMode, window: Rect, tab_count: usize, cell_height: f32) -> Rect {
    let top = top_bar_height(mode, tab_count, cell_height).min(window.height);
    let rest = window.height - top;
    let bottom = bottom_bar_height(mode, cell_height).min(rest);
    let area = Rect::new(
        window.x,
        window.y.saturating_add(top),
        window.width,
        rest - bottom,
    );
    if mode == UiMode::Classic {
        return area;
    }
    let pad_x = UP_PAD_X.min(area.width / 2);
    let pad_y = UP_PAD_Y.min(area.height / 2);
    Rect::new(
        area.x + pad_x,
        area.y + pad_y,
        area.width - 2 * pad_x,
        area.height - 2 * pad_y,
    )
}

/// The text grid of a pane. Up mode gives up one column so half a cell of
/// padding is left on each side for the block card borders; classic mode and
/// hidden panes keep the layout unchanged. `cell_width` is the layout's
/// whole-pixel cell width.
pub fn pane_grid_layout(mode: UiMode, layout: PaneLayout, cell_width: u32) -> PaneLayout {
    if mode == UiMode::Classic || layout.hidden || layout.cols < 2 {
        return layout;
    }
    let cols = layout.cols - 1;
    PaneLayout {
        rect: Rect::new(
            layout.rect.x + cell_width / 2,
            layout.rect.y,
            cols * cell_width,
            layout.rect.height,
        ),
        cols,
        ..layout
    }
}

/// The whole pane area around a text grid from [`pane_grid_layout`].
pub fn pane_frame_rect(mode: UiMode, grid: Rect, cell_width: u32) -> Rect {
    if mode == UiMode::Classic || grid.width == 0 {
        return grid;
    }
    Rect::new(
        grid.x.saturating_sub(cell_width / 2),
        grid.y,
        grid.width + cell_width,
        grid.height,
    )
}

/// One tab of the up-mode tab bar, covering columns `start..end`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabSlot {
    pub start: u32,
    pub end: u32,
    /// The label as drawn (possibly truncated with `…`).
    pub label: String,
    /// Column of the `×` close button.
    pub close_col: u32,
}

/// Column layout of the up-mode tab bar.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UpTabBar {
    pub tabs: Vec<TabSlot>,
    /// Columns `start..end` of the `+` button, when it fits.
    pub plus: Option<(u32, u32)>,
    /// Column of the `◆ nulix` label, when it fits.
    pub brand_col: Option<u32>,
}

/// Columns of a tab slot around its label: padding, space, `×`, padding.
const TAB_EXTRA: u32 = 4;
/// Columns of the `+` button (` + `).
const PLUS_WIDTH: u32 = 3;
/// Columns of `◆ nulix` plus one column of right padding.
const BRAND_WIDTH: u32 = 8;

fn truncate_label(label: &str, max: usize) -> String {
    if label.chars().count() <= max {
        return label.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut text: String = label.chars().take(max - 1).collect();
    text.push('…');
    text
}

/// Largest per-label length cap with which the tabs and `+` fit in `available` columns.
fn label_cap(lengths: &[usize], available: u32) -> Option<usize> {
    let longest = lengths.iter().copied().max().unwrap_or(0);
    (0..=longest).rev().find(|&cap| {
        let tabs: u64 = lengths
            .iter()
            .map(|&len| len.min(cap) as u64 + u64::from(TAB_EXTRA))
            .sum();
        tabs + u64::from(PLUS_WIDTH) <= u64::from(available)
    })
}

/// Lays out the up-mode tab bar in `columns` cell columns. Tabs are sized to
/// their labels; when space runs out the labels shrink (keeping the
/// `◆ nulix` label while every label keeps at least one character), then the
/// label is dropped, and tabs that still cannot fit are left out, so nothing
/// ever overflows the bar.
pub fn up_tab_bar(labels: &[&str], columns: u32) -> UpTabBar {
    let lengths: Vec<usize> = labels.iter().map(|label| label.chars().count()).collect();
    let min_cap = usize::from(lengths.iter().any(|&len| len > 0));
    let with_brand = label_cap(&lengths, columns.saturating_sub(BRAND_WIDTH))
        .filter(|&cap| cap >= min_cap && columns >= BRAND_WIDTH);
    let (cap, brand) = match with_brand {
        Some(cap) => (cap, true),
        None => (label_cap(&lengths, columns).unwrap_or(0), false),
    };
    let mut bar = UpTabBar::default();
    let mut col = 0u32;
    for label in labels {
        let label = truncate_label(label, cap);
        let width = label.chars().count() as u32 + TAB_EXTRA;
        if col + width > columns {
            break;
        }
        bar.tabs.push(TabSlot {
            start: col,
            end: col + width,
            close_col: col + width - 2,
            label,
        });
        col += width;
    }
    if col + PLUS_WIDTH <= columns {
        bar.plus = Some((col, col + PLUS_WIDTH));
    }
    if brand {
        bar.brand_col = Some(columns - BRAND_WIDTH);
    }
    bar
}

/// What a click on the up-mode tab bar does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabBarHit {
    Select(usize),
    Close(usize),
    New,
}

/// Hit-tests cell column `column` of the up-mode tab bar.
pub fn up_tab_bar_hit(bar: &UpTabBar, column: u32) -> Option<TabBarHit> {
    if let Some((index, slot)) = bar
        .tabs
        .iter()
        .enumerate()
        .find(|(_, slot)| (slot.start..slot.end).contains(&column))
    {
        return Some(if column >= slot.close_col {
            TabBarHit::Close(index)
        } else {
            TabBarHit::Select(index)
        });
    }
    bar.plus
        .filter(|(start, end)| (*start..*end).contains(&column))
        .map(|_| TabBarHit::New)
}

/// Cell column under pixel `x`, or `None` outside the bar.
pub fn column_at(x: f64, cell_width: f32, width: u32) -> Option<u32> {
    if !x.is_finite() || x < 0.0 || x >= f64::from(width) || cell_width <= 0.0 {
        return None;
    }
    Some((x / f64::from(cell_width)).floor() as u32)
}

/// Dot and label of the focused pane's state: only a running command counts
/// as busy; a pane without shell integration reads as ready.
pub fn state_label(activity: PaneActivity) -> (&'static str, &'static str) {
    match activity {
        PaneActivity::Running => ("●", "ejecutando"),
        PaneActivity::Idle | PaneActivity::Unknown => ("○", "listo"),
    }
}

pub fn width(text: &str) -> u32 {
    text.chars().count() as u32
}

/// Lays out the bottom hint bar in `columns` cell columns: the pane state on
/// the left, shortcut hints right-aligned. Hints are dropped from the right
/// end until they fit; segments that cannot fit are left out.
pub fn hint_bar(columns: u32, activity: PaneActivity, macos: bool) -> Vec<Segment> {
    let (dot, label) = state_label(activity);
    let running = activity == PaneActivity::Running;
    let mut segments = Vec::new();
    let state = [
        (1, dot, if running { Tone::Accent } else { Tone::Muted }),
        (3, label, if running { Tone::Text } else { Tone::Muted }),
    ];
    for (col, text, tone) in state {
        if col + width(text) <= columns {
            segments.push(Segment {
                col,
                text: text.to_owned(),
                tone,
            });
        }
    }
    let state_end = 3 + width(label);
    let hints: Vec<(&str, &str)> = HINTS
        .iter()
        .map(|(linux, mac, desc)| (if macos { *mac } else { *linux }, *desc))
        .collect();
    let total = |count: usize| -> u32 {
        hints[..count]
            .iter()
            .map(|(key, desc)| width(key) + 1 + width(desc))
            .sum::<u32>()
            + 2 * count.saturating_sub(1) as u32
    };
    let Some(count) = (1..=hints.len())
        .rev()
        .find(|&count| state_end + 2 + total(count) < columns)
    else {
        return segments;
    };
    let mut col = columns - 1 - total(count);
    for (key, desc) in &hints[..count] {
        segments.push(Segment {
            col,
            text: (*key).to_owned(),
            tone: Tone::Text,
        });
        col += width(key) + 1;
        segments.push(Segment {
            col,
            text: (*desc).to_owned(),
            tone: Tone::Muted,
        });
        col += width(desc) + 2;
    }
    segments
}

/// Tab to re-select after closing tab `closed` while tab `active` is
/// selected: `None` when the active tab itself closes (the tab set picks its
/// neighbour), otherwise the previously active tab at its shifted index.
pub fn active_after_closing(closed: usize, active: usize) -> Option<usize> {
    match closed.cmp(&active) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Less => Some(active - 1),
        std::cmp::Ordering::Greater => Some(active),
    }
}

/// A filled chrome rectangle in window pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub color: [u8; 3],
}

/// A chrome text run in window pixels, clipped to `clip` (left, top, right, bottom).
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayText {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub clip: [i32; 4],
    pub text: String,
    pub color: [u8; 3],
}

/// What the up-mode chrome needs to draw one frame.
pub struct UpChrome<'a> {
    pub labels: &'a [String],
    pub active: usize,
    pub activity: PaneActivity,
    pub macos: bool,
    /// Left edge of the bars in pixels (the sidebar width); `width` is the
    /// bars' own width to the right of it.
    pub left: u32,
    pub width: u32,
    pub height: u32,
    pub cell_width: f32,
    pub cell_height: f32,
}

/// Rectangles and text runs of the up-mode tab bar and hint bar.
pub fn up_overlay(chrome: &UpChrome<'_>) -> (Vec<OverlayRect>, Vec<OverlayText>) {
    let full = chrome.width as f32;
    let cw = chrome.cell_width;
    let columns = if cw > 0.0 {
        (full / cw).floor() as u32
    } else {
        0
    };
    let top_h =
        top_bar_height(UiMode::Up, chrome.labels.len(), chrome.cell_height).min(chrome.height);
    let bottom_h = bottom_bar_height(UiMode::Up, chrome.cell_height).min(chrome.height - top_h);
    let bottom_y = (chrome.height - bottom_h) as f32;
    let (top, bottom) = (top_h as f32, bottom_h as f32);
    let mut rects = Vec::new();
    let mut texts = Vec::new();
    let mut rect = |x0: f32, y0: f32, x1: f32, y1: f32, color| {
        rects.push(OverlayRect {
            x0,
            y0,
            x1: x1.min(full),
            y1,
            color,
        });
    };
    // Bars are taller than a text row: centre each run vertically in its bar.
    let line = chrome.cell_height.ceil();
    let mut text = |col: u32, top_y: f32, bar: f32, text: &str, color| {
        texts.push(OverlayText {
            left: col as f32 * cw,
            top: top_y + ((bar - line) / 2.0).max(0.0).floor(),
            width: (width(text) + 1) as f32 * cw,
            height: line.min(bar),
            clip: [0, top_y as i32, chrome.width as i32, (top_y + bar) as i32],
            text: text.to_owned(),
            color,
        });
    };
    if top_h > 0 {
        let labels: Vec<&str> = chrome.labels.iter().map(String::as_str).collect();
        let bar = up_tab_bar(&labels, columns);
        rect(0.0, 0.0, full, top, CHROME);
        rect(0.0, top - 1.0, full, top, BORDER);
        for (index, slot) in bar.tabs.iter().enumerate() {
            let (x0, x1) = (slot.start as f32 * cw, slot.end as f32 * cw);
            let active = index == chrome.active;
            if active {
                rect(x0, 0.0, x1, top, ACTIVE_TAB);
                rect(x0, (top - ACCENT_LINE_PX).max(0.0), x1, top, ACCENT);
            }
            rect(x1 - 1.0, 0.0, x1, top, BORDER);
            let tone = if active { TEXT } else { MUTED };
            text(slot.start + 1, 0.0, top, &slot.label, tone);
            text(slot.close_col, 0.0, top, "×", MUTED);
        }
        if let Some((start, _)) = bar.plus {
            text(start + 1, 0.0, top, "+", TEXT);
        }
        if let Some(col) = bar.brand_col {
            text(col, 0.0, top, BRAND_MARK, ACCENT);
            text(col + 2, 0.0, top, BRAND_NAME, MUTED);
        }
    }
    if bottom_h > 0 {
        rect(0.0, bottom_y, full, bottom_y + bottom, CHROME);
        rect(0.0, bottom_y, full, bottom_y + 1.0, BORDER);
        for segment in hint_bar(columns, chrome.activity, chrome.macos) {
            text(
                segment.col,
                bottom_y,
                bottom,
                &segment.text,
                segment.tone.color(),
            );
        }
    }
    let left = chrome.left as f32;
    if left > 0.0 {
        for rect in &mut rects {
            rect.x0 += left;
            rect.x1 += left;
        }
        for text in &mut texts {
            text.left += left;
            text.clip[0] += chrome.left as i32;
            text.clip[2] += chrome.left as i32;
        }
    }
    (rects, texts)
}

/// Result of a `ui` control request against the window's current mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UiSwitch {
    /// Mode after the request (the current one for a query).
    pub mode: UiMode,
    /// The chrome changed, so every tab must be laid out again.
    pub changed: bool,
    /// Whether the F1 help stays open; it exists only in up mode.
    pub help_open: bool,
}

/// Applies a `ui` request: `None` queries, the current mode again is a no-op.
pub fn switch_ui_mode(current: UiMode, requested: Option<UiMode>, help_open: bool) -> UiSwitch {
    let mode = requested.unwrap_or(current);
    UiSwitch {
        mode,
        changed: mode != current,
        help_open: help_open && mode == UiMode::Up,
    }
}

pub fn ui_mode_from_control(mode: nulix::control::ControlUiMode) -> UiMode {
    match mode {
        nulix::control::ControlUiMode::Up => UiMode::Up,
        nulix::control::ControlUiMode::Classic => UiMode::Classic,
    }
}

pub fn control_ui_mode(mode: UiMode) -> nulix::control::ControlUiMode {
    match mode {
        UiMode::Up => nulix::control::ControlUiMode::Up,
        UiMode::Classic => nulix::control::ControlUiMode::Classic,
    }
}

/// Lays every tab out for `mode`'s chrome in a `window` of whole pixels and
/// returns each pane's grid layout (tab order, pane order). Used on window
/// resize and on a mode switch, whose bars and card inset differ.
pub fn relayout_tabs(
    mode: UiMode,
    tabs: &mut nulix::layout::TabSet,
    window: Rect,
    cell: nulix::layout::CellSize,
    cell_height: f32,
) -> Vec<PaneLayout> {
    let pane_rect = content_rect(mode, window, tabs.tabs().len(), cell_height);
    tabs.resize_all(pane_rect, cell);
    tabs.tabs()
        .iter()
        .flat_map(nulix::layout::Tab::layout)
        .map(|layout| pane_grid_layout(mode, layout, cell.width))
        .collect()
}

/// The once-a-second redraw that advances a running card's `● elapsed` in up
/// mode. Returns whether to redraw now and the next deadline; no deadline
/// (no timer) when nothing visible runs or in classic mode.
pub fn running_tick(
    mode: UiMode,
    any_running: bool,
    now: std::time::Instant,
    deadline: Option<std::time::Instant>,
) -> (bool, Option<std::time::Instant>) {
    if mode != UiMode::Up || !any_running {
        return (false, None);
    }
    let second = std::time::Duration::from_secs(1);
    match deadline {
        Some(due) if now >= due => (true, Some(now + second)),
        Some(due) => (false, Some(due)),
        None => (false, Some(now + second)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn running_blocks_tick_once_per_second_only_in_up_mode() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let second = Duration::from_secs(1);
        // First running frame: no redraw yet, schedule one a second later.
        assert_eq!(
            super::running_tick(UiMode::Up, true, now, None),
            (false, Some(now + second))
        );
        // Not due yet: keep the deadline.
        assert_eq!(
            super::running_tick(UiMode::Up, true, now, Some(now + second)),
            (false, Some(now + second))
        );
        // Due: redraw and schedule the next tick.
        assert_eq!(
            super::running_tick(UiMode::Up, true, now + second, Some(now + second)),
            (true, Some(now + second * 2))
        );
        // Nothing running, or classic mode: no timer at all.
        assert_eq!(
            super::running_tick(UiMode::Up, false, now, Some(now)),
            (false, None)
        );
        assert_eq!(
            super::running_tick(UiMode::Classic, true, now, None),
            (false, None)
        );
    }

    use super::*;

    #[test]
    fn classic_bars_match_the_previous_tab_bar_rule() {
        assert_eq!(top_bar_height(UiMode::Classic, 1, 20.0), 0);
        assert_eq!(top_bar_height(UiMode::Classic, 2, 20.0), 20);
        assert_eq!(bottom_bar_height(UiMode::Classic, 20.0), 0);
        let window = Rect::new(0, 0, 800, 600);
        assert_eq!(content_rect(UiMode::Classic, window, 1, 20.0), window);
        assert_eq!(
            content_rect(UiMode::Classic, window, 3, 20.0),
            Rect::new(0, 20, 800, 580)
        );
    }

    #[test]
    fn up_bars_are_taller_than_a_row_even_with_one_tab() {
        assert_eq!(top_bar_height(UiMode::Up, 1, 19.2), 35);
        assert_eq!(top_bar_height(UiMode::Up, 4, 20.0), 36);
        assert_eq!(bottom_bar_height(UiMode::Up, 19.2), 35);
    }

    #[test]
    fn up_content_is_padded_from_the_window_edges_and_bars() {
        let window = Rect::new(0, 0, 800, 600);
        // 36 px bars, then 14 px side and 8 px top/bottom padding.
        assert_eq!(
            content_rect(UiMode::Up, window, 1, 20.0),
            Rect::new(14, 44, 772, 512)
        );
        assert_eq!(
            content_rect(UiMode::Up, Rect::new(0, 0, 800, 30), 1, 20.0),
            Rect::new(14, 30, 772, 0)
        );
        assert_eq!(
            content_rect(UiMode::Up, Rect::new(0, 0, 20, 10), 1, 20.0),
            Rect::new(10, 10, 0, 0)
        );
    }

    #[test]
    fn up_bar_text_is_centred_vertically_in_its_bar() {
        let labels = vec![String::from("src")];
        let (_, texts) = up_overlay(&UpChrome {
            labels: &labels,
            active: 0,
            activity: PaneActivity::Idle,
            macos: false,
            left: 0,
            width: 800,
            height: 600,
            cell_width: 10.0,
            cell_height: 20.0,
        });
        let tab = texts.iter().find(|t| t.text == "src").unwrap();
        assert_eq!((tab.top, tab.height), (8.0, 20.0));
        let help = texts.iter().find(|t| t.text == "F1").unwrap();
        assert_eq!((help.top, help.height), (564.0 + 8.0, 20.0));
    }

    #[test]
    fn up_tab_bar_sizes_tabs_to_labels_with_close_plus_and_brand() {
        let bar = up_tab_bar(&["src", "docs"], 80);
        assert_eq!(
            bar.tabs,
            vec![
                TabSlot {
                    start: 0,
                    end: 7,
                    label: "src".into(),
                    close_col: 5
                },
                TabSlot {
                    start: 7,
                    end: 15,
                    label: "docs".into(),
                    close_col: 13
                },
            ]
        );
        assert_eq!(bar.plus, Some((15, 18)));
        assert_eq!(bar.brand_col, Some(72));
    }

    #[test]
    fn up_tab_bar_truncates_labels_before_overflowing() {
        // 2 tabs of 10-char labels: natural width 2*14 + 3 + 8 = 39 columns.
        let labels = ["abcdefghij", "klmnopqrst"];
        let bar = up_tab_bar(&labels, 30);
        assert_eq!(bar.brand_col, Some(22));
        assert!(bar.tabs.iter().all(|slot| slot.label.ends_with('…')));
        let (_, plus_end) = bar.plus.unwrap();
        assert!(plus_end <= 22);
        // Too narrow for the brand: it is dropped, tabs and + still fit.
        let bar = up_tab_bar(&labels, 14);
        assert_eq!(bar.brand_col, None);
        assert_eq!(bar.tabs.len(), 2);
        assert!(bar.plus.unwrap().1 <= 14);
        // Far too narrow: whatever is laid out stays inside the bar.
        for columns in 0..40 {
            let bar = up_tab_bar(&labels, columns);
            assert!(bar.tabs.iter().all(|slot| slot.end <= columns));
            assert!(bar.plus.is_none_or(|(_, end)| end <= columns));
            assert!(bar.brand_col.is_none_or(|col| col + 7 <= columns));
        }
    }

    #[test]
    fn up_tab_bar_hits_select_close_and_new() {
        let bar = up_tab_bar(&["src", "docs"], 80);
        assert_eq!(up_tab_bar_hit(&bar, 0), Some(TabBarHit::Select(0)));
        assert_eq!(up_tab_bar_hit(&bar, 4), Some(TabBarHit::Select(0)));
        assert_eq!(up_tab_bar_hit(&bar, 5), Some(TabBarHit::Close(0)));
        assert_eq!(up_tab_bar_hit(&bar, 7), Some(TabBarHit::Select(1)));
        assert_eq!(up_tab_bar_hit(&bar, 13), Some(TabBarHit::Close(1)));
        assert_eq!(up_tab_bar_hit(&bar, 16), Some(TabBarHit::New));
        assert_eq!(up_tab_bar_hit(&bar, 30), None);
        assert_eq!(up_tab_bar_hit(&bar, 74), None);
        assert_eq!(column_at(25.0, 10.0, 800), Some(2));
        assert_eq!(column_at(-1.0, 10.0, 800), None);
        assert_eq!(column_at(800.0, 10.0, 800), None);
    }

    #[test]
    fn state_label_reads_running_only_while_a_command_runs() {
        assert_eq!(state_label(PaneActivity::Running), ("●", "ejecutando"));
        assert_eq!(state_label(PaneActivity::Idle), ("○", "listo"));
        assert_eq!(state_label(PaneActivity::Unknown), ("○", "listo"));
    }

    fn text_of(segments: &[Segment]) -> Vec<&str> {
        segments
            .iter()
            .map(|segment| segment.text.as_str())
            .collect()
    }

    #[test]
    fn hint_bar_shows_state_and_right_aligned_hints() {
        let segments = hint_bar(110, PaneActivity::Running, false);
        assert_eq!(
            text_of(&segments),
            vec![
                "●",
                "ejecutando",
                "F1",
                "ayuda",
                "Ctrl+Shift+D",
                "dividir",
                "Ctrl+Shift+T",
                "tab"
            ]
        );
        assert_eq!(segments[0].tone, Tone::Accent);
        assert_eq!(segments[2].tone, Tone::Text);
        assert_eq!(segments[3].tone, Tone::Muted);
        let last = segments.last().unwrap();
        assert_eq!(last.col + width(&last.text), 109);
        let idle = hint_bar(110, PaneActivity::Unknown, true);
        assert_eq!(
            text_of(&idle)[..6],
            ["○", "listo", "F1", "ayuda", "Cmd+Shift+D", "dividir"]
        );
        assert_eq!(idle[0].tone, Tone::Muted);
    }

    #[test]
    fn hint_bar_drops_hints_from_the_right_end_and_never_overflows() {
        let segments = hint_bar(43, PaneActivity::Idle, false);
        assert_eq!(
            text_of(&segments),
            vec!["○", "listo", "F1", "ayuda", "Ctrl+Shift+D", "dividir"]
        );
        assert_eq!(
            text_of(&hint_bar(10, PaneActivity::Idle, false)),
            ["○", "listo"]
        );
        for columns in 0..120 {
            for segment in hint_bar(columns, PaneActivity::Running, false) {
                assert!(segment.col + width(&segment.text) <= columns);
            }
        }
    }
    #[test]
    fn closing_an_inactive_tab_keeps_the_active_tab_selected() {
        assert_eq!(active_after_closing(2, 2), None);
        assert_eq!(active_after_closing(0, 2), Some(1));
        assert_eq!(active_after_closing(3, 2), Some(2));
    }

    #[test]
    fn up_overlay_draws_both_bars_and_underlines_the_active_tab() {
        let labels = vec!["src".to_owned(), "docs".to_owned()];
        let (rects, texts) = up_overlay(&UpChrome {
            labels: &labels,
            active: 1,
            activity: PaneActivity::Running,
            macos: false,
            left: 0,
            width: 800,
            height: 600,
            cell_width: 10.0,
            cell_height: 20.0,
        });
        let has = |x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]| {
            rects.contains(&OverlayRect {
                x0,
                y0,
                x1,
                y1,
                color,
            })
        };
        assert!(has(0.0, 0.0, 800.0, 36.0, CHROME));
        assert!(has(70.0, 0.0, 150.0, 36.0, ACTIVE_TAB));
        assert!(has(70.0, 34.0, 150.0, 36.0, ACCENT));
        assert!(has(0.0, 564.0, 800.0, 600.0, CHROME));
        assert!(has(0.0, 564.0, 800.0, 565.0, BORDER));
        assert!(rects.iter().all(|rect| rect.y1 <= 36.0 || rect.y0 >= 564.0));
        let find = |text: &str| texts.iter().find(|item| item.text == text).unwrap();
        assert_eq!((find("src").left, find("src").color), (10.0, MUTED));
        assert_eq!((find("docs").left, find("docs").color), (80.0, TEXT));
        assert_eq!(find("+").left, 160.0);
        assert_eq!((find("◆").left, find("◆").color), (720.0, ACCENT));
        assert_eq!((find("ejecutando").top, find("●").color), (572.0, ACCENT));
    }

    fn pane_layout(rect: Rect, cols: u32, rows: u32, hidden: bool) -> PaneLayout {
        PaneLayout {
            pane: nulix::layout::PaneId(7),
            rect,
            cols,
            rows,
            hidden,
        }
    }

    #[test]
    fn classic_pane_grid_is_the_layout_unchanged() {
        let layout = pane_layout(Rect::new(0, 20, 800, 560), 80, 28, false);
        assert_eq!(pane_grid_layout(UiMode::Classic, layout, 10), layout);
        assert_eq!(
            pane_frame_rect(UiMode::Classic, layout.rect, 10),
            layout.rect
        );
    }

    #[test]
    fn up_pane_grid_gives_up_one_column_as_half_a_cell_each_side() {
        let layout = pane_layout(Rect::new(100, 20, 800, 560), 80, 28, false);
        let grid = pane_grid_layout(UiMode::Up, layout, 10);
        assert_eq!(grid.rect, Rect::new(105, 20, 790, 560));
        assert_eq!((grid.cols, grid.rows, grid.pane), (79, 28, layout.pane));
        assert_eq!(pane_frame_rect(UiMode::Up, grid.rect, 10), layout.rect);
        // Hidden panes keep their empty layout.
        let hidden = pane_layout(Rect::new(0, 0, 0, 0), 0, 0, true);
        assert_eq!(pane_grid_layout(UiMode::Up, hidden, 10), hidden);
    }

    #[test]
    fn ui_switch_reports_changes_and_closes_help_outside_up_mode() {
        let query = switch_ui_mode(UiMode::Up, None, true);
        assert_eq!(
            query,
            UiSwitch {
                mode: UiMode::Up,
                changed: false,
                help_open: true
            }
        );
        let same = switch_ui_mode(UiMode::Classic, Some(UiMode::Classic), false);
        assert!(!same.changed);
        assert_eq!(same.mode, UiMode::Classic);
        let up = switch_ui_mode(UiMode::Classic, Some(UiMode::Up), false);
        assert_eq!(
            (up.mode, up.changed, up.help_open),
            (UiMode::Up, true, false)
        );
        let down = switch_ui_mode(UiMode::Up, Some(UiMode::Classic), true);
        assert_eq!(
            (down.mode, down.changed, down.help_open),
            (UiMode::Classic, true, false)
        );
        assert_eq!(
            ui_mode_from_control(nulix::control::ControlUiMode::Up),
            UiMode::Up
        );
        assert_eq!(
            control_ui_mode(UiMode::Classic),
            nulix::control::ControlUiMode::Classic
        );
    }

    #[test]
    fn relayout_for_a_mode_switch_keeps_panes_and_tabs_and_round_trips() {
        use nulix::layout::{CellSize, Direction, TabSet};
        let window = Rect::new(0, 0, 800, 600);
        let cell = CellSize::new(10, 20);
        let mut tabs = TabSet::new(window, cell, 4, 5, 3);
        tabs.active_mut()
            .unwrap()
            .split_focused(Direction::Horizontal)
            .unwrap();
        tabs.add_tab();
        tabs.select(0);
        let tab_ids = tabs.tab_ids();
        let classic = relayout_tabs(UiMode::Classic, &mut tabs, window, cell, 20.0);
        let up = relayout_tabs(UiMode::Up, &mut tabs, window, cell, 20.0);
        let panes = |layouts: &[PaneLayout]| layouts.iter().map(|l| l.pane).collect::<Vec<_>>();
        assert_eq!(panes(&classic), panes(&up));
        assert_eq!(classic.len(), 3);
        assert_eq!(tabs.tab_ids(), tab_ids);
        assert_eq!(tabs.active_index(), Some(0));
        let content = content_rect(UiMode::Up, window, 2, 20.0);
        for (before, after) in classic.iter().zip(&up) {
            // Up adds the hint bar, taller bars, window padding and one
            // column per pane for the card inset, so every grid shrinks.
            assert!(after.rows < before.rows, "{before:?} -> {after:?}");
            assert!(after.cols < before.cols, "{before:?} -> {after:?}");
            assert!(after.rect.x >= content.x);
            assert!(after.rect.x + after.rect.width <= content.x + content.width);
            assert!(after.rect.y >= content.y);
            assert!(after.rect.y + after.rect.height <= content.y + content.height);
        }
        let back = relayout_tabs(UiMode::Classic, &mut tabs, window, cell, 20.0);
        assert_eq!(back, classic);
    }
}
