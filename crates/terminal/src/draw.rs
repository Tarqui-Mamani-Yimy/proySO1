//! One frame of the window: every visible pane (cards, cell backgrounds,
//! block decorations, focus frame, text and kitty images), then the pane
//! dividers, the window chrome with the up-mode sidebar, and the F1 help.
//!
//! [`TerminalWindow::draw`] reads the window state once and hands each step
//! only what it needs, so the steps borrow the GPU state and nothing else.

use super::*;

/// Divider colour between panes.
const DIVIDER: [u8; 3] = [48, 53, 62];
/// Focus frame colour around the focused pane.
const FOCUS_BORDER: [u8; 3] = [90, 145, 205];

/// What one pane shows this frame, from its local model or a server frame.
struct PaneFrame {
    input: PaneRenderInput,
    images: Vec<nulix::attach::FramePlacement>,
    /// Up mode only: the command blocks drawn as cards.
    block_cards: Vec<nulix::renderer::BlockCard>,
    selected_block: Option<u64>,
}

/// A card's right-aligned meta text (`12ms ✓`), shaped this frame.
struct MetaText {
    key: TextKey,
    left: f32,
    top: f32,
    color: [u8; 3],
}

/// The texture draws of a pane's three kitty image layers.
struct ImageLayerDraws {
    under_background: Vec<TextureDraw>,
    under_text: Vec<TextureDraw>,
    over_text: Vec<TextureDraw>,
}

impl TerminalWindow {
    pub(super) fn draw(&mut self) -> Result<FrameRecovery, String> {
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
        let frame = match acquire_frame(gpu, &mut self.surface_retry)? {
            Ok(frame) => frame,
            Err(recovery) => return Ok(recovery),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut rendered_any = false;
        let graphics_store = &self.graphics.store;
        let remote_view = self.remote.as_ref().map(|remote| &remote.view);
        retain_live_textures(&mut gpu.textures, |pane, id| {
            pane_image(remote_view, graphics_store, pane, id).is_some()
        });
        gpu.begin_text_frame();
        // `nulix up` draws command blocks as rounded cards (standalone window only).
        let up_cards = self.ui_mode == UiMode::Up && remote_view.is_none();
        let layout_cell_width = gpu.cell_width.ceil() as u32;
        let now = std::time::SystemTime::now();
        // A lone pane needs no focus frame in up mode; it only adds a box.
        let focus_frame = !up_cards || layouts.iter().filter(|l| !l.hidden).count() > 1;
        for layout in layouts.iter().filter(|layout| !layout.hidden) {
            let Some(pane) = pane_frame(layout.pane, remote_view, &self.panes, up_cards) else {
                continue;
            };
            let palette = &nulix::config::current().palette;
            let cells = pane.input.render_cells(palette);
            // The whole pane around the grid; equal to `layout.rect` in classic mode.
            let frame_rect = chrome::pane_frame_rect(self.ui_mode, layout.rect, layout_cell_width);
            let meta = push_cards(gpu, &pane, &cells, layout.rect, layout_cell_width, now);
            // Placements arrive sorted by z and placement order, so the list
            // position breaks z ties exactly like the placement insertion order.
            let layer_items: Vec<_> = pane
                .images
                .iter()
                .enumerate()
                .map(|(index, placement)| nulix::renderer::ImageLayerItem {
                    z: placement.z,
                    insertion: index as u64,
                })
                .collect();
            let buckets = nulix::renderer::bucket_image_layers(&layer_items);
            gpu.vertices.clear();
            // In up mode default-background cells leave the card fill (or the
            // cleared pane background) visible. In classic mode the pane area
            // still holds the surface clear colour (the palette background),
            // so the rect would change nothing, unless an image drawn beneath
            // the cell backgrounds must be covered.
            let skip_default_background = up_cards || buckets.under_background.is_empty();
            push_cell_backgrounds(gpu, &cells, layout.rect, palette, skip_default_background);
            push_braille_dots(gpu, &cells, layout.rect);
            let background_vertices = gpu.vertices.len();
            // Up mode draws cards instead of the classic block markers.
            if !up_cards {
                push_block_decorations(gpu, &pane.input.decorations, layout.rect);
            }
            if focus_frame && focused == Some(layout.pane) {
                push_focus_frame(gpu, frame_rect);
            }
            prepare_pane_text(gpu, &cells, layout.rect, &meta)?;
            let layers = prepare_image_draws(
                gpu,
                layout.pane,
                layout.rect,
                &pane.images,
                &buckets,
                |id| pane_image(remote_view, graphics_store, layout.pane, id),
            );
            upload_image_vertices(gpu);
            gpu.upload_card_vertices();
            upload_rect_vertices(gpu, "terminal reusable cell vertex buffer");
            render_pane(
                gpu,
                &view,
                rendered_any,
                layout.rect,
                frame_rect,
                background_vertices,
                &layers,
            )?;
            rendered_any = true;
        }
        if !rendered_any {
            clear_surface(gpu, &view);
        }
        if !dividers.is_empty() {
            draw_dividers(gpu, &view, &dividers);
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
            draw_chrome(gpu, &view, &chrome_rects, &chrome_texts, &logo_draws)?;
        }
        if self.help_open && self.ui_mode == UiMode::Up {
            draw_help_overlay(gpu, &view)?;
        }
        gpu.queue.present(frame);
        Ok(FrameRecovery::WaitForEvent)
    }
}

/// The surface texture of this frame, or how to recover when there is none.
fn acquire_frame(
    gpu: &mut GpuState,
    surface_retry: &mut SurfaceRetryBackoff,
) -> Result<Result<wgpu::SurfaceTexture, FrameRecovery>, String> {
    let frame = match gpu.surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(frame)
        | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
        wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
            gpu.surface.configure(&gpu.device, &gpu.config);
            return Ok(Err(FrameRecovery::RetryAfter(surface_retry.next_delay())));
        }
        wgpu::CurrentSurfaceTexture::Timeout => {
            return Ok(Err(nulix::renderer::frame_recovery(
                SurfaceFailure::Timeout,
            )));
        }
        wgpu::CurrentSurfaceTexture::Occluded => {
            return Ok(Err(nulix::renderer::frame_recovery(
                SurfaceFailure::Occluded,
            )));
        }
        wgpu::CurrentSurfaceTexture::Validation => {
            return Err("GPU surface reported a validation error while acquiring a frame".into());
        }
    };
    surface_retry.reset();
    Ok(Ok(frame))
}

/// What pane `id` shows: the server's frame in client mode, else its model.
/// Both reduce to the same render input and projected kitty placements, so
/// the GPU code is shared.
fn pane_frame(
    id: PaneId,
    remote_view: Option<&RemoteView>,
    panes: &BTreeMap<PaneId, Pane>,
    up_cards: bool,
) -> Option<PaneFrame> {
    if let Some(view) = remote_view {
        let pane_view = view.pane(id.0)?;
        return Some(PaneFrame {
            input: pane_view.render_input(),
            images: pane_view.placements.clone(),
            block_cards: Vec::new(),
            selected_block: None,
        });
    }
    let pane = panes.get(&id)?;
    let input = PaneRenderInput::from_model(&pane.model);
    let images = frame_placements(&pane.graphics.placements, &pane.model);
    let block_cards = if up_cards {
        nulix::block_cards(&pane.model, input.rows.len())
    } else {
        Vec::new()
    };
    Some(PaneFrame {
        input,
        images,
        block_cards,
        selected_block: pane.model.selected_block_id(),
    })
}

/// Fills the card vertices of this pane and shapes each card's meta text,
/// returned for the text pass.
fn push_cards(
    gpu: &mut GpuState,
    pane: &PaneFrame,
    cells: &[Vec<nulix::renderer::RenderCell>],
    rect: Rect,
    layout_cell_width: u32,
    now: std::time::SystemTime,
) -> Vec<MetaText> {
    gpu.card_vertices.clear();
    let mut meta = Vec::new();
    for card in &pane.block_cards {
        let card = cards::trim_blank_tail(*card, |row| {
            cells
                .get(row)
                .is_none_or(|line| line.iter().all(|cell| cell.character == ' '))
        });
        cards::push_card_vertices(
            &mut gpu.card_vertices,
            cards::card_rect(&card, rect, gpu.cell_height, layout_cell_width / 2),
            cards::card_style(&card, pane.selected_block == Some(card.block_id)),
            gpu.config.width as f32,
            gpu.config.height as f32,
        );
        let parts = cards::card_meta(&card, now);
        let Some(row) = card.prompt_row.filter(|_| !parts.is_empty()) else {
            continue;
        };
        let characters: Vec<char> = cells[row].iter().map(|cell| cell.character).collect();
        let Some(mut column) = cards::meta_column(&characters, cards::meta_width(&parts)) else {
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
            meta.push(MetaText {
                key,
                left: rect.x as f32 + column as f32 * gpu.cell_width,
                top: rect.y as f32 + row as f32 * gpu.cell_height,
                color: part.color,
            });
            column += columns;
        }
    }
    meta
}

/// One rect per cell whose background must be painted.
fn push_cell_backgrounds(
    gpu: &mut GpuState,
    cells: &[Vec<nulix::renderer::RenderCell>],
    rect: Rect,
    palette: &nulix::renderer::Palette,
    skip_default_background: bool,
) {
    let (width, height) = (gpu.config.width as f32, gpu.config.height as f32);
    for (row, line) in cells.iter().enumerate() {
        for (column, cell) in line.iter().enumerate() {
            if skip_default_background && cell.background == palette.background {
                continue;
            }
            push_overlay_rect(
                &mut gpu.vertices,
                rect.x as f32 + column as f32 * gpu.cell_width,
                rect.y as f32 + row as f32 * gpu.cell_height,
                rect.x as f32 + (column + 1) as f32 * gpu.cell_width,
                rect.y as f32 + (row + 1) as f32 * gpu.cell_height,
                width,
                height,
                cell.background,
            );
        }
    }
}

/// Braille patterns drawn as dots in their foreground colour, with the cell
/// backgrounds and before the text (the font never draws them, see
/// `nulix::renderer::braille_dot_mask`).
fn push_braille_dots(gpu: &mut GpuState, cells: &[Vec<nulix::renderer::RenderCell>], rect: Rect) {
    let (width, height) = (gpu.config.width as f32, gpu.config.height as f32);
    for (row, line) in cells.iter().enumerate() {
        for (column, cell) in line.iter().enumerate() {
            let Some(mask) = nulix::renderer::braille_dot_mask(cell.character) else {
                continue;
            };
            let left = rect.x as f32 + column as f32 * gpu.cell_width;
            let top = rect.y as f32 + row as f32 * gpu.cell_height;
            for [x0, y0, x1, y1] in
                nulix::renderer::braille_dot_rects(mask, gpu.cell_width, gpu.cell_height)
            {
                push_overlay_rect(
                    &mut gpu.vertices,
                    (left + x0).round(),
                    (top + y0).round(),
                    (left + x0).round() + (x1 - x0),
                    (top + y0).round() + (y1 - y0),
                    width,
                    height,
                    cell.foreground,
                );
            }
        }
    }
}

/// Classic block markers: a separator line above a block and a marker in
/// its first cell, coloured by the block's state.
fn push_block_decorations(
    gpu: &mut GpuState,
    decorations: &[nulix::renderer::BlockDecoration],
    rect: Rect,
) {
    let (width, height) = (gpu.config.width as f32, gpu.config.height as f32);
    for decoration in decorations {
        let color = match decoration.color {
            BlockDecorationColor::Accent => [105, 165, 220],
            BlockDecorationColor::Success => [80, 200, 120],
            BlockDecorationColor::Failure => [230, 75, 75],
            BlockDecorationColor::Muted => [110, 115, 125],
        };
        if let Some(row) = decoration.separator_row {
            let y = rect.y as f32 + row as f32 * gpu.cell_height;
            push_overlay_rect(
                &mut gpu.vertices,
                rect.x as f32,
                y,
                rect.x as f32 + rect.width as f32,
                y + 1.5,
                width,
                height,
                color,
            );
        }
        let row_top = rect.y as f32 + decoration.marker_row as f32 * gpu.cell_height;
        let [x0, y0, x1, y1] = block_marker_bounds(gpu.cell_width, gpu.cell_height);
        push_overlay_rect(
            &mut gpu.vertices,
            rect.x as f32 + x0,
            row_top + y0,
            rect.x as f32 + x1,
            row_top + y1,
            width,
            height,
            color,
        );
    }
}

/// A 1 px frame around the whole pane.
fn push_focus_frame(gpu: &mut GpuState, frame_rect: Rect) {
    let (width, height) = (gpu.config.width as f32, gpu.config.height as f32);
    let x = frame_rect.x as f32;
    let y = frame_rect.y as f32;
    let right = (x + frame_rect.width as f32).min(width);
    let bottom = (y + frame_rect.height as f32).min(height);
    for [x0, y0, x1, y1] in [
        [x, y, right, y + 1.0],
        [x, bottom - 1.0, right, bottom],
        [x, y, x + 1.0, bottom],
        [right - 1.0, y, right, bottom],
    ] {
        push_overlay_rect(
            &mut gpu.vertices,
            x0,
            y0,
            x1,
            y1,
            width,
            height,
            FOCUS_BORDER,
        );
    }
}

/// Shapes the pane's glyphs (once per distinct content, shared by every cell
/// and pane, see `glyph_cache.rs`) and prepares them with the card meta text.
fn prepare_pane_text(
    gpu: &mut GpuState,
    cells: &[Vec<nulix::renderer::RenderCell>],
    rect: Rect,
    meta: &[MetaText],
) -> Result<(), String> {
    collect_glyph_positions(cells, &mut gpu.glyph_positions);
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
        left: rect.x as i32,
        top: rect.y as i32,
        right: rect.right().min(gpu.config.width) as i32,
        bottom: rect.bottom().min(gpu.config.height) as i32,
    };
    let glyph_buffers = &gpu.glyph_buffers;
    let text_buffers = &gpu.text_buffers;
    let areas: Vec<_> = gpu
        .glyph_positions
        .iter()
        .zip(&gpu.glyph_keys)
        .map(|(&(row, column), key)| TextArea {
            buffer: glyph_buffers.get(key).expect("glyph shaped this frame"),
            left: rect.x as f32 + column as f32 * gpu.cell_width,
            top: rect.y as f32 + row as f32 * gpu.cell_height,
            scale: 1.0,
            bounds: pane_bounds,
            default_color: Color::rgb(220, 220, 220),
            custom_glyphs: &[],
        })
        .chain(meta.iter().map(|text| {
            let [r, g, b] = text.color;
            TextArea {
                buffer: text_buffers
                    .get(&text.key)
                    .expect("card meta shaped this frame"),
                left: text.left,
                top: text.top,
                scale: 1.0,
                bounds: pane_bounds,
                default_color: Color::rgb(r, g, b),
                custom_glyphs: &[],
            }
        }))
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
        .map_err(|error| format!("could not prepare pane text: {error}"))
}

/// Projects the pane's kitty placements into image quads, one list per
/// layer. Images still in flight (client mode) or without a texture are
/// skipped until complete.
fn prepare_image_draws<'a>(
    gpu: &mut GpuState,
    pane: PaneId,
    rect: Rect,
    images: &[nulix::attach::FramePlacement],
    buckets: &nulix::renderer::ImageLayerBuckets,
    image_of: impl Fn(u32) -> Option<&'a DecodedImage>,
) -> ImageLayerDraws {
    gpu.image_vertices.clear();
    let (width, height) = (gpu.config.width as f32, gpu.config.height as f32);
    let mut layer = |indices: &[usize]| -> Vec<TextureDraw> {
        let mut draws = Vec::new();
        for &index in indices {
            let placement = &images[index];
            let key = (pane, placement.image);
            let Some(image) = image_of(key.1) else {
                continue;
            };
            if !gpu.textures.contains_key(&key) {
                continue;
            }
            let quad = nulix::renderer::project_image_quad(nulix::renderer::ImageQuadInput {
                pane: nulix::renderer::PixelRect {
                    x: rect.x as f32,
                    y: rect.y as f32,
                    width: rect.width as f32,
                    height: rect.height as f32,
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
    ImageLayerDraws {
        under_background: layer(&buckets.under_background),
        under_text: layer(&buckets.under_text),
        over_text: layer(&buckets.over_text),
    }
}

/// Grows the image vertex buffer when needed and writes this pane's quads.
fn upload_image_vertices(gpu: &mut GpuState) {
    let required = gpu.image_vertices.len() * std::mem::size_of::<ImageVertex>();
    if required > gpu.image_vertex_buffer_capacity_bytes {
        gpu.image_vertex_buffer_capacity_bytes = nulix::renderer::next_vertex_buffer_capacity_bytes(
            gpu.image_vertex_buffer_capacity_bytes,
            required,
        );
        gpu.image_vertex_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kitty image quad vertex buffer"),
            size: gpu.image_vertex_buffer_capacity_bytes as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }
    if required > 0 {
        gpu.queue.write_buffer(
            &gpu.image_vertex_buffer,
            0,
            bytemuck::cast_slice(&gpu.image_vertices),
        );
    }
}

/// Grows the shared rect vertex buffer when needed and writes `gpu.vertices`.
fn upload_rect_vertices(gpu: &mut GpuState, label: &'static str) {
    let required = gpu.vertices.len() * std::mem::size_of::<RectVertex>();
    if required > gpu.vertex_buffer_capacity_bytes {
        let capacity = nulix::renderer::next_vertex_buffer_capacity_bytes(
            gpu.vertex_buffer_capacity_bytes,
            required,
        );
        gpu.vertex_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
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
}

/// The palette background as the surface clear colour.
fn clear_color() -> wgpu::Color {
    let [r, g, b, a] = nulix::config::current().palette.clear_color();
    wgpu::Color { r, g, b, a }
}

/// One colour attachment on the frame, cleared first or loaded.
fn color_attachment(
    view: &wgpu::TextureView,
    clear: bool,
) -> Option<wgpu::RenderPassColorAttachment<'_>> {
    Some(wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: if clear {
                wgpu::LoadOp::Clear(clear_color())
            } else {
                wgpu::LoadOp::Load
            },
            store: wgpu::StoreOp::Store,
        },
    })
}

/// Records one pane: cards, images beneath the cells, cell backgrounds,
/// images beneath the text, text, images above it, then decorations and the
/// focus frame. The first pane of the frame clears the surface.
fn render_pane(
    gpu: &mut GpuState,
    view: &wgpu::TextureView,
    rendered_any: bool,
    rect: Rect,
    frame_rect: Rect,
    background_vertices: usize,
    layers: &ImageLayerDraws,
) -> Result<(), String> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nulix pane renderer"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal pane cells and text"),
            color_attachments: &[color_attachment(view, !rendered_any)],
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
        scissor(&mut pass, rect);
        render_texture_draws(
            &mut pass,
            &gpu.image_pipeline,
            &gpu.image_vertex_buffer,
            &gpu.textures,
            &layers.under_background,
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
            &layers.under_text,
        );
        gpu.text_renderer
            .render(&gpu.atlas, &gpu.viewport, &mut pass)
            .map_err(|error| format!("could not render pane text: {error}"))?;
        render_texture_draws(
            &mut pass,
            &gpu.image_pipeline,
            &gpu.image_vertex_buffer,
            &gpu.textures,
            &layers.over_text,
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
    Ok(())
}

/// Clears the surface when no pane is visible.
fn clear_surface(gpu: &mut GpuState, view: &wgpu::TextureView) {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nulix empty surface"),
        });
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clear surface with no visible panes"),
            color_attachments: &[color_attachment(view, true)],
            ..Default::default()
        });
    }
    gpu.queue.submit([encoder.finish()]);
}

/// The lines between split panes, each clipped to its own rect.
fn draw_dividers(gpu: &mut GpuState, view: &wgpu::TextureView, dividers: &[Rect]) {
    gpu.vertices.clear();
    for rect in dividers {
        push_overlay_rect(
            &mut gpu.vertices,
            rect.x as f32,
            rect.y as f32,
            rect.right().min(gpu.config.width) as f32,
            rect.bottom().min(gpu.config.height) as f32,
            gpu.config.width as f32,
            gpu.config.height as f32,
            DIVIDER,
        );
    }
    upload_rect_vertices(gpu, "terminal divider vertex buffer");
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nulix pane dividers"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pane divider overlay"),
            color_attachments: &[color_attachment(view, false)],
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

/// Window chrome: bars and sidebar rects, the sidebar's agent logos, then
/// the chrome text on top.
fn draw_chrome(
    gpu: &mut GpuState,
    view: &wgpu::TextureView,
    rects: &[chrome::OverlayRect],
    texts: &[chrome::OverlayText],
    logo_draws: &[(sidebar::AgentKind, u32, u32)],
) -> Result<(), String> {
    gpu.vertices.clear();
    for rect in rects {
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
    upload_rect_vertices(gpu, "terminal tab-bar vertex buffer");
    gpu.prepare_overlay_texts(texts)
        .map_err(|error| format!("could not prepare tab labels: {error}"))?;
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nulix tab bar"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("tab bar background and labels"),
            color_attachments: &[color_attachment(view, false)],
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
            for (kind, size, start) in logo_draws {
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
    Ok(())
}
