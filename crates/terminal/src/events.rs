//! The winit event loop of the window: window events, PTY wakeups, control
//! requests and timers.

use super::*;

impl ApplicationHandler<UserEvent> for TerminalWindow {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() || self.failed {
            return;
        }
        if let Err(e) = self.initialize(event_loop) {
            eprintln!("nulix: {e}");
            self.failed = true;
            event_loop.exit();
            return;
        }
        self.request_redraw();
    }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::PtyOutput(pane_id) => {
                if let Some(pane) = self.panes.get(&pane_id) {
                    pane.wakeup.acknowledge();
                }
                self.receive_output(pane_id, event_loop);
            }
            UserEvent::GraphicsDecoded(pane_id, anchor, completion) => {
                self.finish_graphics(pane_id, anchor, completion);
                self.apply_segments(pane_id);
                if self.focused_pane_id() == Some(pane_id) {
                    self.refresh_window_title();
                }
                self.request_redraw();
            }
            UserEvent::Control(request, reply) => {
                let response = self.control_command(request, event_loop);
                let _ = reply.send(response);
            }
            UserEvent::Remote(event) => self.remote_event(event, event_loop),
        }
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                if let Some(remote) = self.remote.as_mut() {
                    // Detach leaves the session and its shells running on the server.
                    remote.closing = true;
                    if let Some(connection) = &remote.connection {
                        let _ = connection.detach();
                    }
                }
                self.panes.clear();
                event_loop.exit()
            }
            WindowEvent::Resized(s) => {
                self.resize(s.width, s.height);
                self.request_redraw();
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if !occluded {
                    self.retry_redraw_at = None;
                    self.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw_pending = false;
                if self.occluded {
                    return;
                }
                let drawn = self.draw();
                self.last_frame_at = Instant::now();
                match drawn {
                    Ok(FrameRecovery::RetryAfter(delay)) => {
                        self.retry_redraw_at = Some(Instant::now() + delay)
                    }
                    Ok(FrameRecovery::WaitForEvent) => {}
                    Err(e) => {
                        eprintln!("nulix: {e}");
                        self.failed = true;
                        event_loop.exit();
                    }
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::Ime(winit::event::Ime::Preedit(preedit, _)) => {
                self.ime_gate.preedit(&preedit);
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => {
                if self.help_open {
                    // The help swallows typed input like any other key.
                } else if let Some(modes) = self.focused_modes() {
                    let bytes = encode_ime_commit_with_flags(&text, modes.keyboard_flags);
                    let _ = self.write_focused(&bytes);
                    self.scroll_focused_to_bottom();
                }
                self.request_redraw();
                self.ime_gate.commit();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released => {
                if self.consumed_keys.suppress_release(event.physical_key) {
                    return;
                }
                let flags = self
                    .focused_modes()
                    .map_or(KeyboardFlags::empty(), |modes| modes.keyboard_flags);
                if !flags.contains(KeyboardFlags::REPORT_EVENT_TYPES) {
                    return;
                }
                let key = key_from_winit(
                    &event.logical_key,
                    event.text.as_deref(),
                    event.physical_key,
                    !flags.is_empty(),
                );
                let modifiers = key_modifiers(self.modifiers, self.caps_lock, self.num_lock);
                if let Some(mut input) = key
                    && let Some(modes) = self.focused_modes()
                {
                    input.associated_text = event.text.as_deref();
                    let modifiers =
                        modifier_event_state(modifiers, input.key, KeyEventKind::Release);
                    if let Some(bytes) = encode_key_with_flags(
                        input,
                        modifiers,
                        modes.app_cursor,
                        flags,
                        KeyEventKind::Release,
                    ) {
                        let _ = self.write_focused(&bytes);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if self.consumed_keys.suppress_press(event.physical_key) {
                    return;
                }
                if !event.repeat {
                    match &event.logical_key {
                        Key::Named(NamedKey::CapsLock) => self.caps_lock = !self.caps_lock,
                        Key::Named(NamedKey::NumLock) => self.num_lock = !self.num_lock,
                        _ => {}
                    }
                }
                let mods = key_modifiers(self.modifiers, self.caps_lock, self.num_lock);
                let help_route = help::route_help_key(
                    self.ui_mode,
                    self.help_open,
                    self.focused_modes()
                        .is_some_and(|modes| modes.alternate_screen),
                    help::help_key(&event.logical_key, mods),
                );
                match help_route {
                    HelpRoute::Open | HelpRoute::Close => {
                        self.help_open = help_route == HelpRoute::Open;
                        self.consumed_keys.mark(event.physical_key);
                        self.request_redraw();
                        return;
                    }
                    HelpRoute::Swallow => {
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                    HelpRoute::PassThrough => {}
                }
                if self.ui_mode == UiMode::Up
                    && self.remote.is_none()
                    && sidebar_shortcut(&event.logical_key, mods, cfg!(target_os = "macos"))
                {
                    self.toggle_sidebar();
                    self.consumed_keys.mark(event.physical_key);
                    return;
                }
                let tab_count = self.tab_count();
                let active_tab_index = self.active_tab_index();
                if let Some(action) = tab_shortcut(
                    &event.logical_key,
                    mods,
                    cfg!(target_os = "macos"),
                    tab_count,
                    active_tab_index,
                ) {
                    self.apply_tab_action(action, event_loop);
                    self.consumed_keys.mark(event.physical_key);
                    return;
                }
                let action = block_shortcut(&event.logical_key, mods, cfg!(target_os = "macos"));
                let action = route_block_shortcut(
                    action,
                    self.focused_modes()
                        .is_some_and(|modes| modes.alternate_screen),
                );
                if let Some(action) = action {
                    self.handle_block_shortcut(action);
                    self.consumed_keys.mark(event.physical_key);
                    return;
                }
                match pane_action(&event.logical_key, mods, cfg!(target_os = "macos")) {
                    Some(PaneAction::SplitRight) => {
                        if let Err(error) = self.split_focused(Direction::Horizontal) {
                            eprintln!("nulix: {error}");
                        }
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                    Some(PaneAction::SplitDown) => {
                        if let Err(error) = self.split_focused(Direction::Vertical) {
                            eprintln!("nulix: {error}");
                        }
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                    Some(PaneAction::Close) => {
                        self.close_focused(event_loop);
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                    Some(PaneAction::Focus(direction)) => {
                        self.focus_direction(direction);
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                    None => {}
                }
                let kitty_flags = self
                    .focused_modes()
                    .map_or(KeyboardFlags::empty(), |modes| modes.keyboard_flags);
                let kitty_active = kitty_flags.intersects(
                    KeyboardFlags::DISAMBIGUATE
                        | KeyboardFlags::REPORT_EVENT_TYPES
                        | KeyboardFlags::REPORT_ALL,
                );
                let terminal_input = key_from_winit(
                    &event.logical_key,
                    event.text.as_deref(),
                    event.physical_key,
                    kitty_active,
                );
                let terminal_key = terminal_input.map(|input| input.key);
                if let Some(TerminalKey::Text(text)) = terminal_key {
                    let clipboard_shortcut = (mods.control && mods.shift)
                        || (cfg!(target_os = "macos") && mods.super_key);
                    if clipboard_shortcut && text.eq_ignore_ascii_case("c") {
                        self.copy_selection();
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                    if clipboard_shortcut && text.eq_ignore_ascii_case("v") {
                        self.paste_clipboard();
                        self.consumed_keys.mark(event.physical_key);
                        return;
                    }
                }
                let suppress_key =
                    terminal_key.is_some_and(|key| self.ime_gate.suppresses_key(key, mods.control));
                if let (Some(key), Some(modes)) = (terminal_key, self.focused_modes())
                    && !suppress_key
                {
                    let app_cursor = modes.app_cursor;
                    let mut input = terminal_input.unwrap_or_else(|| KeyInput::new(key));
                    input.associated_text = event.text.as_deref();
                    let kind = if event.repeat {
                        KeyEventKind::Repeat
                    } else {
                        KeyEventKind::Press
                    };
                    let protocol_modifiers = modifier_event_state(mods, key, kind);
                    if let Some(bytes) = encode_key_with_flags(
                        input,
                        protocol_modifiers,
                        app_cursor,
                        modes.keyboard_flags,
                        kind,
                    ) {
                        let _ = self.write_focused(&bytes);
                    }
                    self.scroll_focused_to_bottom();
                }
                self.request_redraw();
            }
            WindowEvent::Ime(winit::event::Ime::Enabled) => {}
            WindowEvent::Ime(winit::event::Ime::Disabled) => self.ime_gate.disable(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_position = position;
                let endpoint = if let Some(origin) = self.selection_origin {
                    let gpu = self.gpu.as_ref();
                    gpu.and_then(|gpu| {
                        pane_cell_for_id(
                            position.x,
                            position.y,
                            origin,
                            &self.pane_layouts(),
                            gpu.cell_width,
                            gpu.cell_height,
                        )
                    })
                } else {
                    self.pane_and_cell_at_cursor()
                };
                if let Some((pane_id, column, row)) = endpoint
                    && let Some(router) = self.selection_router_mut(pane_id)
                    && router.cursor_moved(Some((column, row))) == PointerAction::Extend
                {
                    self.selection_op(pane_id, SelectionOp::Extend { column, row });
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = if button == MouseButton::Left {
                    PointerButton::Primary
                } else {
                    PointerButton::Other
                };
                let state = if state == ElementState::Pressed {
                    PointerState::Pressed
                } else {
                    PointerState::Released
                };
                if self.help_open && state == PointerState::Pressed {
                    // A click anywhere closes the help and does nothing else.
                    self.help_open = false;
                    self.request_redraw();
                    return;
                }
                if state == PointerState::Pressed
                    && button == PointerButton::Primary
                    && (self.sidebar_click(event_loop) || self.up_chrome_click(event_loop))
                {
                    return;
                }
                if state == PointerState::Pressed && button == PointerButton::Primary {
                    let tab_count = self.tab_count();
                    if let Some(remote) = self.remote.as_mut()
                        && let Some(gpu) = self.gpu.as_ref()
                        && self.cursor_position.y >= 0.0
                        && self.cursor_position.y
                            < f64::from(tab_bar_height(tab_count, gpu.cell_height))
                        && let Some(index) =
                            tab_index_at(self.cursor_position.x, gpu.config.width, tab_count)
                    {
                        remote.layout(LayoutAction::SelectTab { index });
                        return;
                    }
                    let bar_height = self
                        .gpu
                        .as_ref()
                        .map_or(0, |gpu| tab_bar_height(tab_count, gpu.cell_height));
                    if self.cursor_position.y >= 0.0
                        && self.cursor_position.y < f64::from(bar_height)
                        && let Some(gpu) = self.gpu.as_ref()
                        && let Some(index) =
                            tab_index_at(self.cursor_position.x, gpu.config.width, tab_count)
                        && let Some(tabs) = self.tabs.as_mut()
                    {
                        tabs.select(index);
                        self.refresh_window_title();
                        self.request_redraw();
                        return;
                    }
                }
                let hit = self.pane_and_cell_at_cursor();
                if state == PointerState::Pressed
                    && button == PointerButton::Primary
                    && let Some(previous) = self.selection_origin
                    && Some(previous) != hit.map(|(pane_id, _, _)| pane_id)
                    && let Some(router) = self.selection_router_mut(previous)
                {
                    let _ = router.mouse_input(
                        PointerButton::Primary,
                        PointerState::Released,
                        None,
                        Instant::now(),
                    );
                }
                if state == PointerState::Pressed
                    && let Some((pane_id, _, _)) = hit
                    && self.focused_pane_id() != Some(pane_id)
                    && let Some(remote) = self.remote.as_mut()
                {
                    remote.layout(LayoutAction::FocusPane { pane: pane_id.0 });
                }
                if state == PointerState::Pressed
                    && let Some((pane_id, _, _)) = hit
                    && let Some(tab) = self.tabs.as_mut().and_then(TabSet::active_mut)
                {
                    let _ = tab.focus_by_click(
                        self.cursor_position.x.max(0.0) as u32,
                        self.cursor_position.y.max(0.0) as u32,
                    );
                    debug_assert_eq!(tab.active_pane(), pane_id);
                }
                if state == PointerState::Pressed && button == PointerButton::Primary {
                    self.selection_origin = hit.map(|(pane_id, _, _)| pane_id);
                }
                let route_id =
                    selection_target(self.selection_origin, hit.map(|(id, _, _)| id), state);
                let route_cell = route_id.and_then(|id| {
                    if state == PointerState::Pressed {
                        hit
                    } else {
                        let gpu = self.gpu.as_ref()?;
                        pane_cell_for_id(
                            self.cursor_position.x,
                            self.cursor_position.y,
                            id,
                            &self.pane_layouts(),
                            gpu.cell_width,
                            gpu.cell_height,
                        )
                    }
                });
                let action = route_id
                    .and_then(|pane_id| {
                        let router = self.selection_router_mut(pane_id)?;
                        let cell = route_cell.map(|(_, column, row)| (column, row));
                        Some(router.mouse_input(button, state, cell, Instant::now()))
                    })
                    .unwrap_or(PointerAction::Ignore);
                let pane_id = route_id;
                match action {
                    PointerAction::Begin(gesture) => {
                        if let (Some((_, column, row)), Some(pane_id)) = (route_cell, pane_id) {
                            let kind = match gesture {
                                SelectionGesture::Simple => SelectionType::Simple,
                                SelectionGesture::Semantic => SelectionType::Semantic,
                                SelectionGesture::Lines => SelectionType::Lines,
                            };
                            self.selection_op(pane_id, SelectionOp::Begin { column, row, kind });
                        }
                    }
                    PointerAction::Clear => {
                        if let Some(pane_id) = pane_id {
                            self.selection_op(pane_id, SelectionOp::Clear);
                        }
                    }
                    _ => {}
                }
                if action != PointerAction::Ignore {
                    self.request_redraw();
                }
                if state == PointerState::Released && button == PointerButton::Primary {
                    self.selection_origin = None;
                }
            }
            WindowEvent::MouseWheel { delta, .. } if self.remote.is_some() => {
                self.remote_wheel(delta);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some((pane_id, _, _)) = self.pane_and_cell_at_cursor()
                    && let Some(pane) = self.panes.get_mut(&pane_id)
                    && !pane.model.mouse_or_alternate_screen_active()
                {
                    let line_delta = match delta {
                        MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                        MouseScrollDelta::PixelDelta(pos) => pos.y / 16.0,
                    };
                    let lines = pane.wheel.push_lines(line_delta);
                    if lines > 0 {
                        pane.model.scroll_up(lines as usize);
                    }
                    if lines < 0 {
                        pane.model.scroll_down(lines.unsigned_abs() as usize);
                    }
                    if lines != 0 {
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(gpu) = self.gpu.as_mut() {
                    (gpu.font_size, gpu.cell_width, gpu.cell_height) = project_terminal_metrics(
                        gpu.logical_font_size,
                        gpu.logical_cell_width,
                        gpu.logical_cell_height,
                        scale_factor,
                    );
                    // Shaped buffers keep their Metrics; the text caches drop
                    // them at the next draw because the metrics changed.
                }
                if let Some(window) = self.window.as_ref() {
                    let size = window.inner_size();
                    self.resize(size.width, size.height);
                    self.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if !self.panes.is_empty() && now >= self.next_exit_poll {
            self.poll_child_exit(event_loop);
        }
        if self.retry_redraw_at.is_some_and(|deadline| deadline <= now) {
            self.retry_redraw_at = None;
            self.request_redraw();
        }
        if let (Some(remote), Some(gpu)) = (self.remote.as_mut(), self.gpu.as_ref())
            && remote.settle.due(now)
        {
            let metrics = WindowMetrics::new(
                gpu.config.width,
                gpu.config.height,
                gpu.cell_width,
                gpu.cell_height,
            );
            if let Err(error) = remote.attach(metrics, self.proxy.clone()) {
                eprintln!("nulix: {error}");
                remote.closing = true;
                self.failed = true;
                event_loop.exit();
                return;
            }
        }
        let any_running = self.pane_layouts().iter().any(|layout| {
            !layout.hidden
                && self
                    .panes
                    .get(&layout.pane)
                    .is_some_and(|pane| pane.model.blocks().activity() == PaneActivity::Running)
        });
        let (redraw, tick) =
            chrome::running_tick(self.ui_mode, any_running, now, self.running_tick_at);
        self.running_tick_at = tick;
        if redraw {
            self.request_redraw();
        }
        if self.ui_mode == UiMode::Up && self.remote.is_none() && self.sidebar.visible {
            if self.sidebar.refresh_at.is_none_or(|at| at <= now) {
                if self.refresh_sidebar() {
                    self.request_redraw();
                }
                self.sidebar.refresh_at = Some(now + SIDEBAR_REFRESH);
            }
        } else {
            self.sidebar.refresh_at = None;
        }
        let attach_deadline = self
            .remote
            .as_ref()
            .and_then(|remote| remote.settle.deadline());
        let next_deadline = [
            (!self.panes.is_empty()).then_some(self.next_exit_poll),
            self.retry_redraw_at,
            self.running_tick_at,
            self.sidebar.refresh_at,
            attach_deadline,
        ]
        .into_iter()
        .flatten()
        .min();
        event_loop.set_control_flow(next_deadline.map_or(
            winit::event_loop::ControlFlow::Wait,
            winit::event_loop::ControlFlow::WaitUntil,
        ));
    }
}
