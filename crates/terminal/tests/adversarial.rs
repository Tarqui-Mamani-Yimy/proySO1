//! Adversarial tests for `nulix` public surfaces (`config`, `control` transport,
//! session name validation, selection routing, and surface sizing).
//!
//! Note: `crates/terminal/src/sidebar.rs` (`parse_stat`, `branch_from_head`, `git_branch`)
//! is a private binary module not exported from `nulix`'s library crate; its code-level
//! findings are documented in the adversarial report.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use nulix::clamp_surface_size;
use nulix::config::{MAX_SCROLLBACK, config_location, parse_config};
use nulix::control::{
    ControlErrorCode, ControlOutcome, ControlResponse, ControlServer, MAX_REQUEST_LINE_BYTES,
    parse_response, validate_session_name,
};
use nulix::selection::{
    ClickTracker, PointerAction, PointerButton, PointerState, SelectionGesture, SelectionRouter,
};

fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path =
        std::env::temp_dir().join(format!("nulix-adv-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[test]
fn config_parser_handles_hostile_values_bom_and_boundaries() {
    let text = "\u{feff}\
# leading comment
font_size = NaN
font_size = inf
font_size = -10
font_size = 5.99
font_size = 72.01
font_size = 14.5
scrollback = -1
scrollback = 100001
scrollback = 100000
color00 = #112233
color+1 = #112233
color16 = #112233
color0 = #12345
color1 = #12345g
color15 = #abcdef
foreground = notacolor
font =
shell =
no_equals_sign_line
unknown_key = value
";
    let (cfg, diags) = parse_config(
        text,
        Path::new("/tmp/nulix.conf"),
        Some(Path::new("/home/u")),
    );
    assert_eq!(cfg.font_size, Some(14.5));
    assert_eq!(cfg.scrollback, MAX_SCROLLBACK);
    assert_eq!(cfg.palette.ansi[15], [0xab, 0xcd, 0xef]);
    assert!(cfg.font.is_none());
    assert!(cfg.shell.is_none());
    // Every bad line must produce a diagnostic.
    assert_eq!(diags.len(), 17, "unexpected diagnostics: {diags:#?}");

    // Empty env vars are treated as unset.
    let map: HashMap<&str, OsString> = HashMap::from([
        ("NULIX_CONFIG", OsString::from("")),
        ("XDG_CONFIG_HOME", OsString::from("")),
        ("HOME", OsString::from("")),
    ]);
    assert!(config_location(|k| map.get(k).cloned()).is_none());
}

#[test]
fn session_name_validation_rejects_traversal_nul_unicode_and_oversized() {
    assert!(validate_session_name("a").is_ok());
    assert!(validate_session_name(&"a".repeat(64)).is_ok());

    for bad in [
        "",
        &"a".repeat(65),
        "../escape",
        "a/b",
        "a\\b",
        "bad name",
        "bad\0name",
        "café",
        "foo.bar",
    ] {
        assert!(
            validate_session_name(bad).is_err(),
            "session name {bad:?} should be rejected"
        );
    }
}

#[test]
fn control_server_rejects_oversized_and_malformed_lines_and_world_writable_dir() {
    let dir = unique_temp_dir("ctrl");

    // World-writable directory must be rejected.
    let bad_dir = dir.join("world");
    fs::create_dir(&bad_dir).unwrap();
    fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        ControlServer::start_at(&bad_dir, 999_001, |_| unreachable!()).is_err(),
        "ControlServer must reject group/world-accessible directory"
    );

    // Valid private directory.
    let ok_dir = dir.join("priv");
    fs::create_dir(&ok_dir).unwrap();
    fs::set_permissions(&ok_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let server = ControlServer::start_at(&ok_dir, 999_002, |req| ControlResponse {
        id: Some(req.id),
        outcome: ControlOutcome::Success(serde_json::json!({ "ok": true })),
    })
    .unwrap();

    // 1. Oversized (> 1 MiB) request line returns LINE_TOO_LARGE cleanly.
    let mut stream = UnixStream::connect(server.socket_path()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut big = vec![b'x'; MAX_REQUEST_LINE_BYTES + 16];
    big.push(b'\n');
    let _ = stream.write_all(&big);
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    let resp = parse_response(line.as_bytes()).unwrap();
    match resp.outcome {
        ControlOutcome::Failure(err) => assert_eq!(err.code, ControlErrorCode::LineTooLarge),
        other => panic!("expected LineTooLarge, got {other:?}"),
    }

    // 2. Malformed JSON returns MALFORMED_JSON cleanly and server stays alive for valid calls.
    let mut stream2 = UnixStream::connect(server.socket_path()).unwrap();
    stream2
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream2.write_all(b"{broken\n").unwrap();
    let mut line2 = String::new();
    BufReader::new(&stream2).read_line(&mut line2).unwrap();
    let resp2 = parse_response(line2.as_bytes()).unwrap();
    match resp2.outcome {
        ControlOutcome::Failure(err) => assert_eq!(err.code, ControlErrorCode::MalformedJson),
        other => panic!("expected MalformedJson, got {other:?}"),
    }

    // 3. Subsequent valid request still succeeds.
    let mut stream3 = UnixStream::connect(server.socket_path()).unwrap();
    stream3
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream3
        .write_all(br#"{"v":1,"id":7,"cmd":"list"}"#)
        .unwrap();
    stream3.write_all(b"\n").unwrap();
    let mut line3 = String::new();
    BufReader::new(&stream3).read_line(&mut line3).unwrap();
    let resp3 = parse_response(line3.as_bytes()).unwrap();
    assert_eq!(resp3.id, Some(7));
    assert!(matches!(resp3.outcome, ControlOutcome::Success(_)));

    drop(server);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn surface_clamp_and_selection_router_edges() {
    assert_eq!(clamp_surface_size(0, 0), (1, 1));
    assert_eq!(clamp_surface_size(u32::MAX, 0), (u32::MAX, 1));

    let now = Instant::now();
    let mut clicks = ClickTracker::default();
    assert_eq!(clicks.click((0, 0), now), SelectionGesture::Simple);
    assert_eq!(
        clicks.click((0, 0), now + Duration::from_millis(500)),
        SelectionGesture::Semantic
    );
    assert_eq!(
        clicks.click((0, 0), now + Duration::from_millis(1000)),
        SelectionGesture::Lines
    );
    assert_eq!(
        clicks.click((0, 0), now + Duration::from_millis(1500)),
        SelectionGesture::Simple
    );

    let mut router = SelectionRouter::default();
    assert_eq!(
        router.mouse_input(PointerButton::Primary, PointerState::Released, None, now),
        PointerAction::Ignore
    );
    assert_eq!(
        router.mouse_input(PointerButton::Primary, PointerState::Pressed, None, now),
        PointerAction::Clear
    );
}
