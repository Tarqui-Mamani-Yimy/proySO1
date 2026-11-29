//! PTY output of local panes: applying it to the models and finishing
//! kitty graphics decodes.

use super::*;

impl TerminalWindow {
    pub(super) fn receive_output(&mut self, pane_id: PaneId, event_loop: &ActiveEventLoop) {
        let mut changed = false;
        if let Some(pane) = self.panes.get_mut(&pane_id) {
            for bytes in pane.pty.drain_output() {
                changed = true;
                pane.graphics.receive(&bytes);
            }
        }
        self.apply_segments(pane_id);
        if self.focused_pane_id() == Some(pane_id) {
            self.refresh_window_title();
        }
        self.poll_child_exit(event_loop);
        if changed
            && self
                .tabs
                .as_ref()
                .is_some_and(|tabs| pane_is_in_active_tab(tabs, pane_id))
        {
            self.request_redraw();
        }
    }

    pub(super) fn apply_segments(&mut self, pane_id: PaneId) {
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            return;
        };
        let mut host = WindowGraphicsHost {
            gpu: self.gpu.as_mut(),
            proxy: &self.proxy,
        };
        pane.apply_output(pane_id, &mut self.graphics, &mut host);
    }

    pub(super) fn finish_graphics(
        &mut self,
        pane_id: PaneId,
        anchor: nulix::blocks::GridAnchor,
        completion: GraphicsCompletion,
    ) {
        let mut host = WindowGraphicsHost {
            gpu: self.gpu.as_mut(),
            proxy: &self.proxy,
        };
        let Some(pane) = self.panes.get_mut(&pane_id) else {
            return;
        };
        let Pane {
            pty,
            model,
            graphics,
            ..
        } = pane;
        graphics.finish_decode(
            pane_id,
            anchor,
            completion,
            model,
            &mut self.graphics,
            &mut host,
            &mut |reply| {
                let _ = pty.write(reply);
            },
        );
        for (evicted_pane, image_id) in self.graphics.take_evicted(&mut host) {
            if let Some(pane) = self.panes.get_mut(&evicted_pane) {
                pane.graphics
                    .forget_evicted(evicted_pane, image_id, &self.graphics.store);
            }
        }
    }
}
