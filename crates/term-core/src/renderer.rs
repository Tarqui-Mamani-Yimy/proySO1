//! Renderer-independent grid layout, terminal color conversion, and kitty image quad projection.
use crate::{
    blocks::{Block, BlockList, BlockState, BlockTimes, GridAnchor, GridScreen},
    model::{CellColor, VisibleCell},
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderCell {
    pub character: char,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub bold: bool,
    pub cursor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockViewport {
    pub evicted_rows: u64,
    pub history_size: usize,
    pub display_offset: usize,
    pub first_visible_line: Option<i64>,
    pub screen_lines: usize,
    pub alternate_screen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockDecorationColor {
    Accent,
    Success,
    Failure,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockDecoration {
    pub block_id: u64,
    pub marker_row: usize,
    pub separator_row: Option<usize>,
    pub color: BlockDecorationColor,
}

/// Absolute primary lines `first..end` shown by `viewport`, or `None` when
/// blocks are not drawn (alternate screen or an empty grid).
fn visible_line_range(viewport: BlockViewport) -> Option<(u64, u64)> {
    if viewport.alternate_screen || viewport.screen_lines == 0 {
        return None;
    }
    let first_line = viewport.first_visible_line.map_or_else(
        || {
            viewport.evicted_rows.saturating_add(
                viewport
                    .history_size
                    .saturating_sub(viewport.display_offset) as u64,
            )
        },
        |line| line.max(0) as u64,
    );
    Some((
        first_line,
        first_line.saturating_add(viewport.screen_lines as u64),
    ))
}

/// The decoration colour of a block's state, shared by the classic markers
/// and the `nulix up` cards.
pub fn block_decoration_color(block: &Block) -> BlockDecorationColor {
    match block.state {
        BlockState::Prompt | BlockState::Input | BlockState::Running => {
            BlockDecorationColor::Accent
        }
        BlockState::Finished if block.exit_status == Some(0) => BlockDecorationColor::Success,
        BlockState::Finished if block.exit_status.is_some_and(|status| status != 0) => {
            BlockDecorationColor::Failure
        }
        BlockState::Finished => BlockDecorationColor::Accent,
        BlockState::Cancelled => BlockDecorationColor::Muted,
    }
}

fn primary_line(anchor: Option<GridAnchor>) -> Option<GridAnchor> {
    anchor.filter(|anchor| anchor.screen == GridScreen::Primary && anchor.line >= 0)
}

/// Purely projects block anchors into viewport-relative overlay decorations.
/// The VT grid remains authoritative and is never modified.
pub fn project_block_decorations(
    blocks: &BlockList,
    viewport: BlockViewport,
) -> Vec<BlockDecoration> {
    let Some((first_line, end_line)) = visible_line_range(viewport) else {
        return Vec::new();
    };
    blocks
        .blocks()
        .iter()
        .filter_map(|block| {
            let anchors = block.grid_anchors;
            let visible_row = |anchor: Option<GridAnchor>| {
                primary_line(anchor)
                    .map(|anchor| anchor.line as u64)
                    .filter(|line| *line >= first_line && *line < end_line)
                    .map(|line| (line - first_line) as usize)
            };
            let prompt_row = visible_row(anchors.prompt_start);
            let marker_row = prompt_row
                .or_else(|| visible_row(anchors.input_start))
                .or_else(|| visible_row(anchors.output_start))
                .or_else(|| visible_row(anchors.end))?;
            Some(BlockDecoration {
                block_id: block.id,
                marker_row,
                separator_row: prompt_row,
                color: block_decoration_color(block),
            })
        })
        .collect()
}

/// The viewport rows of one block drawn as a `nulix up` card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockCard {
    pub block_id: u64,
    /// First visible row of the block.
    pub top_row: usize,
    /// Last visible row of the block (inclusive).
    pub bottom_row: usize,
    /// The block continues above the viewport.
    pub clipped_top: bool,
    /// The block continues below the viewport.
    pub clipped_bottom: bool,
    /// Viewport row of the prompt, when visible.
    pub prompt_row: Option<usize>,
    pub color: BlockDecorationColor,
    pub state: BlockState,
    pub exit_status: Option<i32>,
    pub times: BlockTimes,
}

/// Projects every primary-screen block into the rows its card covers: from
/// its first anchor (normally the prompt) to its last output row. The end
/// mark sits at column 0 of the row after the output, so that row is left
/// out; a block that has not ended reaches `live_line` (the cursor line).
pub fn project_block_cards(
    blocks: &BlockList,
    viewport: BlockViewport,
    live_line: i64,
) -> Vec<BlockCard> {
    let Some((first_line, end_line)) = visible_line_range(viewport) else {
        return Vec::new();
    };
    blocks
        .blocks()
        .iter()
        .filter_map(|block| {
            let anchors = block.grid_anchors;
            let start = primary_line(anchors.prompt_start)
                .or_else(|| primary_line(anchors.input_start))
                .or_else(|| primary_line(anchors.output_start))
                .or_else(|| primary_line(anchors.end))?
                .line as u64;
            let last = match primary_line(anchors.end) {
                Some(end) if end.column == 0 && end.line as u64 > start => end.line as u64 - 1,
                Some(end) => end.line as u64,
                None if matches!(
                    block.state,
                    BlockState::Prompt | BlockState::Input | BlockState::Running
                ) =>
                {
                    live_line.max(0) as u64
                }
                None => start,
            }
            .max(start);
            if last < first_line || start >= end_line {
                return None;
            }
            let prompt_row = primary_line(anchors.prompt_start)
                .map(|anchor| anchor.line as u64)
                .filter(|line| *line >= first_line && *line < end_line)
                .map(|line| (line - first_line) as usize);
            Some(BlockCard {
                block_id: block.id,
                top_row: (start.max(first_line) - first_line) as usize,
                bottom_row: (last.min(end_line - 1) - first_line) as usize,
                clipped_top: start < first_line,
                clipped_bottom: last >= end_line,
                prompt_row,
                color: block_decoration_color(block),
                state: block.state,
                exit_status: block.exit_status,
                times: block.times,
            })
        })
        .collect()
}

pub fn apply_selection_highlight(cell: &mut RenderCell) {
    std::mem::swap(&mut cell.foreground, &mut cell.background);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct ImageQuadInput {
    pub pane: PixelRect,
    pub cell: (f32, f32),
    pub anchor: (i32, i32),
    pub cells: (usize, usize),
    pub pixel_offset: (u32, u32),
    pub source: (u32, u32, u32, u32),
    pub image: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageQuad {
    pub destination: PixelRect,
    /// Normalized (left, top, right, bottom) coordinates in the decoded image.
    pub uv: [f32; 4],
}

/// Projects a placement into pane-clipped pixel geometry and matching source UVs.
pub fn project_image_quad(input: ImageQuadInput) -> Option<ImageQuad> {
    let (image_width, image_height) = input.image;
    if image_width == 0
        || image_height == 0
        || input.cells.0 == 0
        || input.cells.1 == 0
        || input.cell.0 <= 0.0
        || input.cell.1 <= 0.0
        || input.source.2 == 0
        || input.source.3 == 0
    {
        return None;
    }
    let mut width = input.cells.0 as f32 * input.cell.0;
    let mut height = input.cells.1 as f32 * input.cell.1;
    let aspect = input.source.2 as f32 / input.source.3 as f32;
    if width / height > aspect {
        width = height * aspect;
    } else {
        height = width / aspect;
    }
    let left_letterbox = (input.cells.0 as f32 * input.cell.0 - width) / 2.0;
    let top_letterbox = (input.cells.1 as f32 * input.cell.1 - height) / 2.0;
    let x = input.pane.x
        + input.anchor.0 as f32 * input.cell.0
        + input.pixel_offset.0 as f32
        + left_letterbox;
    let y = input.pane.y
        + input.anchor.1 as f32 * input.cell.1
        + input.pixel_offset.1 as f32
        + top_letterbox;
    let right = x + width;
    let bottom = y + height;
    let clipped_x = x.max(input.pane.x);
    let clipped_y = y.max(input.pane.y);
    let clipped_right = right.min(input.pane.x + input.pane.width);
    let clipped_bottom = bottom.min(input.pane.y + input.pane.height);
    if clipped_x >= clipped_right || clipped_y >= clipped_bottom {
        return None;
    }
    let (source_x, source_y, source_width, source_height) = input.source;
    let u0 = source_x as f32 / image_width as f32;
    let v0 = source_y as f32 / image_height as f32;
    let du = source_width as f32 / image_width as f32;
    let dv = source_height as f32 / image_height as f32;
    let left_fraction = (clipped_x - x) / (right - x);
    let top_fraction = (clipped_y - y) / (bottom - y);
    let right_fraction = (clipped_right - x) / (right - x);
    let bottom_fraction = (clipped_bottom - y) / (bottom - y);
    Some(ImageQuad {
        destination: PixelRect {
            x: clipped_x,
            y: clipped_y,
            width: clipped_right - clipped_x,
            height: clipped_bottom - clipped_y,
        },
        uv: [
            u0 + du * left_fraction,
            v0 + dv * top_fraction,
            u0 + du * right_fraction,
            v0 + dv * bottom_fraction,
        ],
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLayerItem {
    pub z: i32,
    pub insertion: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageLayerBuckets {
    pub under_background: Vec<usize>,
    pub under_text: Vec<usize>,
    pub over_text: Vec<usize>,
}

/// Splits textured placements around the terminal cell and text passes.
pub fn bucket_image_layers(items: &[ImageLayerItem]) -> ImageLayerBuckets {
    let mut buckets = ImageLayerBuckets::default();
    for (index, item) in items.iter().enumerate() {
        if item.z < -1_073_741_824 {
            buckets.under_background.push(index);
        } else if item.z < 0 {
            buckets.under_text.push(index);
        } else {
            buckets.over_text.push(index);
        }
    }
    let sort = |indices: &mut Vec<usize>| {
        indices.sort_by_key(|index| (items[*index].z, items[*index].insertion));
    };
    sort(&mut buckets.under_background);
    sort(&mut buckets.under_text);
    sort(&mut buckets.over_text);
    buckets
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceFailure {
    Lost,
    Outdated,
    Timeout,
    Occluded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameRecovery {
    RetryAfter(Duration),
    WaitForEvent,
}

pub fn frame_recovery(failure: SurfaceFailure) -> FrameRecovery {
    match failure {
        SurfaceFailure::Lost | SurfaceFailure::Outdated => {
            FrameRecovery::RetryAfter(Duration::from_millis(50))
        }
        SurfaceFailure::Timeout => FrameRecovery::RetryAfter(Duration::from_millis(50)),
        SurfaceFailure::Occluded => FrameRecovery::WaitForEvent,
    }
}

#[derive(Default)]
pub struct SurfaceRetryBackoff {
    next_ms: u64,
}
impl SurfaceRetryBackoff {
    pub fn next_delay(&mut self) -> Duration {
        let delay = if self.next_ms == 0 { 50 } else { self.next_ms };
        self.next_ms = (delay * 2).min(1000);
        Duration::from_millis(delay)
    }
    pub fn reset(&mut self) {
        self.next_ms = 0;
    }
}

#[derive(Default)]
pub struct WheelAccumulator {
    remainder: f64,
}
impl WheelAccumulator {
    pub fn push_lines(&mut self, lines: f64) -> i32 {
        if !lines.is_finite() {
            return 0;
        }
        let total = self.remainder + lines;
        if !total.is_finite() {
            self.remainder = 0.0;
            return if total.is_sign_positive() {
                i32::MAX
            } else {
                i32::MIN
            };
        }
        let whole_f = if total >= 0.0 {
            (total + 1e-9).floor()
        } else {
            (total - 1e-9).ceil()
        };
        if whole_f >= f64::from(i32::MAX) {
            self.remainder = 0.0;
            return i32::MAX;
        }
        if whole_f <= f64::from(i32::MIN) {
            self.remainder = 0.0;
            return i32::MIN;
        }
        let whole = whole_f as i32;
        let next_remainder = total - f64::from(whole);
        self.remainder = if next_remainder.is_finite() {
            next_remainder
        } else {
            0.0
        };
        whole
    }
}

pub fn scaled_font_size(font_size: f32, scale_factor: f64) -> f32 {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f32
    } else {
        1.0
    };
    (font_size * scale).max(1.0)
}

pub fn unicode_cell_width(character: char) -> usize {
    let code = character as u32;
    if character == '\0'
        || matches!(code, 0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f)
    {
        0
    } else if matches!(code, 0x1100..=0x115f | 0x2329..=0x232a | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe10..=0xfe19 | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 | 0x1f300..=0x1faff | 0x20000..=0x3fffd)
    {
        2
    } else {
        1
    }
}

/// The dot bits of a braille pattern (U+2800-U+28FF), or `None` for any
/// other character. Braille cells are drawn as dots by the renderer instead
/// of the font, because many monospace fonts draw all eight positions of
/// every pattern (the unset ones hollow), which turns braille art into a grid.
pub fn braille_dot_mask(character: char) -> Option<u8> {
    let code = character as u32;
    (0x2800..=0x28ff)
        .contains(&code)
        .then(|| (code - 0x2800) as u8)
}

/// The dots of braille `mask` as `[x0, y0, x1, y1]` in cell-local pixels.
/// Unicode numbers the dots 1-2-3-7 down the left column and 4-5-6-8 down
/// the right one; bit N is dot N+1. Each dot is a whole-pixel square centred
/// in its eighth of the cell, at least one pixel wide.
pub fn braille_dot_rects(mask: u8, cell_width: f32, cell_height: f32) -> Vec<[f32; 4]> {
    const DOTS: [(u8, u8); 8] = [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ];
    let (column_width, row_height) = (cell_width / 2.0, cell_height / 4.0);
    let size = (column_width.min(row_height) * 0.6).round().max(1.0);
    DOTS.iter()
        .enumerate()
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, &(column, row))| {
            let x0 = (column as f32 * column_width + (column_width - size) / 2.0).round();
            let y0 = (row as f32 * row_height + (row_height - size) / 2.0).round();
            [x0, y0, x0 + size, y0 + size]
        })
        .collect()
}

pub fn collect_glyph_positions(rows: &[Vec<RenderCell>], positions: &mut Vec<(usize, usize)>) {
    positions.clear();
    for (row, cells) in rows.iter().enumerate() {
        for (column, cell) in cells.iter().enumerate() {
            if !cell.character.is_whitespace()
                && cell.character != '\0'
                && braille_dot_mask(cell.character).is_none()
            {
                positions.push((row, column));
            }
        }
    }
}

pub fn next_vertex_buffer_capacity_bytes(
    current_capacity_bytes: usize,
    required_bytes: usize,
) -> usize {
    if required_bytes <= current_capacity_bytes {
        current_capacity_bytes.max(1)
    } else {
        let required = required_bytes.max(1);
        required.checked_next_power_of_two().unwrap_or(required)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledRun {
    pub text: String,
    pub foreground: [u8; 3],
    pub bold: bool,
}

pub fn styled_lines(rows: &[Vec<RenderCell>]) -> Vec<Vec<StyledRun>> {
    rows.iter()
        .map(|row| {
            let mut runs: Vec<StyledRun> = Vec::new();
            for cell in row {
                if let Some(last) = runs
                    .last_mut()
                    .filter(|run| run.foreground == cell.foreground && run.bold == cell.bold)
                {
                    last.text.push(cell.character);
                } else {
                    runs.push(StyledRun {
                        text: cell.character.to_string(),
                        foreground: cell.foreground,
                        bold: cell.bold,
                    });
                }
            }
            runs
        })
        .collect()
}

/// Frame interval kept while a flood of PTY output is applied (60 frames a second).
pub const OUTPUT_FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
/// Output applied per pass at least, even when the next frame is already due.
pub const MIN_OUTPUT_BUDGET: Duration = Duration::from_millis(2);

/// Time to spend applying PTY output now: what is left until the next frame
/// after `last_frame`, so output is applied while the GPU waits for vsync
/// instead of after it, and never less than [`MIN_OUTPUT_BUDGET`].
pub fn output_budget(last_frame: Instant, now: Instant) -> Duration {
    (last_frame + OUTPUT_FRAME_INTERVAL)
        .saturating_duration_since(now)
        .max(MIN_OUTPUT_BUDGET)
}

/// Runs `step` until it reports an empty queue (`false`) or `budget` is spent,
/// always running it at least once. Returns true when the budget ran out, so
/// the caller draws a frame and continues with the rest of the output later
/// instead of applying a whole flood of output before the next frame.
pub fn drain_within_budget(budget: Duration, mut step: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while step() {
        if start.elapsed() >= budget {
            return true;
        }
    }
    false
}

#[derive(Default)]
pub struct WakeupGate(AtomicBool);
impl WakeupGate {
    /// Returns true only for the first queued wakeup until the UI acknowledges it.
    pub fn request(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
    pub fn acknowledge(&self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct ExitPollBackoff {
    next_ms: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitPollDecision {
    Exit,
    RetryAt(Instant),
}
impl ExitPollBackoff {
    pub fn new(_now: Instant) -> Self {
        Self { next_ms: 10 }
    }
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next_ms;
        self.next_ms = (self.next_ms * 2).min(500);
        Duration::from_millis(delay)
    }
    pub fn observe_wait_status(&mut self, ready: bool, now: Instant) -> ExitPollDecision {
        if ready {
            ExitPollDecision::Exit
        } else {
            ExitPollDecision::RetryAt(now + self.next_delay())
        }
    }
}

pub fn scaled_cell_metrics(cell_width: f32, cell_height: f32, scale_factor: f64) -> (f32, f32) {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f32
    } else {
        1.0
    };
    (
        (cell_width * scale).max(1.0),
        (cell_height * scale).max(1.0),
    )
}

pub fn project_terminal_metrics(
    logical_font_size: f32,
    logical_cell_width: f32,
    logical_cell_height: f32,
    scale_factor: f64,
) -> (f32, f32, f32) {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor as f32
    } else {
        1.0
    };
    (
        (logical_font_size * scale).max(1.0),
        (logical_cell_width * scale).max(1.0),
        (logical_cell_height * scale).max(1.0),
    )
}

pub fn grid_size(width: u32, height: u32, cell_width: f32, cell_height: f32) -> (usize, usize) {
    let cols = (width as f32 / cell_width.max(1.0)).floor() as usize;
    let rows = (height as f32 / cell_height.max(1.0)).floor() as usize;
    (cols.max(1), rows.max(1))
}

/// Colours used to resolve symbolic cell colours. `Default` is nulix's
/// built-in theme; a configuration file may override any entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// ANSI colours 0-15 (also used by the 256-colour table's first 16 entries).
    pub ansi: [[u8; 3]; 16],
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    /// Block cursor fill; `None` draws the cursor by inverting the cell.
    pub cursor: Option<[u8; 3]>,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            ansi: ANSI,
            foreground: [0xD8, 0xDC, 0xE6],
            background: [20, 22, 28],
            cursor: None,
        }
    }
}

impl Palette {
    /// Resolves a cell colour. Named indices follow vte: 256 foreground,
    /// 257 background, 258 cursor, 259-266 dim ANSI, 267 bright foreground.
    pub fn rgb(&self, color: CellColor) -> [u8; 3] {
        match color {
            CellColor::Rgb(r, g, b) => [r, g, b],
            CellColor::Named(index) => match index {
                0..=15 => self.ansi[index as usize],
                257 => self.background,
                258 => self.cursor.unwrap_or([255, 255, 255]),
                259..=266 => self.ansi[(index - 259) as usize],
                _ => self.foreground,
            },
            CellColor::Indexed(index) => match index {
                0..=15 => self.ansi[index as usize],
                _ => indexed_rgb(index),
            },
        }
    }

    /// The window clear colour (the default background), in linear space.
    pub fn clear_color(&self) -> [f64; 4] {
        let [r, g, b] = self.background;
        [
            f64::from(srgb_to_linear(r)),
            f64::from(srgb_to_linear(g)),
            f64::from(srgb_to_linear(b)),
            1.0,
        ]
    }
}

/// Resolves a cell colour with the built-in palette.
pub fn color_rgb(color: CellColor) -> [u8; 3] {
    Palette::default().rgb(color)
}

pub fn srgb_to_linear(channel: u8) -> f32 {
    let value = f32::from(channel) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// The built-in palette's clear colour.
pub fn surface_clear_color() -> [f64; 4] {
    Palette::default().clear_color()
}

fn indexed_rgb(index: u8) -> [u8; 3] {
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            let i = index - 16;
            [
                CUBE[(i / 36) as usize],
                CUBE[((i / 6) % 6) as usize],
                CUBE[(i % 6) as usize],
            ]
        }
        _ => {
            let gray = 8 + 10 * (index - 232);
            [gray, gray, gray]
        }
    }
}

/// Built-in ANSI colours: soft, low-glare tones on the dark background
/// (`color0`..`color15` in the config file override them).
const ANSI: [[u8; 3]; 16] = [
    [0x2A, 0x2E, 0x3A], // black
    [0xEC, 0x7B, 0x86], // red
    [0x98, 0xCB, 0x8E], // green
    [0xE6, 0xC3, 0x84], // yellow
    [0x7D, 0xA6, 0xF2], // blue
    [0xC3, 0x9F, 0xEE], // magenta
    [0x7F, 0xCE, 0xD6], // cyan
    [0xC5, 0xCA, 0xD6], // white
    [0x5E, 0x66, 0x78], // bright black
    [0xF5, 0x95, 0x9E], // bright red
    [0xB2, 0xDE, 0xA6], // bright green
    [0xF0, 0xD5, 0xA0], // bright yellow
    [0x9E, 0xBC, 0xF7], // bright blue
    [0xD5, 0xBB, 0xF5], // bright magenta
    [0xA2, 0xDE, 0xE4], // bright cyan
    [0xEC, 0xEE, 0xF4], // bright white
];

/// Resolves cells with the built-in palette.
pub fn render_cells(rows: &[Vec<VisibleCell>], cursor: (usize, usize)) -> Vec<Vec<RenderCell>> {
    render_cells_with_palette(rows, cursor, &Palette::default())
}

/// Resolves cells with `palette`. The cursor cell is inverted, or filled with
/// `palette.cursor` (text drawn in the background colour) when one is set.
pub fn render_cells_with_palette(
    rows: &[Vec<VisibleCell>],
    cursor: (usize, usize),
    palette: &Palette,
) -> Vec<Vec<RenderCell>> {
    rows.iter()
        .enumerate()
        .map(|(row, cells)| {
            cells
                .iter()
                .enumerate()
                .map(move |(col, cell)| {
                    let active = (col, row) == cursor;
                    let (foreground, background) = match palette.cursor {
                        Some(fill) if active => (palette.background, fill),
                        _ => {
                            let inverse = cell.inverse ^ active;
                            let (fg, bg) = if inverse {
                                (cell.background, cell.foreground)
                            } else {
                                (cell.foreground, cell.background)
                            };
                            (palette.rgb(fg), palette.rgb(bg))
                        }
                    };
                    RenderCell {
                        character: cell.character,
                        foreground,
                        background,
                        bold: cell.bold,
                        cursor: active,
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_quad_projects_cells_source_uvs_and_pane_clipping() {
        let quad = project_image_quad(ImageQuadInput {
            pane: PixelRect {
                x: 10.0,
                y: 20.0,
                width: 40.0,
                height: 30.0,
            },
            cell: (10.0, 10.0),
            anchor: (2, 1),
            cells: (3, 2),
            pixel_offset: (2, 3),
            source: (4, 8, 30, 20),
            image: (100, 50),
        })
        .unwrap();
        assert_eq!(
            quad.destination,
            PixelRect {
                x: 32.0,
                y: 33.0,
                width: 18.0,
                height: 17.0
            }
        );
        assert_eq!(quad.uv, [0.04, 0.16, 0.22, 0.5]);
    }

    #[test]
    fn image_z_buckets_follow_text_layers_and_keep_placement_order_for_ties() {
        let items = [
            ImageLayerItem { z: 0, insertion: 2 },
            ImageLayerItem {
                z: -1,
                insertion: 1,
            },
            ImageLayerItem {
                z: -1_073_741_825,
                insertion: 0,
            },
            ImageLayerItem { z: 0, insertion: 1 },
        ];
        let buckets = bucket_image_layers(&items);
        assert_eq!(buckets.under_background, [2]);
        assert_eq!(buckets.under_text, [1]);
        assert_eq!(buckets.over_text, [3, 0]);
    }

    fn mark(list: &mut BlockList, mark: crate::osc::SemanticMark, line: i64) {
        let boundary = list.blocks().len() as u64 + 1;
        let observed = crate::osc::ObservedEvent {
            end_offset: boundary,
            event: crate::osc::Event::SemanticMark(mark),
        };
        list.consume_event(
            &observed,
            Some(GridAnchor {
                line,
                column: 0,
                screen: GridScreen::Primary,
            }),
            std::time::SystemTime::UNIX_EPOCH,
        );
    }

    fn finished_block(status: Option<i32>, prompt: i64, output: i64) -> BlockList {
        let mut blocks = BlockList::default();
        mark(&mut blocks, crate::osc::SemanticMark::PromptStart, prompt);
        mark(&mut blocks, crate::osc::SemanticMark::InputStart, prompt);
        mark(&mut blocks, crate::osc::SemanticMark::OutputStart, output);
        mark(
            &mut blocks,
            crate::osc::SemanticMark::CommandFinished {
                exit_status: status,
            },
            output,
        );
        blocks
    }

    fn viewport(start: u64, screen_lines: usize, display_offset: usize) -> BlockViewport {
        BlockViewport {
            evicted_rows: 0,
            history_size: start as usize + display_offset,
            display_offset,
            first_visible_line: None,
            screen_lines,
            alternate_screen: false,
        }
    }

    #[test]
    fn block_decorations_project_visible_partial_scrolled_and_offscreen_anchors() {
        let visible = finished_block(Some(0), 10, 11);
        let decorations = project_block_decorations(&visible, viewport(10, 4, 0));
        assert_eq!(decorations.len(), 1);
        assert_eq!(decorations[0].marker_row, 0);
        assert_eq!(decorations[0].separator_row, Some(0));

        let partial = finished_block(Some(0), 2, 10);
        let decorations = project_block_decorations(&partial, viewport(8, 4, 0));
        assert_eq!(decorations.len(), 1);
        assert_eq!(decorations[0].marker_row, 2);
        assert_eq!(decorations[0].separator_row, None);

        let scrolled = finished_block(Some(0), 5, 5);
        let decorations = project_block_decorations(&scrolled, viewport(4, 4, 4));
        assert_eq!(decorations[0].marker_row, 1);

        let offscreen = finished_block(Some(0), 2, 3);
        assert!(project_block_decorations(&offscreen, viewport(8, 4, 0)).is_empty());
        assert!(
            project_block_decorations(
                &visible,
                BlockViewport {
                    alternate_screen: true,
                    ..viewport(10, 4, 0)
                }
            )
            .is_empty()
        );
        assert!(project_block_decorations(&BlockList::default(), viewport(0, 4, 0)).is_empty());
    }

    #[test]
    fn block_cards_span_prompt_to_last_output_row() {
        // Prompt at line 10, output from 11, D mark at column 0 of line 13:
        // the card covers rows 10..=12, so viewport rows 0..=2.
        let mut blocks = BlockList::default();
        mark(&mut blocks, crate::osc::SemanticMark::PromptStart, 10);
        mark(&mut blocks, crate::osc::SemanticMark::InputStart, 10);
        mark(&mut blocks, crate::osc::SemanticMark::OutputStart, 11);
        mark(
            &mut blocks,
            crate::osc::SemanticMark::CommandFinished {
                exit_status: Some(0),
            },
            13,
        );
        let cards = project_block_cards(&blocks, viewport(10, 6, 0), 13);
        assert_eq!(cards.len(), 1);
        let card = cards[0];
        assert_eq!((card.top_row, card.bottom_row), (0, 2));
        assert_eq!(card.prompt_row, Some(0));
        assert!(!card.clipped_top && !card.clipped_bottom);
        assert_eq!(card.color, BlockDecorationColor::Success);
        assert_eq!(card.state, BlockState::Finished);
        assert_eq!(card.exit_status, Some(0));
    }

    #[test]
    fn block_cards_without_output_keep_the_prompt_row() {
        // `true`: C and D on the row after the prompt, both at column 0.
        let card = project_block_cards(&finished_block(Some(0), 4, 5), viewport(4, 4, 0), 5)[0];
        assert_eq!((card.top_row, card.bottom_row), (0, 0));
    }

    #[test]
    fn block_cards_are_clipped_at_the_viewport_edges() {
        let partial = finished_block(Some(1), 2, 10);
        let card = project_block_cards(&partial, viewport(8, 4, 0), 10)[0];
        assert_eq!((card.top_row, card.bottom_row), (0, 1));
        assert!(card.clipped_top && !card.clipped_bottom);
        assert_eq!(card.prompt_row, None);
        assert_eq!(card.color, BlockDecorationColor::Failure);

        let tall = finished_block(Some(0), 9, 20);
        let card = project_block_cards(&tall, viewport(8, 4, 0), 20)[0];
        assert_eq!((card.top_row, card.bottom_row), (1, 3));
        assert!(!card.clipped_top && card.clipped_bottom);

        let offscreen = finished_block(Some(0), 2, 3);
        assert!(project_block_cards(&offscreen, viewport(8, 4, 0), 3).is_empty());
    }

    #[test]
    fn running_block_cards_extend_to_the_cursor_line() {
        let mut running = BlockList::default();
        mark(&mut running, crate::osc::SemanticMark::PromptStart, 0);
        mark(&mut running, crate::osc::SemanticMark::InputStart, 0);
        mark(&mut running, crate::osc::SemanticMark::OutputStart, 1);
        let card = project_block_cards(&running, viewport(0, 6, 0), 3)[0];
        assert_eq!((card.top_row, card.bottom_row), (0, 3));
        assert_eq!(card.state, BlockState::Running);
        assert_eq!(card.color, BlockDecorationColor::Accent);
    }

    #[test]
    fn block_cards_are_hidden_on_the_alternate_screen() {
        let visible = finished_block(Some(0), 10, 11);
        assert!(
            project_block_cards(
                &visible,
                BlockViewport {
                    alternate_screen: true,
                    ..viewport(10, 4, 0)
                },
                11
            )
            .is_empty()
        );
        assert!(project_block_cards(&BlockList::default(), viewport(0, 4, 0), 0).is_empty());
    }

    #[test]
    fn block_decorations_use_distinct_state_colors() {
        assert_eq!(
            project_block_decorations(&finished_block(Some(0), 0, 0), viewport(0, 2, 0))[0].color,
            BlockDecorationColor::Success
        );
        assert_eq!(
            project_block_decorations(&finished_block(Some(7), 0, 0), viewport(0, 2, 0))[0].color,
            BlockDecorationColor::Failure
        );
        let mut cancelled = BlockList::default();
        mark(&mut cancelled, crate::osc::SemanticMark::PromptStart, 0);
        mark(&mut cancelled, crate::osc::SemanticMark::InputStart, 0);
        mark(&mut cancelled, crate::osc::SemanticMark::PromptStart, 0);
        assert_eq!(
            project_block_decorations(&cancelled, viewport(0, 2, 0))[0].color,
            BlockDecorationColor::Muted
        );
        let mut running = BlockList::default();
        mark(&mut running, crate::osc::SemanticMark::PromptStart, 0);
        mark(&mut running, crate::osc::SemanticMark::OutputStart, 0);
        assert_eq!(
            project_block_decorations(&running, viewport(0, 2, 0))[0].color,
            BlockDecorationColor::Accent
        );
    }

    #[test]
    fn waitpid_not_ready_schedules_bounded_retry_until_exit_is_observed() {
        let start = std::time::Instant::now();
        let mut poll = ExitPollBackoff::new(start);
        assert_eq!(
            poll.observe_wait_status(false, start),
            ExitPollDecision::RetryAt(start + std::time::Duration::from_millis(10))
        );
        let second = start + std::time::Duration::from_millis(10);
        assert_eq!(
            poll.observe_wait_status(false, second),
            ExitPollDecision::RetryAt(second + std::time::Duration::from_millis(20))
        );
        let mut now = second;
        for _ in 0..10 {
            now += poll.next_delay();
        }
        assert_eq!(
            poll.observe_wait_status(false, now),
            ExitPollDecision::RetryAt(now + std::time::Duration::from_millis(500))
        );
        assert_eq!(poll.observe_wait_status(true, now), ExitPollDecision::Exit);
    }

    #[test]
    fn surface_loss_backoff_bounds_reconfigure_redraw_rate() {
        let mut backoff = SurfaceRetryBackoff::default();
        assert_eq!(backoff.next_delay(), Duration::from_millis(50));
        assert_eq!(backoff.next_delay(), Duration::from_millis(100));
        for _ in 0..10 {
            backoff.next_delay();
        }
        assert_eq!(backoff.next_delay(), Duration::from_millis(1000));
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(50));
    }

    #[test]
    fn renderer_glyph_positions_anchor_wide_and_fallback_glyphs_to_cells() {
        let rows = vec![
            "日a\0□🙂"
                .chars()
                .map(|character| RenderCell {
                    character,
                    foreground: [255; 3],
                    background: [0; 3],
                    bold: false,
                    cursor: false,
                })
                .collect(),
        ];
        let mut positions = Vec::new();
        collect_glyph_positions(&rows, &mut positions);
        assert_eq!(positions, [(0, 0), (0, 1), (0, 3), (0, 4)]);
    }

    #[test]
    fn renderer_leaves_braille_patterns_out_of_font_glyphs() {
        let rows = vec![
            "a⠁⣿\u{2800}b"
                .chars()
                .map(|character| RenderCell {
                    character,
                    foreground: [255; 3],
                    background: [0; 3],
                    bold: false,
                    cursor: false,
                })
                .collect(),
        ];
        let mut positions = Vec::new();
        collect_glyph_positions(&rows, &mut positions);
        assert_eq!(positions, [(0, 0), (0, 4)]);
        assert_eq!(braille_dot_mask('⠁'), Some(0x01));
        assert_eq!(braille_dot_mask('⣿'), Some(0xff));
        assert_eq!(braille_dot_mask('\u{2800}'), Some(0));
        assert_eq!(braille_dot_mask('a'), None);
        assert_eq!(braille_dot_mask('\u{2900}'), None);
    }

    #[test]
    fn renderer_places_braille_dots_on_a_two_by_four_grid() {
        // 10x20 cell: columns of 5 px, rows of 5 px; dots 3 px, centred.
        assert_eq!(braille_dot_rects(0, 10.0, 20.0), Vec::<[f32; 4]>::new());
        assert_eq!(braille_dot_rects(0x01, 10.0, 20.0), [[1.0, 1.0, 4.0, 4.0]]);
        // Bit 7 is the bottom-right dot.
        assert_eq!(
            braille_dot_rects(0x80, 10.0, 20.0),
            [[6.0, 16.0, 9.0, 19.0]]
        );
        // Bits 0-2 run down the left column, bit 6 below them, 3-5 and 7 on the right.
        let positions = |mask| {
            braille_dot_rects(mask, 10.0, 20.0)
                .iter()
                .map(|rect| ((rect[0] / 5.0) as u8, (rect[1] / 5.0) as u8))
                .collect::<Vec<_>>()
        };
        assert_eq!(positions(0x47), [(0, 0), (0, 1), (0, 2), (0, 3)]);
        assert_eq!(positions(0xb8), [(1, 0), (1, 1), (1, 2), (1, 3)]);
        assert_eq!(braille_dot_rects(0xff, 10.0, 20.0).len(), 8);
        // A tiny cell still draws one-pixel dots.
        assert!(
            braille_dot_rects(0xff, 2.0, 4.0)
                .iter()
                .all(|rect| rect[2] - rect[0] >= 1.0 && rect[3] - rect[1] >= 1.0)
        );
    }

    #[test]
    fn wheel_accumulator_quantizes_across_events_and_preserves_direction() {
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push_lines(0.4), 0);
        assert_eq!(wheel.push_lines(0.4), 0);
        assert_eq!(wheel.push_lines(0.4), 1);
        assert_eq!(wheel.push_lines(-0.6), 0);
        assert_eq!(wheel.push_lines(-0.6), -1);
    }

    #[test]
    fn wheel_accumulator_ignores_non_finite_deltas_without_poisoning_remainder() {
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push_lines(f64::NAN), 0);
        assert_eq!(wheel.push_lines(f64::INFINITY), 0);
        assert_eq!(wheel.push_lines(f64::NEG_INFINITY), 0);
        assert_eq!(wheel.push_lines(0.6), 0);
        assert_eq!(wheel.push_lines(0.5), 1);
    }

    #[test]
    fn font_size_scales_with_hidpi_cell_metrics() {
        assert_eq!(scaled_font_size(14.0, 2.0), 28.0);
    }

    #[test]
    fn failed_surface_frame_uses_bounded_retry_policy() {
        assert_eq!(
            frame_recovery(SurfaceFailure::Lost),
            FrameRecovery::RetryAfter(Duration::from_millis(50))
        );
        assert_eq!(
            frame_recovery(SurfaceFailure::Outdated),
            FrameRecovery::RetryAfter(Duration::from_millis(50))
        );
        assert_eq!(
            frame_recovery(SurfaceFailure::Timeout),
            FrameRecovery::RetryAfter(std::time::Duration::from_millis(50))
        );
        assert_eq!(
            frame_recovery(SurfaceFailure::Occluded),
            FrameRecovery::WaitForEvent
        );
    }

    #[test]
    fn line_shaping_groups_spans_by_foreground_and_bold_without_losing_spaces() {
        let cells = vec![
            RenderCell {
                character: 'a',
                foreground: [255, 0, 0],
                background: [0; 3],
                bold: false,
                cursor: false,
            },
            RenderCell {
                character: 'b',
                foreground: [255, 0, 0],
                background: [0; 3],
                bold: false,
                cursor: false,
            },
            RenderCell {
                character: ' ',
                foreground: [255, 0, 0],
                background: [0; 3],
                bold: false,
                cursor: false,
            },
            RenderCell {
                character: 'c',
                foreground: [0, 255, 0],
                background: [0; 3],
                bold: true,
                cursor: false,
            },
        ];
        let lines = styled_lines(&[cells]);
        assert_eq!(
            lines[0]
                .iter()
                .map(|run| run.text.as_str())
                .collect::<String>(),
            "ab c"
        );
        assert_eq!(lines[0].len(), 2);
        assert_eq!(lines[0][1].foreground, [0, 255, 0]);
        assert!(lines[0][1].bold);
    }

    #[test]
    fn output_budget_fills_the_time_until_the_next_frame() {
        let frame = Instant::now();
        assert_eq!(output_budget(frame, frame), OUTPUT_FRAME_INTERVAL);
        assert_eq!(
            output_budget(frame, frame + Duration::from_millis(10)),
            OUTPUT_FRAME_INTERVAL - Duration::from_millis(10)
        );
        assert_eq!(
            output_budget(frame, frame + Duration::from_secs(1)),
            MIN_OUTPUT_BUDGET,
            "a late frame still applies some output first"
        );
    }

    #[test]
    fn output_drain_stops_when_the_frame_budget_runs_out() {
        let mut steps = 0;
        let ran_out = drain_within_budget(Duration::ZERO, || {
            steps += 1;
            true
        });
        assert!(ran_out, "a spent budget leaves output for the next frame");
        assert_eq!(steps, 1, "at least one chunk is applied per frame");

        let mut queued = 3;
        let ran_out = drain_within_budget(Duration::from_secs(60), || {
            if queued == 0 {
                return false;
            }
            queued -= 1;
            true
        });
        assert!(!ran_out, "an emptied queue is not reported as left over");
        assert_eq!(queued, 0);
    }

    #[test]
    fn pty_wakeups_coalesce_until_the_ui_drains_them() {
        let gate = WakeupGate::default();
        assert!(gate.request());
        assert!(!gate.request());
        gate.acknowledge();
        assert!(gate.request());
    }

    #[test]
    fn vertex_capacity_grows_geometrically_and_is_retained() {
        assert_eq!(next_vertex_buffer_capacity_bytes(1024, 700), 1024);
        assert_eq!(next_vertex_buffer_capacity_bytes(1024, 1025), 2048);
        assert_eq!(next_vertex_buffer_capacity_bytes(0, 1), 1);
    }

    #[test]
    fn tiny_grid_and_hidpi_metrics_keep_at_least_one_cell() {
        assert_eq!(grid_size(1, 1, 8.0, 16.0), (1, 1));
        assert_eq!(scaled_cell_metrics(8.0, 16.0, 2.0), (16.0, 32.0));
        let (cw, ch) = scaled_cell_metrics(8.0, 16.0, 1.5);
        assert_eq!(grid_size(1200, 900, cw, ch), (100, 37));
        assert_eq!(scaled_cell_metrics(8.0, 16.0, f64::NAN), (8.0, 16.0));
    }

    #[test]
    fn terminal_metric_projection_scales_logical_measurements_once() {
        assert_eq!(
            project_terminal_metrics(14.0, 8.0, 19.0, 2.0),
            (28.0, 16.0, 38.0)
        );
        assert_eq!(
            project_terminal_metrics(14.0, 8.0, 19.0, 1.0),
            (14.0, 8.0, 19.0)
        );
        assert_eq!(
            project_terminal_metrics(14.0, 8.0, 19.0, f64::NAN),
            (14.0, 8.0, 19.0)
        );
    }

    #[test]
    fn grid_layout_clamps_minimized_and_nonintegral_sizes() {
        assert_eq!(grid_size(0, 0, 8.0, 16.0), (1, 1));
        assert_eq!(grid_size(81, 35, 8.0, 16.0), (10, 2));
    }

    #[test]
    fn indexed_palette_includes_cube_grayscale_and_truecolor() {
        assert_eq!(color_rgb(CellColor::Named(1)), [0xEC, 0x7B, 0x86]);
        assert_eq!(color_rgb(CellColor::Named(256)), [0xD8, 0xDC, 0xE6]);
        assert_eq!(color_rgb(CellColor::Indexed(196)), [255, 0, 0]);
        assert_eq!(color_rgb(CellColor::Indexed(244)), [128, 128, 128]);
        assert_eq!(color_rgb(CellColor::Rgb(1, 2, 3)), [1, 2, 3]);
    }

    #[test]
    fn surface_clear_matches_default_terminal_cell_background() {
        let model = crate::model::Model::new(1, 1);
        let cell = &model.visible_cells()[0][0];
        let [r, g, b] = color_rgb(cell.background);
        assert_eq!(
            surface_clear_color(),
            [
                f64::from(srgb_to_linear(r)),
                f64::from(srgb_to_linear(g)),
                f64::from(srgb_to_linear(b)),
                1.0,
            ]
        );
    }

    #[test]
    fn default_palette_matches_the_built_in_colours() {
        let palette = Palette::default();
        for color in [
            CellColor::Named(1),
            CellColor::Named(256),
            CellColor::Named(257),
            CellColor::Named(258),
            CellColor::Named(260),
            CellColor::Named(267),
            CellColor::Indexed(3),
            CellColor::Indexed(196),
            CellColor::Rgb(1, 2, 3),
        ] {
            assert_eq!(palette.rgb(color), color_rgb(color), "{color:?}");
        }
        assert_eq!(palette.clear_color(), surface_clear_color());
    }

    #[test]
    fn default_palette_keeps_every_named_and_indexed_colour() {
        // The built-in colours, resolved without a palette.
        fn previous(color: CellColor) -> [u8; 3] {
            const FG: [u8; 3] = [0xD8, 0xDC, 0xE6];
            match color {
                CellColor::Rgb(r, g, b) => [r, g, b],
                CellColor::Named(index) => match index {
                    0..=15 => ANSI[index as usize],
                    256 => FG,
                    257 => [20, 22, 28],
                    258 => [255, 255, 255],
                    259..=266 => ANSI[(index - 259) as usize],
                    _ => FG,
                },
                CellColor::Indexed(index) => indexed_rgb(index),
            }
        }
        let palette = Palette::default();
        for index in 0..=u16::MAX {
            let color = CellColor::Named(index);
            assert_eq!(palette.rgb(color), previous(color), "{color:?}");
        }
        for index in 0..=u8::MAX {
            let color = CellColor::Indexed(index);
            assert_eq!(palette.rgb(color), previous(color), "{color:?}");
        }
    }

    #[test]
    fn custom_palette_resolves_named_indexed_and_dim_colours() {
        let mut palette = Palette::default();
        palette.ansi[1] = [1, 1, 1];
        palette.foreground = [2, 2, 2];
        palette.background = [3, 3, 3];
        assert_eq!(palette.rgb(CellColor::Named(1)), [1, 1, 1]);
        assert_eq!(palette.rgb(CellColor::Indexed(1)), [1, 1, 1]);
        assert_eq!(palette.rgb(CellColor::Named(260)), [1, 1, 1]);
        assert_eq!(palette.rgb(CellColor::Named(256)), [2, 2, 2]);
        assert_eq!(palette.rgb(CellColor::Named(267)), [2, 2, 2]);
        assert_eq!(palette.rgb(CellColor::Named(257)), [3, 3, 3]);
        assert_eq!(palette.rgb(CellColor::Indexed(196)), [255, 0, 0]);
    }

    #[test]
    fn configured_cursor_colour_fills_the_cursor_cell() {
        let cell = |character| VisibleCell {
            character,
            foreground: CellColor::Named(256),
            background: CellColor::Named(257),
            bold: false,
            inverse: false,
        };
        let rows = vec![vec![cell('a'), cell('b')]];
        let palette = Palette {
            cursor: Some([9, 8, 7]),
            ..Palette::default()
        };
        let cells = render_cells_with_palette(&rows, (0, 0), &palette);
        assert_eq!(cells[0][0].background, [9, 8, 7]);
        assert_eq!(cells[0][0].foreground, palette.background);
        assert!(cells[0][0].cursor);
        assert_eq!(cells[0][1].background, palette.background);
        assert_eq!(cells[0][1].foreground, palette.foreground);
    }

    #[test]
    fn cursor_and_inverse_swap_colors_in_snapshot_projection() {
        let rows = vec![vec![VisibleCell {
            character: 'x',
            foreground: CellColor::Rgb(1, 2, 3),
            background: CellColor::Rgb(4, 5, 6),
            bold: true,
            inverse: false,
        }]];
        let cell = render_cells(&rows, (0, 0))[0][0];
        assert_eq!(cell.foreground, [4, 5, 6]);
        assert_eq!(cell.background, [1, 2, 3]);
        assert!(cell.cursor && cell.bold);
    }

    #[test]
    fn selection_highlight_swaps_foreground_and_background() {
        let mut cell = RenderCell {
            character: 'x',
            foreground: [1, 2, 3],
            background: [4, 5, 6],
            bold: false,
            cursor: false,
        };
        apply_selection_highlight(&mut cell);
        assert_eq!(cell.foreground, [4, 5, 6]);
        assert_eq!(cell.background, [1, 2, 3]);
    }

    #[test]
    fn background_channels_are_converted_for_srgb_surface_output() {
        assert!((srgb_to_linear(20) - 0.007).abs() < 0.001);
        assert_eq!(srgb_to_linear(0), 0.0);
        assert_eq!(srgb_to_linear(255), 1.0);
    }
}
