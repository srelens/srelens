//! Human QA Matrix journeys for AI Assistant mouse drag-to-scroll selection:
//! D1: Input Disorder & Boundary Escape (drag outside pane, implicit release on Moved)
//! D2: Selection Normalization (reverse bottom-to-top vs top-to-bottom extraction)
//! D3: Temporal & Stationary Hold Ramp / Streaming stability
//! D4: Scale Extremes & Work Budget (a whole 1,000-message history, counted in heap bytes)
//! D5: State Transitions (tool chip toggle on Down vs dragging across chip lines)
//! D6: Buffer Truthfulness & Trailing Newlines Trimmed
//! D7: Perceptual Reality on 80x24 Terminal (padding columns intact)

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use crossterm::event::{MouseButton, MouseEventKind};
use srectl::app::{ActiveView, App};
use srectl::views::assistant_view::{ChatMessage, DragScrollZone};

use crate::common::{self, click, mouse, render_app};

/// D4's ceiling on the heap bytes its gesture asks for, per selected line.
/// Measured at 14,200 on 2026-10-30. Half as much again leaves room for a
/// ratatui upgrade and still fails a frame that does its work twice. When it
/// fails, find the change; do not raise the number.
const MAX_HEAP_BYTES_PER_LINE: u64 = 21_000;

thread_local! {
    // Const-initialised with no destructor, so reading it never allocates.
    static HEAP_BYTES: Cell<u64> = const { Cell::new(0) };
}

/// Counts the bytes each thread asks the heap for, which is how D4 measures
/// work: the assistant view rebuilds every message on every frame, and every
/// line it builds is on the heap. A stopwatch reads whatever else the machine
/// is doing; this count does not. It is per thread, so tests running alongside
/// do not add to it. `realloc` and `alloc_zeroed` default to `alloc`, so they
/// are counted too.
// ponytail: a nested loop that never allocates goes unseen; add a lines-visited
// counter to the view if one ever lands on this path.
struct CountingAllocator;

// SAFETY: all memory comes from and returns to `System` unchanged.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP_BYTES.with(|bytes| bytes.set(bytes.get() + layout.size() as u64));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn toast(app: &App) -> String {
    app.toast
        .as_ref()
        .map(|(msg, _, _)| msg.clone())
        .unwrap_or_default()
}

fn seed_chat_messages(app: &mut App, count: usize) {
    app.active_view = ActiveView::Assistant;
    app.assistant_state.messages.clear();
    for i in 0..count {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        app.assistant_state.messages.push(ChatMessage {
            role: role.to_string(),
            content: format!("Message line {i:03}: incident response diagnostics for pod-{i}"),
            timestamp: "12:00:00".to_string(),
            tool_calls: Vec::new(),
            token_usage: None,
        });
    }
}

/// D5: help or the notification history opens over a chat drag that is scrolling
/// upwards. The button's release goes to the overlay, so the drag ends there and
/// the chat behind it stays where it was.
#[tokio::test]
async fn journey_an_overlay_ends_the_chat_drag_behind_it() {
    let _settings = common::env::isolate_settings();
    for overlay in ["help", "notifications"] {
        let (mut app, _rx) = common::app().await;
        seed_chat_messages(&mut app, 40);
        render_app(&mut app, 80, 24);
        let vp = app.assistant_state.last_viewport_rect.get();
        app.handle_mouse(click(vp.x + 5, vp.y + vp.height - 2)).await;
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), vp.x + 5, 0))
            .await;
        assert!(app.assistant_state.drag_scroll.is_some());

        if overlay == "help" {
            common::press(&mut app, common::ch('?')).await;
            assert!(app.show_help);
        } else {
            app.show_notifications = true;
        }
        let scroll = app.assistant_state.effective_scroll();
        for _ in 0..5 {
            app.handle_tick();
        }
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), vp.x + 5, 0))
            .await;
        for _ in 0..5 {
            app.handle_tick();
        }
        assert_eq!(app.assistant_state.effective_scroll(), scroll, "{overlay}");
        assert!(!app.assistant_state.is_selecting, "{overlay}");
    }
}

/// D1: Boundary Escape & Implicit Release.
/// A user clicks near the bottom, drags upward into the header bar (row 0),
/// and releases outside the window where the terminal emulator emits `Moved`
/// instead of `Up`. Viewport scrolls up, selection completes, and clipboard copies.
#[tokio::test]
async fn journey_d1_drag_above_top_boundary_scrolls_up_and_moved_implicit_release() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_chat_messages(&mut app, 40);

    // Initial render populates geometry
    render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();
    assert!(vp.height >= 8);

    let initial_scroll = app.assistant_state.effective_scroll();
    assert!(initial_scroll > 5);

    // Click near bottom of viewport to start selection
    let click_row = vp.y + vp.height.saturating_sub(2);
    app.handle_mouse(click(vp.x + 5, click_row)).await;
    assert!(app.assistant_state.is_selecting);

    // Drag above top boundary into row 0 (the header)
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), vp.x + 5, 0))
        .await;
    render_app(&mut app, 80, 24);

    // Viewport has scrolled up and Up zone is active
    assert_eq!(
        app.assistant_state.drag_scroll,
        Some(DragScrollZone::Up { ticks: 0 })
    );
    let scrolled = app.assistant_state.effective_scroll();
    assert!(scrolled < initial_scroll);

    // Terminal drops Up event outside window and sends Moved as pointer re-enters at row vp.y + 4
    app.handle_mouse(mouse(MouseEventKind::Moved, vp.x + 5, vp.y + 4))
        .await;

    // Selection finished, drag_scroll cleared, toast set
    assert!(!app.assistant_state.is_selecting);
    assert_eq!(app.assistant_state.drag_scroll, None);
    assert_eq!(toast(&app), "✓ Copied selection to clipboard");
    // Verify selection end was preserved at the drag endpoint, not overwritten by Moved row
    let sel = app.assistant_state.selection.as_ref().unwrap();
    assert_eq!(sel.end.line, scrolled);
}

/// D2: Selection Normalization.
/// Dragging backward (bottom-to-top, right-to-left) normalizes start/end
/// bounds so copied text exactly equals forward selection over the same coordinates.
#[tokio::test]
async fn journey_d2_reverse_selection_preserves_normalized_extraction_order() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_chat_messages(&mut app, 30);
    render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();

    let start_row = vp.y + 6;
    let end_row = vp.y + 2;

    // Forward selection
    app.handle_mouse(click(vp.x + 5, end_row)).await;
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        vp.x + 20,
        start_row,
    ))
    .await;
    let forward_text = app.assistant_state.get_selected_text().unwrap();
    app.assistant_state.clear_selection();

    // Reverse selection across same coordinates
    app.handle_mouse(click(vp.x + 20, start_row)).await;
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        vp.x + 5,
        end_row,
    ))
    .await;
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        vp.x + 5,
        end_row,
    ))
    .await;

    assert_eq!(toast(&app), "✓ Copied selection to clipboard");
    let reverse_text = app.assistant_state.get_selected_text().unwrap();
    assert_eq!(reverse_text, forward_text);
    assert!(reverse_text.contains("Message line"));
}

/// D3: Temporal & Stationary Hold Ramp / Streaming stability.
/// 1. Holding mouse stationary at top boundary triggers accelerating scroll ramp.
/// 2. Assistant streaming chunks while user has scrolled up does not hijack viewport.
#[tokio::test]
async fn journey_d3_stationary_hold_acceleration_ramp_and_streaming_stability() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_chat_messages(&mut app, 50);
    render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();

    // Start selection near bottom
    let click_row = vp.y + vp.height.saturating_sub(2);
    app.handle_mouse(click(vp.x + 5, click_row)).await;
    // Drag to row 0
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), vp.x + 5, 0))
        .await;
    render_app(&mut app, 80, 24);
    let s0 = app.assistant_state.effective_scroll();

    // Stationary hold: tick 1
    app.handle_tick();
    render_app(&mut app, 80, 24);
    let s1 = app.assistant_state.effective_scroll();
    assert!(s1 < s0);

    // Stationary hold: tick 2 (accelerated step)
    app.handle_tick();
    render_app(&mut app, 80, 24);
    let s2 = app.assistant_state.effective_scroll();
    assert!(s2 < s1);

    // Streaming mid-selection with auto_scroll=false preserves stable viewport
    assert!(!app.assistant_state.auto_scroll);
    let pre_stream_scroll = app.assistant_state.effective_scroll();
    app.assistant_state
        .append_stream_chunk("Chunk while user reading earlier history\n");
    render_app(&mut app, 80, 24);
    assert_eq!(app.assistant_state.effective_scroll(), pre_stream_scroll);

    // Release mouse
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), vp.x + 5, 0))
        .await;
    assert_eq!(toast(&app), "✓ Copied selection to clipboard");
}

/// One run of D4's gesture over `messages` messages: press at the bottom of the
/// history, jump to its top, hold a drag above the viewport through 10 rendered
/// drag + tick cycles, and release. Every frame highlights the whole history and
/// the release extracts all of it, the worst case for a selection. Returns the
/// heap bytes the gesture asked for and the number of lines it selected.
fn heap_bytes_to_select_whole_history(messages: usize) -> (u64, u64) {
    let _settings = common::env::isolate_settings();
    // A runtime per run: dropping it drops the clipboard write the release
    // spawned, which a second run on the same runtime could otherwise poll.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let (mut app, _rx) = common::app().await;
        seed_chat_messages(&mut app, messages);
        render_app(&mut app, 80, 24);
        let vp = app.assistant_state.last_viewport_rect.get();

        let before = HEAP_BYTES.with(Cell::get);
        let click_row = vp.y + vp.height.saturating_sub(2);
        app.handle_mouse(click(vp.x + 5, click_row)).await;
        app.assistant_state.scroll_to_top();
        for _ in 0..10 {
            app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), vp.x + 5, 0))
                .await;
            app.handle_tick();
            render_app(&mut app, 80, 24);
        }
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), vp.x + 5, 0))
            .await;
        let heap_bytes = HEAP_BYTES.with(Cell::get) - before;

        assert_eq!(toast(&app), "✓ Copied selection to clipboard");
        let selected = app.assistant_state.get_selected_text().unwrap();
        assert!(selected.contains("Message line 000"));
        assert!(selected.contains(&format!("pod-{}", messages - 1)));
        (heap_bytes, selected.lines().count() as u64)
    })
}

/// D4: Scale Extremes & Work Budget.
/// Selecting a whole history costs work in proportion to its length, and no
/// more per line than the ceiling allows. Both are held on counts: wall-clock
/// time here failed on a contended CI runner with no code at fault (#1010).
#[test]
fn journey_d4_scale_extreme_and_work_budget_1000_messages() {
    let (half, _) = heap_bytes_to_select_whole_history(500);
    let (full, lines) = heap_bytes_to_select_whole_history(1000);

    assert!(
        full <= 2 * half,
        "doubling the history took the gesture from {half} to {full} heap bytes"
    );
    assert!(
        full / lines <= MAX_HEAP_BYTES_PER_LINE,
        "{} heap bytes per line over {lines} lines",
        full / lines
    );
}

/// D5: State Transitions & View Ownership.
/// Tabbing or navigating away from Assistant cancels active drag-scrolling
/// and mouse events in other views clear pending selections.
#[tokio::test]
async fn journey_d5_leaving_assistant_cancels_hidden_drag_scroll() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    let original_view = std::mem::replace(&mut app.active_view, ActiveView::Assistant);
    seed_chat_messages(&mut app, 40);
    render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();

    // Start drag in Assistant to activate Up zone
    let click_row = vp.y + vp.height.saturating_sub(2);
    app.handle_mouse(click(vp.x + 5, click_row)).await;
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), vp.x + 5, 0))
        .await;
    assert_eq!(
        app.assistant_state.drag_scroll,
        Some(DragScrollZone::Up { ticks: 0 })
    );

    // Switch view (e.g. user pressed Tab / Esc to return to previous view)
    app.active_view = original_view;

    // Ticks in another view cancel the hidden drag_scroll
    app.handle_tick();
    assert_eq!(app.assistant_state.drag_scroll, None);

    // Mouse events in another view clear the dangling selection
    app.handle_mouse(click(10, 10)).await;
    assert!(!app.assistant_state.is_selecting);
    assert_eq!(app.assistant_state.selection, None);
}

/// D5: State Transitions & Tool Chips.
/// Clicking a chip toggles expansion; dragging across chips selects text.
#[tokio::test]
async fn journey_d5_tool_chips_click_vs_drag_transitions() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    app.assistant_state.messages.clear();
    app.assistant_state.messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: "Here is what I found:".to_string(),
        timestamp: "12:00:00".to_string(),
        tool_calls: vec![srectl::views::assistant_view::ToolCallRecord {
            id: "call_1".to_string(),
            tool: "k8s.listPods".to_string(),
            args_summary: "{}".to_string(),
            status: srectl::views::assistant_view::ToolCallStatus::Success,
        }],
        token_usage: None,
    });
    render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();

    let chip_lines = app.assistant_state.tool_chip_lines.borrow().clone();
    assert!(!chip_lines.is_empty(), "expected at least one chip line");
    let chip_line = chip_lines[0];
    let chip_row = (vp.y as usize + chip_line) as u16;

    let was_expanded = app.assistant_state.expand_tools;
    // Click on chip row toggles expansion without starting selection
    app.handle_mouse(click(vp.x + 2, chip_row)).await;
    assert_ne!(app.assistant_state.expand_tools, was_expanded);
    assert!(!app.assistant_state.is_selecting);

    // Drag started on role header (row vp.y) continues across chip row
    app.handle_mouse(click(vp.x + 5, vp.y)).await;
    assert!(app.assistant_state.is_selecting);
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        vp.x + 5,
        chip_row,
    ))
    .await;
    // expand_tools did not toggle again
    assert_ne!(app.assistant_state.expand_tools, was_expanded);
    assert!(app.assistant_state.is_selecting);
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        vp.x + 5,
        chip_row,
    ))
    .await;
}

/// D6: Buffer Truthfulness & Trailing Newlines Trimmed.
/// Dragging past the bottom border into breathing room padding copies text
/// without trailing newline clutter.
#[tokio::test]
async fn journey_d6_buffer_truthfulness_and_trailing_newlines_trimmed() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_chat_messages(&mut app, 20);
    render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();

    // Select down into the input area / breathing room (strictly below vp)
    app.handle_mouse(click(vp.x + 2, vp.y + 2)).await;
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        vp.x + 10,
        vp.y + vp.height + 2,
    ))
    .await;
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        vp.x + 10,
        vp.y + vp.height + 2,
    ))
    .await;

    assert_eq!(toast(&app), "✓ Copied selection to clipboard");
    let text = app.assistant_state.get_selected_text().unwrap();
    assert!(
        !text.ends_with("\n\n"),
        "trailing breathing room blank lines must be trimmed"
    );
}

/// D7: Perceptual Reality on 80x24 Terminal.
/// Text column boundaries on narrow terminals remain intact without corruption.
#[tokio::test]
async fn journey_d7_perceptual_reality_padding_columns_intact_on_80x24() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    seed_chat_messages(&mut app, 20);
    let _initial_frame = render_app(&mut app, 80, 24);
    let vp = app.assistant_state.last_viewport_rect.get();

    // Drag across width
    app.handle_mouse(click(vp.x + 1, vp.y + 2)).await;
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        vp.x + vp.width.saturating_sub(2),
        vp.y + 2,
    ))
    .await;
    let selected_frame = render_app(&mut app, 80, 24);

    assert!(selected_frame.contains("incident response"));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        vp.x + vp.width.saturating_sub(2),
        vp.y + 2,
    ))
    .await;
    assert_eq!(toast(&app), "✓ Copied selection to clipboard");
}
