//! Requests from the local control socket (`nulixctl`, `nulix up`) run on
//! the window.

use super::*;

impl TerminalWindow {
    pub(super) fn control_command(
        &mut self,
        request: ControlRequest,
        event_loop: &ActiveEventLoop,
    ) -> ControlResponse {
        let id = Some(request.id);
        let fail = |code, message: String| ControlResponse {
            id,
            outcome: ControlOutcome::Failure(ControlError::for_request(id, code, message)),
        };
        let result = match request.command {
            ControlCommand::List => {
                let Some(tabs) = self.tabs.as_ref() else {
                    return fail(
                        ControlErrorCode::Unavailable,
                        "pane layout is not initialized".into(),
                    );
                };
                let active = tabs.active_index().unwrap_or(0);
                let values: Vec<_> = tabs.tabs().iter().enumerate().map(|(index, tab)| {
                    let panes: Vec<_> = tab.layout_tree().panes().iter().map(|pane_id| {
                        let pane = self.panes.get(pane_id).map(|pane| control::ListPane {
                            cwd: &pane.cwd,
                            title: &pane.title,
                            model: &pane.model,
                        });
                        let focused = index == active && tab.active_pane() == *pane_id;
                        control::list_pane_entry(pane_id.0, focused, pane)
                    }).collect();
                    serde_json::json!({"index": index, "active": index == active, "panes": panes})
                }).collect();
                serde_json::json!({"tabs": values})
            }
            ControlCommand::NewTab => match self.new_tab() {
                Ok(()) => {
                    let index = self
                        .tabs
                        .as_ref()
                        .and_then(|tabs| tabs.active_index())
                        .unwrap_or(0);
                    let pane = self
                        .tabs
                        .as_ref()
                        .and_then(|tabs| tabs.active())
                        .map(|tab| tab.active_pane().0)
                        .unwrap_or(0);
                    serde_json::json!({"index": index, "pane": pane})
                }
                Err(error) => return fail(ControlErrorCode::OperationRefused, error),
            },
            ControlCommand::Split { pane, direction } => {
                if let Some(pane_id) = pane
                    && !self.focus_pane_id(PaneId(pane_id))
                {
                    return fail(
                        ControlErrorCode::NotFound,
                        format!("pane {pane_id} does not exist"),
                    );
                }
                let direction = match direction {
                    control::ControlDirection::Right => Direction::Horizontal,
                    control::ControlDirection::Down => Direction::Vertical,
                };
                match self.split_focused(direction) {
                    Ok(()) => {
                        serde_json::json!({"pane": self.focused_pane_id().map(|pane| pane.0)})
                    }
                    Err(error) => return fail(ControlErrorCode::OperationRefused, error),
                }
            }
            ControlCommand::Focus { pane } => {
                if !self.focus_pane_id(PaneId(pane)) {
                    return fail(
                        ControlErrorCode::NotFound,
                        format!("pane {pane} does not exist"),
                    );
                }
                self.request_redraw();
                serde_json::json!({"pane": pane})
            }
            ControlCommand::Close { pane } => {
                let pane_id = PaneId(pane);
                let Some(tabs) = self.tabs.as_mut() else {
                    return fail(
                        ControlErrorCode::Unavailable,
                        "pane layout is not initialized".into(),
                    );
                };
                if !tabs
                    .tabs()
                    .iter()
                    .any(|tab| tab.layout_tree().panes().contains(&pane_id))
                {
                    return fail(
                        ControlErrorCode::NotFound,
                        format!("pane {pane} does not exist"),
                    );
                }
                let close_window = close_pane_lifecycle(tabs, pane_id);
                self.panes.remove(&pane_id);
                self.graphics.store.remove_pane(pane_id);
                if close_window {
                    self.panes.clear();
                    self.graphics.store = GraphicsStore::default();
                    if let Some(gpu) = self.gpu.as_mut() {
                        gpu.textures.clear();
                    }
                    event_loop.exit();
                } else {
                    if let Some(gpu) = self.gpu.as_ref() {
                        self.resize(gpu.config.width, gpu.config.height);
                    }
                    self.refresh_window_title();
                    self.request_redraw();
                }
                serde_json::json!({"closed": pane})
            }
            ControlCommand::SendText { pane, text } => {
                let pane_id = pane.map(PaneId).or_else(|| self.focused_pane_id());
                let Some(pane_id) = pane_id else {
                    return fail(ControlErrorCode::Unavailable, "no focused pane".into());
                };
                let Some(target) = self.panes.get_mut(&pane_id) else {
                    return fail(
                        ControlErrorCode::NotFound,
                        format!("pane {} does not exist", pane_id.0),
                    );
                };
                if let Err(error) = target.pty.write(text.as_bytes()) {
                    return fail(
                        ControlErrorCode::Unavailable,
                        format!("could not write to PTY: {error}"),
                    );
                }
                target.model.scroll_to_bottom();
                self.request_redraw();
                serde_json::json!({"pane": pane_id.0, "written": text.len()})
            }
            ControlCommand::Block { pane, block } => {
                let Some(pane_id) = pane.map(PaneId).or_else(|| self.focused_pane_id()) else {
                    return fail(ControlErrorCode::Unavailable, "no focused pane".into());
                };
                let Some(target) = self.panes.get(&pane_id) else {
                    return fail(
                        ControlErrorCode::NotFound,
                        format!("pane {} does not exist", pane_id.0),
                    );
                };
                match control::block_result(pane_id.0, &target.model, block) {
                    Ok(result) => result,
                    Err((code, message)) => return fail(code, message),
                }
            }
            ControlCommand::GetText { pane, scope } => {
                let pane_id = pane.map(PaneId).or_else(|| self.focused_pane_id());
                let Some(pane_id) = pane_id else {
                    return fail(ControlErrorCode::Unavailable, "no focused pane".into());
                };
                let Some(target) = self.panes.get(&pane_id) else {
                    return fail(
                        ControlErrorCode::NotFound,
                        format!("pane {} does not exist", pane_id.0),
                    );
                };
                let text = match scope {
                    TextScope::Screen => Some(target.model.visible_text()),
                    TextScope::LastBlock => target.model.last_finished_block_output_text(),
                };
                let Some(text) = text else {
                    return fail(
                        ControlErrorCode::OperationRefused,
                        "last finished block is unavailable or its anchors were evicted".into(),
                    );
                };
                serde_json::json!({"pane": pane_id.0, "text": text})
            }
            ControlCommand::Shutdown => {
                return fail(
                    ControlErrorCode::OperationRefused,
                    "shutdown is only supported by nulix-server".into(),
                );
            }
            ControlCommand::Attach => {
                return fail(
                    ControlErrorCode::OperationRefused,
                    "attach is only supported by nulix-server".into(),
                );
            }
            ControlCommand::Ui { mode } => {
                self.switch_ui_mode(mode.map(chrome::ui_mode_from_control));
                control::ui_result(chrome::control_ui_mode(self.ui_mode))
            }
        };
        ControlResponse {
            id,
            outcome: ControlOutcome::Success(result),
        }
    }

    /// `nulix up` / `nulix down` inside this window (control `ui`): switches
    /// the chrome at runtime. Every tab is laid out again through the window
    /// resize path, because bar rows and the card inset differ between modes,
    /// so PTY grids follow; pane ids and tab order are untouched.
    pub(super) fn switch_ui_mode(&mut self, requested: Option<UiMode>) {
        let switch = chrome::switch_ui_mode(self.ui_mode, requested, self.help_open);
        self.help_open = switch.help_open;
        if !switch.changed {
            return;
        }
        self.ui_mode = switch.mode;
        // The running-card tick is re-armed by the next redraw in up mode.
        self.running_tick_at = None;
        if let Some(gpu) = self.gpu.as_ref() {
            self.resize(gpu.config.width, gpu.config.height);
        }
        self.request_redraw();
    }
}
