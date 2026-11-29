//! Input routed to panes: PTY writes, mouse selection, clipboard, block
//! shortcuts and clicks on the up-mode chrome.

use super::*;

impl TerminalWindow {
    pub(super) fn focused_modes(&self) -> Option<FocusedModes> {
        let focused = self.focused_pane_id()?;
        if let Some(remote) = &self.remote {
            let pane = remote.view.pane(focused.0)?;
            return Some(FocusedModes {
                keyboard_flags: pane.keyboard_flags(),
                app_cursor: pane.modes.app_cursor,
                bracketed_paste: pane.modes.bracketed_paste,
                alternate_screen: pane.modes.alternate_screen,
            });
        }
        let model = &self.panes.get(&focused)?.model;
        Some(FocusedModes {
            keyboard_flags: model.keyboard_flags(),
            app_cursor: model.application_cursor_keys(),
            bracketed_paste: model.bracketed_paste_enabled(),
            alternate_screen: model.alternate_screen_active(),
        })
    }

    /// Writes already-encoded input to the focused pane: its PTY locally, or an
    /// `Input` message that the server writes to the pane PTY.
    pub(super) fn write_focused(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let Some(focused) = self.focused_pane_id() else {
            return Ok(());
        };
        if let Some(remote) = &self.remote {
            remote.send(ClientMessage::Input {
                pane: focused.0,
                data: bytes.to_vec(),
            });
            return Ok(());
        }
        match self.panes.get_mut(&focused) {
            Some(pane) => pane.pty.write(bytes),
            None => Ok(()),
        }
    }

    /// Local panes follow the live bottom after input; the server does the same
    /// for every `Input` message, so client mode needs no extra message.
    pub(super) fn scroll_focused_to_bottom(&mut self) {
        if let Some(pane) = self.focused_pane_mut() {
            pane.model.scroll_to_bottom();
        }
    }

    pub(super) fn selection_router_mut(&mut self, pane: PaneId) -> Option<&mut SelectionRouter> {
        if let Some(remote) = self.remote.as_mut() {
            return Some(&mut remote.pane_state(pane).selection_router);
        }
        self.panes
            .get_mut(&pane)
            .map(|pane| &mut pane.selection_router)
    }

    pub(super) fn selection_op(&mut self, pane: PaneId, op: SelectionOp) {
        if let Some(remote) = &self.remote {
            remote.send(ClientMessage::Selection { pane: pane.0, op });
            return;
        }
        let Some(pane) = self.panes.get_mut(&pane) else {
            return;
        };
        match op {
            SelectionOp::Begin { column, row, kind } => {
                pane.model.begin_selection(column, row, kind)
            }
            SelectionOp::Extend { column, row } => pane.model.extend_selection(column, row),
            SelectionOp::Clear => pane.model.clear_selection(),
        }
    }

    pub(super) fn clipboard(&mut self) -> Option<&mut Clipboard> {
        if self.clipboard.is_none() {
            match Clipboard::new() {
                Ok(clipboard) => self.clipboard = Some(clipboard),
                Err(error) => {
                    eprintln!("nulix: clipboard initialization failed: {error}");
                    return None;
                }
            }
        }
        self.clipboard.as_mut()
    }

    pub(super) fn copy_selection(&mut self) {
        if let (Some(focused), Some(remote)) = (self.focused_pane_id(), self.remote.as_mut()) {
            // The clipboard is set when the matching `CopyText` arrives.
            remote.copy(focused, CopySource::Selection);
            return;
        }
        let Some(text) = self
            .focused_pane()
            .and_then(|pane| pane.model.selection_text())
        else {
            return;
        };
        let Some(clipboard) = self.clipboard() else {
            return;
        };
        if let Err(error) = clipboard.set_text(text) {
            eprintln!("nulix: clipboard copy failed: {error}");
        }
    }

    pub(super) fn copy_block_text(&mut self, input: bool) {
        if let (Some(focused), Some(remote)) = (self.focused_pane_id(), self.remote.as_mut()) {
            let source = if input {
                CopySource::BlockInput
            } else {
                CopySource::BlockOutput
            };
            remote.copy(focused, source);
            return;
        }
        let text = self.focused_pane().and_then(|pane| {
            if input {
                pane.model.selected_block_input_text()
            } else {
                pane.model.selected_block_output_text()
            }
        });
        let Some(text) = text else { return };
        let Some(clipboard) = self.clipboard() else {
            return;
        };
        if let Err(error) = clipboard.set_text(text) {
            eprintln!("nulix: clipboard copy failed: {error}");
        }
    }

    pub(super) fn handle_block_shortcut(&mut self, action: BlockShortcut) {
        if let (Some(focused), Some(remote)) = (self.focused_pane_id(), self.remote.as_ref()) {
            let op = match action {
                BlockShortcut::Previous => Some(BlockOp::Previous),
                BlockShortcut::Next => Some(BlockOp::Next),
                BlockShortcut::Select => Some(BlockOp::Select),
                BlockShortcut::CopyOutput | BlockShortcut::CopyInput => None,
            };
            if let Some(op) = op {
                remote.send(ClientMessage::Block {
                    pane: focused.0,
                    op,
                });
                return;
            }
        }
        match action {
            BlockShortcut::Previous => {
                if let Some(pane) = self.focused_pane_mut() {
                    pane.model
                        .navigate_block(nulix::block_navigation::NavigationDirection::Previous);
                }
            }
            BlockShortcut::Next => {
                if let Some(pane) = self.focused_pane_mut() {
                    pane.model
                        .navigate_block(nulix::block_navigation::NavigationDirection::Next);
                }
            }
            BlockShortcut::Select => {
                if let Some(pane) = self.focused_pane_mut() {
                    pane.model.select_block_at_viewport();
                }
            }
            BlockShortcut::CopyOutput => self.copy_block_text(false),
            BlockShortcut::CopyInput => self.copy_block_text(true),
        }
        self.request_redraw();
    }

    pub(super) fn paste_clipboard(&mut self) {
        let text = match self
            .clipboard()
            .and_then(|clipboard| match clipboard.get_text() {
                Ok(text) => Some(text),
                Err(error) => {
                    eprintln!("nulix: clipboard paste failed: {error}");
                    None
                }
            }) {
            Some(text) => text,
            None => return,
        };
        let bracketed = self
            .focused_modes()
            .is_some_and(|modes| modes.bracketed_paste);
        let bytes = encode_paste(&text, bracketed);
        if let Err(error) = self.write_focused(&bytes) {
            eprintln!("nulix: clipboard paste write failed: {error}");
        }
        self.scroll_focused_to_bottom();
        self.request_redraw();
    }

    /// Handles a primary press on `nulix up`'s bars: select, close (`×`) or
    /// create (`+`) tabs through the tab actions; the hint bar ignores clicks.
    /// Returns whether the press landed on a bar.
    pub(super) fn up_chrome_click(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.ui_mode != UiMode::Up || self.remote.is_some() {
            return false;
        }
        let Some(gpu) = self.gpu.as_ref() else {
            return false;
        };
        let left = self.sidebar_width();
        let (x, y) = (
            self.cursor_position.x - f64::from(left),
            self.cursor_position.y,
        );
        if x < 0.0 {
            return false;
        }
        let bars_width = gpu.config.width - left;
        let window_height = f64::from(gpu.config.height);
        let top = chrome::top_bar_height(UiMode::Up, self.tab_count(), gpu.cell_height);
        let bottom = chrome::bottom_bar_height(UiMode::Up, gpu.cell_height);
        if y >= window_height - f64::from(bottom) && y < window_height {
            return true;
        }
        if !(0.0..f64::from(top)).contains(&y) {
            return false;
        }
        let Some(column) = chrome::column_at(x, gpu.cell_width, bars_width) else {
            return true;
        };
        let columns = (bars_width as f32 / gpu.cell_width).floor() as u32;
        let labels = self.local_tab_labels();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let bar = chrome::up_tab_bar(&labels, columns);
        match chrome::up_tab_bar_hit(&bar, column) {
            Some(chrome::TabBarHit::Select(index)) => {
                self.apply_tab_action(TabAction::Select(index), event_loop);
            }
            Some(chrome::TabBarHit::Close(index)) => {
                let active = self.active_tab_index();
                self.apply_tab_action(TabAction::Select(index), event_loop);
                self.apply_tab_action(TabAction::Close, event_loop);
                if let Some(previous) = chrome::active_after_closing(index, active) {
                    self.apply_tab_action(TabAction::Select(previous), event_loop);
                }
            }
            Some(chrome::TabBarHit::New) => self.apply_tab_action(TabAction::New, event_loop),
            None => {}
        }
        true
    }
}
