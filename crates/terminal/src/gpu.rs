//! GPU state of the nulix window and the draw helpers that do not need the
//! window itself: textures, quads, overlay rects, shaped text and the F1 help.

use super::*;

pub(super) struct GpuState {
    pub(super) surface: wgpu::Surface<'static>,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) config: wgpu::SurfaceConfiguration,
    pub(super) font_system: FontSystem,
    pub(super) swash_cache: SwashCache,
    pub(super) atlas: TextAtlas,
    pub(super) text_renderer: TextRenderer,
    pub(super) viewport: Viewport,
    pub(super) cell_width: f32,
    pub(super) cell_height: f32,
    pub(super) font_size: f32,
    pub(super) logical_font_size: f32,
    pub(super) logical_cell_width: f32,
    pub(super) logical_cell_height: f32,
    pub(super) rect_pipeline: wgpu::RenderPipeline,
    pub(super) image_pipeline: wgpu::RenderPipeline,
    pub(super) image_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) image_sampler: wgpu::Sampler,
    pub(super) textures: BTreeMap<(PaneId, u32), ImageTexture>,
    /// Sidebar agent logos, scaled to their pixel size (rebuilt when it changes).
    pub(super) logo_textures: BTreeMap<(sidebar::AgentKind, u32), ImageTexture>,
    pub(super) logo_vertex_buffer: Option<(wgpu::Buffer, usize)>,
    pub(super) vertices: Vec<RectVertex>,
    pub(super) vertex_buffer: wgpu::Buffer,
    pub(super) vertex_buffer_capacity_bytes: usize,
    pub(super) image_vertices: Vec<ImageVertex>,
    pub(super) image_vertex_buffer: wgpu::Buffer,
    pub(super) image_vertex_buffer_capacity_bytes: usize,
    pub(super) card_pipeline: wgpu::RenderPipeline,
    pub(super) card_vertices: Vec<cards::CardVertex>,
    pub(super) card_vertex_buffer: wgpu::Buffer,
    pub(super) card_vertex_buffer_capacity_bytes: usize,
    /// Shaped grid glyphs keyed by content, shared by every pane.
    pub(super) glyph_buffers: ShapedBufferCache<GlyphKey, Buffer>,
    /// Shaped chrome, help and card meta text runs keyed by content.
    pub(super) text_buffers: ShapedBufferCache<TextKey, Buffer>,
    /// Per-pane scratch: grid positions with a glyph and their cache keys.
    pub(super) glyph_positions: Vec<(usize, usize)>,
    pub(super) glyph_keys: Vec<GlyphKey>,
}

impl GpuState {
    /// Starts a draw for the shaped-buffer caches; they drop everything when
    /// the font metrics changed (for example on a device scale change).
    pub(super) fn begin_text_frame(&mut self) {
        let metrics = FontMetricsKey::new(self.font_size, self.cell_width, self.cell_height);
        self.glyph_buffers.begin_frame(metrics);
        self.text_buffers.begin_frame(metrics);
    }

    /// Copies `card_vertices` into the card vertex buffer, growing it first.
    pub(super) fn upload_card_vertices(&mut self) {
        let required = self.card_vertices.len() * std::mem::size_of::<cards::CardVertex>();
        if required > self.card_vertex_buffer_capacity_bytes {
            self.card_vertex_buffer_capacity_bytes =
                nulix::renderer::next_vertex_buffer_capacity_bytes(
                    self.card_vertex_buffer_capacity_bytes,
                    required,
                );
            self.card_vertex_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("nulix up block card vertex buffer"),
                size: self.card_vertex_buffer_capacity_bytes as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if required > 0 {
            self.queue.write_buffer(
                &self.card_vertex_buffer,
                0,
                bytemuck::cast_slice(&self.card_vertices),
            );
        }
    }

    /// Shapes window-chrome text runs and prepares them for `text_renderer`
    /// over the whole window viewport.
    pub(super) fn prepare_overlay_texts(
        &mut self,
        texts: &[chrome::OverlayText],
    ) -> Result<(), glyphon::PrepareError> {
        let metrics = Metrics::new(self.font_size, self.cell_height);
        let keys: Vec<TextKey> = texts
            .iter()
            .map(|item| TextKey::new(&item.text, item.color, item.width.max(1.0), item.height))
            .collect();
        for key in &keys {
            let font_system = &mut self.font_system;
            self.text_buffers
                .ensure(key, || shape_text_key(font_system, metrics, key));
        }
        let text_buffers = &self.text_buffers;
        let areas: Vec<_> = keys
            .iter()
            .zip(texts)
            .map(|(key, item)| TextArea {
                buffer: text_buffers.get(key).expect("text run shaped this frame"),
                left: item.left,
                top: item.top,
                scale: 1.0,
                bounds: TextBounds {
                    left: item.clip[0],
                    top: item.clip[1],
                    right: item.clip[2],
                    bottom: item.clip[3],
                },
                default_color: Color::rgb(item.color[0], item.color[1], item.color[2]),
                custom_glyphs: &[],
            })
            .collect();
        self.viewport.update(
            &self.queue,
            Resolution {
                width: self.config.width,
                height: self.config.height,
            },
        );
        self.text_renderer.prepare(
            &self.device,
            &self.queue,
            &mut self.font_system,
            &mut self.atlas,
            &self.viewport,
            areas,
            &mut self.swash_cache,
        )
    }
}

/// Draws `nulix up`'s F1 help over the finished frame: the translucent scrim
/// and the rounded panel through the card pipeline, then the panel text.
pub(super) fn draw_help_overlay(
    gpu: &mut GpuState,
    view: &wgpu::TextureView,
) -> Result<(), String> {
    let (width, height) = (gpu.config.width, gpu.config.height);
    let layout = help::help_layout(
        &help::help_groups(cfg!(target_os = "macos")),
        width,
        height,
        gpu.cell_width,
        gpu.cell_height,
    );
    gpu.card_vertices.clear();
    cards::push_scrim_vertices(
        &mut gpu.card_vertices,
        help::SCRIM,
        help::SCRIM_OPACITY,
        width as f32,
        height as f32,
    );
    cards::push_card_vertices(
        &mut gpu.card_vertices,
        cards::CardRect {
            x0: layout.x0,
            y0: layout.y0,
            x1: layout.x1,
            y1: layout.y1,
        },
        cards::CardStyle {
            fill: chrome::SURFACE,
            border: help::PANEL_BORDER,
            border_px: 1.0,
        },
        width as f32,
        height as f32,
    );
    gpu.upload_card_vertices();
    let panel_visible = layout.x1 > layout.x0 && layout.y1 > layout.y0;
    if panel_visible {
        gpu.prepare_overlay_texts(&layout.texts)
            .map_err(|error| format!("could not prepare the help text: {error}"))?;
    }
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nulix up help"),
        });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("help scrim, panel and text"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&gpu.card_pipeline);
        pass.set_vertex_buffer(0, gpu.card_vertex_buffer.slice(..));
        pass.draw(0..gpu.card_vertices.len() as u32, 0..1);
        if panel_visible {
            gpu.text_renderer
                .render(&gpu.atlas, &gpu.viewport, &mut pass)
                .map_err(|error| format!("could not render the help text: {error}"))?;
        }
    }
    gpu.queue.submit([encoder.finish()]);
    Ok(())
}

pub(super) struct ImageTexture {
    pub(super) _texture: wgpu::Texture,
    pub(super) bind_group: wgpu::BindGroup,
}

#[derive(Clone, Copy)]
pub(super) struct TextureDraw {
    pub(super) key: (PaneId, u32),
    pub(super) start: u32,
}

pub(super) fn render_texture_draws<'a>(
    pass: &mut wgpu::RenderPass<'a>,
    pipeline: &'a wgpu::RenderPipeline,
    vertex_buffer: &'a wgpu::Buffer,
    textures: &'a BTreeMap<(PaneId, u32), ImageTexture>,
    draws: &'a [TextureDraw],
) {
    if draws.is_empty() {
        return;
    }
    pass.set_pipeline(pipeline);
    pass.set_vertex_buffer(0, vertex_buffer.slice(..));
    for draw in draws {
        if let Some(texture) = textures.get(&draw.key) {
            pass.set_bind_group(0, &texture.bind_group, &[]);
            pass.draw(draw.start..draw.start + 6, 0..1);
        }
    }
}

pub(super) fn retain_live_textures<T>(
    textures: &mut BTreeMap<(PaneId, u32), T>,
    mut image_exists: impl FnMut(PaneId, u32) -> bool,
) {
    textures.retain(|(pane, id), _| image_exists(*pane, *id));
}

pub(super) fn upload_image_texture(
    gpu: &mut GpuState,
    pane: PaneId,
    id: u32,
    image: &graphics::DecodedImage,
) -> bool {
    if image.width == 0
        || image.height == 0
        || image.width > gpu.device.limits().max_texture_dimension_2d
        || image.height > gpu.device.limits().max_texture_dimension_2d
    {
        return false;
    }
    let texture = rgba_texture(gpu, image.width, image.height, &image.rgba);
    gpu.textures.insert((pane, id), texture);
    true
}

/// A sampled sRGB texture holding `rgba` (straight alpha, `width` x `height`).
pub(super) fn rgba_texture(gpu: &GpuState, width: u32, height: u32, rgba: &[u8]) -> ImageTexture {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("decoded RGBA image"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("image bind group"),
        layout: &gpu.image_bind_group_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&gpu.image_sampler),
            },
        ],
    });
    ImageTexture {
        _texture: texture,
        bind_group,
    }
}

/// Makes sure every sidebar logo has a texture at its drawn size, then
/// writes their quads into the logo vertex buffer; returns the draws.
pub(super) fn prepare_logo_draws(
    gpu: &mut GpuState,
    icons: &[sidebar::OverlayIcon],
) -> Vec<(sidebar::AgentKind, u32, u32)> {
    let (width, height) = (gpu.config.width as f32, gpu.config.height as f32);
    let mut vertices = Vec::new();
    let mut draws = Vec::new();
    for icon in icons {
        let size = icon.size as u32;
        let key = (icon.kind, size);
        if !gpu.logo_textures.contains_key(&key) {
            let Some(rgba) = sidebar::logo_rgba(icon.kind, size) else {
                continue;
            };
            // Only the current size of each logo is kept.
            gpu.logo_textures.retain(|(kind, _), _| *kind != icon.kind);
            let texture = rgba_texture(gpu, size, size, &rgba);
            gpu.logo_textures.insert(key, texture);
        }
        let start = vertices.len() as u32;
        append_image_quad_vertices(
            &mut vertices,
            nulix::renderer::ImageQuad {
                destination: nulix::renderer::PixelRect {
                    x: icon.x,
                    y: icon.y,
                    width: icon.size,
                    height: icon.size,
                },
                uv: [0.0, 0.0, 1.0, 1.0],
            },
            width,
            height,
        );
        draws.push((icon.kind, size, start));
    }
    let required = vertices.len() * std::mem::size_of::<ImageVertex>();
    if required == 0 {
        return Vec::new();
    }
    if gpu
        .logo_vertex_buffer
        .as_ref()
        .is_none_or(|(_, capacity)| *capacity < required)
    {
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sidebar logo vertex buffer"),
            size: required as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.logo_vertex_buffer = Some((buffer, required));
    }
    if let Some((buffer, _)) = &gpu.logo_vertex_buffer {
        gpu.queue
            .write_buffer(buffer, 0, bytemuck::cast_slice(&vertices));
    }
    draws
}

pub(super) fn append_image_quad_vertices(
    vertices: &mut Vec<ImageVertex>,
    quad: nulix::renderer::ImageQuad,
    width: f32,
    height: f32,
) {
    let x0 = quad.destination.x / width * 2.0 - 1.0;
    let x1 = (quad.destination.x + quad.destination.width) / width * 2.0 - 1.0;
    let y0 = 1.0 - quad.destination.y / height * 2.0;
    let y1 = 1.0 - (quad.destination.y + quad.destination.height) / height * 2.0;
    let [u0, v0, u1, v1] = quad.uv;
    for (x, y, u, v) in [
        (x0, y0, u0, v0),
        (x1, y0, u1, v0),
        (x1, y1, u1, v1),
        (x0, y0, u0, v0),
        (x1, y1, u1, v1),
        (x0, y1, u0, v1),
    ] {
        vertices.push(ImageVertex {
            position: [x, y],
            uv: [u, v],
        });
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct RectVertex {
    pub(super) position: [f32; 2],
    pub(super) color: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct ImageVertex {
    pub(super) position: [f32; 2],
    pub(super) uv: [f32; 2],
}

pub(super) fn overlay_vertex_range(
    background_vertices: usize,
    total_vertices: usize,
) -> Option<std::ops::Range<u32>> {
    (total_vertices > background_vertices)
        .then_some(background_vertices as u32..total_vertices as u32)
}

pub(super) fn block_marker_bounds(cell_width: f32, cell_height: f32) -> [f32; 4] {
    let marker_width = cell_width.clamp(0.0, 2.5);
    let top = cell_height.clamp(0.0, 2.0);
    [
        cell_width - marker_width,
        top,
        cell_width,
        (cell_height - 2.0).max(top),
    ]
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_overlay_rect(
    vertices: &mut Vec<RectVertex>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    viewport_width: f32,
    viewport_height: f32,
    color: [u8; 3],
) {
    if viewport_width <= 0.0 || viewport_height <= 0.0 || x1 <= x0 || y1 <= y0 {
        return;
    }
    let points = [
        [
            x0 / viewport_width * 2.0 - 1.0,
            1.0 - y0 / viewport_height * 2.0,
        ],
        [
            x1 / viewport_width * 2.0 - 1.0,
            1.0 - y0 / viewport_height * 2.0,
        ],
        [
            x1 / viewport_width * 2.0 - 1.0,
            1.0 - y1 / viewport_height * 2.0,
        ],
        [
            x0 / viewport_width * 2.0 - 1.0,
            1.0 - y1 / viewport_height * 2.0,
        ],
    ];
    let color = color.map(nulix::renderer::srgb_to_linear);
    for point in [0, 1, 2, 0, 2, 3] {
        vertices.push(RectVertex {
            position: points[point],
            color,
        });
    }
}

/// Shapes one text run into a new buffer of the given bounds.
pub(super) fn shape_text_buffer(
    font_system: &mut FontSystem,
    metrics: Metrics,
    bounds: (f32, f32),
    text: &str,
    attrs: &Attrs<'_>,
) -> Buffer {
    let mut buffer = Buffer::new(font_system, metrics);
    buffer.set_size(Some(bounds.0), Some(bounds.1));
    buffer.set_text(text, attrs, cosmic_text::Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, true);
    buffer
}

/// Shapes a chrome or card text run in its colour (see [`TextKey`]).
pub(super) fn shape_text_key(
    font_system: &mut FontSystem,
    metrics: Metrics,
    key: &TextKey,
) -> Buffer {
    let [r, g, b] = key.color;
    shape_text_buffer(
        font_system,
        metrics,
        (
            f32::from_bits(key.width_bits),
            f32::from_bits(key.height_bits),
        ),
        &key.text,
        &Attrs::new()
            .family(Family::Monospace)
            .color(Color::rgb(r, g, b)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_or_quota_evicted_images_drop_their_cached_texture_keys() {
        let mut cached = std::collections::BTreeMap::from([
            ((PaneId(1), 10), "deleted"),
            ((PaneId(2), 20), "quota-evicted"),
            ((PaneId(2), 21), "still-live"),
        ]);
        retain_live_textures(&mut cached, |pane, id| (pane, id) == (PaneId(2), 21));
        assert_eq!(
            cached,
            std::collections::BTreeMap::from([((PaneId(2), 21), "still-live")])
        );
    }

    #[test]
    fn decoration_vertices_are_separate_for_compositing_after_text() {
        assert_eq!(overlay_vertex_range(12, 24), Some(12..24));
        assert_eq!(overlay_vertex_range(12, 12), None);
    }

    #[test]
    fn block_marker_uses_the_first_cell_trailing_padding() {
        assert_eq!(block_marker_bounds(8.0, 20.0), [5.5, 2.0, 8.0, 18.0]);
    }
}
