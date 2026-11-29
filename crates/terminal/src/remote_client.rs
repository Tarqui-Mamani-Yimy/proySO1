//! `nulix --session` client state: the attach stream and the frames received
//! from `nulix-server`.

use super::*;

/// Window state of `nulix --session NAME`: the server owns PTYs and models,
/// so this holds only the attach stream, the frame store, and per-pane
/// pointer/glyph state that stays local to the window.
pub(super) struct RemoteClient {
    pub(super) socket: PathBuf,
    pub(super) connection: Option<AttachConnection>,
    pub(super) view: RemoteView,
    pub(super) panes: BTreeMap<PaneId, RemotePaneState>,
    pub(super) next_request: u64,
    pub(super) copy_requests: HashSet<u64>,
    /// Holds the attach back until the window size settled (see [`AttachSettle`]).
    pub(super) settle: AttachSettle,
    /// Set once the window detaches or the server reports `Exit`, so the
    /// following end of stream is not reported as a broken connection.
    pub(super) closing: bool,
}

#[derive(Default)]
pub(super) struct RemotePaneState {
    pub(super) selection_router: SelectionRouter,
    pub(super) wheel: WheelAccumulator,
}

impl RemoteClient {
    pub(super) fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            connection: None,
            view: RemoteView::default(),
            panes: BTreeMap::new(),
            next_request: 1,
            copy_requests: HashSet::new(),
            settle: AttachSettle::new(Instant::now()),
            closing: false,
        }
    }

    /// Attaches with the settled window metrics; `Hello` is sent by the connection.
    pub(super) fn attach(
        &mut self,
        metrics: WindowMetrics,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Result<(), String> {
        self.settle.attached();
        let connection = AttachConnection::attach(&self.socket, metrics, move |event| {
            let _ = proxy.send_event(UserEvent::Remote(event));
        })
        .map_err(|error| {
            format!(
                "could not attach to session socket {}: {error}",
                self.socket.display()
            )
        })?;
        self.connection = Some(connection);
        Ok(())
    }

    /// Send failures are not reported here: the reader thread observes the
    /// same broken stream and closes the window with one diagnostic.
    pub(super) fn send(&self, message: ClientMessage) {
        if let Some(connection) = &self.connection {
            let _ = connection.send(&message);
        }
    }

    pub(super) fn request_id(&mut self) -> u64 {
        let id = self.next_request;
        self.next_request = self.next_request.wrapping_add(1).max(1);
        id
    }

    pub(super) fn layout(&mut self, action: LayoutAction) {
        let request = self.request_id();
        self.send(ClientMessage::Layout { request, action });
    }

    pub(super) fn copy(&mut self, pane: PaneId, source: CopySource) {
        let request = self.request_id();
        self.copy_requests.insert(request);
        self.send(ClientMessage::Copy {
            request,
            pane: pane.0,
            source,
        });
    }

    pub(super) fn pane_state(&mut self, pane: PaneId) -> &mut RemotePaneState {
        self.panes.entry(pane).or_default()
    }
}

impl TerminalWindow {
    /// Applies one attach-stream event in client mode.
    pub(super) fn remote_event(&mut self, event: RemoteEvent, event_loop: &ActiveEventLoop) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        match event {
            RemoteEvent::Message(ServerMessage::CopyText { request, text }) => {
                if remote.copy_requests.remove(&request)
                    && let Some(text) = text
                    && let Some(clipboard) = self.clipboard()
                    && let Err(error) = clipboard.set_text(text)
                {
                    eprintln!("nulix: clipboard copy failed: {error}");
                }
            }
            RemoteEvent::Message(ServerMessage::LayoutResult { error, .. }) => {
                if let Some(error) = error {
                    eprintln!("nulix: {error}");
                }
            }
            RemoteEvent::Message(ServerMessage::Error { code, message }) => {
                eprintln!("nulix: session server error ({code}): {message}");
            }
            RemoteEvent::Message(ServerMessage::Exit { .. }) => {
                remote.closing = true;
                event_loop.exit();
            }
            RemoteEvent::Message(message) => match remote.view.apply(message) {
                ViewChange::Layout { removed } => {
                    for pane in removed {
                        remote.panes.remove(&PaneId(pane));
                        if self.selection_origin == Some(PaneId(pane)) {
                            self.selection_origin = None;
                        }
                    }
                    self.refresh_window_title();
                    self.request_redraw();
                }
                ViewChange::Frame { pane, outcome } => match outcome {
                    FrameOutcome::Applied => self.request_redraw(),
                    FrameOutcome::ResyncNeeded => {
                        remote.send(ClientMessage::Resync { pane: Some(pane) })
                    }
                    FrameOutcome::Ignored => {}
                },
                ViewChange::Image {
                    pane,
                    image,
                    change,
                } => {
                    let key = (PaneId(pane), image);
                    if let Some(gpu) = self.gpu.as_mut() {
                        // A replaced or removed image never keeps its old texture.
                        gpu.textures.remove(&key);
                        if change == ImageChange::Ready
                            && let Some(decoded) = remote.view.image(pane, image)
                        {
                            upload_image_texture(gpu, key.0, key.1, decoded);
                        }
                    }
                    if let ImageChange::Rejected(reason) = change {
                        eprintln!("nulix: dropped kitty image from session server: {reason}");
                    }
                    self.request_redraw();
                }
                ViewChange::None => {}
            },
            RemoteEvent::Closed(diagnostic) => {
                if !remote.closing {
                    remote.closing = true;
                    eprintln!(
                        "nulix: {}",
                        diagnostic
                            .as_deref()
                            .unwrap_or("session server closed the attach stream")
                    );
                    self.failed = true;
                }
                event_loop.exit();
            }
        }
    }

    /// Wheel in client mode: scrollback on the server, or arrow keys for a
    /// full-screen application on the alternate screen (alternate scroll).
    /// Mouse-reporting applications on the primary screen get nothing, as in
    /// the standalone window.
    pub(super) fn remote_wheel(&mut self, delta: MouseScrollDelta) {
        let Some((pane_id, _, _)) = self.pane_and_cell_at_cursor() else {
            return;
        };
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        let Some(pane) = remote.view.pane(pane_id.0) else {
            return;
        };
        let (modes, flags) = (pane.modes, pane.keyboard_flags());
        let line_delta = match delta {
            MouseScrollDelta::LineDelta(_, y) => f64::from(y),
            MouseScrollDelta::PixelDelta(pos) => pos.y / 16.0,
        };
        let lines = remote.pane_state(pane_id).wheel.push_lines(line_delta);
        if lines == 0 {
            return;
        }
        if !modes.mouse_or_alternate {
            remote.send(ClientMessage::Scroll {
                pane: pane_id.0,
                lines,
            });
        } else if modes.alternate_screen {
            let key = if lines > 0 {
                TerminalKey::Up
            } else {
                TerminalKey::Down
            };
            let Some(bytes) = encode_key_with_flags(
                KeyInput::new(key),
                KeyModifiers::default(),
                modes.app_cursor,
                flags,
                KeyEventKind::Press,
            ) else {
                return;
            };
            remote.send(ClientMessage::Input {
                pane: pane_id.0,
                data: bytes.repeat(lines.unsigned_abs() as usize),
            });
        }
    }
}
