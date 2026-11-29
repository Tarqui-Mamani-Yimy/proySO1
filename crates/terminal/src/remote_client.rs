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
