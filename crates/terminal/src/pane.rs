//! A local pane (PTY, model, graphics) of the standalone window and the pure
//! helpers that map pixels and ids to its cells.

use super::*;

pub(super) struct Pane {
    pub(super) pty: nulix::pty::Pty,
    pub(super) model: Model,
    pub(super) graphics: PaneGraphics,
    pub(super) title: String,
    pub(super) explicit_title: Option<String>,
    pub(super) cwd: PathBuf,
    pub(super) wakeup: Arc<WakeupGate>,
    pub(super) wheel: WheelAccumulator,
    pub(super) selection_router: SelectionRouter,
}

impl Pane {
    /// Runs queued PTY output through the shared graphics pipeline and the
    /// model, writing replies and terminal query answers to the PTY.
    pub(super) fn apply_output(
        &mut self,
        id: PaneId,
        shared: &mut SharedGraphics,
        host: &mut dyn GraphicsHost,
    ) {
        let Pane {
            pty,
            model,
            graphics,
            title,
            explicit_title,
            cwd,
            ..
        } = self;
        graphics.apply(
            id,
            model,
            shared,
            host,
            &mut |reply| {
                let _ = pty.write(reply);
            },
            &mut |event| {
                if let nulix::osc::Event::CurrentDirectory { path, .. } = event {
                    let text = String::from_utf8_lossy(&path).into_owned();
                    *cwd = PathBuf::from(text);
                    *title = pane_tab_title(cwd, explicit_title.as_deref());
                }
            },
        );
        for ev in model.take_events() {
            if let Some(new_title) = apply_title_event(cwd, explicit_title, &ev) {
                *title = new_title;
                continue;
            }
            match ev {
                ModelEvent::PtyWrite(bytes) => {
                    let _ = pty.write(&bytes);
                }
                ModelEvent::Title(_) | ModelEvent::ResetTitle => unreachable!(),
                ModelEvent::Bell | ModelEvent::Other(_) => {}
            }
        }
    }
}

/// The window side of the graphics pipeline: images become GPU textures and
/// decodes report back through the event loop.
pub(super) struct WindowGraphicsHost<'a> {
    pub(super) gpu: Option<&'a mut GpuState>,
    pub(super) proxy: &'a EventLoopProxy<UserEvent>,
}

impl GraphicsHost for WindowGraphicsHost<'_> {
    fn cell_size(&self) -> (f32, f32) {
        self.gpu
            .as_ref()
            .map_or((8.0, 16.0), |gpu| (gpu.cell_width, gpu.cell_height))
    }

    fn image_stored(&mut self, pane: PaneId, id: u32, image: &DecodedImage) -> bool {
        let Some(gpu) = self.gpu.as_deref_mut() else {
            return false;
        };
        gpu.textures.remove(&(pane, id));
        upload_image_texture(gpu, pane, id, image)
    }

    fn image_displayable(&mut self, pane: PaneId, id: u32, image: &DecodedImage) -> bool {
        let Some(gpu) = self.gpu.as_deref_mut() else {
            return false;
        };
        gpu.textures.contains_key(&(pane, id)) || upload_image_texture(gpu, pane, id, image)
    }

    fn image_freed(&mut self, pane: PaneId, id: u32) {
        if let Some(gpu) = self.gpu.as_deref_mut() {
            gpu.textures.remove(&(pane, id));
        }
    }

    fn start_decode(&mut self, pane: PaneId, anchor: nulix::blocks::GridAnchor, job: DecodeJob) {
        let sender = self.proxy.clone();
        std::thread::spawn(move || {
            let completion = graphics::decode_transfer(job);
            let _ = sender.send_event(UserEvent::GraphicsDecoded(pane, anchor, completion));
        });
    }
}

/// Kitty image data shown in a pane: the server's copy in client mode,
/// otherwise the window's own store.
pub(super) fn pane_image<'a>(
    remote: Option<&'a RemoteView>,
    store: &'a GraphicsStore,
    pane: PaneId,
    id: u32,
) -> Option<&'a DecodedImage> {
    match remote {
        Some(view) => view.image(pane.0, id),
        None => store.get(pane, id),
    }
}

pub(super) fn selection_target(
    origin: Option<PaneId>,
    hit: Option<PaneId>,
    state: PointerState,
) -> Option<PaneId> {
    match state {
        PointerState::Pressed => hit,
        PointerState::Released => origin,
    }
}

pub(super) fn pane_is_in_active_tab(tabs: &TabSet, pane: PaneId) -> bool {
    tabs.active()
        .is_some_and(|tab| tab.layout_tree().panes().contains(&pane))
}

pub(super) fn pane_exit_needs_redraw(
    active_tab_pane: bool,
    tabs_before: usize,
    tabs_after: usize,
) -> bool {
    active_tab_pane || tabs_before != tabs_after
}

pub(super) fn pane_cell_at(
    x: f64,
    y: f64,
    layouts: &[PaneLayout],
    cell_width: f32,
    cell_height: f32,
) -> Option<(PaneId, usize, usize)> {
    if !x.is_finite() || !y.is_finite() || cell_width <= 0.0 || cell_height <= 0.0 {
        return None;
    }
    let layout = layouts.iter().find(|layout| {
        !layout.hidden
            && x >= f64::from(layout.rect.x)
            && x < f64::from(layout.rect.right())
            && y >= f64::from(layout.rect.y)
            && y < f64::from(layout.rect.bottom())
    })?;
    let column = ((x - f64::from(layout.rect.x)) / f64::from(cell_width)).floor() as usize;
    let row = ((y - f64::from(layout.rect.y)) / f64::from(cell_height)).floor() as usize;
    Some((
        layout.pane,
        column.min(layout.cols.saturating_sub(1) as usize),
        row.min(layout.rows.saturating_sub(1) as usize),
    ))
}

pub(super) fn pane_cell_for_id(
    x: f64,
    y: f64,
    pane: PaneId,
    layouts: &[PaneLayout],
    cell_width: f32,
    cell_height: f32,
) -> Option<(PaneId, usize, usize)> {
    let layout = layouts
        .iter()
        .find(|layout| layout.pane == pane && !layout.hidden)?;
    if !x.is_finite() || !y.is_finite() || cell_width <= 0.0 || cell_height <= 0.0 {
        return None;
    }
    let local_x =
        (x - f64::from(layout.rect.x)).clamp(0.0, f64::from(layout.rect.width.saturating_sub(1)));
    let local_y =
        (y - f64::from(layout.rect.y)).clamp(0.0, f64::from(layout.rect.height.saturating_sub(1)));
    let column = (local_x / f64::from(cell_width)).floor() as usize;
    let row = (local_y / f64::from(cell_height)).floor() as usize;
    Some((
        pane,
        column.min(layout.cols.saturating_sub(1) as usize),
        row.min(layout.rows.saturating_sub(1) as usize),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_release_routes_to_the_pane_that_started_selection() {
        let origin = PaneId(11);
        let other = PaneId(12);
        assert_eq!(
            selection_target(None, Some(origin), PointerState::Pressed),
            Some(origin)
        );
        assert_eq!(
            selection_target(Some(origin), Some(other), PointerState::Released),
            Some(origin)
        );
        assert_eq!(
            selection_target(None, Some(other), PointerState::Released),
            None
        );
    }

    #[test]
    fn hidden_tab_output_does_not_request_a_redraw_for_the_active_tab() {
        use nulix::layout::{CellSize, TabSet};
        let mut tabs = TabSet::new(Rect::new(0, 0, 800, 600), CellSize::new(10, 10), 4, 5, 3);
        let first = tabs.active().unwrap().active_pane();
        tabs.add_tab();
        assert_ne!(first, tabs.active().unwrap().active_pane());
        assert!(pane_is_in_active_tab(
            &tabs,
            tabs.active().unwrap().active_pane()
        ));
        assert!(!pane_is_in_active_tab(&tabs, first));
    }

    #[test]
    fn hidden_tab_exit_only_redraws_when_the_visible_tab_bar_changes() {
        assert!(!pane_exit_needs_redraw(false, 2, 2));
        assert!(pane_exit_needs_redraw(false, 2, 1));
        assert!(pane_exit_needs_redraw(true, 2, 2));
    }

    #[test]
    fn pointer_routing_uses_visible_pane_rects_and_local_cell_coordinates() {
        let panes = [
            PaneLayout {
                pane: PaneId(101),
                rect: Rect::new(0, 0, 100, 80),
                cols: 10,
                rows: 8,
                hidden: false,
            },
            PaneLayout {
                pane: PaneId(102),
                rect: Rect::new(104, 0, 96, 80),
                cols: 9,
                rows: 8,
                hidden: false,
            },
            PaneLayout {
                pane: PaneId(103),
                rect: Rect::new(0, 0, 0, 0),
                cols: 0,
                rows: 0,
                hidden: true,
            },
        ];
        let cases = [
            (25.0, 35.0, Some((PaneId(101), 2, 3))),
            (124.0, 75.0, Some((PaneId(102), 2, 7))),
            (102.0, 20.0, None),
            (210.0, 20.0, None),
        ];
        for (x, y, expected) in cases {
            assert_eq!(pane_cell_at(x, y, &panes, 10.0, 10.0), expected);
        }
    }
}
