//! Pane and tab management of the window: focus, splits, closes, tabs and
//! the window title.

use super::*;

impl TerminalWindow {
    pub(super) fn focused_pane_id(&self) -> Option<PaneId> {
        if let Some(remote) = &self.remote {
            return remote.view.focused_pane();
        }
        self.tabs.as_ref()?.active().map(Tab::active_pane)
    }

    pub(super) fn tab_count(&self) -> usize {
        if let Some(remote) = &self.remote {
            return remote.view.tab_count();
        }
        self.tabs.as_ref().map_or(0, |tabs| tabs.tabs().len())
    }

    pub(super) fn active_tab_index(&self) -> usize {
        if let Some(remote) = &self.remote {
            return remote.view.active_tab_index();
        }
        self.tabs
            .as_ref()
            .and_then(TabSet::active_index)
            .unwrap_or(0)
    }

    pub(super) fn focused_pane(&self) -> Option<&Pane> {
        self.panes.get(&self.focused_pane_id()?)
    }

    pub(super) fn focused_pane_mut(&mut self) -> Option<&mut Pane> {
        let id = self.focused_pane_id()?;
        self.panes.get_mut(&id)
    }

    pub(super) fn poll_child_exit(&mut self, event_loop: &ActiveEventLoop) {
        let exited: Vec<_> = self
            .panes
            .iter_mut()
            .filter_map(|(id, pane)| pane.pty.try_wait().ok().flatten().map(|_| *id))
            .collect();
        for pane in exited {
            let tab_count_before = self.tabs.as_ref().map_or(0, |tabs| tabs.tabs().len());
            let active_pane_exited = self
                .tabs
                .as_ref()
                .is_some_and(|tabs| pane_is_in_active_tab(tabs, pane));
            let close_window = self
                .tabs
                .as_mut()
                .is_none_or(|tabs| close_pane_lifecycle(tabs, pane));
            self.panes.remove(&pane);
            self.graphics.store.remove_pane(pane);
            if close_window {
                event_loop.exit();
                return;
            }
            if let Some(gpu) = self.gpu.as_ref() {
                self.resize(gpu.config.width, gpu.config.height);
            }
            self.refresh_window_title();
            let tab_count_after = self.tabs.as_ref().map_or(0, |tabs| tabs.tabs().len());
            if pane_exit_needs_redraw(active_pane_exited, tab_count_before, tab_count_after) {
                self.request_redraw();
            }
        }
        if !self.panes.is_empty()
            && let ExitPollDecision::RetryAt(deadline) =
                self.exit_poll.observe_wait_status(false, Instant::now())
        {
            self.next_exit_poll = deadline;
        }
    }

    pub(super) fn pane_layouts(&self) -> Vec<PaneLayout> {
        if let Some(remote) = &self.remote {
            return remote.view.pane_layouts();
        }
        let layouts = self
            .tabs
            .as_ref()
            .and_then(TabSet::active)
            .map_or_else(Vec::new, Tab::layout);
        let Some(cell_width) = self.layout_cell_width() else {
            return layouts;
        };
        layouts
            .into_iter()
            .map(|layout| chrome::pane_grid_layout(self.ui_mode, layout, cell_width))
            .collect()
    }

    /// Whole-pixel cell width the pane layout uses.
    pub(super) fn layout_cell_width(&self) -> Option<u32> {
        self.gpu.as_ref().map(|gpu| gpu.cell_width.ceil() as u32)
    }

    pub(super) fn pane_and_cell_at_cursor(&self) -> Option<(PaneId, usize, usize)> {
        let gpu = self.gpu.as_ref()?;
        pane_cell_at(
            self.cursor_position.x,
            self.cursor_position.y,
            &self.pane_layouts(),
            gpu.cell_width,
            gpu.cell_height,
        )
    }

    pub(super) fn split_focused(&mut self, direction: Direction) -> Result<(), String> {
        if let Some(remote) = self.remote.as_mut() {
            let direction = match direction {
                Direction::Horizontal => SplitDirection::Right,
                Direction::Vertical => SplitDirection::Down,
            };
            remote.layout(LayoutAction::Split { direction });
            return Ok(());
        }
        let pane_id = self
            .tabs
            .as_mut()
            .and_then(TabSet::active_mut)
            .ok_or_else(|| "pane layout is not initialized".to_owned())?
            .split_focused(direction)
            .map_err(|error| format!("cannot split pane: {error:?}"))?;
        let layout = self
            .pane_layouts()
            .into_iter()
            .find(|layout| layout.pane == pane_id && !layout.hidden)
            .ok_or_else(|| "new pane does not satisfy the minimum size".to_owned())?;
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        match Self::create_pane(
            pane_id,
            layout.cols as usize,
            layout.rows as usize,
            cwd,
            self.proxy.clone(),
        ) {
            Ok(pane) => {
                self.panes.insert(pane_id, pane);
                self.resize(
                    self.gpu.as_ref().map_or(1, |gpu| gpu.config.width),
                    self.gpu.as_ref().map_or(1, |gpu| gpu.config.height),
                );
                self.request_redraw();
                Ok(())
            }
            Err(error) => {
                if let Some(tab) = self.tabs.as_mut().and_then(TabSet::active_mut) {
                    let _ = tab.close_pane(pane_id);
                }
                Err(error)
            }
        }
    }

    pub(super) fn close_focused(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(remote) = self.remote.as_mut() {
            remote.layout(LayoutAction::ClosePane);
            return;
        }
        let Some(pane_id) = self.focused_pane_id() else {
            return;
        };
        let close_window = self
            .tabs
            .as_mut()
            .is_none_or(|tabs| close_pane_lifecycle(tabs, pane_id));
        if close_window {
            self.panes.remove(&pane_id);
            self.graphics.store.remove_pane(pane_id);
            event_loop.exit();
            return;
        }
        self.panes.remove(&pane_id);
        self.graphics.store.remove_pane(pane_id);
        if let Some(gpu) = self.gpu.as_ref() {
            self.resize(gpu.config.width, gpu.config.height);
        }
        self.refresh_window_title();
        self.request_redraw();
    }

    pub(super) fn focus_direction(&mut self, direction: FocusDirection) {
        if let Some(remote) = self.remote.as_mut() {
            let direction = match direction {
                FocusDirection::Left => RemoteFocusDirection::Left,
                FocusDirection::Right => RemoteFocusDirection::Right,
                FocusDirection::Up => RemoteFocusDirection::Up,
                FocusDirection::Down => RemoteFocusDirection::Down,
            };
            remote.layout(LayoutAction::FocusDirection { direction });
            return;
        }
        if let Some(tab) = self.tabs.as_mut().and_then(TabSet::active_mut) {
            tab.move_focus(direction);
        }
        self.request_redraw();
    }

    /// Labels of the standalone window's tabs: each active pane's title.
    pub(super) fn local_tab_labels(&self) -> Vec<String> {
        self.tabs.as_ref().map_or_else(Vec::new, |tabs| {
            tabs.tabs()
                .iter()
                .map(|tab| {
                    self.panes
                        .get(&tab.active_pane())
                        .map(|pane| pane.title.clone())
                        .unwrap_or_else(|| "shellux".into())
                })
                .collect()
        })
    }

    pub(super) fn refresh_window_title(&self) {
        let Some(window) = &self.window else { return };
        if let Some(remote) = &self.remote {
            let title = remote.view.active_title().unwrap_or("shellux");
            window.set_title(&format!("nulix — {title}"));
            return;
        }
        let title = self
            .tabs
            .as_ref()
            .and_then(TabSet::active)
            .and_then(|tab| self.panes.get(&tab.active_pane()))
            .map(|pane| pane.title.as_str())
            .unwrap_or("shellux");
        window.set_title(&format!("nulix — {title}"));
    }

    pub(super) fn new_tab(&mut self) -> Result<(), String> {
        let cwd = self
            .focused_pane()
            .map(|pane| pane.cwd.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let proxy = self.proxy.clone();
        let ui_mode = self.ui_mode;
        let cell_width = self.layout_cell_width().unwrap_or(1);
        let result = {
            let tabs = self.tabs.as_mut().ok_or("tab set is not initialized")?;
            create_tab_with(tabs, |pane_id, layout| {
                let layout = chrome::pane_grid_layout(ui_mode, layout, cell_width);
                Self::create_pane(
                    pane_id,
                    layout.cols as usize,
                    layout.rows as usize,
                    cwd,
                    proxy,
                )
            })
        };
        let (pane_id, pane) = result?;
        self.panes.insert(pane_id, pane);
        self.refresh_window_title();
        self.request_redraw();
        Ok(())
    }

    pub(super) fn focus_pane_id(&mut self, pane: PaneId) -> bool {
        let Some(tabs) = self.tabs.as_mut() else {
            return false;
        };
        let Some(index) = tabs.tab_index_for_pane(pane) else {
            return false;
        };
        tabs.select(index);
        tabs.tab_mut(index).is_some_and(|tab| tab.focus_pane(pane))
    }

    pub(super) fn close_active_tab(&mut self, event_loop: &ActiveEventLoop) {
        let Some(tabs) = self.tabs.as_mut() else {
            return;
        };
        let Some(active) = tabs.active() else { return };
        let panes = active.layout_tree().panes();
        if matches!(tabs.close_active(), nulix::layout::TabCloseResult::LastTab) {
            self.panes.clear();
            self.graphics.store = GraphicsStore::default();
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.textures.clear();
            }
            event_loop.exit();
            return;
        }
        for pane in panes {
            self.panes.remove(&pane);
            self.graphics.store.remove_pane(pane);
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.textures
                    .retain(|(cached_pane, _), _| *cached_pane != pane);
            }
        }
        self.refresh_window_title();
        self.request_redraw();
    }

    pub(super) fn apply_tab_action(&mut self, action: TabAction, event_loop: &ActiveEventLoop) {
        if let Some(remote) = self.remote.as_mut() {
            remote.layout(match action {
                TabAction::New => LayoutAction::NewTab,
                TabAction::Close => LayoutAction::CloseTab,
                TabAction::Next => LayoutAction::NextTab,
                TabAction::Previous => LayoutAction::PreviousTab,
                TabAction::Select(index) => LayoutAction::SelectTab { index },
            });
            return;
        }
        let geometry_changed = tab_action_changes_geometry(action);
        match action {
            TabAction::New => {
                if let Err(error) = self.new_tab() {
                    eprintln!("nulix: {error}");
                }
            }
            TabAction::Close => self.close_active_tab(event_loop),
            TabAction::Next => {
                if let Some(tabs) = self.tabs.as_mut() {
                    tabs.next();
                }
            }
            TabAction::Previous => {
                if let Some(tabs) = self.tabs.as_mut() {
                    tabs.prev();
                }
            }
            TabAction::Select(index) => {
                if let Some(tabs) = self.tabs.as_mut() {
                    tabs.select(index);
                }
            }
        }
        if geometry_changed && let Some(gpu) = self.gpu.as_ref() {
            self.resize(gpu.config.width, gpu.config.height);
        }
        self.refresh_window_title();
        self.request_redraw();
    }
}
