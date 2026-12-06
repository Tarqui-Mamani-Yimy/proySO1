mod cards;
mod chrome;
mod cli;
mod control_requests;
mod draw;
mod events;
mod glyph_cache;
mod gpu;
mod help;
mod input;
mod keys;
mod output;
mod pane;
mod remote_client;
mod sidebar;
mod sidebar_state;
mod startup;
mod tab_bar;
mod tabs;

use chrome::UiMode;
use cli::*;
use glyph_cache::{FontMetricsKey, GlyphKey, ShapedBufferCache, TextKey};
use gpu::*;
use help::HelpRoute;
use keys::*;
use nulix::blocks::PaneActivity;
use pane::*;
use remote_client::*;
use sidebar_state::*;
use tab_bar::*;

use alacritty_terminal::selection::SelectionType;
use arboard::Clipboard;
use cosmic_text::{Attrs, Buffer, Family, Metrics, Weight};
use glyphon::{
    Cache, Color, FontSystem, Resolution, SwashCache, TextArea, TextAtlas, TextBounds,
    TextRenderer, Viewport,
};
use graphics::{DecodeJob, DecodedImage, GraphicsCompletion, GraphicsStore};
use nulix::control::{
    self as control, ControlCommand, ControlError, ControlErrorCode, ControlOutcome,
    ControlRequest, ControlResponse, ControlServer, TextScope,
};
use nulix::{
    PaneRenderInput,
    attach::{
        BlockOp, ClientMessage, CopySource, FocusDirection as RemoteFocusDirection, LayoutAction,
        SelectionOp, ServerMessage, SplitDirection,
    },
    clamp_surface_size, graphics,
    graphics_pipeline::{GraphicsHost, PaneGraphics, SharedGraphics, frame_placements},
    keyboard::{
        ImePreeditGate, Key as TerminalKey, KeyEventKind, KeyInput, KeyboardFlags,
        Modifiers as KeyModifiers, encode_ime_commit_with_flags, encode_key_with_flags,
        encode_paste,
    },
    layout::{CellSize, Direction, FocusDirection, PaneId, PaneLayout, Rect, Tab, TabSet},
    model::{Model, ModelEvent},
    remote::{
        AttachConnection, AttachSettle, FrameOutcome, ImageChange, RemoteEvent, RemoteView,
        ViewChange, WindowMetrics,
    },
    renderer::{
        BlockDecorationColor, ExitPollBackoff, ExitPollDecision, FrameRecovery, SurfaceFailure,
        SurfaceRetryBackoff, WakeupGate, WheelAccumulator, collect_glyph_positions, grid_size,
        project_terminal_metrics,
    },
    selection::{PointerAction, PointerButton, PointerState, SelectionGesture, SelectionRouter},
    session::{
        apply_title_event, close_pane_lifecycle, create_tab_with, cwd_basename_title,
        pane_tab_title,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::dpi::PhysicalPosition;
use winit::{
    application::ApplicationHandler,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{Window, WindowAttributes, WindowId},
};

enum UserEvent {
    PtyOutput(PaneId),
    GraphicsDecoded(PaneId, nulix::blocks::GridAnchor, GraphicsCompletion),
    Control(ControlRequest, std::sync::mpsc::SyncSender<ControlResponse>),
    Remote(RemoteEvent),
}
struct TerminalWindow {
    window: Option<Arc<Window>>,
    gpu: Option<GpuState>,
    tabs: Option<TabSet>,
    panes: BTreeMap<PaneId, Pane>,
    selection_origin: Option<PaneId>,
    failed: bool,
    modifiers: winit::keyboard::ModifiersState,
    caps_lock: bool,
    num_lock: bool,
    consumed_keys: ConsumedKeyPresses,
    ime_gate: ImePreeditGate,
    surface_retry: SurfaceRetryBackoff,
    proxy: EventLoopProxy<UserEvent>,
    exit_poll: ExitPollBackoff,
    next_exit_poll: Instant,
    retry_redraw_at: Option<Instant>,
    /// Up mode: next redraw that advances running cards' elapsed time.
    running_tick_at: Option<Instant>,
    /// When the last frame was drawn; PTY output fills the time until the next.
    last_frame_at: Instant,
    occluded: bool,
    redraw_pending: bool,
    cursor_position: PhysicalPosition<f64>,
    clipboard: Option<Clipboard>,
    /// Process-wide kitty image storage of the standalone window's panes.
    graphics: SharedGraphics,
    _control_server: Option<ControlServer>,
    /// Attached-client state; `None` for the standalone window.
    remote: Option<RemoteClient>,
    /// Chrome of the window: classic, or `nulix up`'s bars (standalone only).
    ui_mode: UiMode,
    /// Up mode: the F1 help overlay is shown (see `help.rs`).
    help_open: bool,
    /// Up mode: the left sidebar and its slowly refreshed probes.
    sidebar: SidebarState,
}

impl TerminalWindow {
    fn request_redraw(&mut self) {
        if self.redraw_pending || self.occluded {
            return;
        }
        if let Some(window) = self.window.as_ref() {
            self.redraw_pending = true;
            window.request_redraw();
        }
    }
}

fn main() {
    let args = parse_window_args(std::env::args_os().skip(1));
    if let Ok(args) = &args {
        // Set before any thread, PTY or server process exists, so every pane
        // shell (and an autostarted nulix-server) inherits the final value.
        match nulix_ui_env(args) {
            Some(value) => unsafe { std::env::set_var("NULIX_UI", value) },
            None => unsafe { std::env::remove_var("NULIX_UI") },
        }
    }
    let code = match args {
        Ok(WindowArgs::Help) => {
            print!("{USAGE}");
            0
        }
        Ok(WindowArgs::Standalone) => {
            nulix::config::init();
            run_terminal(None, UiMode::Classic)
        }
        Ok(WindowArgs::Up) => run_ui_switch(UiMode::Up),
        Ok(WindowArgs::Down) => run_ui_switch(UiMode::Classic),
        Ok(WindowArgs::Session(session)) => {
            // The client applies fonts and colours; the server reads the same
            // file for `shell` and `scrollback`.
            nulix::config::init();
            run_session_client(&session)
        }
        Err(error) => {
            eprintln!("nulix: {error}");
            eprint!("{USAGE}");
            2
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_app_id_matches_the_desktop_entry() {
        let desktop = include_str!("../../../packaging/linux/nulix.desktop");
        assert!(
            desktop
                .lines()
                .any(|line| line == format!("StartupWMClass={}", startup::APP_ID)),
            "desktops pair the window with nulix.desktop (and its icon) by this id"
        );
    }

    #[test]
    fn failed_new_tab_spawn_rolls_back_the_empty_tab() {
        use nulix::layout::{CellSize, TabSet};
        let mut tabs = TabSet::new(Rect::new(0, 0, 800, 600), CellSize::new(10, 10), 4, 5, 3);
        let original = tabs.active().unwrap().id();
        let mut spawn_attempted = false;
        let result = create_tab_with(&mut tabs, |_, _| {
            spawn_attempted = true;
            Err::<(), _>("injected PTY spawn failure".to_owned())
        });
        assert!(spawn_attempted);
        assert_eq!(result, Err("injected PTY spawn failure".to_owned()));
        assert_eq!(tabs.tabs().len(), 1);
        assert_eq!(tabs.active().unwrap().id(), original);
    }

    #[test]
    fn cwd_title_uses_the_basename_and_explicit_title_takes_precedence() {
        let cwd = std::path::Path::new("/tmp/project");
        assert_eq!(cwd_basename_title(cwd), "project");
        assert_eq!(pane_tab_title(cwd, None), "project");
        assert_eq!(pane_tab_title(cwd, Some("custom title")), "custom title");
        assert_eq!(pane_tab_title(cwd, None), "project", "reset returns to cwd");
        assert_eq!(cwd_basename_title(std::path::Path::new("/")), "shellux");
        let mut explicit_title = None;
        assert_eq!(
            apply_title_event(
                cwd,
                &mut explicit_title,
                &ModelEvent::Title("hello".to_owned())
            ),
            Some("hello".to_owned())
        );
        assert_eq!(
            apply_title_event(cwd, &mut explicit_title, &ModelEvent::ResetTitle),
            Some("project".to_owned())
        );
        let mut model = Model::new(20, 3);
        model.feed(b"\x1b]2;hello\x07");
        assert!(
            model
                .take_events()
                .contains(&ModelEvent::Title("hello".into()))
        );
    }

    #[test]
    fn pane_exit_uses_the_same_close_lifecycle_and_returns_resized_siblings() {
        use nulix::layout::{CellSize, Direction, TabSet};
        let mut tabs = TabSet::new(Rect::new(0, 0, 1200, 600), CellSize::new(10, 10), 4, 5, 3);
        let left = tabs.active().unwrap().active_pane();
        let right = tabs
            .active_mut()
            .unwrap()
            .split_focused(Direction::Horizontal)
            .unwrap();
        let before = tabs
            .active()
            .unwrap()
            .layout()
            .into_iter()
            .find(|pane| pane.pane == left)
            .unwrap()
            .cols;
        assert!(!close_pane_lifecycle(&mut tabs, right));
        let after = tabs.active().unwrap().layout();
        assert_eq!(after.len(), 1);
        assert!(after[0].cols > before);
    }

    #[test]
    #[cfg(unix)]
    fn two_headless_pty_models_keep_output_isolated() {
        use std::{
            path::PathBuf,
            time::{Duration, Instant},
        };

        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let first_mark = "PANE_ALPHA_MARK";
        let second_mark = "PANE_BETA_MARK";
        let first_pty = nulix::pty::Pty::spawn_with_args(
            "/bin/sh",
            ["-c", "printf PANE_ALPHA_MARK; sleep 0.1"],
            &cwd,
            80,
            24,
        )
        .expect("spawn first PTY");
        let second_pty = nulix::pty::Pty::spawn_with_args(
            "/bin/sh",
            ["-c", "printf PANE_BETA_MARK; sleep 0.1"],
            &cwd,
            80,
            24,
        )
        .expect("spawn second PTY");
        let mut first_model = Model::new(80, 24);
        let mut second_model = Model::new(80, 24);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            for bytes in first_pty.drain_output() {
                first_model.feed(&bytes);
            }
            for bytes in second_pty.drain_output() {
                second_model.feed(&bytes);
            }
            let first_text: String = first_model
                .visible_cells()
                .iter()
                .flatten()
                .map(|cell| cell.character)
                .collect();
            let second_text: String = second_model
                .visible_cells()
                .iter()
                .flatten()
                .map(|cell| cell.character)
                .collect();
            if first_text.contains(first_mark) && second_text.contains(second_mark) {
                assert!(!first_text.contains(second_mark));
                assert!(!second_text.contains(first_mark));
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("PTY output markers were not observed before the deadline");
    }
}
