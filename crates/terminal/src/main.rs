mod cards;
mod chrome;
mod cli;
mod control_requests;
mod events;
mod glyph_cache;
mod gpu;
mod help;
mod input;
mod keys;
mod output;
mod pane;
mod remote_client;
mod sidebar;
mod sidebar_state;
mod startup;
mod tab_bar;
mod tabs;

use chrome::UiMode;
use cli::*;
use glyph_cache::{FontMetricsKey, GlyphKey, ShapedBufferCache, TextKey};
use gpu::*;
use help::HelpRoute;
use keys::*;
use nulix::blocks::PaneActivity;
use pane::*;
use remote_client::*;
use sidebar_state::*;
use tab_bar::*;

use alacritty_terminal::selection::SelectionType;
use arboard::Clipboard;
use cosmic_text::{Attrs, Buffer, Family, Metrics, Weight};
use glyphon::{
    Cache, Color, FontSystem, Resolution, SwashCache, TextArea, TextAtlas, TextBounds,
    TextRenderer, Viewport,
};
use graphics::{DecodeJob, DecodedImage, GraphicsCompletion, GraphicsStore};
use nulix::control::{
    self as control, ControlCommand, ControlError, ControlErrorCode, ControlOutcome,
    ControlRequest, ControlResponse, ControlServer, TextScope,
};
use nulix::{
    PaneRenderInput,
    attach::{
        BlockOp, ClientMessage, CopySource, FocusDirection as RemoteFocusDirection, LayoutAction,
        SelectionOp, ServerMessage, SplitDirection,
    },
    clamp_surface_size, graphics,
    graphics_pipeline::{GraphicsHost, PaneGraphics, SharedGraphics, frame_placements},
    keyboard::{
        ImePreeditGate, Key as TerminalKey, KeyEventKind, KeyInput, KeyboardFlags,
        Modifiers as KeyModifiers, encode_ime_commit_with_flags, encode_key_with_flags,
        encode_paste,
    },
    layout::{CellSize, Direction, FocusDirection, PaneId, PaneLayout, Rect, Tab, TabSet},
    model::{Model, ModelEvent},
    remote::{
        AttachConnection, AttachSettle, FrameOutcome, ImageChange, RemoteEvent, RemoteView,
        ViewChange, WindowMetrics,
    },
    renderer::{
        BlockDecorationColor, ExitPollBackoff, ExitPollDecision, FrameRecovery, SurfaceFailure,
        SurfaceRetryBackoff, WakeupGate, WheelAccumulator, collect_glyph_positions, grid_size,
        project_terminal_metrics, unicode_cell_width,
    },
    selection::{PointerAction, PointerButton, PointerState, SelectionGesture, SelectionRouter},
    session::{
        apply_title_event, close_pane_lifecycle, create_tab_with, cwd_basename_title,
        pane_tab_title,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::dpi::PhysicalPosition;
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{Window, WindowAttributes, WindowId},
};

enum UserEvent {
    PtyOutput(PaneId),
    GraphicsDecoded(PaneId, nulix::blocks::GridAnchor, GraphicsCompletion),
    Control(ControlRequest, std::sync::mpsc::SyncSender<ControlResponse>),
    Remote(RemoteEvent),
}
struct TerminalWindow {
    window: Option<Arc<Window>>,
    gpu: Option<GpuState>,
    tabs: Option<TabSet>,
    panes: BTreeMap<PaneId, Pane>,
    selection_origin: Option<PaneId>,
    failed: bool,
    modifiers: winit::keyboard::ModifiersState,
    caps_lock: bool,
    num_lock: bool,
    consumed_keys: ConsumedKeyPresses,
    ime_gate: ImePreeditGate,
    surface_retry: SurfaceRetryBackoff,
    proxy: EventLoopProxy<UserEvent>,
    exit_poll: ExitPollBackoff,
    next_exit_poll: Instant,
    retry_redraw_at: Option<Instant>,
    /// Up mode: next redraw that advances running cards' elapsed time.
    running_tick_at: Option<Instant>,
    occluded: bool,
    redraw_pending: bool,
    cursor_position: PhysicalPosition<f64>,
    clipboard: Option<Clipboard>,
    /// Process-wide kitty image storage of the standalone window's panes.
    graphics: SharedGraphics,
    _control_server: Option<ControlServer>,
    /// Attached-client state; `None` for the standalone window.
    remote: Option<RemoteClient>,
    /// Chrome of the window: classic, or `nulix up`'s bars (standalone only).
    ui_mode: UiMode,
    /// Up mode: the F1 help overlay is shown (see `help.rs`).
    help_open: bool,
    /// Up mode: the left sidebar and its slowly refreshed probes.
    sidebar: SidebarState,
}

impl TerminalWindow {
    fn request_redraw(&mut self) {
        if self.redraw_pending || self.occluded {
            return;
        }
        if let Some(window) = self.window.as_ref() {
            self.redraw_pending = true;
            window.request_redraw();
        }
    }

    fn draw(&mut self) -> Result<FrameRecovery, String> {
        let layouts = self.pane_layouts();
        let focused = self.focused_pane_id();
        let tabs = self.tabs.as_ref();
        let tab_count = self.tab_count();
        let active_tab_index = self.active_tab_index();
        let tab_bar_height = self
            .gpu
            .as_ref()
            .map_or(0, |gpu| tab_bar_height(tab_count, gpu.cell_height));
        let (dividers, tab_labels): (Vec<Rect>, Vec<String>) = if let Some(remote) = &self.remote {
            (remote.view.divider_rects(), remote.view.tab_titles())
        } else {
            let dividers = tabs.and_then(TabSet::active).map_or_else(Vec::new, |tab| {
                tab.layout_tree().divider_rects(tab.active_pane())
            });
            (dividers, self.local_tab_labels())
        };
        let focused_activity = focused
            .and_then(|pane| self.panes.get(&pane))
            .map_or(PaneActivity::Unknown, |pane| pane.model.blocks().activity());
        let sidebar_left = self.sidebar_width();
        let sidebar_layout = self.sidebar_layout();
        let Some(gpu) = self.gpu.as_mut() else {
            return Ok(FrameRecovery::WaitForEvent);
        };
        let frame = match gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Lost => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                return Ok(FrameRecovery::RetryAfter(self.surface_retry.next_delay()));
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                return Ok(FrameRecovery::RetryAfter(self.surface_retry.next_delay()));
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                return Ok(nulix::renderer::frame_recovery(SurfaceFailure::Timeout));
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(nulix::renderer::frame_recovery(SurfaceFailure::Occluded));
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(
                    "GPU surface reported a validation error while acquiring a frame".into(),
                );
            }
        };
        self.surface_retry.reset();
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut rendered_any = false;
        let graphics_store = &self.graphics.store;
        let remote_view = self.remote.as_ref().map(|remote| &remote.view);
        retain_live_textures(&mut gpu.textures, |pane, id| {
            pane_image(remote_view, graphics_store, pane, id).is_some()
        });
        let panes = &self.panes;
        gpu.begin_text_frame();
        // `nulix up` draws command blocks as rounded cards (standalone window only).
        let up_cards = self.ui_mode == UiMode::Up && remote_view.is_none();
        let layout_cell_width = gpu.cell_width.ceil() as u32;
        let now = std::time::SystemTime::now();
        // A lone pane needs no focus frame in up mode; it only adds a box.
        let focus_frame = !up_cards || layouts.iter().filter(|l| !l.hidden).count() > 1;
        for layout in layouts.iter().filter(|layout| !layout.hidden) {
            // Both window modes reduce a pane to the same render input and the
            // same projected kitty placements, so the GPU code is shared.
            let (input, frame_images, block_cards, selected_block) = if let Some(view) = remote_view
            {
                let Some(pane_view) = view.pane(layout.pane.0) else {
                    continue;
                };
                (
                    pane_view.render_input(),
                    pane_view.placements.clone(),
                    Vec::new(),
                    None,
                )
            } else {
                let Some(pane) = panes.get(&layout.pane) else {
                    continue;
                };
                let input = PaneRenderInput::from_model(&pane.model);
                let images = frame_placements(&pane.graphics.placements, &pane.model);
                let block_cards = if up_cards {
                    nulix::block_cards(&pane.model, input.rows.len())
                } else {
                    Vec::new()
                };
                let selected = pane.model.selected_block_id();
                (input, images, block_cards, selected)
            };
            let palette = &nulix::config::current().palette;
            let cells = input.render_cells(palette);
            // The whole pane around the grid; equal to `layout.rect` in classic mode.
            let frame_rect = chrome::pane_frame_rect(self.ui_mode, layout.rect, layout_cell_width);
            gpu.card_vertices.clear();
            let mut meta_buffers = Vec::new();
            for card in &block_cards {
                let card = cards::trim_blank_tail(*card, |row| {
                    cells
                        .get(row)
                        .is_none_or(|line| line.iter().all(|cell| cell.character == ' '))
                });
                cards::push_card_vertices(
                    &mut gpu.card_vertices,
                    cards::card_rect(&card, layout.rect, gpu.cell_height, layout_cell_width / 2),
                    cards::card_style(&card, selected_block == Some(card.block_id)),
                    gpu.config.width as f32,
                    gpu.config.height as f32,
                );
                let parts = cards::card_meta(&card, now);
                let Some(row) = card.prompt_row.filter(|_| !parts.is_empty()) else {
                    continue;
                };
                let characters: Vec<char> = cells[row].iter().map(|cell| cell.character).collect();
                let Some(mut column) = cards::meta_column(&characters, cards::meta_width(&parts))
                else {
                    continue;
                };
                for part in parts {
                    let columns = part.text.chars().count();
                    let key = TextKey::new(
                        &part.text,
                        part.color,
                        gpu.cell_width * (columns + 1) as f32,
                        gpu.cell_height,
                    );
                    let font_system = &mut gpu.font_system;
                    let metrics = Metrics::new(gpu.font_size, gpu.cell_height);
                    gpu.text_buffers
                        .ensure(&key, || shape_text_key(font_system, metrics, &key));
                    meta_buffers.push((
                        key,
                        layout.rect.x as f32 + column as f32 * gpu.cell_width,
                        layout.rect.y as f32 + row as f32 * gpu.cell_height,
                        part.color,
                    ));
                    column += columns;
                }
            }
            // Placements arrive sorted by z and placement order, so the list
            // position breaks z ties exactly like the placement insertion order.
            let layer_items: Vec<_> = frame_images
                .iter()
                .enumerate()
                .map(|(index, placement)| nulix::renderer::ImageLayerItem {
                    z: placement.z,
                    insertion: index as u64,
                })
                .collect();
            let buckets = nulix::renderer::bucket_image_layers(&layer_items);
            gpu.vertices.clear();
            let width = gpu.config.width as f32;
            let height = gpu.config.height as f32;
            // In up mode default-background cells leave the card fill (or the
            // cleared pane background) visible. In classic mode the pane area
            // still holds the surface clear colour (the palette background),
            // so the rect would change nothing, unless an image drawn beneath
            // the cell backgrounds must be covered.
            let skip_default_background = up_cards || buckets.under_background.is_empty();
            for (row, line) in cells.iter().enumerate() {
                for (column, cell) in line.iter().enumerate() {
                    if skip_default_background && cell.background == palette.background {
                        continue;
                    }
                    push_overlay_rect(
                        &mut gpu.vertices,
                        layout.rect.x as f32 + column as f32 * gpu.cell_width,
                        layout.rect.y as f32 + row as f32 * gpu.cell_height,
                        layout.rect.x as f32 + (column + 1) as f32 * gpu.cell_width,
                        layout.rect.y as f32 + (row + 1) as f32 * gpu.cell_height,
                        width,
                        height,
                        cell.background,
                    );
                }
            }
            let background_vertices = gpu.vertices.len();
            // Up mode draws cards instead of the classic block markers.
            let decorations: &[nulix::renderer::BlockDecoration] =
                if up_cards { &[] } else { &input.decorations };
            for decoration in decorations {
                let color = match decoration.color {
                    BlockDecorationColor::Accent => [105, 165, 220],
                    BlockDecorationColor::Success => [80, 200, 120],
                    BlockDecorationColor::Failure => [230, 75, 75],
                    BlockDecorationColor::Muted => [110, 115, 125],
                };
                if let Some(row) = decoration.separator_row {
                    let y = layout.rect.y as f32 + row as f32 * gpu.cell_height;
                    push_overlay_rect(
                        &mut gpu.vertices,
                        layout.rect.x as f32,
                        y,
                        layout.rect.x as f32 + layout.rect.width as f32,
                        y + 1.5,
                        width,
                        height,
                        color,
                    );
                }
                let row_top = layout.rect.y as f32 + decoration.marker_row as f32 * gpu.cell_height;
                let [x0, y0, x1, y1] = block_marker_bounds(gpu.cell_width, gpu.cell_height);
                push_overlay_rect(
                    &mut gpu.vertices,
                    layout.rect.x as f32 + x0,
                    row_top + y0,
                    layout.rect.x as f32 + x1,
                    row_top + y1,
                    width,
                    height,
                    color,
                );
            }
            if focus_frame && focused == Some(layout.pane) {
                let border = [90, 145, 205];
                let x = frame_rect.x as f32;
                let y = frame_rect.y as f32;
                let right = (x + frame_rect.width as f32).min(width);
                let bottom = (y + frame_rect.height as f32).min(height);
                push_overlay_rect(
                    &mut gpu.vertices,
                    x,
                    y,
                    right,
                    y + 1.0,
                    width,
                    height,
                    border,
                );
                push_overlay_rect(
                    &mut gpu.vertices,
                    x,
                    bottom - 1.0,
                    right,
                    bottom,
                    width,
                    height,
                    border,
                );
                push_overlay_rect(
                    &mut gpu.vertices,
                    x,
                    y,
                    x + 1.0,
                    bottom,
                    width,
                    height,
                    border,
                );
                push_overlay_rect(
                    &mut gpu.vertices,
                    right - 1.0,
                    y,
                    right,
                    bottom,
                    width,
                    height,
                    border,
                );
            }
            // Glyphs are shaped once per distinct content and shared by
            // every cell and pane that shows it (see `glyph_cache.rs`).
            collect_glyph_positions(&cells, &mut gpu.glyph_positions);
            gpu.glyph_keys.clear();
            let metrics = Metrics::new(gpu.font_size, gpu.cell_height);
            for &(row, column) in &gpu.glyph_positions {
                let cell = cells[row][column];
                let key = GlyphKey {
                    character: cell.character,
                    foreground: cell.foreground,
                    bold: cell.bold,
                    width_cells: unicode_cell_width(cell.character).max(1),
                };
                let font_system = &mut gpu.font_system;
                let cell_width = gpu.cell_width;
                let cell_height = gpu.cell_height;
                gpu.glyph_buffers.ensure(&key, || {
                    let [r, g, b] = key.foreground;
                    let attrs = Attrs::new()
                        .family(Family::Monospace)
                        .color(Color::rgb(r, g, b))
                        .weight(if key.bold {
                            Weight::BOLD
                        } else {
                            Weight::NORMAL
                        });
                    let mut text = [0; 4];
                    shape_text_buffer(
                        font_system,
                        metrics,
                        (cell_width * key.width_cells as f32, cell_height),
                        key.character.encode_utf8(&mut text),
                        &attrs,
                    )
                });
                gpu.glyph_keys.push(key);
            }
            gpu.viewport.update(
                &gpu.queue,
                Resolution {
                    width: gpu.config.width,
                    height: gpu.config.height,
                },
            );
            let pane_bounds = TextBounds {
                left: layout.rect.x as i32,
                top: layout.rect.y as i32,
                right: layout.rect.right().min(gpu.config.width) as i32,
                bottom: layout.rect.bottom().min(gpu.config.height) as i32,
            };
            let glyph_buffers = &gpu.glyph_buffers;
            let text_buffers = &gpu.text_buffers;
            let areas: Vec<_> = gpu
                .glyph_positions
                .iter()
                .zip(&gpu.glyph_keys)
                .map(|(&(row, column), key)| TextArea {
                    buffer: glyph_buffers.get(key).expect("glyph shaped this frame"),
                    left: layout.rect.x as f32 + column as f32 * gpu.cell_width,
                    top: layout.rect.y as f32 + row as f32 * gpu.cell_height,
                    scale: 1.0,
                    bounds: pane_bounds,
                    default_color: Color::rgb(220, 220, 220),
                    custom_glyphs: &[],
                })
                .chain(
                    meta_buffers
                        .iter()
                        .map(|(key, left, top, [r, g, b])| TextArea {
                            buffer: text_buffers.get(key).expect("card meta shaped this frame"),
                            left: *left,
                            top: *top,
                            scale: 1.0,
                            bounds: pane_bounds,
                            default_color: Color::rgb(*r, *g, *b),
                            custom_glyphs: &[],
                        }),
                )
                .collect();
            gpu.text_renderer
                .prepare(
                    &gpu.device,
                    &gpu.queue,
                    &mut gpu.font_system,
                    &mut gpu.atlas,
                    &gpu.viewport,
                    areas,
                    &mut gpu.swash_cache,
                )
                .map_err(|error| format!("could not prepare pane text: {error}"))?;
            gpu.image_vertices.clear();
            let mut draw_layer = |indices: &[usize]| -> Vec<TextureDraw> {
                let mut draws = Vec::new();
                for &index in indices {
                    let placement = &frame_images[index];
                    let key = (layout.pane, placement.image);
                    // Images still in flight (client mode) are skipped until complete.
                    let Some(image) = pane_image(remote_view, graphics_store, key.0, key.1) else {
                        continue;
                    };
                    if !gpu.textures.contains_key(&key) {
                        continue;
                    }
                    let quad =
                        nulix::renderer::project_image_quad(nulix::renderer::ImageQuadInput {
                            pane: nulix::renderer::PixelRect {
                                x: layout.rect.x as f32,
                                y: layout.rect.y as f32,
                                width: layout.rect.width as f32,
                                height: layout.rect.height as f32,
                            },
                            cell: (gpu.cell_width, gpu.cell_height),
                            anchor: (
                                placement.column.min(i32::MAX as usize) as i32,
                                placement.row,
                            ),
                            cells: (placement.columns, placement.rows),
                            pixel_offset: (placement.x_offset, placement.y_offset),
                            source: (
                                placement.source_x,
                                placement.source_y,
                                placement.source_width,
                                placement.source_height,
                            ),
                            image: (image.width, image.height),
                        });
                    if let Some(quad) = quad {
                        let start = gpu.image_vertices.len() as u32;
                        append_image_quad_vertices(&mut gpu.image_vertices, quad, width, height);
                        draws.push(TextureDraw { key, start });
                    }
                }
                draws
            };
            let under_background_draws = draw_layer(&buckets.under_background);
            let under_text_draws = draw_layer(&buckets.under_text);
            let over_text_draws = draw_layer(&buckets.over_text);
            drop(draw_layer);
            let image_required = gpu.image_vertices.len() * std::mem::size_of::<ImageVertex>();
            if image_required > gpu.image_vertex_buffer_capacity_bytes {
                gpu.image_vertex_buffer_capacity_bytes =
                    nulix::renderer::next_vertex_buffer_capacity_bytes(
                        gpu.image_vertex_buffer_capacity_bytes,
                        image_required,
                    );
                gpu.image_vertex_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("kitty image quad vertex buffer"),
                    size: gpu.image_vertex_buffer_capacity_bytes as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            if image_required > 0 {
                gpu.queue.write_buffer(
                    &gpu.image_vertex_buffer,
                    0,
                    bytemuck::cast_slice(&gpu.image_vertices),
                );
            }
            gpu.upload_card_vertices();
            let required = gpu.vertices.len() * std::mem::size_of::<RectVertex>();
            let capacity = nulix::renderer::next_vertex_buffer_capacity_bytes(
                gpu.vertex_buffer_capacity_bytes,
                required,
            );
            if capacity > gpu.vertex_buffer_capacity_bytes {
                gpu.vertex_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("terminal reusable cell vertex buffer"),
                    size: capacity as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                gpu.vertex_buffer_capacity_bytes = capacity;
            }
            if required > 0 {
                gpu.queue
                    .write_buffer(&gpu.vertex_buffer, 0, bytemuck::cast_slice(&gpu.vertices));
            }
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("nulix pane renderer"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("terminal pane cells and text"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: if rendered_any {
                                wgpu::LoadOp::Load
                            } else {
                                wgpu::LoadOp::Clear(wgpu::Color {
                                    r: nulix::config::current().palette.clear_color()[0],
                                    g: nulix::config::current().palette.clear_color()[1],
                                    b: nulix::config::current().palette.clear_color()[2],
                                    a: nulix::config::current().palette.clear_color()[3],
                                })
                            },
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                let scissor = |pass: &mut wgpu::RenderPass<'_>, rect: Rect| {
                    pass.set_scissor_rect(
                        rect.x,
                        rect.y,
                        rect.width.min(gpu.config.width.saturating_sub(rect.x)),
                        rect.height.min(gpu.config.height.saturating_sub(rect.y)),
                    );
                };
                // Cards go first, over the pane background; they reach into
                // the grid padding, so they are clipped to the whole pane.
                if !gpu.card_vertices.is_empty() {
                    scissor(&mut pass, frame_rect);
                    pass.set_pipeline(&gpu.card_pipeline);
                    pass.set_vertex_buffer(0, gpu.card_vertex_buffer.slice(..));
                    pass.draw(0..gpu.card_vertices.len() as u32, 0..1);
                }
                scissor(&mut pass, layout.rect);
                render_texture_draws(
                    &mut pass,
                    &gpu.image_pipeline,
                    &gpu.image_vertex_buffer,
                    &gpu.textures,
                    &under_background_draws,
                );
                if background_vertices > 0 {
                    pass.set_pipeline(&gpu.rect_pipeline);
                    pass.set_vertex_buffer(0, gpu.vertex_buffer.slice(..));
                    pass.draw(0..background_vertices as u32, 0..1);
                }
                render_texture_draws(
                    &mut pass,
                    &gpu.image_pipeline,
                    &gpu.image_vertex_buffer,
                    &gpu.textures,
                    &under_text_draws,
                );
                gpu.text_renderer
                    .render(&gpu.atlas, &gpu.viewport, &mut pass)
                    .map_err(|error| format!("could not render pane text: {error}"))?;
                render_texture_draws(
                    &mut pass,
                    &gpu.image_pipeline,
                    &gpu.image_vertex_buffer,
                    &gpu.textures,
                    &over_text_draws,
                );
                if let Some(range) = overlay_vertex_range(background_vertices, gpu.vertices.len()) {
                    // The focus border follows the whole pane.
                    scissor(&mut pass, frame_rect);
                    pass.set_pipeline(&gpu.rect_pipeline);
                    pass.set_vertex_buffer(0, gpu.vertex_buffer.slice(..));
                    pass.draw(range, 0..1);
                }
            }
            gpu.queue.submit([encoder.finish()]);
            rendered_any = true;
        }
        if !rendered_any {
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("nulix empty surface"),
                });
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("clear surface with no visible panes"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: nulix::config::current().palette.clear_color()[0],
                                g: nulix::config::current().palette.clear_color()[1],
                                b: nulix::config::current().palette.clear_color()[2],
                                a: nulix::config::current().palette.clear_color()[3],
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
            }
            gpu.queue.submit([encoder.finish()]);
        }
        if !dividers.is_empty() {
            gpu.vertices.clear();
            for rect in &dividers {
                push_overlay_rect(
                    &mut gpu.vertices,
                    rect.x as f32,
                    rect.y as f32,
                    rect.right().min(gpu.config.width) as f32,
                    rect.bottom().min(gpu.config.height) as f32,
                    gpu.config.width as f32,
                    gpu.config.height as f32,
                    [48, 53, 62],
                );
            }
            let required = gpu.vertices.len() * std::mem::size_of::<RectVertex>();
            if required > gpu.vertex_buffer_capacity_bytes {
                let capacity = nulix::renderer::next_vertex_buffer_capacity_bytes(
                    gpu.vertex_buffer_capacity_bytes,
                    required,
                );
                gpu.vertex_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("terminal divider vertex buffer"),
                    size: capacity as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                gpu.vertex_buffer_capacity_bytes = capacity;
            }
            gpu.queue
                .write_buffer(&gpu.vertex_buffer, 0, bytemuck::cast_slice(&gpu.vertices));
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("nulix pane dividers"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pane divider overlay"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&gpu.rect_pipeline);
                pass.set_vertex_buffer(0, gpu.vertex_buffer.slice(..));
                for (index, rect) in dividers.iter().enumerate() {
                    pass.set_scissor_rect(
                        rect.x,
                        rect.y,
                        rect.width.min(gpu.config.width.saturating_sub(rect.x)),
                        rect.height.min(gpu.config.height.saturating_sub(rect.y)),
                    );
                    let start = (index * 6) as u32;
                    pass.draw(start..start + 6, 0..1);
                }
            }
            gpu.queue.submit([encoder.finish()]);
        }
        // Window chrome: the classic tab bar (several tabs only) or `nulix up`'s bars.
        let (mut chrome_rects, mut chrome_texts) = match self.ui_mode {
            UiMode::Up => chrome::up_overlay(&chrome::UpChrome {
                labels: &tab_labels,
                active: active_tab_index,
                activity: focused_activity,
                macos: cfg!(target_os = "macos"),
                left: sidebar_left,
                width: gpu.config.width - sidebar_left,
                height: gpu.config.height,
                cell_width: gpu.cell_width,
                cell_height: gpu.cell_height,
            }),
            UiMode::Classic if tab_count > 1 && tab_bar_height > 0 => classic_tab_bar_overlay(
                &tab_labels,
                active_tab_index,
                gpu.config.width,
                tab_bar_height,
            ),
            UiMode::Classic => (Vec::new(), Vec::new()),
        };
        chrome_rects.extend(sidebar_layout.rects);
        chrome_texts.extend(sidebar_layout.texts);
        let logo_draws = prepare_logo_draws(gpu, &sidebar_layout.icons);
        if !chrome_rects.is_empty() || !chrome_texts.is_empty() {
            gpu.vertices.clear();
            for rect in &chrome_rects {
                push_overlay_rect(
                    &mut gpu.vertices,
                    rect.x0,
                    rect.y0,
                    rect.x1,
                    rect.y1,
                    gpu.config.width as f32,
                    gpu.config.height as f32,
                    rect.color,
                );
            }
            let required = gpu.vertices.len() * std::mem::size_of::<RectVertex>();
            if required > gpu.vertex_buffer_capacity_bytes {
                let capacity = nulix::renderer::next_vertex_buffer_capacity_bytes(
                    gpu.vertex_buffer_capacity_bytes,
                    required,
                );
                gpu.vertex_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("terminal tab-bar vertex buffer"),
                    size: capacity as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                gpu.vertex_buffer_capacity_bytes = capacity;
            }
            if required > 0 {
                gpu.queue
                    .write_buffer(&gpu.vertex_buffer, 0, bytemuck::cast_slice(&gpu.vertices));
            }
            gpu.prepare_overlay_texts(&chrome_texts)
                .map_err(|error| format!("could not prepare tab labels: {error}"))?;
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("nulix tab bar"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("tab bar background and labels"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&gpu.rect_pipeline);
                pass.set_vertex_buffer(0, gpu.vertex_buffer.slice(..));
                pass.draw(0..gpu.vertices.len() as u32, 0..1);
                if let Some((buffer, _)) = &gpu.logo_vertex_buffer
                    && !logo_draws.is_empty()
                {
                    pass.set_pipeline(&gpu.image_pipeline);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    for (kind, size, start) in &logo_draws {
                        if let Some(texture) = gpu.logo_textures.get(&(*kind, *size)) {
                            pass.set_bind_group(0, &texture.bind_group, &[]);
                            pass.draw(*start..*start + 6, 0..1);
                        }
                    }
                }
                gpu.text_renderer
                    .render(&gpu.atlas, &gpu.viewport, &mut pass)
                    .map_err(|error| format!("could not render tab labels: {error}"))?;
            }
            gpu.queue.submit([encoder.finish()]);
        }
        if self.help_open && self.ui_mode == UiMode::Up {
            draw_help_overlay(gpu, &view)?;
        }
        gpu.queue.present(frame);
        Ok(FrameRecovery::WaitForEvent)
    }
}

fn main() {
    let args = parse_window_args(std::env::args_os().skip(1));
    if let Ok(args) = &args {
        // Set before any thread, PTY or server process exists, so every pane
        // shell (and an autostarted nulix-server) inherits the final value.
        match nulix_ui_env(args) {
            Some(value) => unsafe { std::env::set_var("NULIX_UI", value) },
            None => unsafe { std::env::remove_var("NULIX_UI") },
        }
    }
    let code = match args {
        Ok(WindowArgs::Help) => {
            print!("{USAGE}");
            0
        }
        Ok(WindowArgs::Standalone) => {
            nulix::config::init();
            run_terminal(None, UiMode::Classic)
        }
        Ok(WindowArgs::Up) => run_ui_switch(UiMode::Up),
        Ok(WindowArgs::Down) => run_ui_switch(UiMode::Classic),
        Ok(WindowArgs::Session(session)) => {
            // The client applies fonts and colours; the server reads the same
            // file for `shell` and `scrollback`.
            nulix::config::init();
            run_session_client(&session)
        }
        Err(error) => {
            eprintln!("nulix: {error}");
            eprint!("{USAGE}");
            2
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_new_tab_spawn_rolls_back_the_empty_tab() {
        use nulix::layout::{CellSize, TabSet};
        let mut tabs = TabSet::new(Rect::new(0, 0, 800, 600), CellSize::new(10, 10), 4, 5, 3);
        let original = tabs.active().unwrap().id();
        let mut spawn_attempted = false;
        let result = create_tab_with(&mut tabs, |_, _| {
            spawn_attempted = true;
            Err::<(), _>("injected PTY spawn failure".to_owned())
        });
        assert!(spawn_attempted);
        assert_eq!(result, Err("injected PTY spawn failure".to_owned()));
        assert_eq!(tabs.tabs().len(), 1);
        assert_eq!(tabs.active().unwrap().id(), original);
    }

    #[test]
    fn cwd_title_uses_the_basename_and_explicit_title_takes_precedence() {
        let cwd = std::path::Path::new("/tmp/project");
        assert_eq!(cwd_basename_title(cwd), "project");
        assert_eq!(pane_tab_title(cwd, None), "project");
        assert_eq!(pane_tab_title(cwd, Some("custom title")), "custom title");
        assert_eq!(pane_tab_title(cwd, None), "project", "reset returns to cwd");
        assert_eq!(cwd_basename_title(std::path::Path::new("/")), "shellux");
        let mut explicit_title = None;
        assert_eq!(
            apply_title_event(
                cwd,
                &mut explicit_title,
                &ModelEvent::Title("hello".to_owned())
            ),
            Some("hello".to_owned())
        );
        assert_eq!(
            apply_title_event(cwd, &mut explicit_title, &ModelEvent::ResetTitle),
            Some("project".to_owned())
        );
        let mut model = Model::new(20, 3);
        model.feed(b"\x1b]2;hello\x07");
        assert!(
            model
                .take_events()
                .contains(&ModelEvent::Title("hello".into()))
        );
    }

    #[test]
    fn pane_exit_uses_the_same_close_lifecycle_and_returns_resized_siblings() {
        use nulix::layout::{CellSize, Direction, TabSet};
        let mut tabs = TabSet::new(Rect::new(0, 0, 1200, 600), CellSize::new(10, 10), 4, 5, 3);
        let left = tabs.active().unwrap().active_pane();
        let right = tabs
            .active_mut()
            .unwrap()
            .split_focused(Direction::Horizontal)
            .unwrap();
        let before = tabs
            .active()
            .unwrap()
            .layout()
            .into_iter()
            .find(|pane| pane.pane == left)
            .unwrap()
            .cols;
        assert!(!close_pane_lifecycle(&mut tabs, right));
        let after = tabs.active().unwrap().layout();
        assert_eq!(after.len(), 1);
        assert!(after[0].cols > before);
    }

    #[test]
    #[cfg(unix)]
    fn two_headless_pty_models_keep_output_isolated() {
        use std::{
            path::PathBuf,
            time::{Duration, Instant},
        };

        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let first_mark = "PANE_ALPHA_MARK";
        let second_mark = "PANE_BETA_MARK";
        let first_pty = nulix::pty::Pty::spawn_with_args(
            "/bin/sh",
            ["-c", "printf PANE_ALPHA_MARK; sleep 0.1"],
            &cwd,
            80,
            24,
        )
        .expect("spawn first PTY");
        let second_pty = nulix::pty::Pty::spawn_with_args(
            "/bin/sh",
            ["-c", "printf PANE_BETA_MARK; sleep 0.1"],
            &cwd,
            80,
            24,
        )
        .expect("spawn second PTY");
        let mut first_model = Model::new(80, 24);
        let mut second_model = Model::new(80, 24);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            for bytes in first_pty.drain_output() {
                first_model.feed(&bytes);
            }
            for bytes in second_pty.drain_output() {
                second_model.feed(&bytes);
            }
            let first_text: String = first_model
                .visible_cells()
                .iter()
                .flatten()
                .map(|cell| cell.character)
                .collect();
            let second_text: String = second_model
                .visible_cells()
                .iter()
                .flatten()
                .map(|cell| cell.character)
                .collect();
            if first_text.contains(first_mark) && second_text.contains(second_mark) {
                assert!(!first_text.contains(second_mark));
                assert!(!second_text.contains(first_mark));
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("PTY output markers were not observed before the deadline");
    }
}
