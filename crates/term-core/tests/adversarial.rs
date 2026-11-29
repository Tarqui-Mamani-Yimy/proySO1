//! Adversarial tests for `nulix-core`: control protocol, OSC 7/133 observer,
//! kitty graphics parser, pane layout, placements, and renderer helpers.

use nulix_core::blocks::{GridAnchor, GridScreen};
use nulix_core::control::{
    ControlErrorCode, MAX_REQUEST_LINE_BYTES, parse_request, parse_response,
};
use nulix_core::graphics::{
    ControlData, GraphicsFilePolicy, GraphicsProtocol, Ingest, ResponseContext, parse_control,
    reply,
};
use nulix_core::layout::{CellSize, CloseResult, Direction, LayoutTree, Rect, SplitError};
use nulix_core::osc::{Event, Observer as OscObserver, SemanticMark};
use nulix_core::placements::{
    CellSize as PlacementCells, DeleteSelector, Placement, PlacementStore, SourceRect, Viewport,
};
use nulix_core::renderer::{WheelAccumulator, next_vertex_buffer_capacity_bytes, scaled_font_size};

// ============================================================================
// Findings (known failures — ignored so default `cargo test` stays green)
// ============================================================================

#[test]
fn graphics_invalid_placement_on_transmit_display_permanently_locks_decoding() {
    let mut proto = GraphicsProtocol::new(GraphicsFilePolicy::default());
    // Valid 1x1 RGBA (4 zero bytes = "AAAAAA=="), but invalid C=2 placement option.
    let bad = proto.ingest(b"Ga=T,f=32,s=1,v=1,i=1,C=2;AAAAAA==");
    assert!(
        matches!(bad, Ingest::Reply(Some(_))),
        "expected EINVAL reply for C=2, got {bad:?}"
    );

    // Subsequent valid transfer MUST NOT be stuck in EBUSY.
    let next = proto.ingest(b"Ga=t,f=32,s=1,v=1,i=2;AAAAAA==");
    assert!(
        matches!(next, Ingest::Decode(_)),
        "pane graphics permanently bricked after invalid a=T placement: {next:?}"
    );
}

#[test]
fn graphics_quiet_mode_2_still_emits_ok_replies() {
    let ctx = |quiet| ResponseContext {
        image_id: Some(7),
        image_number: None,
        placement_id: None,
        quiet,
    };
    assert_eq!(
        reply(&ctx(2), Ok(())),
        None,
        "q=2 must suppress both OK and error replies"
    );
    assert_eq!(
        reply(
            &ctx(2),
            Err(nulix_core::graphics::GraphicsError::not_found())
        ),
        None,
        "q=2 must suppress error replies"
    );
    // Normal quiet modes keep their existing behavior.
    assert!(reply(&ctx(0), Ok(())).is_some());
    assert!(
        reply(
            &ctx(0),
            Err(nulix_core::graphics::GraphicsError::not_found())
        )
        .is_some()
    );
    assert_eq!(reply(&ctx(1), Ok(())), None);
    assert!(
        reply(
            &ctx(1),
            Err(nulix_core::graphics::GraphicsError::not_found())
        )
        .is_some()
    );
}

#[test]
fn graphics_delete_y_zero_underflows_to_negative_row() {
    let mut proto = GraphicsProtocol::new(GraphicsFilePolicy::default());
    match proto.ingest(b"Ga=d,d=p,x=0,y=0") {
        Ingest::Delete(cmd) => {
            assert_eq!(
                cmd.selector,
                DeleteSelector::Cell { column: 0, row: 0 },
                "y=0 underflowed to negative row: {:?}",
                cmd.selector
            );
        }
        other => panic!("unexpected ingest outcome: {other:?}"),
    }
    match proto.ingest(b"Ga=d,d=y,y=0") {
        Ingest::Delete(cmd) => assert_eq!(cmd.selector, DeleteSelector::Row { row: 0 }),
        other => panic!("unexpected ingest outcome for d=y,y=0: {other:?}"),
    }
    // Normal 1-based coordinates map to 0-based indices unchanged.
    match proto.ingest(b"Ga=d,d=p,x=3,y=4") {
        Ingest::Delete(cmd) => {
            assert_eq!(cmd.selector, DeleteSelector::Cell { column: 2, row: 3 });
        }
        other => panic!("unexpected ingest outcome for d=p,x=3,y=4: {other:?}"),
    }
    match proto.ingest(b"Ga=d,d=y,y=4") {
        Ingest::Delete(cmd) => assert_eq!(cmd.selector, DeleteSelector::Row { row: 3 }),
        other => panic!("unexpected ingest outcome for d=y,y=4: {other:?}"),
    }
}

#[test]
fn renderer_next_vertex_buffer_capacity_overflows_and_panics() {
    let huge = (usize::MAX / 2) + 2;
    assert_eq!(next_vertex_buffer_capacity_bytes(0, huge), huge);
    assert_eq!(next_vertex_buffer_capacity_bytes(0, usize::MAX), usize::MAX);
}

#[test]
fn renderer_wheel_accumulator_poisoned_to_infinity() {
    let mut wheel = WheelAccumulator::default();
    assert_eq!(wheel.push_lines(1e308), i32::MAX);
    assert_eq!(wheel.push_lines(1e308), i32::MAX);
    // After overflowing, scrolling down by -1 line works normally instead of staying at i32::MAX.
    assert_eq!(wheel.push_lines(-1.0), -1);

    let mut neg = WheelAccumulator::default();
    assert_eq!(neg.push_lines(-1e308), i32::MIN);
    assert_eq!(neg.push_lines(-1e308), i32::MIN);
    assert_eq!(neg.push_lines(1.0), 1);
}

#[test]
fn control_split_non_string_direction_reports_missing_instead_of_invalid() {
    for raw in [
        br#"{"v":1,"id":1,"cmd":"split","direction":123}"#.as_slice(),
        br#"{"v":1,"id":1,"cmd":"split","direction":null}"#.as_slice(),
    ] {
        let err = parse_request(raw).unwrap_err();
        assert_eq!(
            err.code,
            ControlErrorCode::InvalidArguments,
            "expected INVALID_ARGUMENTS for {}, got {:?}",
            String::from_utf8_lossy(raw),
            err
        );
    }
    // Missing direction still reports MISSING_ARGUMENTS.
    let missing = parse_request(br#"{"v":1,"id":1,"cmd":"split"}"#).unwrap_err();
    assert_eq!(missing.code, ControlErrorCode::MissingArguments);
}

#[test]
fn layout_nested_split_exact_min_width_hides_pane_and_draws_orphan_divider() {
    // cell = 10x10, divider = 5, min_cols = 4 (40px), min_rows = 2 (20px).
    // Inner Split(p1, p3) needs 85px -> rounded to 9 cells (90px) by outer child_rects,
    // so outer Split(Split(p1, p3), p2) needs 90 + 5 + 40 = 135px to show all three panes.
    let mut tree = LayoutTree::new(Rect::new(0, 0, 200, 100), CellSize::new(10, 10), 5, 4, 2);
    let p1 = tree.root_pane();
    let p2 = tree.split(p1, Direction::Horizontal).unwrap();
    let p3 = tree.split(p1, Direction::Horizontal).unwrap();

    // At 130px the whole tree cannot fit, so focused p2 stays visible and no orphan divider is drawn.
    tree.resize_window(Rect::new(0, 0, 130, 100));
    let panes = tree.layout(p2);
    let p2_layout = panes.iter().find(|p| p.pane == p2).unwrap();
    let dividers = tree.divider_rects(p2);
    assert!(
        !p2_layout.hidden,
        "focused pane p2 became hidden at 130px: {panes:?}, dividers={dividers:?}"
    );
    assert!(
        dividers.is_empty(),
        "no divider may border hidden panes when only p2 is visible: {dividers:?}"
    );

    // At 135px all three panes fit at their minimum cell widths with two valid dividers.
    tree.resize_window(Rect::new(0, 0, 135, 100));
    let panes = tree.layout(p2);
    assert!(
        panes
            .iter()
            .all(|p| !p.hidden && p.cols >= 4 && p.rows >= 2)
    );
    assert_eq!(tree.divider_rects(p2).len(), 2);
    assert!(panes.iter().any(|p| p.pane == p3 && !p.hidden));
}

#[test]
fn placements_huge_rows_wraps_i64_negative() {
    let mut store = PlacementStore::default();
    store.place(Placement::new(
        1,
        Some(1),
        GridAnchor {
            screen: GridScreen::Primary,
            line: 0,
            column: 0,
        },
        SourceRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
        PlacementCells {
            columns: 1,
            rows: usize::MAX,
        },
        (0, 0),
        0,
    ));
    let viewport = Viewport {
        screen: GridScreen::Primary,
        top_row: 0,
        rows: 10,
        columns: 10,
    };
    let visible = store.visible(viewport);
    assert_eq!(
        visible.len(),
        1,
        "placement anchored at (0,0) vanished because rows as i64 wrapped negative"
    );
    assert_eq!(visible[0].rows, 10);

    // DeleteSelector::Row and prune_evicted_primary also saturate safely.
    let freed = store.delete(
        DeleteSelector::Row { row: 5 },
        true,
        GridAnchor {
            screen: GridScreen::Primary,
            line: 0,
            column: 0,
        },
        GridScreen::Primary,
        viewport,
    );
    assert_eq!(freed, vec![1]);
}

// ============================================================================
// Adversarial tests that currently pass (areas attacked that held up)
// ============================================================================

#[test]
fn renderer_next_vertex_buffer_capacity_zero_zero_and_font_size_edges() {
    assert_eq!(next_vertex_buffer_capacity_bytes(0, 0), 1);
    assert_eq!(next_vertex_buffer_capacity_bytes(0, 1), 1);
    assert_eq!(next_vertex_buffer_capacity_bytes(16, 0), 16);
    assert_eq!(next_vertex_buffer_capacity_bytes(16, 17), 32);
    assert_eq!(scaled_font_size(12.0, f64::NAN), 12.0);
    assert_eq!(scaled_font_size(12.0, -2.0), 12.0);
    assert_eq!(scaled_font_size(0.0, 2.0), 1.0);
}

#[test]
fn control_parser_handles_malformed_oversized_and_unknown_versions() {
    let oversized = vec![b' '; MAX_REQUEST_LINE_BYTES + 1];
    assert_eq!(
        parse_request(&oversized).unwrap_err().code,
        ControlErrorCode::LineTooLarge
    );

    let cases: &[(&[u8], ControlErrorCode)] = &[
        (b"", ControlErrorCode::MalformedJson),
        (b"{bad json", ControlErrorCode::MalformedJson),
        (b"[]", ControlErrorCode::InvalidArguments),
        (b"\"str\"", ControlErrorCode::InvalidArguments),
        (
            br#"{"v":0,"id":1,"cmd":"list"}"#,
            ControlErrorCode::UnknownVersion,
        ),
        (
            br#"{"v":999,"id":1,"cmd":"list"}"#,
            ControlErrorCode::UnknownVersion,
        ),
        (
            br#"{"v":"1","id":1,"cmd":"list"}"#,
            ControlErrorCode::InvalidArguments,
        ),
        (
            br#"{"v":1,"id":-1,"cmd":"list"}"#,
            ControlErrorCode::InvalidArguments,
        ),
        (
            br#"{"v":1,"id":1,"cmd":"list","extra":1}"#,
            ControlErrorCode::InvalidArguments,
        ),
        (
            br#"{"v":1,"id":1,"cmd":"ui","mode":"neon"}"#,
            ControlErrorCode::InvalidArguments,
        ),
    ];
    for &(line, expected) in cases {
        assert_eq!(
            parse_request(line).unwrap_err().code,
            expected,
            "line={}",
            String::from_utf8_lossy(line)
        );
    }

    assert_eq!(
        parse_response(b"not json").unwrap_err().code,
        ControlErrorCode::MalformedJson
    );
    assert_eq!(
        parse_response(br#"{"v":2,"id":1,"ok":true}"#)
            .unwrap_err()
            .code,
        ControlErrorCode::UnknownVersion
    );
}

#[test]
fn osc_observer_handles_split_sequences_oversized_and_garbage() {
    // Byte-by-byte split across OSC 133 A/B/C/D and OSC 7.
    let stream = b"\x1b]7;file://host/tmp/a%20b\x1b\\\x1b]133;A\x07\x1b]133;D;42\x1b\\";
    let mut obs = OscObserver::new();
    let mut events = Vec::new();
    for &b in stream {
        events.extend(obs.feed(&[b]));
    }
    assert_eq!(events.len(), 3);
    assert_eq!(
        events[0].event,
        Event::CurrentDirectory {
            host: b"host".to_vec(),
            path: b"/tmp/a b".to_vec()
        }
    );
    assert_eq!(
        events[1].event,
        Event::SemanticMark(SemanticMark::PromptStart)
    );
    assert_eq!(
        events[2].event,
        Event::SemanticMark(SemanticMark::CommandFinished {
            exit_status: Some(42)
        })
    );

    // Oversized (>4 KiB) OSC discarded cleanly and resynchronizes on next OSC.
    let mut obs = OscObserver::new();
    let mut big = b"\x1b]7;file://h/".to_vec();
    big.extend(std::iter::repeat_n(b'a', 8192));
    big.extend_from_slice(b"\x07\x1b]133;B\x07");
    let res = obs.feed(&big);
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].event, Event::SemanticMark(SemanticMark::InputStart));

    // Malformed percent encoding, overflow exit status, CAN/SUB abort.
    let mut obs = OscObserver::new();
    let garbage =
        b"\x1b]7;file://h/%ZZ\x07\x1b]133;D;999999999999999999999\x07\x1b]133;A\x18\x1b]133;C\x07";
    let res = obs.feed(garbage);
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].event, Event::SemanticMark(SemanticMark::OutputStart));
}

#[test]
fn graphics_rejects_bad_base64_zero_and_huge_dimensions_and_chunk_abuse() {
    assert!(parse_control(b"a=t,a=T").is_err());
    assert!(parse_control(b"unknown=1").is_err());
    assert_eq!(parse_control(b"").unwrap(), ControlData::default());

    let mut proto = GraphicsProtocol::new(GraphicsFilePolicy::default());
    // Zero dimensions, oversized dimensions (> 10_000), bad base64, shared memory.
    for payload in [
        b"Ga=t,f=32,s=0,v=1,i=1;AAAA".as_slice(),
        b"Ga=t,f=32,s=1,v=0,i=1;AAAA".as_slice(),
        b"Ga=t,f=32,s=10001,v=1,i=1;AAAA".as_slice(),
        b"Ga=t,f=32,s=10000,v=10000,i=1;AAAA".as_slice(),
        b"Ga=t,f=32,s=1,v=1,i=1;!!!not-base64!!!".as_slice(),
        b"Ga=t,t=s,f=32,s=1,v=1,i=1;AAAA".as_slice(),
        b"Ga=t,m=2,f=32,s=1,v=1,i=1;AAAA".as_slice(),
    ] {
        let out = proto.ingest(payload);
        assert!(
            matches!(out, Ingest::Reply(Some(_))),
            "expected error reply for {:?}, got {out:?}",
            String::from_utf8_lossy(payload)
        );
    }

    // Chunk continuation with illegal extra control keys aborts cleanly.
    assert!(matches!(
        proto.ingest(b"Ga=t,f=32,s=1,v=1,i=5,m=1;AA"),
        Ingest::Pending
    ));
    let out = proto.ingest(b"Gs=99,m=0;AA==");
    assert!(matches!(out, Ingest::Reply(Some(_))));
}

#[test]
fn layout_splits_to_minimum_and_refuses_closing_last_pane() {
    let mut tree = LayoutTree::new(Rect::new(0, 0, 160, 80), CellSize::new(8, 16), 2, 4, 2);
    let root = tree.root_pane();
    assert_eq!(tree.close(root), CloseResult::LastPane);

    // Repeatedly split horizontally until minimum size rejects further splits.
    let mut focused = root;
    let mut splits = 0;
    loop {
        match tree.split(focused, Direction::Horizontal) {
            Ok(child) => {
                focused = child;
                splits += 1;
                assert!(splits < 64, "split loop did not hit MinimumSize");
            }
            Err(SplitError::MinimumSize) => break,
            Err(other) => panic!("unexpected split error: {other:?}"),
        }
    }
    assert!(splits >= 1);

    // Close all panes until only one remains; closing the final pane must return LastPane.
    while tree.panes().len() > 1 {
        let victim = *tree.panes().last().unwrap();
        assert!(matches!(tree.close(victim), CloseResult::Closed { .. }));
    }
    let last = tree.root_pane();
    assert_eq!(tree.close(last), CloseResult::LastPane);

    // Zero-sized window hides all panes cleanly without panicking.
    tree.resize_window(Rect::new(0, 0, 0, 0));
    let panes = tree.layout(last);
    assert_eq!(panes.len(), 1);
    assert!(panes[0].hidden);

    // Zero CellSize is clamped safely to 1x1.
    let clamped = CellSize::new(0, 0);
    assert_eq!(
        clamped,
        CellSize {
            width: 1,
            height: 1
        }
    );
}
