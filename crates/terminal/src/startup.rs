//! Window startup: GPU and font setup, the first tab, new pane PTYs and
//! the layout pass that runs on every window resize.

use super::*;

/// Application id of the window: Wayland `app_id` and X11 `WM_CLASS`. Desktops
/// match it against `StartupWMClass` in `packaging/linux/nulix.desktop` to show
/// the nulix icon for the open window.
pub(super) const APP_ID: &str = "nulix";

fn window_attributes() -> WindowAttributes {
    let attributes = WindowAttributes::default().with_title("nulix");
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    let attributes = {
        use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
        let attributes = WindowAttributesExtWayland::with_name(attributes, APP_ID, APP_ID);
        WindowAttributesExtX11::with_name(attributes, APP_ID, APP_ID)
    };
    attributes
}

impl TerminalWindow {
    /// `session_socket` selects client mode: no local PTYs, models or control
    /// listener; the window attaches to that session server instead.
    pub(super) fn new(
        proxy: EventLoopProxy<UserEvent>,
        session_socket: Option<PathBuf>,
        ui_mode: UiMode,
    ) -> Self {
        // Session clients render the server's layout and keep the classic chrome.
        let ui_mode = if session_socket.is_some() {
            UiMode::Classic
        } else {
            ui_mode
        };
        let now = Instant::now();
        let control_server = if session_socket.is_some() {
            None
        } else {
            let control_server = start_control_server(proxy.clone());
            if let Some(server) = &control_server {
                // The value is established before any pane PTY is created and is inherited by every pane shell.
                unsafe { std::env::set_var("NULIX_SOCKET", server.socket_path().as_os_str()) };
            } else {
                unsafe { std::env::remove_var("NULIX_SOCKET") };
            }
            control_server
        };
        Self {
            window: None,
            gpu: None,
            tabs: None,
            panes: BTreeMap::new(),
            selection_origin: None,
            failed: false,
            modifiers: winit::keyboard::ModifiersState::empty(),
            caps_lock: false,
            num_lock: false,
            consumed_keys: ConsumedKeyPresses::default(),
            ime_gate: ImePreeditGate::default(),
            surface_retry: SurfaceRetryBackoff::default(),
            proxy,
            exit_poll: ExitPollBackoff::new(now),
            next_exit_poll: now,
            retry_redraw_at: None,
            running_tick_at: None,
            last_frame_at: Instant::now(),
            occluded: false,
            redraw_pending: false,
            cursor_position: PhysicalPosition::new(0.0, 0.0),
            clipboard: None,
            graphics: SharedGraphics::default(),
            _control_server: control_server,
            remote: session_socket.map(RemoteClient::new),
            ui_mode,
            help_open: false,
            sidebar: SidebarState::default(),
        }
    }

    pub(super) fn initialize(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let window = Arc::new(
            event_loop
                .create_window(window_attributes())
                .map_err(|e| format!("could not create nulix window: {e}"))?,
        );
        window.set_ime_allowed(true);
        let size = window.inner_size();
        let (width, height) = clamp_surface_size(size.width, size.height);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| format!("could not create GPU surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::default(),
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| {
            format!("could not find a GPU adapter compatible with the window surface: {e}")
        })?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("nulix device"),
            ..Default::default()
        }))
        .map_err(|e| format!("could not initialize GPU device: {e}"))?;
        let config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| "GPU adapter does not support the window surface".to_owned())?;
        surface.configure(&device, &config);
        let mut font_system = FontSystem::new();
        // NULIX_FONT / NULIX_FONT_SIZE override the config file's keys.
        let term_config = nulix::config::current();
        if let Some(font) = std::env::var_os("NULIX_FONT")
            .map(PathBuf::from)
            .or_else(|| term_config.font.clone())
        {
            font_system.db_mut().load_font_file(font).ok();
        }
        let font_size = std::env::var("NULIX_FONT_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|value: &f32| {
                value.is_finite() && nulix::config::FONT_SIZE_RANGE.contains(value)
            })
            .or(term_config.font_size)
            .unwrap_or(14.0);
        let metrics = Metrics::new(font_size, font_size * 1.35);
        let mut measure = Buffer::new(&mut font_system, metrics);
        measure.set_text(
            "M",
            &Attrs::new().family(Family::Monospace),
            cosmic_text::Shaping::Advanced,
            None,
        );
        measure.shape_until_scroll(&mut font_system, true);
        let (cell_width, cell_height) = measure
            .layout_runs()
            .next()
            .and_then(|run| {
                run.glyphs
                    .first()
                    .map(|glyph| (glyph.w.max(1.0), run.line_height.max(1.0)))
            })
            .unwrap_or((font_size * 0.6, font_size * 1.35));
        let (physical_font_size, physical_cell_width, physical_cell_height) =
            project_terminal_metrics(font_size, cell_width, cell_height, window.scale_factor());
        let cache = Cache::new(&device);
        let mut atlas = TextAtlas::new(&device, &queue, &cache, config.format);
        let text_renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);
        let viewport = Viewport::new(&device, &cache);
        let swash_cache = SwashCache::new();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("terminal cell color shader"),
            source: wgpu::ShaderSource::Wgsl(r#"
                struct Out { @builtin(position) position: vec4<f32>, @location(0) color: vec3<f32> };
                @vertex fn vs_main(@location(0) p: vec2<f32>, @location(1) c: vec3<f32>) -> Out { var o: Out; o.position=vec4<f32>(p,0.0,1.0); o.color=c; return o; }
                @fragment fn fs_main(i: Out) -> @location(0) vec4<f32> { return vec4<f32>(i.color,1.0); }
            "#.into()),
        });
        let rect_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terminal cell color pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RectVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x3],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let image_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kitty image texture layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        let image_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kitty image sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let image_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kitty image shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("image.wgsl").into()),
        });
        let image_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kitty image pipeline layout"),
                bind_group_layouts: &[Some(&image_bind_group_layout)],
                immediate_size: 0,
            });
        let image_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kitty image pipeline"),
            layout: Some(&image_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &image_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<ImageVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &image_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let card_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nulix up block card shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("card.wgsl").into()),
        });
        let card_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("nulix up block card pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &card_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<cards::CardVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2,
                        1 => Float32x2,
                        2 => Float32x2,
                        3 => Float32x2,
                        4 => Float32x3,
                        5 => Float32x3
                    ],
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &card_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let card_vertex_buffer_capacity_bytes = 6 * std::mem::size_of::<cards::CardVertex>();
        let card_vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("nulix up block card vertex buffer"),
            size: card_vertex_buffer_capacity_bytes as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vertex_buffer_capacity_bytes = 1024;
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal reusable cell vertex buffer"),
            size: vertex_buffer_capacity_bytes as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let image_vertex_buffer_capacity_bytes = 6 * std::mem::size_of::<ImageVertex>();
        let image_vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kitty image quad vertex buffer"),
            size: image_vertex_buffer_capacity_bytes as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.window = Some(Arc::clone(&window));
        if let Some(remote) = self.remote.as_mut() {
            // The attach itself waits in about_to_wait until the size settled.
            remote.settle = AttachSettle::new(Instant::now());
        } else {
            self.create_initial_tab(width, height, physical_cell_width, physical_cell_height)?;
        }
        self.gpu = Some(GpuState {
            surface,
            device,
            queue,
            config,
            font_system,
            swash_cache,
            atlas,
            text_renderer,
            viewport,
            cell_width: physical_cell_width,
            cell_height: physical_cell_height,
            font_size: physical_font_size,
            logical_font_size: font_size,
            logical_cell_width: cell_width,
            logical_cell_height: cell_height,
            rect_pipeline,
            image_pipeline,
            image_bind_group_layout,
            image_sampler,
            textures: BTreeMap::new(),
            logo_textures: BTreeMap::new(),
            logo_vertex_buffer: None,
            vertices: Vec::new(),
            vertex_buffer,
            vertex_buffer_capacity_bytes,
            image_vertices: Vec::new(),
            image_vertex_buffer,
            image_vertex_buffer_capacity_bytes,
            card_pipeline,
            card_vertices: Vec::new(),
            glyph_buffers: ShapedBufferCache::new(glyph_cache::GLYPH_CAPACITY),
            text_buffers: ShapedBufferCache::new(glyph_cache::TEXT_CAPACITY),
            glyph_positions: Vec::new(),
            glyph_keys: Vec::new(),
            card_vertex_buffer,
            card_vertex_buffer_capacity_bytes,
        });
        Ok(())
    }

    pub(super) fn create_initial_tab(
        &mut self,
        width: u32,
        height: u32,
        physical_cell_width: f32,
        physical_cell_height: f32,
    ) -> Result<(), String> {
        let tabs = TabSet::new(
            chrome::content_rect(
                self.ui_mode,
                self.chrome_window(width, height, physical_cell_width),
                1,
                physical_cell_height,
            ),
            CellSize::new(
                physical_cell_width.ceil() as u32,
                physical_cell_height.ceil() as u32,
            ),
            4,
            20,
            5,
        );
        let pane_id = tabs.active().expect("initial tab exists").active_pane();
        let (cols, rows) = tabs
            .active()
            .expect("initial tab exists")
            .layout()
            .into_iter()
            .find(|layout| layout.pane == pane_id && !layout.hidden)
            .map(|layout| {
                chrome::pane_grid_layout(self.ui_mode, layout, physical_cell_width.ceil() as u32)
            })
            .map(|layout| (layout.cols as usize, layout.rows as usize))
            .unwrap_or_else(|| grid_size(width, height, physical_cell_width, physical_cell_height));
        self.tabs = Some(tabs);
        self.panes.insert(
            pane_id,
            Self::create_pane(
                pane_id,
                cols,
                rows,
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                self.proxy.clone(),
            )?,
        );
        Ok(())
    }

    pub(super) fn create_pane(
        pane_id: PaneId,
        cols: usize,
        rows: usize,
        cwd: PathBuf,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Result<Pane, String> {
        let wakeup = Arc::new(WakeupGate::default());
        let notify_wakeup = Arc::clone(&wakeup);
        let pty = nulix::pty::Pty::spawn_shell_notified(
            cwd.clone(),
            cols as u16,
            rows as u16,
            move || {
                if notify_wakeup.request() {
                    let _ = proxy.send_event(UserEvent::PtyOutput(pane_id));
                }
            },
        )
        .map_err(|error| format!("could not start shell PTY for pane {}: {error}", pane_id.0))?;
        Ok(Pane {
            pty,
            model: Model::with_scrollback_limit(cols, rows, nulix::config::current().scrollback),
            graphics: PaneGraphics::default(),
            title: cwd_basename_title(&cwd),
            explicit_title: None,
            cwd,
            wakeup,
            wheel: WheelAccumulator::default(),
            selection_router: SelectionRouter::default(),
        })
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let (w, h) = clamp_surface_size(width, height);
        gpu.config.width = w;
        gpu.config.height = h;
        gpu.surface.configure(&gpu.device, &gpu.config);
        if let Some(remote) = self.remote.as_mut() {
            if remote.connection.is_none() {
                // Not attached yet: the settled size goes into `Hello` instead.
                remote.settle.resized(Instant::now());
                return;
            }
            // The server adopts the window metrics and answers with layout and full frames.
            remote.send(WindowMetrics::new(w, h, gpu.cell_width, gpu.cell_height).resize());
            return;
        }
        let Some(tabs) = self.tabs.as_mut() else {
            return;
        };
        let cell = CellSize::new(gpu.cell_width.ceil() as u32, gpu.cell_height.ceil() as u32);
        let sidebar = sidebar_px(self.ui_mode, self.sidebar.visible, gpu.cell_width, w, false);
        let layouts = chrome::relayout_tabs(
            self.ui_mode,
            tabs,
            Rect::new(sidebar, 0, w - sidebar, h),
            cell,
            gpu.cell_height,
        );
        for layout in layouts {
            if let Some(pane) = self.panes.get_mut(&layout.pane)
                && !layout.hidden
            {
                pane.graphics.resize_model(
                    &mut pane.model,
                    layout.cols as usize,
                    layout.rows as usize,
                );
                let _ = pane.pty.resize(
                    layout.cols.min(u16::MAX as u32) as u16,
                    layout.rows.min(u16::MAX as u32) as u16,
                    layout.rect.width.min(u16::MAX as u32) as u16,
                    layout.rect.height.min(u16::MAX as u32) as u16,
                );
            }
        }
    }
}
