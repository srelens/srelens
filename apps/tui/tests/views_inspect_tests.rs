//! Integration tests for the four "inspect something" views: the node
//! inspector, the settings screen, the cluster overview and the YAML viewer.
//!
//! Every test builds a state through its public constructors and mutators,
//! asserts the state, then renders it through ratatui's `TestBackend` at a
//! wide and a narrow size and asserts on text that only the intended branch
//! could have drawn. Nothing here touches a cluster, the network, the user's
//! config file or an editor.

mod common;

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::{Frame, Terminal};

use srelens_kube::node_inspector::{
    NodeConditionInfo, NodeInspectorDetails, NodePodItem, NodeTaintInfo,
};
use srectl::ai_config::{AiProvider, AiSettings};
use srectl::theme::Theme;
use srectl::views::node_inspector_view::{render_node_inspector_view, NodeInspectorState};
use srectl::views::overview_view::{
    render_overview_view, ClusterOverviewData, OverviewViewState,
};
use srectl::views::settings_view::{render_settings_view, SettingField, SettingsViewState};
use srectl::views::tui_config_view::{render_tui_config_view, TuiConfigViewState};
use srectl::views::yaml_view::{render_yaml_view, YamlViewState};
use srectl::{CommandPopupDensity, TuiConfig};

/// Render one frame and hand back the raw buffer, for the few assertions that
/// need a cell's style rather than its text.
fn render_buffer<F>(width: u16, height: u16, draw: F) -> Buffer
where
    F: FnOnce(&mut Frame),
{
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    terminal.draw(draw).expect("draw");
    terminal.backend().buffer().clone()
}

/// The screen column at which `needle` starts in a rendered row. `str::find`
/// gives a byte offset, which drifts from the column as soon as a row holds
/// a box-drawing or bullet character.
fn col(line: &str, needle: &str) -> u16 {
    let byte = line
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle:?} in {line:?}"));
    line[..byte].chars().count() as u16
}

/// The row index of the first rendered line containing `needle`.
fn row_of(lines: &[String], needle: &str) -> usize {
    lines
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no row contains {needle:?}:\n{}", lines.join("\n")))
}

// ───────────────────────────── node inspector ─────────────────────────────

fn pod(namespace: &str, name: &str, phase: &str) -> NodePodItem {
    NodePodItem {
        name: name.to_string(),
        namespace: namespace.to_string(),
        phase: phase.to_string(),
        ready_containers: "1/1".to_string(),
        restarts: 0,
        age: "3d".to_string(),
        cpu_requests_millicores: 100,
        mem_requests_mib: 128,
        gpu_requests: 0,
        gpu_mem_requests_mib: 0,
        pod_ip: "10.244.1.5".to_string(),
    }
}

fn node_details(name: &str) -> NodeInspectorDetails {
    NodeInspectorDetails {
        name: name.to_string(),
        status: "Ready".to_string(),
        unschedulable: false,
        roles: "worker".to_string(),
        instance_type: "m5.xlarge".to_string(),
        zone: None,
        region: None,
        nodepool: None,
        internal_ip: None,
        external_ip: None,
        os_image: "Ubuntu 22.04".to_string(),
        kernel_version: "5.15.0".to_string(),
        container_runtime: "containerd://1.7".to_string(),
        kubelet_version: "v1.30.2".to_string(),
        architecture: "amd64".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        cpu_capacity_millicores: 8000,
        cpu_allocatable_millicores: 7800,
        cpu_requests_millicores: 2500,
        mem_capacity_mib: 32768,
        mem_allocatable_mib: 31000,
        mem_requests_mib: 14000,
        pods_capacity: 110,
        pods_allocatable: 110,
        pods_count: 2,
        has_gpu: false,
        gpu_model: None,
        gpu_driver_version: None,
        gpu_cuda_version: None,
        gpu_capacity_count: 0,
        gpu_allocatable_count: 0,
        gpu_requests_count: 0,
        gpu_memory_total_mib: None,
        gpu_memory_requests_mib: 0,
        is_virtual_gpu: false,
        physical_gpu_count: 0,
        physical_gpu_memory_total_mib: None,
        virtual_gpu_count: None,
        virtual_gpu_memory_total_mib: None,
        conditions: vec![NodeConditionInfo {
            type_: "Ready".to_string(),
            status: "True".to_string(),
            reason: None,
            message: None,
        }],
        taints: vec![],
        pods: vec![
            pod("kube-system", "coredns-abc", "Running"),
            pod("monitoring", "node-exporter", "Running"),
        ],
    }
}

fn node_state(details: NodeInspectorDetails) -> NodeInspectorState {
    let mut state = NodeInspectorState::new(details.name.clone());
    state.set_details(details);
    state
}

fn render_node(width: u16, height: u16, state: &NodeInspectorState) -> String {
    common::render_text(width, height, |f| {
        render_node_inspector_view(f, f.area(), state)
    })
}

/// The REST column is sized from the number it draws. The thresholds this
/// replaced padded a four-digit count as five and gave a seven-digit count
/// five cells: `pad_display` pads but never truncates, so the excess pushed
/// every later column of that row out of line with the header.
#[test]
fn node_inspector_sizes_the_restart_column_from_a_seven_digit_count() {
    let mut details = node_details("node-1");
    let mut restarted = pod("default", "crashy", "Running");
    restarted.restarts = 1_000_000;
    details.pods = vec![restarted, pod("kube-system", "quiet", "Running")];
    let state = node_state(details);

    let lines = common::render_lines(200, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let header = &lines[row_of(&lines, "NAMESPACE")];
    let crashy = &lines[row_of(&lines, "crashy")];
    let quiet = &lines[row_of(&lines, "quiet")];

    assert_eq!(
        col(crashy, "1000000"),
        col(header, "REST"),
        "the count starts under its header:\n{header}\n{crashy}"
    );
    // Every column after REST lines up with the header in both rows — the
    // one carrying the wide count and the one that does not.
    for (heading, cell) in [("CPU REQ", "100m"), ("AGE", "3d")] {
        assert_eq!(
            col(crashy, cell),
            col(header, heading),
            "{heading} drifted on the wide row:\n{header}\n{crashy}"
        );
        assert_eq!(
            col(quiet, cell),
            col(header, heading),
            "{heading} drifted on the narrow row:\n{header}\n{quiet}"
        );
    }
}

#[test]
fn node_inspector_starts_loading_and_draws_the_loading_placeholder() {
    let state = NodeInspectorState::new("node-1".to_string());
    assert!(state.is_loading);
    assert!(state.details.is_none());
    assert_eq!(state.pods_len(), 0);
    assert!(state.selected_pod().is_none());

    let wide = render_node(120, 40, &state);
    assert!(wide.contains("Node Inspector: node-1"), "{wide}");
    assert!(wide.contains("Inspecting node 'node-1'..."), "{wide}");
    assert!(wide.contains("Fetching hardware capacity"), "{wide}");
    assert!(!wide.contains("Scheduled Pods"), "{wide}");

    let narrow = render_node(60, 20, &state);
    assert!(narrow.contains("Node Inspector: node-1"), "{narrow}");
    assert!(narrow.contains("Inspecting node 'node-1'"), "{narrow}");
}

#[test]
fn node_inspector_error_without_details_draws_the_error_panel_with_retry_hint() {
    let mut state = NodeInspectorState::new("node-1".to_string());
    state.set_error("nodes \"node-1\" not found".to_string());
    assert!(!state.is_loading);
    assert_eq!(state.error.as_deref(), Some("nodes \"node-1\" not found"));

    let text = render_node(120, 40, &state);
    assert!(text.contains("Node Inspector Error: node-1"), "{text}");
    assert!(text.contains("Failed to inspect node 'node-1':"), "{text}");
    assert!(text.contains("nodes \"node-1\" not found"), "{text}");
    assert!(
        text.contains("Press <Esc> or <q> to return, or <r> to retry."),
        "{text}"
    );
    assert!(!text.contains("Scheduled Pods"), "{text}");
}

#[test]
fn node_inspector_error_after_details_keeps_showing_the_dashboard() {
    let mut state = node_state(node_details("node-1"));
    state.set_error("refresh failed".to_string());
    assert!(state.details.is_some());

    let text = render_node(120, 40, &state);
    assert!(!text.contains("Node Inspector Error"), "{text}");
    assert!(text.contains("Scheduled Pods (2 Total)"), "{text}");
}

#[test]
fn node_inspector_not_loading_with_no_details_and_no_error_draws_nothing() {
    let mut state = NodeInspectorState::new("node-1".to_string());
    state.is_loading = false;
    let lines = common::render_lines(60, 20, |f| render_node_inspector_view(f, f.area(), &state));
    assert!(lines.iter().all(|l| l.is_empty()), "{lines:?}");
}

#[test]
fn node_inspector_set_details_clears_error_and_clamps_the_selection() {
    let mut state = NodeInspectorState::new("node-1".to_string());
    state.set_error("boom".to_string());
    state.selected_pod_idx = 7;
    state.set_details(node_details("node-1"));
    assert!(state.error.is_none());
    assert!(!state.is_loading);
    assert_eq!(state.pods_len(), 2);
    assert_eq!(state.selected_pod_idx, 1);
    assert_eq!(state.selected_pod().unwrap().name, "node-exporter");

    // With no pods the selection clamps to zero rather than underflowing.
    let mut empty = node_details("node-1");
    empty.pods.clear();
    state.selected_pod_idx = 3;
    state.set_details(empty);
    assert_eq!(state.selected_pod_idx, 0);
    assert!(state.selected_pod().is_none());
}

#[test]
fn node_inspector_selection_moves_within_bounds_and_pages() {
    let mut details = node_details("node-1");
    details.pods = (0..10)
        .map(|i| pod("default", &format!("pod-{i}"), "Running"))
        .collect();
    let mut state = node_state(details);

    state.select_prev();
    assert_eq!(state.selected_pod_idx, 0);
    state.select_next();
    state.select_next();
    assert_eq!(state.selected_pod_idx, 2);
    state.page_down(5);
    assert_eq!(state.selected_pod_idx, 7);
    state.page_down(50);
    assert_eq!(state.selected_pod_idx, 9);
    state.select_next();
    assert_eq!(
        state.selected_pod_idx, 9,
        "select_next stops at the last pod"
    );
    state.page_up(4);
    assert_eq!(state.selected_pod_idx, 5);
    state.page_up(100);
    assert_eq!(state.selected_pod_idx, 0);
    state.select_last();
    assert_eq!(state.selected_pod_idx, 9);
    state.scroll_offset = 4;
    state.select_first();
    assert_eq!(state.selected_pod_idx, 0);
    assert_eq!(state.scroll_offset, 0);

    // Empty pod lists never move the selection.
    let mut empty = NodeInspectorState::new("n".to_string());
    empty.select_next();
    empty.select_last();
    empty.page_down(3);
    assert_eq!(empty.selected_pod_idx, 0);
}

#[test]
fn node_inspector_metrics_history_is_replaced_wholesale() {
    let mut state = NodeInspectorState::new("node-1".to_string());
    state.update_metrics_history(&[1, 2, 3], &[10, 20]);
    assert_eq!(state.cpu_history, vec![1, 2, 3]);
    assert_eq!(state.mem_history, vec![10, 20]);
    state.update_metrics_history(&[9], &[]);
    assert_eq!(state.cpu_history, vec![9]);
    assert!(state.mem_history.is_empty());
}

#[test]
fn node_inspector_pods_table_gpu_emoji_cell_width_alignment() {
    let mut details = node_details("gpu-node-1");
    let mut gpu_pod = pod("default", "vllm-llama-70b", "Running");
    gpu_pod.gpu_mem_requests_mib = 81920; // 80 GiB
    gpu_pod.gpu_requests = 1;
    gpu_pod.age = "2d".to_string();
    details.pods = vec![gpu_pod];

    let state = node_state(details);
    let text = render_node(140, 30, &state);
    assert!(text.contains("80.0 GiB"), "{text}");
    assert!(text.contains("AGE"), "{text}");
    assert!(text.contains("2d"), "{text}");
}

#[test]
fn node_inspector_header_shows_status_role_type_kubelet_os_kernel_and_runtime() {
    let state = node_state(node_details("node-1"));
    let text = render_node(160, 40, &state);
    assert!(text.contains("Node: node-1"), "{text}");
    assert!(text.contains("● Ready"), "{text}");
    assert!(!text.contains("CORDONED"), "{text}");
    assert!(text.contains("Role: worker"), "{text}");
    assert!(text.contains("Type: m5.xlarge"), "{text}");
    assert!(!text.contains("Zone:"), "{text}");
    assert!(!text.contains("Pool:"), "{text}");
    assert!(text.contains("Kubelet: v1.30.2"), "{text}");
    assert!(text.contains("OS: Ubuntu 22.04 (amd64)"), "{text}");
    assert!(text.contains("Kernel: 5.15.0"), "{text}");
    assert!(text.contains("Runtime: containerd://1.7"), "{text}");
    assert!(!text.contains("IP:"), "{text}");
}

#[test]
fn node_inspector_header_shows_cordon_badge_gpu_model_zone_pool_and_ip() {
    let _theme = common::theme::lock();
    let mut details = node_details("gpu-node");
    details.status = "NotReady".to_string();
    details.unschedulable = true;
    details.has_gpu = true;
    details.gpu_model = Some("Tesla T4".to_string());
    details.zone = Some("eu-west-1b".to_string());
    details.nodepool = Some("gpu-pool".to_string());
    details.internal_ip = Some("10.0.1.50".to_string());
    let state = node_state(details);

    let text = render_node(180, 40, &state);
    assert!(text.contains("● NotReady"), "{text}");
    assert!(text.contains("[CORDONED / UNSCHEDULABLE]"), "{text}");
    assert!(text.contains("Tesla T4]"), "{text}");
    assert!(text.contains("Zone: eu-west-1b"), "{text}");
    assert!(text.contains("Pool: gpu-pool"), "{text}");
    assert!(text.contains("IP: 10.0.1.50"), "{text}");
    // The footer flips its cordon hint when the node is already cordoned.
    assert!(text.contains("<c>:Uncordon"), "{text}");
    assert!(!text.contains(":Cordon "), "{text}");

    let buf = render_buffer(180, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let lines = common::render_lines(180, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let y = row_of(&lines, "● NotReady") as u16;
    let x = col(&lines[y as usize], "● NotReady");
    assert_eq!(
        buf[(x, y)].fg,
        Theme::RED,
        "a non-Ready status is drawn red"
    );
}

#[test]
fn node_inspector_gpu_model_falls_back_to_a_generic_label() {
    let mut details = node_details("gpu-node");
    details.has_gpu = true;
    details.gpu_model = None;
    details.gpu_capacity_count = 1;
    details.gpu_allocatable_count = 1;
    let state = node_state(details);
    let text = render_node(160, 40, &state);
    assert!(text.contains("GPU Accelerator]"), "{text}");
    assert!(text.contains("GPU (Alloc): 0/1 (0%)"), "{text}");
}

#[test]
fn node_inspector_footer_lists_every_shortcut_with_the_cordon_hint() {
    let state = node_state(node_details("node-1"));
    let lines = common::render_lines(200, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let footer = lines.last().unwrap();
    for hint in [
        "<↑/↓>:Select Pod",
        "<Enter>:Jump",
        "<l>:Logs",
        "<d>:Pod Describe",
        "<D>:Node Describe",
        "<y>:Pod YAML",
        "<Y>:Node YAML",
        "<x>:Actions",
        "<c>:Cordon",
        "<s>:Shell",
        "<S>:Node Debug",
        "<r>:Refresh",
        "<Esc>:Back",
    ] {
        assert!(footer.contains(hint), "missing {hint} in {footer}");
    }
}

#[test]
fn node_inspector_gauges_show_cpu_memory_and_pod_percentages_without_a_gpu() {
    let state = node_state(node_details("node-1"));
    let text = render_node(120, 40, &state);
    assert!(text.contains("CPU (Alloc): 2.5/7.8 Cores (32%)"), "{text}");
    assert!(
        text.contains("Memory (Alloc): 13.7/30.3 GiB (45%)"),
        "{text}"
    );
    assert!(text.contains("Pods: 2/110 (2%)"), "{text}");
    assert!(!text.contains("VRAM"), "{text}");
    assert!(!text.contains("Slices"), "{text}");
}

#[test]
fn node_inspector_gauges_report_zero_when_allocatable_is_zero() {
    let mut details = node_details("node-1");
    details.cpu_allocatable_millicores = 0;
    details.mem_allocatable_mib = 0;
    details.pods_allocatable = 0;
    details.pods_count = 3;
    let state = node_state(details);
    let text = render_node(120, 40, &state);
    assert!(text.contains("CPU (Alloc): 2.5/0.0 Cores (0%)"), "{text}");
    assert!(text.contains("Memory (Alloc): 13.7/0.0 GiB (0%)"), "{text}");
    // pods_allocatable is floored to 1 so the ratio does not divide by zero.
    assert!(text.contains("Pods: 3/0 (300%)"), "{text}");
}

#[test]
fn node_inspector_gauges_go_yellow_then_red_as_pressure_rises() {
    let _theme = common::theme::lock();
    let mut details = node_details("node-1");
    details.cpu_requests_millicores = 6000; // 77%
    details.mem_requests_mib = 30000; // 97%
    details.pods_count = 80; // 73%
    let state = node_state(details);
    let lines = common::render_lines(160, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let buf = render_buffer(160, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let title_row = row_of(&lines, "CPU (Alloc): 6.0/7.8 Cores (77%)");
    let cpu_x = col(&lines[title_row], "CPU (Alloc): 6.0");
    let mem_x = col(&lines[title_row], "Memory (Alloc): 29.3/30.3 GiB (97%)");
    let pods_x = col(&lines[title_row], "Pods: 80/110 (73%)");
    // The gauge body sits one row under its title; the filled part carries the fg colour.
    let body = title_row as u16 + 1;
    assert_eq!(buf[(cpu_x, body)].fg, Theme::YELLOW);
    assert_eq!(buf[(mem_x, body)].fg, Theme::RED);
    assert_eq!(buf[(pods_x, body)].fg, Theme::YELLOW);
}

#[test]
fn node_inspector_gpu_gauge_prefers_vram_when_memory_requests_are_known() {
    let mut details = node_details("gpu-node");
    details.has_gpu = true;
    details.gpu_model = Some("Tesla T4".to_string());
    details.gpu_capacity_count = 1;
    details.gpu_allocatable_count = 1;
    details.gpu_requests_count = 1;
    details.gpu_memory_total_mib = Some(15360);
    details.gpu_memory_requests_mib = 7168;
    let state = node_state(details);
    let text = render_node(200, 40, &state);
    assert!(
        text.contains("Tesla T4 (Alloc): 7.0/15.0 GiB VRAM (47%)"),
        "{text}"
    );
}

#[test]
fn node_inspector_gpu_gauge_shows_virtual_gpus_and_total_virtual_vram_for_hami() {
    let mut details = node_details("gpu-node-hami");
    details.has_gpu = true;
    details.is_virtual_gpu = true;
    details.gpu_model = Some("Tesla T4".to_string());
    details.physical_gpu_count = 1;
    details.physical_gpu_memory_total_mib = Some(15360);
    details.gpu_capacity_count = 10;
    details.gpu_allocatable_count = 10;
    details.virtual_gpu_count = Some(10);
    details.virtual_gpu_memory_total_mib = Some(15360);
    details.gpu_requests_count = 3;
    // 1 physical T4 with 10 vGPUs sharing 15 GiB total VRAM
    details.gpu_memory_total_mib = Some(15360);
    details.gpu_memory_requests_mib = 15360; // 15 GiB requested
    let state = node_state(details);
    let text_wide = render_node(260, 40, &state);
    // Header card badge with Option 1:
    assert!(
        text_wide.contains("1x Tesla T4 (HAMi 10 vGPUs)"),
        "{text_wide}"
    );
    // GPU gauge VRAM allocation showing virtual pool and physical capacity on wide screen:
    assert!(
        text_wide.contains("Tesla T4 (Alloc): 15.0/15G (100% HAMi vPool) • 1x 15G Phys"),
        "{text_wide}"
    );

    // Ultra-wide GPU gauge showing physical percentage and saturation tag:
    let text_ultra = render_node(320, 40, &state);
    assert!(
        text_ultra
            .contains("Tesla T4 (Alloc): 15.0/15G (100% HAMi vPool) • 1x 15G Phys (100% [Sat])"),
        "{text_ultra}"
    );

    // Compact GPU gauge on narrower screens:
    let text_compact = render_node(200, 40, &state);
    assert!(
        text_compact.contains("Tesla T4 (Alloc): 15.0/15G (100% HAMi pool)"),
        "{text_compact}"
    );
}

#[test]
fn node_inspector_renders_multi_gpu_physical_multiplier_for_hami_nodes() {
    let _theme = common::theme::lock();
    let mut details = node_details("multi-gpu-node");
    details.has_gpu = true;
    details.is_virtual_gpu = true;
    details.gpu_model = Some("Tesla T4".to_string());
    details.physical_gpu_count = 4;
    details.physical_gpu_memory_total_mib = Some(61440);
    details.gpu_capacity_count = 40;
    details.gpu_allocatable_count = 40;
    details.virtual_gpu_count = Some(40);
    details.virtual_gpu_memory_total_mib = Some(61440);
    details.gpu_requests_count = 4;
    details.gpu_memory_total_mib = Some(61440);
    details.gpu_memory_requests_mib = 30720; // 30 GiB requested (50% phys, so not saturated)
    let state = node_state(details);
    let text_wide = render_node(260, 40, &state);

    assert!(
        text_wide.contains("4x Tesla T4 (HAMi 40 vGPUs)"),
        "{text_wide}"
    );
    assert!(
        text_wide.contains("Tesla T4 (Alloc): 30.0/60G (50% HAMi vPool) • 4x 60G Phys"),
        "{text_wide}"
    );

    let text_ultra = render_node(320, 40, &state);
    assert!(
        text_ultra.contains("Tesla T4 (Alloc): 30.0/60G (50% HAMi vPool) • 4x 60G Phys (50%)"),
        "{text_ultra}"
    );
}

#[test]
fn node_inspector_renders_unspecified_physical_gpu_count_without_guessing_multiplier() {
    let _theme = common::theme::lock();
    let mut details = node_details("unknown-phys-gpu-node");
    details.has_gpu = true;
    details.is_virtual_gpu = true;
    details.gpu_model = Some("Tesla T4".to_string());
    details.physical_gpu_count = 0; // Not reported / unknown
    details.physical_gpu_memory_total_mib = None;
    details.gpu_capacity_count = 10;
    details.gpu_allocatable_count = 10;
    details.virtual_gpu_count = Some(10);
    details.virtual_gpu_memory_total_mib = Some(15360);
    details.gpu_requests_count = 2;
    details.gpu_memory_total_mib = Some(15360);
    details.gpu_memory_requests_mib = 3072;
    let state = node_state(details);
    let text_wide = render_node(260, 40, &state);

    // Inspector badge must not guess "1x":
    assert!(
        text_wide.contains("Tesla T4 (HAMi 10 vGPUs)"),
        "{text_wide}"
    );
    assert!(!text_wide.contains("1x Tesla T4"), "{text_wide}");
}

#[test]
fn node_inspector_gpu_gauge_counts_slices_when_more_than_one_gpu_is_allocatable() {
    let _theme = common::theme::lock();
    let mut details = node_details("gpu-node");
    details.has_gpu = true;
    details.gpu_model = Some("A100".to_string());
    details.gpu_capacity_count = 8;
    details.gpu_allocatable_count = 8;
    details.gpu_requests_count = 3;
    let state = node_state(details);
    let text = render_node(160, 40, &state);
    assert!(text.contains("A100 (Alloc): 3/8 Slices (38%)"), "{text}");

    // Over-commit beyond 90% turns the gauge red.
    let mut hot = node_details("gpu-node");
    hot.has_gpu = true;
    hot.gpu_model = Some("A100".to_string());
    hot.gpu_capacity_count = 4;
    hot.gpu_allocatable_count = 4;
    hot.gpu_requests_count = 4;
    let hot_state = node_state(hot);
    let lines = common::render_lines(160, 40, |f| {
        render_node_inspector_view(f, f.area(), &hot_state)
    });
    let buf = render_buffer(160, 40, |f| {
        render_node_inspector_view(f, f.area(), &hot_state)
    });
    let row = row_of(&lines, "A100 (Alloc): 4/4 Slices (100%)");
    let x = col(&lines[row], "A100 (Alloc): 4/4");
    assert_eq!(buf[(x, row as u16 + 1)].fg, Theme::RED);
}

#[test]
fn node_inspector_sparklines_only_appear_when_the_terminal_is_tall_enough() {
    let mut state = node_state(node_details("node-1"));

    // No samples yet: both cards explain they are waiting on metrics-server.
    let tall = render_node(160, 40, &state);
    assert!(
        tall.contains("CPU Usage Trend [cur: 2500m | peak: 2500m | alloc: 7800m]"),
        "{tall}"
    );
    assert!(
        tall.contains("Memory Usage Trend [cur: 14000MiB | peak: 14000MiB | alloc: 31000MiB]"),
        "{tall}"
    );
    assert_eq!(
        tall.matches("Awaiting metrics-server samples...").count(),
        2,
        "{tall}"
    );

    // With samples the sparkline replaces the placeholder and the title tracks cur/peak.
    state.update_metrics_history(&[100, 900, 400], &[2048, 4096]);
    let with_data = render_node(160, 40, &state);
    assert!(
        with_data.contains("CPU Usage Trend [cur: 400m | peak: 900m | alloc: 7800m]"),
        "{with_data}"
    );
    assert!(
        with_data.contains("Memory Usage Trend [cur: 4096MiB | peak: 4096MiB"),
        "{with_data}"
    );
    assert!(
        !with_data.contains("Awaiting metrics-server samples"),
        "{with_data}"
    );

    // Under 26 rows the timeline is dropped entirely.
    let short = render_node(160, 25, &state);
    assert!(!short.contains("Usage Trend"), "{short}");
    assert!(short.contains("Scheduled Pods"), "{short}");
}

#[test]
fn node_inspector_conditions_and_taints_render_or_say_none() {
    let _theme = common::theme::lock();
    let mut state = node_state(node_details("node-1"));
    let text = render_node(160, 40, &state);
    assert!(text.contains("Health Conditions & Taints"), "{text}");
    assert!(text.contains("Conditions: Ready:True"), "{text}");
    assert!(text.contains("Taints: None"), "{text}");

    let mut details = node_details("node-1");
    details.conditions = vec![
        NodeConditionInfo {
            type_: "Ready".to_string(),
            status: "False".to_string(),
            reason: None,
            message: None,
        },
        NodeConditionInfo {
            type_: "MemoryPressure".to_string(),
            status: "True".to_string(),
            reason: None,
            message: None,
        },
        NodeConditionInfo {
            type_: "DiskPressure".to_string(),
            status: "False".to_string(),
            reason: None,
            message: None,
        },
    ];
    details.taints = vec![
        NodeTaintInfo {
            key: "nvidia.com/gpu".to_string(),
            value: Some("present".to_string()),
            effect: "NoSchedule".to_string(),
        },
        NodeTaintInfo {
            key: "dedicated".to_string(),
            value: None,
            effect: "NoExecute".to_string(),
        },
    ];
    state.set_details(details);
    let lines = common::render_lines(160, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let buf = render_buffer(160, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let row = row_of(&lines, "Conditions:");
    let line = &lines[row];
    assert!(
        line.contains("Ready:False MemoryPressure:True DiskPressure:False"),
        "{line}"
    );
    assert!(
        line.contains("Taints: nvidia.com/gpu=present:NoSchedule dedicated:NoExecute"),
        "{line}"
    );
    let bad = col(&line, "Ready:False");
    let good = col(&line, "DiskPressure:False");
    assert_eq!(buf[(bad, row as u16)].fg, Theme::RED);
    assert_eq!(buf[(good, row as u16)].fg, Theme::GREEN);

    let mut none = node_details("node-1");
    none.conditions.clear();
    state.set_details(none);
    let text = render_node(160, 40, &state);
    assert!(text.contains("Conditions: None"), "{text}");
}

#[test]
fn node_inspector_pods_table_lists_pods_and_marks_the_selected_one() {
    let _theme = common::theme::lock();
    let mut details = node_details("node-1");
    details.pods = vec![
        {
            let mut p = pod("ai-prod", "vllm-serve-7b", "Running");
            p.cpu_requests_millicores = 2000;
            p.mem_requests_mib = 12000;
            p.gpu_requests = 1;
            p.gpu_mem_requests_mib = 7168;
            p.restarts = 3;
            p
        },
        {
            let mut p = pod("batch", "trainer", "Pending");
            p.cpu_requests_millicores = 0;
            p.mem_requests_mib = 0;
            p.gpu_requests = 2;
            p.pod_ip = String::new();
            p
        },
        {
            let mut p = pod("batch", "small-vram", "Failed");
            p.gpu_mem_requests_mib = 512;
            p
        },
        pod(
            "kube-system",
            "a-very-long-pod-name-that-will-be-truncated",
            "Succeeded",
        ),
    ];
    let mut state = node_state(details);
    state.select_next();

    let lines = common::render_lines(160, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let text = lines.join("\n");
    // Emoji take two cells, so assert on the text either side of them.
    assert!(text.contains("Scheduled Pods (4 Total |"), "{text}");
    assert!(text.contains("3 GPU Workloads)"), "{text}");
    let header = &lines[row_of(&lines, "NAMESPACE")];
    for col in [
        "NAME", "IP", "STATUS", "READY", "REST", "CPU REQ", "MEM REQ", "GPU REQ", "AGE",
    ] {
        assert!(header.contains(col), "missing {col} in {header}");
    }

    // Rows sit inside the table's block, so each one opens with its border.
    let vllm = &lines[row_of(&lines, "vllm-serve-7b")];
    assert!(
        vllm.starts_with("│  ai-prod"),
        "unselected rows have a blank marker: {vllm}"
    );
    assert!(vllm.contains("2.0c"), "{vllm}");
    assert!(vllm.contains("11.7 GiB"), "{vllm}");
    assert!(vllm.contains("7.0 GiB"), "{vllm}");
    assert!(vllm.contains("10.244.1.5"), "{vllm}");

    let trainer = &lines[row_of(&lines, "trainer")];
    assert!(
        trainer.starts_with("│▶ batch"),
        "selected row carries the marker: {trainer}"
    );
    assert!(
        trainer.contains(" -  "),
        "missing ip/cpu/mem show as dashes: {trainer}"
    );
    assert!(trainer.contains("2 GPU"), "{trainer}");
    assert!(trainer.contains("Pending"), "{trainer}");

    let small = &lines[row_of(&lines, "small-vram")];
    assert!(small.contains("512 MiB"), "{small}");
    assert!(small.contains("100m"), "{small}");
    assert!(small.contains("128 MiB"), "{small}");

    let long = &lines[row_of(&lines, "a-very-long-pod-name")];
    assert!(
        long.contains("a-very-long-pod-name-that-will-be-truncated"),
        "{long}"
    );

    let buf = render_buffer(160, 40, |f| render_node_inspector_view(f, f.area(), &state));
    let sel_row = row_of(&lines, "trainer") as u16;
    assert_eq!(
        buf[(4, sel_row)].bg,
        Theme::SEL_BG,
        "selected row is highlighted"
    );
    let other_row = row_of(&lines, "vllm-serve-7b") as u16;
    assert_eq!(buf[(4, other_row)].bg, Color::Reset);
    let status_x = col(&vllm, "Running");
    assert_eq!(buf[(status_x, other_row)].fg, Theme::GREEN);
    let pending_x = col(&trainer, "Pending");
    assert_eq!(buf[(pending_x, sel_row)].fg, Theme::YELLOW);
    let failed_row = row_of(&lines, "small-vram") as u16;
    let failed_x = col(&small, "Failed");
    assert_eq!(buf[(failed_x, failed_row)].fg, Theme::RED);
    let succeeded_row = row_of(&lines, "a-very-long-pod-name") as u16;
    let succeeded_x = col(&long, "Succeeded");
    assert_eq!(buf[(succeeded_x, succeeded_row)].fg, Theme::CYAN);
}

#[test]
fn node_inspector_pods_table_says_so_when_the_node_is_empty() {
    let mut details = node_details("node-1");
    details.pods.clear();
    let state = node_state(details);
    let text = render_node(120, 40, &state);
    assert!(text.contains("Scheduled Pods (0 Total)"), "{text}");
    assert!(
        text.contains("No pods currently scheduled on this node."),
        "{text}"
    );
    assert!(!text.contains("NAMESPACE"), "{text}");
}

#[test]
fn node_inspector_pods_table_scrolls_to_keep_the_selection_visible() {
    let mut details = node_details("node-1");
    details.pods = (0..30)
        .map(|i| pod("default", &format!("pod-{i:02}"), "Running"))
        .collect();
    let mut state = node_state(details);

    // Wide/tall. The footer hints wrap onto a second row, so the pod table
    // shows 20 rows. Selecting the last pod scrolls down.
    state.select_last();
    let text = render_node(120, 40, &state);
    assert!(text.contains("▶ default"), "{text}");
    assert!(text.contains("pod-29"), "{text}");
    assert!(!text.contains("pod-00"), "{text}");
    assert_eq!(state.last_scroll_offset.get(), 10);
    assert!(state.last_pods_table_rect.get().height > 0);

    // A stale scroll offset below the selection snaps back up to it.
    state.select_first();
    state.scroll_offset = 5;
    let text = render_node(120, 40, &state);
    assert!(text.contains("pod-00"), "{text}");
    assert_eq!(state.last_scroll_offset.get(), 0);

    // Narrow terminal: only a handful of rows fit, the selection still shows.
    state.scroll_offset = 0;
    state.page_down(12);
    let narrow = render_node(60, 20, &state);
    assert!(narrow.contains("pod-12"), "{narrow}");
    assert!(!narrow.contains("pod-00"), "{narrow}");
    assert!(narrow.contains("Scheduled Pods (30 Total)"), "{narrow}");
    assert!(state.last_scroll_offset.get() > 0);
}

#[test]
fn node_inspector_pods_table_skips_rows_when_there_is_no_room_for_them() {
    let state = node_state(node_details("node-1"));
    // At three rows the layout squeezes the table down to its borders, so
    // the renderer bails before recording where the rows would have gone.
    let sentinel = ratatui::layout::Rect::new(7, 7, 7, 7);
    state.last_pods_table_rect.set(sentinel);
    let text = render_node(80, 3, &state);
    assert!(!text.contains("NAMESPACE"), "{text}");
    assert!(!text.contains("coredns"), "{text}");
    assert_eq!(
        state.last_pods_table_rect.get(),
        sentinel,
        "no table rect is recorded"
    );
}

// ─────────────────────────────── settings ───────────────────────────────

fn settings_state() -> SettingsViewState {
    SettingsViewState {
        settings: AiSettings::default(),
        selected_provider_idx: 0,
        selected_field: SettingField::ProviderToggle,
        is_editing: false,
        edit_buffer: String::new(),
        toast: None,
        picker: None,
        agents_focused: false,
        selected_agent_idx: 0,
        agent_paths: Vec::new(),
    }
}

fn render_settings(width: u16, height: u16, state: &SettingsViewState) -> String {
    common::render_text(width, height, |f| render_settings_view(f, f.area(), state))
}

/// What a list row says at its right edge: the line with the borders and
/// the padding before them trimmed off.
fn row_end(line: &str) -> &str {
    line.trim_end_matches(['│', ' '])
}

/// The cursor on agent row `idx`: srelens, Claude Code, Codex, Cursor.
fn focus_agent(state: &mut SettingsViewState, idx: usize) {
    state.agents_focused = true;
    state.selected_agent_idx = idx;
    state.selected_field = SettingField::Agent;
}

/// The fields Tab visits from the focused one until it comes round again.
fn tab_round(state: &mut SettingsViewState) -> Vec<SettingField> {
    let start = state.selected_field;
    let mut seen = vec![start];
    for _ in 0..8 {
        state.select_next_field();
        if state.selected_field == start {
            break;
        }
        seen.push(state.selected_field);
    }
    seen
}

#[test]
fn settings_view_new_selects_the_configured_default_provider() {
    let _settings = common::env::isolate_settings();
    // The cursor starts on the default provider loaded from isolated settings.
    let state = SettingsViewState::new(&common::no_agents());
    assert_eq!(state.current_provider(), state.settings.default_provider);
    assert_eq!(state.selected_field, SettingField::ProviderToggle);
    assert!(!state.is_editing);
    assert!(state.edit_buffer.is_empty());
    assert!(state.toast.is_none());
    assert!(!state.agents_focused, "the cursor starts on a provider");
}

#[test]
fn settings_view_rows_run_through_the_providers_then_the_agents_and_freeze_while_editing() {
    use srelens_agent::adapter::AgentKind;
    let mut state = settings_state();
    assert_eq!(state.current_provider(), AiProvider::Anthropic);
    state.select_next_row();
    assert_eq!(state.current_provider(), AiProvider::OpenAi);
    state.select_prev_row();
    assert_eq!(state.current_provider(), AiProvider::Anthropic);
    assert!(!state.agents_focused);

    // Up from the first provider wraps to the last agent, at the bottom.
    state.select_prev_row();
    assert!(state.agents_focused);
    assert_eq!(state.focused_agent(), AgentKind::Copilot);
    assert_eq!(state.selected_field, SettingField::Agent);
    // Down from the last agent wraps to the first provider.
    state.select_next_row();
    assert!(!state.agents_focused);
    assert_eq!(state.current_provider(), AiProvider::Anthropic);
    assert_eq!(state.selected_field, SettingField::ProviderToggle);

    // Down past the last provider walks the agents in order.
    state.selected_provider_idx = 3;
    let mut agents = Vec::new();
    for _ in 0..4 {
        state.select_next_row();
        assert!(state.agents_focused);
        agents.push(state.focused_agent());
    }
    assert_eq!(
        agents,
        [
            AgentKind::Srelens,
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::Cursor
        ]
    );
    // Up from the first agent is the last provider.
    for _ in 0..3 {
        state.select_prev_row();
    }
    assert_eq!(state.focused_agent(), AgentKind::Srelens);
    state.select_prev_row();
    assert!(!state.agents_focused);
    assert_eq!(state.current_provider(), AiProvider::OpenAiCompatible);

    state.is_editing = true;
    state.select_next_row();
    state.select_prev_row();
    assert_eq!(state.current_provider(), AiProvider::OpenAiCompatible);
    assert!(!state.agents_focused);

    // An out-of-range index is folded back into the provider list.
    state.selected_provider_idx = 6;
    assert_eq!(state.current_provider(), AiProvider::Gemini);
}

#[test]
fn each_agent_row_steps_through_its_own_fields() {
    use srelens_agent::adapter::AgentKind;
    use SettingField::{Agent, ApiKey, BaseUrl, Model, ProviderToggle, Timeout};
    let mut state = settings_state();
    focus_agent(&mut state, 0);
    assert_eq!(state.focused_agent(), AgentKind::Srelens);
    assert_eq!(tab_round(&mut state), [Agent, Model]);
    focus_agent(&mut state, 1);
    assert_eq!(tab_round(&mut state), [Agent, Model, Timeout]);
    focus_agent(&mut state, 2);
    assert_eq!(tab_round(&mut state), [Agent, Model, Timeout]);
    focus_agent(&mut state, 3);
    assert_eq!(tab_round(&mut state), [Agent, Model, ApiKey, Timeout]);
    focus_agent(&mut state, 4);
    assert_eq!(state.focused_agent(), AgentKind::Copilot);
    assert_eq!(tab_round(&mut state), [Agent, Model, Timeout]);
    state.select_prev_field();
    assert_eq!(state.selected_field, Timeout, "back from Agent wraps round");

    // A field the next row also has stays put, from an agent to a provider
    // and back.
    state.select_next_row();
    assert!(!state.agents_focused);
    assert_eq!(state.selected_field, Timeout);
    state.select_prev_row();
    assert_eq!(state.focused_agent(), AgentKind::Copilot);
    assert_eq!(state.selected_field, Timeout);
    state.select_prev_row();
    assert_eq!(state.focused_agent(), AgentKind::Cursor);
    assert_eq!(state.selected_field, Timeout);

    // One it lacks becomes the row itself: Codex has no key of its own.
    state.select_prev_field();
    assert_eq!(state.selected_field, ApiKey);
    state.select_prev_row();
    assert_eq!(state.focused_agent(), AgentKind::Codex);
    assert_eq!(state.selected_field, Agent);

    state.select_next_field();
    state.select_prev_row();
    state.select_prev_row();
    assert_eq!(state.focused_agent(), AgentKind::Srelens);
    assert_eq!(state.selected_field, Model);

    state.select_prev_field();
    state.select_prev_row();
    assert_eq!(state.current_provider(), AiProvider::OpenAiCompatible);
    assert_eq!(state.selected_field, ProviderToggle);
    state.selected_field = BaseUrl;
    state.select_next_row();
    assert_eq!(state.focused_agent(), AgentKind::Srelens);
    assert_eq!(state.selected_field, Agent);
}

#[test]
fn an_agent_row_edits_its_own_agent_not_the_active_one() {
    use srectl::views::settings_view::PickerTarget;
    use srelens_agent::adapter::AgentKind;
    let mut state = settings_state();
    assert_eq!(state.settings.agent, AgentKind::Srelens);

    focus_agent(&mut state, 2);
    assert_eq!(
        state.agent_picker_target(),
        PickerTarget::Agent(AgentKind::Codex)
    );
    state.selected_field = SettingField::Timeout;
    state.start_editing();
    assert_eq!(
        state.edit_buffer,
        state
            .settings
            .get_agent_timeout_seconds(AgentKind::Codex)
            .to_string()
    );
    state.edit_buffer = "300".to_string();
    state.finish_editing();
    assert_eq!(
        state.settings.get_agent_timeout_seconds(AgentKind::Codex),
        300
    );
    assert_eq!(state.settings.agent, AgentKind::Srelens, "still srelens");

    focus_agent(&mut state, 3);
    state.selected_field = SettingField::ApiKey;
    state.start_editing();
    state.edit_buffer = "cur-key".to_string();
    state.finish_editing();
    assert_eq!(
        state.settings.api_keys.get("cursor").map(String::as_str),
        Some("cur-key")
    );

    // srelens's own row picks from the default provider's models.
    focus_agent(&mut state, 0);
    assert_eq!(
        state.agent_picker_target(),
        PickerTarget::Provider(state.settings.default_provider)
    );
}

#[test]
fn using_an_agent_row_makes_that_agent_the_assistants() {
    use srelens_agent::adapter::AgentKind;
    let mut state = settings_state();
    focus_agent(&mut state, 1);
    state.selected_field = SettingField::Model;
    assert_eq!(state.use_focused_agent(), AgentKind::Claude);
    assert_eq!(state.settings.agent, AgentKind::Claude);
    assert_eq!(
        state.selected_field,
        SettingField::Model,
        "the cursor stays"
    );
    assert_eq!(
        state.settings.default_provider,
        AiSettings::default().default_provider
    );
}

#[test]
fn settings_view_field_cycle_skips_base_url_unless_the_provider_is_custom() {
    let mut state = settings_state();
    let mut seen = vec![state.selected_field];
    for _ in 0..4 {
        state.select_next_field();
        seen.push(state.selected_field);
    }
    assert_eq!(
        seen,
        vec![
            SettingField::ProviderToggle,
            SettingField::ApiKey,
            SettingField::Model,
            SettingField::Timeout,
            SettingField::ProviderToggle,
        ]
    );

    let mut back = vec![state.selected_field];
    for _ in 0..4 {
        state.select_prev_field();
        back.push(state.selected_field);
    }
    assert_eq!(
        back,
        vec![
            SettingField::ProviderToggle,
            SettingField::Timeout,
            SettingField::Model,
            SettingField::ApiKey,
            SettingField::ProviderToggle,
        ]
    );

    // The OpenAI-compatible provider adds Base URL between Model and Timeout.
    state.selected_provider_idx = 3;
    assert_eq!(state.current_provider(), AiProvider::OpenAiCompatible);
    let mut custom = vec![state.selected_field];
    for _ in 0..5 {
        state.select_next_field();
        custom.push(state.selected_field);
    }
    assert_eq!(
        custom,
        vec![
            SettingField::ProviderToggle,
            SettingField::ApiKey,
            SettingField::Model,
            SettingField::BaseUrl,
            SettingField::Timeout,
            SettingField::ProviderToggle,
        ]
    );
    state.select_prev_field();
    assert_eq!(state.selected_field, SettingField::Timeout);
    state.select_prev_field();
    assert_eq!(state.selected_field, SettingField::BaseUrl);
    state.select_prev_field();
    assert_eq!(state.selected_field, SettingField::Model);

    // Field navigation is frozen while an edit is open.
    state.is_editing = true;
    state.select_next_field();
    state.select_prev_field();
    assert_eq!(state.selected_field, SettingField::Model);
}

#[test]
fn settings_view_enter_on_the_provider_row_activates_it_instead_of_editing() {
    let mut state = settings_state();
    state.selected_provider_idx = 2;
    state.start_editing();
    assert!(!state.is_editing);
    assert_eq!(state.settings.default_provider, AiProvider::Gemini);
    assert!(state.edit_buffer.is_empty());

    state.selected_provider_idx = 3;
    state.set_active_provider();
    assert_eq!(
        state.settings.default_provider,
        AiProvider::OpenAiCompatible
    );
}

#[test]
fn settings_view_start_editing_prefills_the_buffer_from_the_current_value() {
    let mut state = settings_state();
    state
        .settings
        .api_keys
        .insert("anthropic".to_string(), "sk-ant-secret".to_string());

    state.selected_field = SettingField::ApiKey;
    state.start_editing();
    assert!(state.is_editing);
    assert_eq!(state.edit_buffer, "sk-ant-secret");
    state.cancel_editing();
    assert!(!state.is_editing);
    assert!(state.edit_buffer.is_empty());

    state.selected_field = SettingField::Model;
    state.start_editing();
    assert_eq!(state.edit_buffer, "claude-3-7-sonnet-20250219");
    state.cancel_editing();

    state.selected_field = SettingField::Timeout;
    state.start_editing();
    assert_eq!(state.edit_buffer, "120");
    state.cancel_editing();

    state.selected_provider_idx = 3;
    state.selected_field = SettingField::BaseUrl;
    state.start_editing();
    assert_eq!(state.edit_buffer, "http://localhost:11434/v1");
    state.cancel_editing();

    // A provider with no stored key starts from an empty buffer.
    state.selected_provider_idx = 1;
    state.selected_field = SettingField::ApiKey;
    state.start_editing();
    assert_eq!(state.edit_buffer, "");
}

#[test]
fn settings_view_finish_editing_stores_trimmed_values_and_removes_blanks() {
    let mut state = settings_state();
    state.selected_provider_idx = 1; // OpenAI

    state.selected_field = SettingField::ApiKey;
    state.start_editing();
    state.edit_buffer = "  sk-openai-1234  ".to_string();
    state.finish_editing();
    assert!(!state.is_editing);
    assert!(state.edit_buffer.is_empty());
    assert_eq!(
        state.settings.api_keys.get("openai").map(String::as_str),
        Some("sk-openai-1234")
    );

    state.start_editing();
    state.edit_buffer = "   ".to_string();
    state.finish_editing();
    assert!(!state.settings.api_keys.contains_key("openai"));

    state.selected_field = SettingField::Model;
    state.start_editing();
    state.edit_buffer = "gpt-4.1-mini".to_string();
    state.finish_editing();
    assert_eq!(state.settings.get_model(AiProvider::OpenAi), "gpt-4.1-mini");
    state.start_editing();
    state.edit_buffer.clear();
    state.finish_editing();
    assert!(!state.settings.models.contains_key("openai"));
    assert_eq!(
        state.settings.get_model(AiProvider::OpenAi),
        "gpt-6-luna",
        "falls back to the default"
    );

    state.selected_provider_idx = 3; // OpenAI-compatible
    state.selected_field = SettingField::BaseUrl;
    state.start_editing();
    state.edit_buffer = "http://ollama.internal:11434/v1".to_string();
    state.finish_editing();
    assert_eq!(
        state.settings.get_base_url(AiProvider::OpenAiCompatible),
        "http://ollama.internal:11434/v1"
    );
    state.start_editing();
    state.edit_buffer.clear();
    state.finish_editing();
    assert!(!state.settings.base_urls.contains_key("openai-compatible"));
    assert_eq!(
        state.settings.get_base_url(AiProvider::OpenAiCompatible),
        "http://localhost:11434/v1"
    );
}

#[test]
fn settings_view_timeout_edits_are_parsed_and_clamped() {
    let mut state = settings_state();
    state.selected_field = SettingField::Timeout;

    state.start_editing();
    state.edit_buffer = "300".to_string();
    state.finish_editing();
    assert_eq!(
        state.settings.get_timeout_seconds(AiProvider::Anthropic),
        300
    );

    state.start_editing();
    state.edit_buffer = "1".to_string();
    state.finish_editing();
    assert_eq!(state.settings.get_timeout_seconds(AiProvider::Anthropic), 5);

    state.start_editing();
    state.edit_buffer = "99999".to_string();
    state.finish_editing();
    assert_eq!(
        state.settings.get_timeout_seconds(AiProvider::Anthropic),
        3600
    );

    state.start_editing();
    state.edit_buffer = "soon".to_string();
    state.finish_editing();
    assert_eq!(
        state.settings.get_timeout_seconds(AiProvider::Anthropic),
        3600,
        "garbage is ignored"
    );
    assert!(!state.is_editing);

    // Finishing on the provider row changes nothing.
    state.selected_field = SettingField::ProviderToggle;
    state.is_editing = true;
    state.edit_buffer = "ignored".to_string();
    let before = state.settings.clone();
    state.finish_editing();
    assert_eq!(state.settings, before);
    assert!(!state.is_editing);
}

#[test]
fn settings_view_lists_each_provider_on_one_row_and_expands_only_the_one_under_the_cursor() {
    let mut env = common::env::lock();
    for var in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "OPENAI_COMPATIBLE_API_KEY",
    ] {
        env.remove(var);
    }
    let mut state = settings_state();
    state.settings.default_provider = AiProvider::Gemini;
    state.selected_provider_idx = 1;
    let lines = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &state));
    let text = lines.join("\n");
    let row = |name: &str| lines[row_of(&lines, name)].as_str();

    assert!(text.contains("SRElens AI & Assistant Settings"), "{text}");
    assert!(
        !text.contains("Active AI Provider"),
        "the badge says it: {text}"
    );
    assert!(
        text.contains("srelens's own agent talks directly to a provider with your API key."),
        "{text}"
    );
    assert!(
        row("Anthropic (Claude)").contains("○ Anthropic (Claude)"),
        "{text}"
    );
    assert!(
        row("Google Gemini").contains("● Google Gemini  [DEFAULT]"),
        "{text}"
    );
    assert_eq!(text.matches("[DEFAULT]").count(), 1, "{text}");
    assert!(!text.contains("1. Anthropic"), "no numbers: {text}");

    // Each row ends in whether it has a key, at the right edge.
    assert!(
        row_end(row("Anthropic (Claude)")).ends_with("  no key"),
        "{text}"
    );
    assert!(
        row_end(row("Google Gemini")).ends_with("  no key"),
        "{text}"
    );
    assert!(
        row_end(row("OpenAI-Compatible / Ollama (Local)")).ends_with("  key optional · llama3.2"),
        "{text}"
    );
    let ends: Vec<usize> = ["Anthropic (Claude)", "OpenAI", "Google Gemini"]
        .iter()
        .map(|n| row_end(row(n)).chars().count())
        .collect();
    assert!(
        ends.windows(2).all(|w| w[0] == w[1]),
        "right-aligned: {text}"
    );

    // Only the row under the cursor shows its fields, right below it.
    assert_eq!(text.matches("API Key:").count(), 1, "{text}");
    let openai = row_of(&lines, "OpenAI");
    assert!(lines[openai + 1].contains("API Key: no key set"), "{text}");
    assert!(lines[openai + 2].contains("Model:   gpt-6-luna"), "{text}");
    assert!(lines[openai + 3].contains("Timeout: 120s"), "{text}");
    assert!(lines[openai + 4].contains("● Google Gemini"), "{text}");

    // The providers come first, then the agent CLIs.
    assert!(row_of(&lines, "Providers") < row_of(&lines, "Anthropic (Claude)"));
    assert!(row_of(&lines, "OpenAI-Compatible") < row_of(&lines, "Agent CLIs"));
    assert!(row_of(&lines, "Agent CLIs") < row_of(&lines, "srelens (built-in)"));

    assert!(
        text.contains(
            "[↑/↓/j/k] Row  [Tab/←/→] Field  [Space] Use  [e/Enter] Edit  [s] Save  [Esc/q] Back"
        ),
        "{text}"
    );
    assert!(
        !text.contains("Enter new value"),
        "no modal unless editing: {text}"
    );
}

/// Put a fake `codex` in a scratch directory; look for agents there and
/// nowhere else ([`common::agents_only_in`]), so no other agent can be found.
/// Keep the returned directory alive.
fn install_only_a_fake_codex() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("scratch bin dir");
    let (name, body) = if cfg!(windows) {
        ("codex.cmd", "@echo off\r\n")
    } else {
        ("codex", "#!/bin/sh\n")
    };
    let codex = dir.path().join(name);
    std::fs::write(&codex, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (dir, codex)
}

#[test]
fn the_agent_cli_list_has_a_row_per_agent_saying_whether_it_is_installed() {
    let _settings = common::env::isolate_settings();
    let (bin, codex) = install_only_a_fake_codex();
    let mut state = SettingsViewState::new(&common::agents_only_in(bin.path()));
    // Wide enough for every install link, so nothing is cut off.
    let lines = common::render_lines(240, 40, |f| render_settings_view(f, f.area(), &state));
    let text = lines.join("\n");
    let row = |agent: &str| row_end(&lines[row_of(&lines, agent)]).to_lowercase();

    assert!(
        row("srelens (built-in)").contains("● srelens (built-in)"),
        "srelens is the active agent: {text}"
    );
    assert!(
        row("srelens (built-in)").ends_with("  anthropic (claude) · claude-3-7-sonnet-20250219"),
        "srelens answers through the default provider: {text}"
    );
    assert!(
        row("○ Claude Code")
            .ends_with("  not installed — https://docs.anthropic.com/en/docs/claude-code/setup"),
        "{text}"
    );
    assert!(row("○ Codex").ends_with("  installed · default"), "{text}");
    assert!(
        row("○ Cursor").ends_with("  not installed — https://docs.cursor.com/en/cli/overview"),
        "{text}"
    );
    assert!(
        row_of(&lines, "Claude Code") > row_of(&lines, "OpenAI-Compatible"),
        "the agents sit below the providers: {text}"
    );

    // The row under the cursor shows where its CLI was found.
    focus_agent(&mut state, 2);
    let text = render_settings(240, 40, &state).to_lowercase();
    // Windows may spell the extension in PATHEXT's case.
    assert!(
        text.contains(&format!("path:    {}", codex.display()).to_lowercase()),
        "{text}"
    );
}

#[test]
fn the_agent_row_under_the_cursor_shows_its_own_model_and_timeout() {
    use srelens_agent::adapter::AgentKind;
    let _env = common::env::lock();
    let mut state = settings_state();
    state.settings.default_provider = AiProvider::Gemini;
    focus_agent(&mut state, 0);
    let text = render_settings(160, 40, &state);
    assert!(
        text.contains("Model:   Google Gemini · gemini-2.5-flash"),
        "srelens answers through the default provider: {text}"
    );
    assert!(
        !text.contains("Timeout:"),
        "srelens runs under its provider's timeout: {text}"
    );

    // Codex's row, while srelens is still the active agent.
    focus_agent(&mut state, 2);
    let text = render_settings(160, 40, &state);
    assert!(text.contains("● srelens (built-in)"), "{text}");
    assert!(text.contains("○ Codex"), "{text}");
    assert!(text.contains("Model:   Default"), "{text}");
    let timeout = state.settings.get_agent_timeout_seconds(AgentKind::Codex);
    assert!(text.contains(&format!("Timeout: {timeout}s")), "{text}");
    assert!(
        text.contains(&format!(
            "Install: {}",
            srectl::ai_config::agent_install_url(AgentKind::Codex)
        )),
        "a missing CLI's row says in full where to get it: {text}"
    );

    state
        .settings
        .set_agent_model(AgentKind::Codex, Some("gpt-5.6-sol".to_string()));
    let text = render_settings(160, 40, &state);
    assert!(text.contains("Model:   gpt-5.6-sol"), "{text}");
}

#[test]
fn a_short_terminal_scrolls_to_keep_the_cursor_row_and_its_fields_in_view() {
    let _env = common::env::lock();
    let mut state = settings_state();
    let tall = render_settings(100, 40, &state);
    assert!(tall.contains("● Anthropic (Claude)"), "{tall}");
    assert!(tall.contains("○ Cursor"), "{tall}");

    // 10 rows between the frame and the hints.
    let short = render_settings(100, 14, &state);
    assert!(short.contains("● Anthropic (Claude)"), "{short}");
    assert!(short.contains("API Key:"), "{short}");
    assert!(!short.contains("○ Cursor"), "{short}");

    focus_agent(&mut state, 3);
    let short = render_settings(100, 14, &state);
    assert!(short.contains("○ Cursor"), "{short}");
    assert!(short.contains("Timeout:"), "its fields show too: {short}");
    assert!(
        !short.contains("● Anthropic (Claude)"),
        "scrolled past: {short}"
    );
    assert!(!short.contains("Providers"), "{short}");
}

#[test]
fn a_narrow_terminal_keeps_each_row_on_one_line_and_cuts_its_status_short() {
    let _env = common::env::lock();
    let state = settings_state();
    let lines = common::render_lines(60, 40, |f| render_settings_view(f, f.area(), &state));
    let text = lines.join("\n");
    let claude = row_of(&lines, "○ Claude Code");
    assert!(
        lines[claude].contains("not installed — https://docs"),
        "{text}"
    );
    assert!(row_end(&lines[claude]).ends_with('…'), "{text}");
    assert_eq!(row_of(&lines, "○ Codex"), claude + 1, "one line: {text}");
}

#[test]
fn settings_view_masks_stored_api_keys_and_flags_missing_ones() {
    let mut env = common::env::lock();
    env.remove("OPENAI_API_KEY");
    env.remove("OPENAI_COMPATIBLE_API_KEY");
    let mut state = settings_state();
    state.settings.api_keys.insert(
        "anthropic".to_string(),
        "sk-ant-api03-verylongkey-wxyz".to_string(),
    );
    state
        .settings
        .api_keys
        .insert("gemini".to_string(), "short".to_string());
    state
        .settings
        .api_keys
        .insert("openai".to_string(), "   ".to_string());
    let lines = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &state));
    let text = lines.join("\n");
    let row = |name: &str| row_end(&lines[row_of(&lines, name)]).to_string();

    assert!(
        row("Anthropic (Claude)").ends_with("  key set · claude-3-7-sonnet-20250219"),
        "{text}"
    );
    assert!(
        row("Google Gemini").ends_with("  key set · gemini-2.5-flash"),
        "{text}"
    );
    // A blank stored key counts as unset, regardless of the developer's shell.
    assert!(row("OpenAI").ends_with("  no key"), "{text}");

    // The row under the cursor shows the key itself, masked.
    assert!(
        text.contains("API Key: sk-a••••••••wxyz [stored in config]"),
        "{text}"
    );
    assert!(
        !text.contains("verylongkey"),
        "the middle of the key never reaches the screen"
    );
    state.selected_provider_idx = 2;
    let text = render_settings(120, 40, &state);
    assert!(
        text.contains("API Key: •••••••• [stored in config]"),
        "{text}"
    );
    assert!(!text.contains("short"), "{text}");
    state.selected_provider_idx = 1;
    let text = render_settings(120, 40, &state);
    assert!(
        text.contains("API Key: no key set (press 'e' to set or export OPENAI_API_KEY)"),
        "{text}"
    );
    state.selected_provider_idx = 3;
    let text = render_settings(120, 40, &state);
    assert!(text.contains("API Key: optional (local Ollama)"), "{text}");
}

#[test]
fn settings_view_reports_an_api_key_that_comes_from_the_environment() {
    // Dropping the guard puts back any key the developer's shell exports.
    let mut env = common::env::lock();
    env.set("GEMINI_API_KEY", "from-env");
    let mut state = settings_state();
    state.selected_provider_idx = 2;
    let lines = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &state));
    drop(env);
    let text = lines.join("\n");
    assert!(
        row_end(&lines[row_of(&lines, "Google Gemini")])
            .ends_with("  env GEMINI_API_KEY · gemini-2.5-flash"),
        "{text}"
    );
    assert!(
        text.contains("API Key: [env: GEMINI_API_KEY set]"),
        "{text}"
    );
    assert!(
        !text.contains("from-env"),
        "the value itself is never shown: {text}"
    );
}

#[test]
fn settings_view_highlights_the_focused_field_on_the_selected_row() {
    let _env = common::env::lock();
    let _theme = common::theme::lock();
    let mut state = settings_state();
    state.selected_provider_idx = 1;
    state.selected_field = SettingField::Model;
    let lines = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &state));
    let buf = render_buffer(120, 40, |f| render_settings_view(f, f.area(), &state));

    let openai_row = row_of(&lines, "OpenAI");
    let model_row = openai_row + 2;
    assert!(
        lines[model_row].contains("Model:   gpt-6-luna"),
        "{}",
        lines[model_row]
    );
    let model_x = col(&lines[model_row], "Model:");
    assert_eq!(
        buf[(model_x, model_row as u16)].fg,
        Theme::YELLOW,
        "focused label is yellow"
    );
    let value_x = col(&lines[model_row], "gpt-6-luna");
    assert_eq!(
        buf[(value_x, model_row as u16)].fg,
        Theme::YELLOW,
        "focused value is yellow"
    );
    let timeout_row = openai_row + 3;
    let timeout_x = col(&lines[timeout_row], "Timeout:");
    assert_eq!(
        buf[(timeout_x, timeout_row as u16)].fg,
        Theme::DIM,
        "unfocused label stays dim"
    );

    // The list with the cursor has a cyan frame, the other the plain one.
    let providers_top = row_of(&lines, "Providers") as u16;
    let agents_top = row_of(&lines, "Agent CLIs") as u16;
    assert_eq!(buf[(1, providers_top)].fg, Theme::CYAN);
    assert_eq!(buf[(1, agents_top)].fg, Theme::BORDER);
    let mut on_agents = settings_state();
    focus_agent(&mut on_agents, 1);
    let l = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &on_agents));
    let b = render_buffer(120, 40, |f| render_settings_view(f, f.area(), &on_agents));
    assert_eq!(b[(1, row_of(&l, "Providers") as u16)].fg, Theme::BORDER);
    assert_eq!(b[(1, row_of(&l, "Agent CLIs") as u16)].fg, Theme::CYAN);

    // Timeout, API key and Base URL focus each light up their own label.
    let mut s = settings_state();
    s.selected_field = SettingField::Timeout;
    let b = render_buffer(120, 40, |f| render_settings_view(f, f.area(), &s));
    let l = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &s));
    let r = row_of(&l, "Anthropic (Claude)") + 3;
    let tx = col(&l[r], "Timeout:");
    assert_eq!(b[(tx, r as u16)].fg, Theme::YELLOW);

    s.selected_field = SettingField::ApiKey;
    let b = render_buffer(120, 40, |f| render_settings_view(f, f.area(), &s));
    let r = row_of(&l, "Anthropic (Claude)") + 1;
    let kx = col(&l[r], "API Key:");
    assert_eq!(b[(kx, r as u16)].fg, Theme::YELLOW);

    s.selected_provider_idx = 3;
    s.selected_field = SettingField::BaseUrl;
    let b = render_buffer(120, 40, |f| render_settings_view(f, f.area(), &s));
    let l = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &s));
    let r = row_of(&l, "OpenAI-Compatible / Ollama (Local)") + 3;
    assert!(
        l[r].contains("Base URL: http://localhost:11434/v1"),
        "{}",
        l[r]
    );
    let bx = col(&l[r], "Base URL:");
    assert_eq!(b[(bx, r as u16)].fg, Theme::YELLOW);
    let vx = col(&l[r], "http://localhost:11434/v1");
    assert_eq!(b[(vx, r as u16)].fg, Theme::YELLOW);
}

/// A model id that fills its line at 80 columns is cut short; the Timeout
/// field after it stays in sight, lit when it is the focused one.
#[test]
fn a_long_model_id_never_hides_the_timeout_field() {
    let _env = common::env::lock();
    let _theme = common::theme::lock();
    let mut state = settings_state();
    state
        .settings
        .models
        .insert("anthropic".to_string(), format!("acme/{}", "m".repeat(55)));
    state.selected_field = SettingField::Timeout;
    let lines = common::render_lines(80, 40, |f| render_settings_view(f, f.area(), &state));
    let buf = render_buffer(80, 40, |f| render_settings_view(f, f.area(), &state));

    let r = row_of(&lines, "Timeout: 120s");
    let tx = col(&lines[r], "Timeout:");
    assert_eq!(
        buf[(tx, r as u16)].fg,
        Theme::YELLOW,
        "{}",
        lines.join("\n")
    );
}

#[test]
fn settings_view_renders_base_url_for_openai_compatible_provider() {
    let _env = common::env::lock();
    let mut state = settings_state();
    state.selected_provider_idx = 3;
    let lines = common::render_lines(120, 40, |f| render_settings_view(f, f.area(), &state));
    let oai_compat_row = row_of(&lines, "OpenAI-Compatible / Ollama (Local)");
    let base_url_row = oai_compat_row + 3;
    assert!(
        lines[base_url_row].contains("Base URL: http://localhost:11434/v1"),
        "Base URL row must be rendered: {}",
        lines[base_url_row]
    );
}

#[test]
fn settings_view_edit_modal_names_the_field_and_shows_the_buffer() {
    let _env = common::env::lock();
    let mut state = settings_state();
    state.selected_provider_idx = 1;
    state.selected_field = SettingField::Model;
    state.start_editing();
    state.edit_buffer.push_str("-mini");
    let text = render_settings(160, 40, &state);
    assert!(text.contains("Edit Model ID for OpenAI"), "{text}");
    assert!(text.contains("Enter new value for Model ID:"), "{text}");
    assert!(text.contains("gpt-6-luna-mini█"), "{text}");
    assert!(
        text.contains("<Enter> Confirm  |  <Ctrl+v> Paste  |  <Ctrl+w> Rubout  |  <Esc> Cancel"),
        "{text}"
    );
    // The modal is drawn over the lists, which stay visible around it.
    assert!(text.contains("Anthropic (Claude)"), "{text}");

    state.cancel_editing();
    state.selected_field = SettingField::Timeout;
    state.start_editing();
    let text = render_settings(160, 40, &state);
    assert!(
        text.contains("Edit Turn Timeout (seconds, e.g. 120) for OpenAI"),
        "{text}"
    );
    assert!(text.contains("120█"), "{text}");

    state.cancel_editing();
    state.selected_field = SettingField::ApiKey;
    state.start_editing();
    let text = render_settings(160, 40, &state);
    assert!(text.contains("Edit API Key for OpenAI"), "{text}");
    assert!(text.contains("Enter new value for API Key:"), "{text}");

    state.cancel_editing();
    state.selected_provider_idx = 3;
    state.selected_field = SettingField::BaseUrl;
    state.start_editing();
    let text = render_settings(160, 40, &state);
    assert!(
        text.contains("Edit Base URL (e.g. http://localhost:11434/v1) for OpenAI-Compatible"),
        "{text}"
    );
    assert!(text.contains("http://localhost:11434/v1█"), "{text}");

    // A forced edit on the provider row still labels itself sensibly.
    state.cancel_editing();
    state.selected_field = SettingField::ProviderToggle;
    state.is_editing = true;
    let text = render_settings(160, 40, &state);
    assert!(
        text.contains("Edit Provider for OpenAI-Compatible"),
        "{text}"
    );
}

// ─────────────────────────────── overview ───────────────────────────────

fn overview_data() -> ClusterOverviewData {
    ClusterOverviewData {
        context_name: "prod-eu".to_string(),
        cluster_name: "eks-prod".to_string(),
        server_url: "https://k8s.example.com:6443".to_string(),
        k8s_version: "v1.30.2".to_string(),
        is_reachable: true,
        node_count: 3,
        ready_nodes: 3,
        total_pods: 42,
        running_pods: 40,
        pending_pods: 0,
        failed_pods: 0,
        total_cpu_millicores: 8000,
        used_cpu_millicores: 2500,
        total_mem_mib: 32768,
        used_mem_mib: 14000,
        total_gpus: 0,
        allocated_gpus: 0,
        total_gpu_mem_mib: 0,
        used_gpu_mem_mib: 0,
    }
}

fn render_overview(width: u16, height: u16, state: &OverviewViewState) -> String {
    common::render_text(width, height, |f| render_overview_view(f, f.area(), state))
}

#[test]
fn overview_summary_text_covers_every_optional_line() {
    let empty = ClusterOverviewData::default();
    let text = empty.to_summary_text();
    assert!(text.contains("Cluster:  ()"), "{text}");
    assert!(text.contains("Status: Unreachable"), "{text}");
    assert!(!text.contains("Server:"), "{text}");
    assert!(!text.contains("Kubernetes Version:"), "{text}");
    assert!(text.contains("Nodes: 0/0 Ready"), "{text}");
    assert!(
        text.contains("CPU Allocation: 0.0 / 0.0 Cores (0%)"),
        "{text}"
    );
    assert!(
        text.contains("Memory Allocation: 0.0 / 0.0 GiB (0%)"),
        "{text}"
    );
    assert!(!text.contains("GPU Allocation"), "{text}");
    assert!(
        text.contains("Workloads: 0 Total (0 Running, 0 Pending, 0 Failed/Crash)"),
        "{text}"
    );

    let mut full = overview_data();
    full.pending_pods = 1;
    full.failed_pods = 1;
    full.total_gpus = 4;
    full.allocated_gpus = 3;
    full.used_gpu_mem_mib = 20480;
    let text = full.to_summary_text();
    assert!(text.contains("Cluster: eks-prod (prod-eu)"), "{text}");
    assert!(text.contains("Status: Reachable / Healthy"), "{text}");
    assert!(
        text.contains("Server: https://k8s.example.com:6443"),
        "{text}"
    );
    assert!(text.contains("Kubernetes Version: v1.30.2"), "{text}");
    assert!(text.contains("Nodes: 3/3 Ready"), "{text}");
    assert!(
        text.contains("CPU Allocation: 2.5 / 8.0 Cores (31%)"),
        "{text}"
    );
    assert!(
        text.contains("Memory Allocation: 13.7 / 32.0 GiB (43%)"),
        "{text}"
    );
    assert!(
        text.contains("GPU Allocation: 3 / 4 GPUs (75%), VRAM Allocated: 20.0 GiB"),
        "{text}"
    );
    assert!(
        text.contains("Workloads: 42 Total (40 Running, 1 Pending, 1 Failed/Crash)"),
        "{text}"
    );

    // VRAM without any counted GPUs still earns a GPU line, at 0%.
    let mut vram_only = overview_data();
    vram_only.used_gpu_mem_mib = 1024;
    let text = vram_only.to_summary_text();
    assert!(
        text.contains("GPU Allocation: 0 / 0 GPUs (0%), VRAM Allocated: 1.0 GiB"),
        "{text}"
    );

    // GPUs without VRAM accounting omit the VRAM suffix.
    let mut gpus_only = overview_data();
    gpus_only.total_gpus = 2;
    let text = gpus_only.to_summary_text();
    assert!(text.contains("GPU Allocation: 0 / 2 GPUs (0%)\n"), "{text}");
}

#[test]
fn overview_state_constructors_and_set_data_replace_the_snapshot() {
    let state = OverviewViewState::new();
    assert!(state.data.context_name.is_empty());
    assert!(!state.data.is_reachable);

    let mut state = OverviewViewState::with_data(overview_data());
    assert_eq!(state.data.cluster_name, "eks-prod");

    let mut next = overview_data();
    next.cluster_name = "eks-staging".to_string();
    next.is_reachable = false;
    state.set_data(next);
    assert_eq!(state.data.cluster_name, "eks-staging");
    assert!(!state.data.is_reachable);
}

#[test]
fn overview_view_before_any_data_shows_placeholders_and_zeroed_gauges() {
    let state = OverviewViewState::new();
    let text = render_overview(120, 40, &state);
    assert!(
        text.contains(
            "Cluster Health & Resource Overview [<s> Summarise, <c> Copy, <r> Refresh, <Esc> Back]"
        ),
        "{text}"
    );
    assert!(text.contains("● UNREACHABLE"), "{text}");
    assert!(text.contains("K8s Version:   Connecting..."), "{text}");
    assert!(text.contains("Nodes:         Fetching..."), "{text}");
    assert!(text.contains("CPU Allocation: 0m / 0m (0%)"), "{text}");
    assert!(
        text.contains("Memory Allocation: 0MiB / 0MiB (0%)"),
        "{text}"
    );
    assert!(!text.contains("GPU"), "{text}");
    assert!(text.contains("Workload Health Distribution"), "{text}");
    assert!(text.contains("Total Pods:     0"), "{text}");
    assert!(text.contains("● Running:      0"), "{text}");
    assert!(text.contains("● Pending:      0"), "{text}");
    assert!(!text.contains("Unschedulable"), "{text}");
    assert!(text.contains("● Failed/Crash: 0"), "{text}");
    assert!(!text.contains("OOMKilled"), "{text}");
}

#[test]
fn overview_view_populated_cluster_shows_health_version_nodes_and_gauges() {
    let _theme = common::theme::lock();
    let state = OverviewViewState::with_data(overview_data());
    let lines = common::render_lines(120, 40, |f| render_overview_view(f, f.area(), &state));
    let text = lines.join("\n");
    assert!(text.contains("Context:     prod-eu"), "{text}");
    assert!(text.contains("● REACHABLE / HEALTHY"), "{text}");
    assert!(text.contains("Cluster:     eks-prod"), "{text}");
    assert!(text.contains("K8s Version:   v1.30.2"), "{text}");
    assert!(
        text.contains("Server:      https://k8s.example.com:6443"),
        "{text}"
    );
    assert!(text.contains("Nodes:         3/3 Ready"), "{text}");
    assert!(
        text.contains("CPU Allocation: 2.5 / 8.0 Cores (31%)"),
        "{text}"
    );
    assert!(
        text.contains("Memory Allocation: 13.7 / 32.0 GiB (42%)"),
        "{text}"
    );
    assert!(text.contains("Total Pods:     42"), "{text}");
    assert!(text.contains("● Running:      40"), "{text}");
    assert!(!text.contains("GPU Slices"), "{text}");

    let buf = render_buffer(120, 40, |f| render_overview_view(f, f.area(), &state));
    let cpu_row = row_of(&lines, "CPU Allocation") as u16 + 1;
    assert_eq!(
        buf[(2, cpu_row)].fg,
        Theme::CYAN,
        "a cool CPU gauge is cyan"
    );
    let mem_row = row_of(&lines, "Memory Allocation") as u16 + 1;
    assert_eq!(
        buf[(2, mem_row)].fg,
        Theme::ACCENT,
        "a cool memory gauge uses the accent"
    );
}

#[test]
fn overview_view_prefixes_a_bare_version_with_v_and_uses_small_units_for_small_totals() {
    let _theme = common::theme::lock();
    let mut data = overview_data();
    data.k8s_version = "1.29.0".to_string();
    data.total_cpu_millicores = 900;
    data.used_cpu_millicores = 800;
    data.total_mem_mib = 1000;
    data.used_mem_mib = 900;
    let state = OverviewViewState::with_data(data);
    let lines = common::render_lines(120, 40, |f| render_overview_view(f, f.area(), &state));
    let text = lines.join("\n");
    assert!(text.contains("K8s Version:   v1.29.0"), "{text}");
    assert!(text.contains("CPU Allocation: 800m / 900m (88%)"), "{text}");
    assert!(
        text.contains("Memory Allocation: 900MiB / 1000MiB (90%)"),
        "{text}"
    );

    let buf = render_buffer(120, 40, |f| render_overview_view(f, f.area(), &state));
    let cpu_row = row_of(&lines, "CPU Allocation") as u16 + 1;
    assert_eq!(buf[(2, cpu_row)].fg, Theme::RED, "over 85% turns red");
    let mem_row = row_of(&lines, "Memory Allocation") as u16 + 1;
    assert_eq!(buf[(2, mem_row)].fg, Theme::RED);

    // 70-85% is the yellow band.
    let mut warm = overview_data();
    warm.used_cpu_millicores = 6000; // 75%
    warm.used_mem_mib = 26000; // 79%
    let warm_state = OverviewViewState::with_data(warm);
    let lines = common::render_lines(120, 40, |f| render_overview_view(f, f.area(), &warm_state));
    let buf = render_buffer(120, 40, |f| render_overview_view(f, f.area(), &warm_state));
    let cpu_row = row_of(&lines, "CPU Allocation: 6.0 / 8.0 Cores (75%)") as u16 + 1;
    assert_eq!(buf[(2, cpu_row)].fg, Theme::YELLOW);
    let mem_row = row_of(&lines, "Memory Allocation: 25.4 / 32.0 GiB (79%)") as u16 + 1;
    assert_eq!(buf[(2, mem_row)].fg, Theme::YELLOW);
}

#[test]
fn overview_view_explains_pending_and_failed_pods_when_there_are_any() {
    let mut data = overview_data();
    data.pending_pods = 2;
    data.failed_pods = 1;
    data.ready_nodes = 2;
    data.is_reachable = false;
    let state = OverviewViewState::with_data(data);
    let text = render_overview(120, 40, &state);
    assert!(
        text.contains("● Pending:      2  (Unschedulable or waiting for resources/PVC)"),
        "{text}"
    );
    assert!(
        text.contains("● Failed/Crash: 1  (OOMKilled, CrashLoopBackOff, or Error)"),
        "{text}"
    );
    assert!(text.contains("Nodes:         2/3 Ready"), "{text}");
    assert!(text.contains("● UNREACHABLE"), "{text}");
}

#[test]
fn overview_view_adds_a_gpu_gauge_and_slice_line_when_the_cluster_has_gpus() {
    let mut data = overview_data();
    data.total_gpus = 4;
    data.allocated_gpus = 3;
    let state = OverviewViewState::with_data(data.clone());
    let text = render_overview(120, 40, &state);
    assert!(text.contains("GPU Allocation: 3 / 4 GPUs (75%)"), "{text}");
    assert!(!text.contains("VRAM"), "{text}");
    assert!(text.contains("GPU Slices:     3/4 Physical GPUs"), "{text}");

    // VRAM used but no total: allocated GiB only.
    data.used_gpu_mem_mib = 20480;
    let state = OverviewViewState::with_data(data.clone());
    let text = render_overview(120, 40, &state);
    assert!(
        text.contains("GPU Allocation: 3 / 4 GPUs (75%)  •  VRAM Allocated: 20.0 GiB"),
        "{text}"
    );
    assert!(
        text.contains("GPU Slices:     3/4 Physical GPUs  [VRAM: 20.0 GiB allocated]"),
        "{text}"
    );

    // VRAM used and total known: a ratio and a percentage.
    data.total_gpu_mem_mib = 65536;
    let state = OverviewViewState::with_data(data);
    let text = render_overview(120, 40, &state);
    assert!(
        text.contains("GPU Allocation: 3 / 4 GPUs (75%)  •  VRAM: 20.0 / 64.0 GiB (31%)"),
        "{text}"
    );
    assert!(
        text.contains("GPU Slices:     3/4 Physical GPUs  [VRAM: 20.0 / 64.0 GiB allocated]"),
        "{text}"
    );
}

#[test]
fn overview_view_vram_without_counted_gpus_lists_slices_but_draws_no_gauge() {
    let mut data = overview_data();
    data.used_gpu_mem_mib = 2048;
    let state = OverviewViewState::with_data(data);
    let text = render_overview(120, 40, &state);
    assert!(
        !text.contains("GPU Allocation"),
        "no gauge without physical GPUs: {text}"
    );
    assert!(
        text.contains("GPU Slices:     0/0 Physical GPUs  [VRAM: 2.0 GiB allocated]"),
        "{text}"
    );
}

#[test]
fn overview_view_narrow_terminal_keeps_the_key_facts_visible() {
    let state = OverviewViewState::with_data(overview_data());
    let text = render_overview(60, 20, &state);
    assert!(
        text.contains("Cluster Health & Resource Overview"),
        "{text}"
    );
    assert!(text.contains("prod-eu"), "{text}");
    assert!(
        text.contains("CPU Allocation: 2.5 / 8.0 Cores (31%)"),
        "{text}"
    );
    assert!(text.contains("Total Pods:     42"), "{text}");
}

// ───────────────────────────────── yaml ─────────────────────────────────

const POD_YAML: &str = "\
apiVersion: v1
kind: Pod
metadata:
  name: test-pod
  namespace: default
  labels:
    app: \"web\"
spec:
  containers:
    - name: nginx
      image: nginx:1.25
      ports:
        - containerPort: 80
      readinessProbe:
        enabled: true
# trailing comment
---
status:
  phase: Running";

fn yaml_state(yaml: &str) -> YamlViewState {
    YamlViewState::new(
        "test-pod".to_string(),
        "Pod".to_string(),
        Some("default".to_string()),
        yaml.to_string(),
    )
}

fn render_yaml(width: u16, height: u16, state: &YamlViewState) -> String {
    common::render_text(width, height, |f| render_yaml_view(f, f.area(), state))
}

#[test]
fn yaml_view_new_splits_lines_and_neutralises_tabs_escapes_and_control_characters() {
    let raw = "kind: Pod\nmessage: a\tb\n\u{1b}[31mred\u{1b}[0m: value\nbell:\u{07} x\r\nplain: ok";
    let state = yaml_state(raw);
    assert_eq!(state.resource_name, "test-pod");
    assert_eq!(state.resource_kind, "Pod");
    assert_eq!(state.namespace.as_deref(), Some("default"));
    assert_eq!(
        state.yaml_content, raw,
        "the raw content is kept for editing"
    );
    assert_eq!(state.scroll_offset, 0);
    assert!(state.search_matches.is_empty());
    assert!(state.selection.is_none());
    assert!(!state.is_diff);

    assert_eq!(state.lines.len(), 5);
    assert_eq!(state.lines[0], "kind: Pod");
    assert_eq!(
        state.lines[1], "message: a      b",
        "tab expands to the next 8-column stop"
    );
    assert_eq!(
        state.lines[2], "red: value",
        "ANSI colour sequences are dropped"
    );
    assert_eq!(state.lines[3], "bell: x", "BEL and CR are removed");
    assert_eq!(state.lines[4], "plain: ok");
    for line in &state.lines {
        assert!(!line.chars().any(char::is_control), "{line:?}");
    }

    // What reaches the screen is the sanitised text.
    let text = render_yaml(80, 12, &state);
    assert!(text.contains("2 │ message: a      b"), "{text}");
    assert!(text.contains("3 │ red: value"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
}

#[test]
fn yaml_view_update_content_resanitises_and_resets_navigation_state() {
    let mut state = yaml_state(POD_YAML);
    state.set_search_query("name");
    state.scroll_down(3);
    state.start_selection(1);
    state.update_selection(2);
    assert!(state.selection.is_some());
    assert!(!state.search_matches.is_empty());

    state.update_content("a: 1\nb:\tc\n\u{1b}[1mbold\u{1b}[0m: yes".to_string());
    assert_eq!(state.lines, vec!["a: 1", "b:      c", "bold: yes"]);
    assert_eq!(
        state.yaml_content,
        "a: 1\nb:\tc\n\u{1b}[1mbold\u{1b}[0m: yes"
    );
    assert_eq!(state.scroll_offset, 0);
    assert!(state.search_matches.is_empty());
    assert!(state.current_match_idx.is_none());
    assert!(state.selection.is_none());
    assert!(!state.is_selecting);
    // The query string itself survives, so the badge still reports zero matches.
    assert_eq!(state.search_query, "name");
    // Wide enough that the block title is not truncated to fit the border.
    let text = render_yaml(160, 10, &state);
    assert!(text.contains("[Search: \"name\" (0 matches)]"), "{text}");
}

#[test]
fn yaml_view_search_is_case_insensitive_jumps_to_the_first_match_and_cycles() {
    let mut state = yaml_state(POD_YAML);
    state.set_search_query("NGINX");
    assert_eq!(state.search_query, "NGINX");
    assert_eq!(state.search_matches, vec![9, 10]);
    assert_eq!(state.current_match_idx, Some(0));
    assert_eq!(state.scroll_offset, 9);

    state.next_match();
    assert_eq!(state.current_match_idx, Some(1));
    assert_eq!(state.scroll_offset, 10);
    state.next_match();
    assert_eq!(state.current_match_idx, Some(0), "wraps to the first match");
    assert_eq!(state.scroll_offset, 9);
    state.prev_match();
    assert_eq!(state.current_match_idx, Some(1), "wraps to the last match");
    assert_eq!(state.scroll_offset, 10);
    state.prev_match();
    assert_eq!(state.current_match_idx, Some(0));

    // With the index cleared, next goes to the first and prev to the last.
    state.current_match_idx = None;
    state.next_match();
    assert_eq!(state.current_match_idx, Some(0));
    state.current_match_idx = None;
    state.prev_match();
    assert_eq!(state.current_match_idx, Some(1));

    // No matches: nothing to cycle, index stays empty.
    state.set_search_query("zzz-not-here");
    assert!(state.search_matches.is_empty());
    assert!(state.current_match_idx.is_none());
    let before = state.scroll_offset;
    state.next_match();
    state.prev_match();
    assert_eq!(state.scroll_offset, before);

    // An empty query clears the match list.
    state.set_search_query("name");
    state.set_search_query("");
    assert!(state.search_matches.is_empty());
    assert!(state.current_match_idx.is_none());
    assert!(state.search_query.is_empty());

    // "name" also lives inside "namespace", so substring matching finds three.
    state.set_search_query("name");
    assert_eq!(state.search_matches, vec![3, 4, 9]);
    state.clear_search();
    assert!(state.search_query.is_empty());
    assert!(state.search_matches.is_empty());
    assert!(state.current_match_idx.is_none());
}

#[test]
fn yaml_view_selection_tracks_a_drag_and_yields_the_covered_lines() {
    let mut state = yaml_state(POD_YAML);
    assert!(state.selected_text().is_none());
    assert!(
        state.finish_selection(2).is_none(),
        "no selection to finish"
    );

    state.start_selection(1);
    assert!(state.is_selecting);
    assert_eq!(state.selection, Some((1, 1)));
    state.update_selection(3);
    assert_eq!(state.selection, Some((1, 3)));
    assert_eq!(
        state.selected_text().as_deref(),
        Some("kind: Pod\nmetadata:\n  name: test-pod")
    );

    // Dragging upwards past the anchor still yields the lines in order.
    let text = state.finish_selection(0).unwrap();
    assert_eq!(text, "apiVersion: v1\nkind: Pod");
    assert!(!state.is_selecting);
    assert_eq!(state.selection, Some((1, 0)));

    // Updates after the drag ended are ignored.
    state.update_selection(5);
    assert_eq!(state.selection, Some((1, 0)));

    // Indices past the end clamp to the last line.
    state.start_selection(999);
    let last = state.lines.len() - 1;
    assert_eq!(state.selection, Some((last, last)));
    assert_eq!(state.selected_text().as_deref(), Some("  phase: Running"));

    state.clear_selection();
    assert!(state.selection.is_none());
    assert!(!state.is_selecting);

    // An empty document never selects anything.
    let mut empty = yaml_state("");
    empty.start_selection(0);
    empty.update_selection(0);
    assert!(empty.selection.is_none());
    assert!(!empty.is_selecting);
    assert!(empty.finish_selection(0).is_none());
    assert!(empty.selected_text().is_none());
}

#[test]
fn yaml_view_scrolling_stays_within_the_document() {
    let mut state = yaml_state(POD_YAML);
    let last = state.lines.len() - 1;
    state.scroll_down(5);
    assert_eq!(state.scroll_offset, 5);
    state.scroll_down(1000);
    assert_eq!(state.scroll_offset, 5, "a jump past the end is refused");
    state.scroll_up(2);
    assert_eq!(state.scroll_offset, 3);
    state.scroll_up(100);
    assert_eq!(state.scroll_offset, 0);
    state.scroll_bottom();
    assert_eq!(state.scroll_offset, last);
    state.scroll_down(1);
    assert_eq!(state.scroll_offset, last);
    state.scroll_top();
    assert_eq!(state.scroll_offset, 0);

    let mut empty = yaml_state("");
    empty.scroll_bottom();
    empty.scroll_down(1);
    assert_eq!(empty.scroll_offset, 0);
}

#[test]
fn yaml_view_spawn_editor_reports_a_missing_editor_without_running_anything() {
    // Point $EDITOR at a binary that cannot exist so the spawn fails fast.
    // The quoted form also exercises the shlex split.
    let mut env = common::env::lock();
    env.set("EDITOR", "\"srelens-no-such-editor-0x5b\" --wait");
    let state = yaml_state(POD_YAML);
    let result = state.spawn_editor();
    drop(env);
    let err = result.expect_err("a nonexistent editor cannot be spawned");
    assert!(
        err.starts_with("Failed to spawn editor '\"srelens-no-such-editor-0x5b\" --wait':"),
        "{err}"
    );
}

#[test]
fn yaml_view_title_reports_kind_name_namespace_position_and_hints() {
    let state = yaml_state(POD_YAML);
    let lines = common::render_lines(120, 40, |f| render_yaml_view(f, f.area(), &state));
    let title = &lines[0];
    assert!(
        title.contains(
            "YAML: Pod/test-pod (default) (Line 1/19) [e: Edit, c: Copy, /: Search, Esc: Back]"
        ),
        "{title}"
    );
    assert!(!title.contains("Search:"), "{title}");
    assert_eq!(state.last_viewport_rect.get().height, 38);
    assert_eq!(state.last_viewport_rect.get().width, 118);

    let text = lines.join("\n");
    assert!(text.contains("   1 │ apiVersion: v1"), "{text}");
    assert!(text.contains("  19 │   phase: Running"), "{text}");

    // Cluster-scoped resources have no namespace.
    let node = YamlViewState::new(
        "worker-1".to_string(),
        "Node".to_string(),
        None,
        "kind: Node".to_string(),
    );
    let text = render_yaml(100, 5, &node);
    assert!(text.contains("YAML: Node/worker-1  (Line 1/1)"), "{text}");
}

#[test]
fn yaml_view_renders_only_the_visible_window_from_the_scroll_offset() {
    let mut state = yaml_state(POD_YAML);
    state.scroll_down(4);
    let lines = common::render_lines(60, 8, |f| render_yaml_view(f, f.area(), &state));
    assert!(lines[0].contains("(Line 5/19)"), "{}", lines[0]);
    assert!(
        lines[1].contains("   5 │   namespace: default"),
        "{}",
        lines[1]
    );
    assert!(
        lines[6].contains("  10 │     - name: nginx"),
        "{}",
        lines[6]
    );
    assert!(lines.iter().all(|l| !l.contains("apiVersion")), "{lines:?}");
    assert!(lines.iter().all(|l| !l.contains("image:")), "{lines:?}");

    // Narrow terminal: long lines are cut, not wrapped onto extra rows.
    let long = yaml_state(
        "key: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nnext: 1",
    );
    let lines = common::render_lines(40, 6, |f| render_yaml_view(f, f.area(), &long));
    assert!(lines[1].contains("   1 │ key: aaaa"), "{}", lines[1]);
    assert!(lines[2].contains("   2 │ next: 1"), "{}", lines[2]);
}

#[test]
fn yaml_view_search_badge_counts_matches_and_highlights_them_in_yellow() {
    let _theme = common::theme::lock();
    let mut state = yaml_state(POD_YAML);
    state.set_search_query("Nginx");
    // 160 columns keep the whole title, badge included, off the border.
    let lines = common::render_lines(160, 40, |f| render_yaml_view(f, f.area(), &state));
    assert!(
        lines[0].contains("[Search: \"Nginx\" (1/2 matches, n/N)]"),
        "{}",
        lines[0]
    );
    // The first match is scrolled to the top of the viewport.
    assert!(
        lines[1].contains("  10 │     - name: nginx"),
        "{}",
        lines[1]
    );

    let buf = render_buffer(160, 40, |f| render_yaml_view(f, f.area(), &state));
    let x = col(&lines[1], "nginx");
    assert_eq!(
        buf[(x, 1)].bg,
        Theme::YELLOW,
        "the matched text gets the match background"
    );
    let before = col(&lines[1], "name:");
    assert_ne!(
        buf[(before, 1)].bg,
        Theme::YELLOW,
        "the rest of the line is not highlighted"
    );

    state.next_match();
    let lines = common::render_lines(160, 40, |f| render_yaml_view(f, f.area(), &state));
    assert!(lines[0].contains("(2/2 matches, n/N)"), "{}", lines[0]);
    assert!(
        lines[1].contains("  11 │       image: nginx:1.25"),
        "{}",
        lines[1]
    );

    state.set_search_query("nowhere");
    let text = render_yaml(160, 40, &state);
    assert!(text.contains("[Search: \"nowhere\" (0 matches)]"), "{text}");
}

#[test]
fn yaml_view_selection_changes_the_hint_and_shades_the_selected_rows() {
    let _theme = common::theme::lock();
    let mut state = yaml_state(POD_YAML);
    state.start_selection(2);
    state.update_selection(0);
    let lines = common::render_lines(120, 40, |f| render_yaml_view(f, f.area(), &state));
    assert!(
        lines[0].contains("[c: Copy Selection, Esc: Clear Selection]"),
        "{}",
        lines[0]
    );
    assert!(!lines[0].contains("e: Edit"), "{}", lines[0]);

    let buf = render_buffer(120, 40, |f| render_yaml_view(f, f.area(), &state));
    let shaded = Color::Rgb(35, 55, 95);
    for row in 1..=3u16 {
        assert_eq!(
            buf[(10, row)].bg,
            shaded,
            "row {row} is inside the selection"
        );
        assert_eq!(
            buf[(1, row)].fg,
            Theme::CYAN,
            "selected line numbers turn cyan"
        );
    }
    assert_ne!(buf[(10, 4)].bg, shaded, "row 4 is outside the selection");
    assert_eq!(buf[(1, 4)].fg, Theme::DIM);
}

#[test]
fn yaml_view_colours_comments_separators_keys_and_scalar_values() {
    let _theme = common::theme::lock();
    let state = yaml_state(POD_YAML);
    let lines = common::render_lines(120, 40, |f| render_yaml_view(f, f.area(), &state));
    let buf = render_buffer(120, 40, |f| render_yaml_view(f, f.area(), &state));
    let style_at = |needle: &str, offset: usize| {
        let row = row_of(&lines, needle);
        let x = col(&lines[row], needle) + offset as u16;
        buf[(x, row as u16)].fg
    };

    assert_eq!(style_at("# trailing comment", 0), Theme::DIM);
    assert_eq!(style_at("---", 0), Theme::YELLOW);
    assert_eq!(style_at("apiVersion:", 0), Theme::CYAN, "keys are cyan");
    assert_eq!(
        style_at("apiVersion: v1", 12),
        Theme::FG,
        "bare scalars use the foreground"
    );
    assert_eq!(
        style_at("app: \"web\"", 5),
        Theme::GREEN,
        "quoted strings are green"
    );
    assert_eq!(
        style_at("containerPort: 80", 15),
        Theme::YELLOW,
        "numbers are yellow"
    );
    assert_eq!(
        style_at("enabled: true", 9),
        Theme::YELLOW,
        "booleans are yellow"
    );
    assert_eq!(
        style_at("- name: nginx", 0),
        Theme::YELLOW,
        "list dashes are yellow"
    );
    assert_eq!(
        style_at("- name: nginx", 2),
        Theme::CYAN,
        "the key after the dash is cyan"
    );

    // A line with no colon at all is plain foreground, and single-quoted
    // scalars count as strings too.
    let plain = yaml_state("just words here\nq: 'single'\nempty:");
    let lines = common::render_lines(60, 6, |f| render_yaml_view(f, f.area(), &plain));
    let buf = render_buffer(60, 6, |f| render_yaml_view(f, f.area(), &plain));
    let x = col(&lines[1], "just");
    assert_eq!(buf[(x, 1)].fg, Theme::FG);
    let x = col(&lines[2], "'single'");
    assert_eq!(buf[(x, 2)].fg, Theme::GREEN);
    assert!(lines[3].contains("   3 │ empty:"), "{}", lines[3]);
}

#[test]
fn yaml_view_empty_document_renders_a_bare_frame() {
    let state = yaml_state("");
    assert!(state.lines.is_empty());
    let lines = common::render_lines(60, 20, |f| render_yaml_view(f, f.area(), &state));
    assert!(
        lines[0].contains("YAML: Pod/test-pod (default) (Line 1/0)"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1..19].iter().all(|l| !l.contains(" │ ")),
        "no numbered rows: {lines:?}"
    );
}

// ───────────────────────────── tui config view ─────────────────────────────

#[test]
fn tui_config_view_state_field_navigation_and_adjustments() {
    // Saves the config and resets the process-wide ArgoCD timeout: keep both
    // off the reader's real files and away from the other config tests.
    let _settings = common::env::isolate_settings();
    let mut state = TuiConfigViewState::new();
    assert_eq!(state.selected_field, 0);

    state.select_next_field();
    assert_eq!(state.selected_field, 1);

    state.select_next_field();
    assert_eq!(state.selected_field, 2);

    state.select_next_field();
    assert_eq!(state.selected_field, 3);

    state.select_next_field();
    assert_eq!(state.selected_field, 4);

    state.select_next_field();
    assert_eq!(state.selected_field, 5, "Changed SRE Guide Banner");

    state.select_next_field();
    assert_eq!(state.selected_field, 6, "ArgoCD Hub Context");

    state.select_next_field();
    assert_eq!(state.selected_field, 7, "ArgoCD Hub Kubeconfig");

    state.select_next_field();
    assert_eq!(state.selected_field, 8, "ArgoCD UI URL");

    state.select_next_field();
    assert_eq!(state.selected_field, 9, "ArgoCD fetch timeout");

    state.select_next_field();
    assert_eq!(state.selected_field, 0, "wraps after the last field");

    state.select_prev_field();
    assert_eq!(state.selected_field, 9, "wraps back to the last field");

    state.select_prev_field();
    state.select_prev_field();
    state.select_prev_field();
    assert_eq!(state.selected_field, 6);

    let mut config = TuiConfig::default();
    assert_eq!(config.command_popup_max_width, 65);
    assert_eq!(config.command_popup_max_visible, 6);
    assert_eq!(config.command_popup_density, CommandPopupDensity::Compact);
    assert!(config.show_feature_banner);
    assert!(config.check_updates);
    assert!(config.show_changed_guide);
    assert_eq!(config.argo_hub_context, None);
    assert_eq!(config.argo_hub_kubeconfig, None);

    // Selected field 6: ArgoCD Hub Context cycling and editing
    state.available_contexts = vec!["ctx-mgmt".to_string(), "ctx-prod".to_string()];
    let _ = state.adjust_current(1, &mut config);
    assert_eq!(config.argo_hub_context.as_deref(), Some("ctx-mgmt"));
    let _ = state.adjust_current(1, &mut config);
    assert_eq!(config.argo_hub_context.as_deref(), Some("ctx-prod"));
    let _ = state.adjust_current(1, &mut config);
    assert_eq!(config.argo_hub_context, None); // cycled back to None

    // Direct editing of field 6 with cursor movement and insertion
    state.start_editing(&config);
    assert!(state.is_editing);
    assert_eq!(state.cursor_pos(), 0);
    state.insert_str("hub-prod");
    assert_eq!(state.edit_buffer, "hub-prod");
    assert_eq!(state.cursor_pos(), 8);

    // Left navigation
    state.move_cursor_left();
    state.move_cursor_left();
    state.move_cursor_left();
    state.move_cursor_left();
    assert_eq!(state.cursor_pos(), 4);

    // Insert in middle
    state.insert_char('x');
    assert_eq!(state.edit_buffer, "hub-xprod");
    assert_eq!(state.cursor_pos(), 5);

    // Delete at cursor
    state.delete(); // deletes 'p'
    assert_eq!(state.edit_buffer, "hub-xrod");

    // Backspace before cursor
    state.backspace(); // deletes 'x'
    assert_eq!(state.edit_buffer, "hub-rod");
    assert_eq!(state.cursor_pos(), 4);

    // Home, End
    state.move_cursor_home();
    assert_eq!(state.cursor_pos(), 0);
    state.move_cursor_end();
    assert_eq!(state.cursor_pos(), 7);

    let _ = state.finish_editing(&mut config);
    assert!(!state.is_editing);
    assert_eq!(config.argo_hub_context.as_deref(), Some("hub-rod"));

    let _ = state.clear_current(&mut config);
    assert_eq!(config.argo_hub_context, None);

    // Selected field 7: ArgoCD Hub Kubeconfig Path editing and clearing
    state.select_next_field();
    assert_eq!(state.selected_field, 7);
    state.start_editing(&config);
    assert!(state.is_editing);
    state.edit_buffer = "/path/to/custom/kubeconfig".to_string();
    let _ = state.finish_editing(&mut config);
    assert_eq!(
        config
            .argo_hub_kubeconfig
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        Some("/path/to/custom/kubeconfig".to_string())
    );

    let _ = state.clear_current(&mut config);
    assert_eq!(config.argo_hub_kubeconfig, None);

    // Selected field 5: Changed SRE Guide Banner toggle
    state.select_prev_field();
    state.select_prev_field();
    assert_eq!(state.selected_field, 5);
    assert!(config.show_changed_guide);
    let _ = state.adjust_current(1, &mut config);
    assert!(!config.show_changed_guide);
    let _ = state.cycle_current(&mut config);
    assert!(config.show_changed_guide);

    // Selected field 4: Startup Update Check toggle
    state.select_prev_field();
    assert_eq!(state.selected_field, 4);
    assert!(config.check_updates);
    let _ = state.adjust_current(1, &mut config);
    assert!(!config.check_updates);
    let _ = state.cycle_current(&mut config);
    assert!(config.check_updates);

    // Selected field 3: Startup Feature Banner toggle
    state.select_prev_field();
    assert_eq!(state.selected_field, 3);
    assert!(config.show_feature_banner);
    let _ = state.adjust_current(1, &mut config);
    assert!(!config.show_feature_banner);
    let _ = state.cycle_current(&mut config);
    assert!(config.show_feature_banner);

    // Switch to field 2: Text size / density slider (1..=4)
    state.select_prev_field();
    assert_eq!(state.selected_field, 2);

    let _ = state.adjust_current(1, &mut config);
    assert_eq!(config.command_popup_density, CommandPopupDensity::Standard);
    let _ = state.adjust_current(1, &mut config);
    assert_eq!(config.command_popup_density, CommandPopupDensity::Large);
    let _ = state.adjust_current(1, &mut config);
    assert_eq!(
        config.command_popup_density,
        CommandPopupDensity::ExtraLarge
    );
    let _ = state.adjust_current(1, &mut config);
    assert_eq!(
        config.command_popup_density,
        CommandPopupDensity::ExtraLarge
    ); // Clamped at 4
    let _ = state.adjust_current(-1, &mut config);
    assert_eq!(config.command_popup_density, CommandPopupDensity::Large);
    let _ = state.cycle_current(&mut config);
    assert_eq!(
        config.command_popup_density,
        CommandPopupDensity::ExtraLarge
    );
    let _ = state.cycle_current(&mut config);
    assert_eq!(config.command_popup_density, CommandPopupDensity::Compact);

    // Switch to field 1: Visible Rows (step 1, range 3..=20)
    state.select_prev_field();
    assert_eq!(state.selected_field, 1);

    let _ = state.adjust_current(1, &mut config);
    assert_eq!(config.command_popup_max_visible, 7);

    let _ = state.adjust_current(-3, &mut config);
    assert_eq!(config.command_popup_max_visible, 4);

    let _ = state.adjust_current(-10, &mut config);
    assert_eq!(config.command_popup_max_visible, 3); // Clamped at 3

    // Switch to field 0: Width (step 5, range 40..=200)
    state.select_prev_field();
    assert_eq!(state.selected_field, 0);

    let _ = state.adjust_current(2, &mut config);
    assert_eq!(config.command_popup_max_width, 75);

    let _ = state.adjust_current(50, &mut config);
    assert_eq!(config.command_popup_max_width, 200); // Clamped at 200

    let _ = state.adjust_current(-50, &mut config);
    assert_eq!(config.command_popup_max_width, 40); // Clamped at 40

    // Reset defaults
    let _ = state.reset_defaults(&mut config);
    assert_eq!(config.command_popup_max_width, 65);
    assert_eq!(config.command_popup_max_visible, 6);
    assert_eq!(config.command_popup_density, CommandPopupDensity::Compact);
    assert!(config.show_feature_banner);
    assert!(config.check_updates);
}

#[test]
fn tui_config_view_renders_cards_and_live_preview_at_wide_and_narrow() {
    let state = TuiConfigViewState::new();
    let config = TuiConfig {
        command_popup_max_width: 80,
        command_popup_max_visible: 8,
        command_popup_density: CommandPopupDensity::Compact,
        show_feature_banner: true,
        check_updates: true,
        show_changed_guide: true,
        argo_hub_context: None,
        argo_hub_kubeconfig: None,
        argo_ui_url: None,
        argo_timeout_secs: None,
        cost_cpu_core_hour: None,
        cost_mem_gib_hour: None,
        update_available: None,
    };

    // Wide render (120x30)
    let lines = common::render_lines(120, 30, |f| {
        render_tui_config_view(f, f.area(), &state, &config)
    });
    let full = lines.join("\n");

    assert!(full.contains("TUI Configuration"), "has title");
    assert!(
        full.contains("Command Popup Max Width"),
        "has width setting card"
    );
    assert!(
        full.contains("Command Popup Max Visible Rows"),
        "has rows setting card"
    );
    assert!(
        full.contains("Command Popup Text Size"),
        "has text size setting card"
    );
    assert!(
        full.contains("Startup Feature Banner"),
        "has startup banner setting card"
    );
    assert!(
        full.contains("Startup Update Check"),
        "has startup update check setting card"
    );
    assert!(full.contains("ArgoCD (:argo)"), "has the ArgoCD group box");
    assert!(full.contains("Hub Context"), "has hub context row");
    assert!(full.contains("Hub Kubeconfig"), "has hub kubeconfig row");
    assert!(full.contains("UI URL"), "has UI URL row");
    assert!(full.contains("Fetch Timeout"), "has fetch timeout row");
    assert!(full.contains("80 cols"), "shows configured width");
    assert!(full.contains("8 rows"), "shows configured visible rows");
    assert!(
        full.contains("Live Preview: Command Popup"),
        "shows live preview title"
    );
    assert!(full.contains(":po█"), "shows simulated command bar prompt");
    assert!(full.contains("pods"), "shows sample suggestions in preview");

    // Banner preview render when selected_field == 3
    let mut banner_state = TuiConfigViewState::new();
    banner_state.selected_field = 3;
    let banner_lines = common::render_lines(120, 30, |f| {
        render_tui_config_view(f, f.area(), &banner_state, &config)
    });
    let banner_full = banner_lines.join("\n");
    assert!(
        banner_full.contains("Live Preview: Startup Feature Banner"),
        "shows banner preview title"
    );
    assert!(
        banner_full.contains("Welcome to srectl"),
        "shows banner contents in preview"
    );

    // Startup update check preview when selected_field == 4
    let mut update_state = TuiConfigViewState::new();
    update_state.selected_field = srectl::views::tui_config_view::FIELD_STARTUP_UPDATES;
    let update_lines = common::render_lines(120, 30, |f| {
        render_tui_config_view(f, f.area(), &update_state, &config)
    });
    let update_full = update_lines.join("\n");
    assert!(
        update_full.contains("Live Preview: Startup Update Check"),
        "shows update check preview title"
    );
    assert!(
        update_full.contains("Header Indicator Preview"),
        "shows header indicator preview"
    );

    // Changed Guide preview when selected_field == FIELD_CHANGED_GUIDE
    let mut guide_state = TuiConfigViewState::new();
    guide_state.selected_field = srectl::views::tui_config_view::FIELD_CHANGED_GUIDE;
    let guide_lines = common::render_lines(120, 30, |f| {
        render_tui_config_view(f, f.area(), &guide_state, &config)
    });
    let guide_full = guide_lines.join("\n");
    assert!(
        guide_full.contains("Live Preview: Changed SRE Triage Guide"),
        "shows guide preview title: {guide_full}"
    );
    assert!(
        guide_full.contains("SRE Scope & Triage Guide"),
        "shows guide banner content: {guide_full}"
    );

    // ArgoCD GitOps Live Preview when selected_field == FIELD_ARGO_HUB_CONTEXT
    let mut argo_state = TuiConfigViewState::new();
    argo_state.selected_field = srectl::views::tui_config_view::FIELD_ARGO_HUB_CONTEXT;
    argo_state.available_contexts = vec!["ctx-mgmt".to_string(), "ctx-worker".to_string()];
    let argo_lines = common::render_lines(120, 30, |f| {
        render_tui_config_view(f, f.area(), &argo_state, &config)
    });
    let argo_full = argo_lines.join("\n");
    assert!(
        argo_full.contains("Live Preview: ArgoCD GitOps Hub-and-Spoke Topology"),
        "shows argo gitops preview title"
    );
    assert!(argo_full.contains("Topology Mode"), "shows topology mode");
    assert!(
        argo_full.contains("ctx-mgmt"),
        "shows available contexts in preview"
    );

    // Edit modal dialog when is_editing == true
    let mut edit_state = TuiConfigViewState::new();
    edit_state.selected_field = srectl::views::tui_config_view::FIELD_ARGO_HUB_CONTEXT;
    edit_state.is_editing = true;
    edit_state.edit_buffer = "my-argo-hub".to_string();
    edit_state.edit_cursor = "my-argo-hub".chars().count();
    let edit_lines = common::render_lines(120, 30, |f| {
        render_tui_config_view(f, f.area(), &edit_state, &config)
    });
    let edit_full = edit_lines.join("\n");
    assert!(
        edit_full.contains("Edit ArgoCD Hub Context"),
        "renders edit modal title"
    );
    assert!(
        edit_full.contains("my-argo-hub"),
        "renders edit buffer text in modal"
    );

    // Narrow render (70x24) — should not panic, uses vertical split layout
    let narrow_lines = common::render_lines(70, 24, |f| {
        render_tui_config_view(f, f.area(), &state, &config)
    });
    let narrow_full = narrow_lines.join("\n");
    assert!(narrow_full.contains("TUI Configuration"));
    assert!(narrow_full.contains("Command Popup Max Width"));
    assert!(narrow_full.contains("Command Popup Text Size"));
    assert!(narrow_full.contains("Startup Feature Banner"));
}

fn config_render(state: &TuiConfigViewState, config: &TuiConfig) -> String {
    common::render_lines(140, 40, |f| {
        render_tui_config_view(f, f.area(), state, config)
    })
    .join("\n")
}

#[test]
fn tui_config_argo_box_shows_each_setting_and_marks_the_selected_one() {
    let _settings = common::env::isolate_settings();
    use srectl::views::tui_config_view::{FIELD_ARGO_TIMEOUT, FIELD_ARGO_UI_URL};
    let config = TuiConfig {
        argo_hub_context: Some("hub-prod".to_string()),
        argo_ui_url: Some("https://argocd.example.com".to_string()),
        argo_timeout_secs: Some(30),
        ..TuiConfig::default()
    };
    let mut state = TuiConfigViewState::new();

    let unselected = config_render(&state, &config);
    assert!(
        unselected.contains("Hub Context    hub-prod"),
        "{unselected}"
    );
    assert!(unselected.contains("UI URL         https://argocd.example.com"));
    assert!(unselected.contains("Fetch Timeout  30s"));
    assert!(unselected.contains("j/k to select an ArgoCD setting"));

    state.selected_field = FIELD_ARGO_UI_URL;
    let url = config_render(&state, &config);
    assert!(url.contains("▶ UI URL"), "{url}");
    assert!(url.contains("e/Enter Edit · c Clear"));
    // The preview names the link `a` will open and what the timeout covers.
    assert!(
        url.contains("UI Link:       https://argocd.example.com/applications/<application>"),
        "{url}"
    );
    assert!(url.contains("Fetch Timeout: 30s"));
    assert!(
        url.contains("Opened by a in an :argo app's details."),
        "{url}"
    );
    assert!(
        url.contains("Bounds list and detail reads; never cuts off a sync."),
        "{url}"
    );

    state.selected_field = FIELD_ARGO_TIMEOUT;
    let timeout = config_render(&state, &config);
    assert!(timeout.contains("▶ Fetch Timeout"));
    assert!(timeout.contains("h/l Change · c Reset to inherit"));

    // Unset values say what being unset means.
    let empty = config_render(&state, &TuiConfig::default());
    assert!(
        empty.contains("not set (a in app details is off)"),
        "{empty}"
    );
    assert!(empty.contains("inherit (8s request timeout)"));
}

#[test]
fn tui_config_argo_ui_url_is_validated_before_it_is_saved() {
    let _settings = common::env::isolate_settings();
    use srectl::views::tui_config_view::FIELD_ARGO_UI_URL;
    let mut config = TuiConfig::default();
    let mut state = TuiConfigViewState::new();
    state.selected_field = FIELD_ARGO_UI_URL;
    assert!(state.is_text_field());

    // Not a URL: rejected, nothing changes, the modal stays open to fix it.
    state.start_editing(&config);
    state.insert_str("argo.local");
    let err = state.finish_editing(&mut config).unwrap_err();
    assert!(err.contains("https://"), "{err}");
    assert!(state.is_editing, "still editing after a rejected value");
    assert_eq!(config.argo_ui_url, None);

    let editing = config_render(&state, &config);
    assert!(editing.contains("Edit ArgoCD UI URL"));
    assert!(editing.contains("Base URL of the ArgoCD web UI"));

    // A URL: saved without its trailing slash.
    state.clear_input();
    state.insert_str("https://argocd.example.com/");
    state.finish_editing(&mut config).unwrap();
    assert!(!state.is_editing);
    assert_eq!(
        config.argo_ui_url.as_deref(),
        Some("https://argocd.example.com")
    );
    let saved = std::fs::read_to_string(TuiConfig::config_file_path()).unwrap();
    assert!(
        saved.contains(r#""argoUiUrl": "https://argocd.example.com""#),
        "{saved}"
    );

    // `c` clears it.
    assert!(state.is_clearable_field());
    state.clear_current(&mut config).unwrap();
    assert_eq!(config.argo_ui_url, None);
}

#[test]
fn tui_config_argo_timeout_steps_and_applies_to_argo_reads() {
    let _settings = common::env::isolate_settings();
    use srectl::views::tui_config_view::FIELD_ARGO_TIMEOUT;
    let mut config = TuiConfig::default();
    let mut state = TuiConfigViewState::new();
    state.selected_field = FIELD_ARGO_TIMEOUT;
    assert!(!state.is_text_field(), "stepped, not typed");
    let request = srelens_kube::connect::request_timeout();

    state.adjust_current(1, &mut config).unwrap();
    assert_eq!(config.argo_timeout_secs, Some(5));
    assert_eq!(
        srelens_kube::argo::argo_timeout(),
        std::time::Duration::from_secs(5)
    );

    state.adjust_current(1, &mut config).unwrap();
    assert_eq!(config.argo_timeout_secs, Some(10));
    assert_eq!(
        srelens_kube::argo::argo_timeout(),
        std::time::Duration::from_secs(10)
    );

    // Space/Enter walk forward too, wrapping from the maximum to inherit.
    config.argo_timeout_secs = Some(120);
    state.cycle_current(&mut config).unwrap();
    assert_eq!(config.argo_timeout_secs, None);
    assert_eq!(srelens_kube::argo::argo_timeout(), request);

    state.adjust_current(1, &mut config).unwrap();
    state.clear_current(&mut config).unwrap();
    assert_eq!(config.argo_timeout_secs, None, "c resets to inherit");
    assert_eq!(srelens_kube::argo::argo_timeout(), request);
}

fn render_gpu(
    width: u16,
    height: u16,
    state: &srectl::views::gpu_view::GpuViewState,
) -> String {
    common::render_text(width, height, |f| {
        srectl::views::gpu_view::render(f, f.area(), state)
    })
}

#[test]
fn gpu_view_renders_hami_virtual_gpus_with_dual_reality() {
    let _theme = common::theme::lock();
    let node = srelens_kube::gpu_info::GpuNodeInfo {
        name: "gpu-node-hami".to_string(),
        status: "Ready".to_string(),
        unschedulable: false,
        roles: "worker".to_string(),
        instance_type: "g4dn.xlarge".to_string(),
        gpu_model: Some("Tesla T4".to_string()),
        gpu_driver_version: Some("535.129.03".to_string()),
        gpu_cuda_version: Some("12.2".to_string()),
        gpu_capacity: 10,
        gpu_allocatable: 10,
        gpu_requests: 3,
        vram_per_gpu_mib: Some(15360),
        vram_capacity_total_mib: Some(15360),
        vram_requests_total_mib: 15360,
        pods: vec![srelens_kube::gpu_info::GpuPodItem {
            name: "test-pod-0".to_string(),
            namespace: "default".to_string(),
            phase: "Running".to_string(),
            gpu_requests: 3,
            vram_requests_mib: 15360,
            ready_containers: "1/1".to_string(),
            restarts: 0,
            age: "10m".to_string(),
            containers: vec!["worker".to_string()],
        }],
        is_virtual_gpu: true,
        physical_gpu_count: 1,
        physical_vram_total_mib: Some(15360),
    };

    let info = srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 3,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 15360,
        total_gpu_pods: 1,
    };

    let mut state = srectl::views::gpu_view::GpuViewState::new();
    state.set_info(info);

    let text = render_gpu(160, 40, &state);

    // Left table:
    assert!(text.contains("3/10v"), "{text}");
    assert!(text.contains("15/15G(v)"), "{text}");

    // Right details header:
    assert!(text.contains("1x Tesla T4 (HAMi 10 vGPUs)"), "{text}");

    // Gauges:
    assert!(text.contains("vGPUs (Alloc): 3 / 10 (30%)"), "{text}");
    assert!(
        text.contains("Physical VRAM (Alloc): 15 GiB / 15 GiB (100.0%)"),
        "{text}"
    );
    assert!(
        text.contains("Virtual Pool: 15 GiB / 15 GiB vVRAM"),
        "{text}"
    );

    // Summary footer:
    assert!(text.contains("Available vGPUs: "), "{text}");
    assert!(text.contains("Available vVRAM: "), "{text}");

    // Pods table:
    assert!(text.contains("test-pod-0"), "{text}");

    // Legend on bottom border:
    assert!(text.contains("v: Virtual GPUs detected (HAMi)"), "{text}");
}

#[test]
fn gpu_view_renders_unspecified_physical_gpu_count_without_guessing_multiplier() {
    let _theme = common::theme::lock();
    let node = srelens_kube::gpu_info::GpuNodeInfo {
        name: "gpu-node-unspecified-phys".to_string(),
        status: "Ready".to_string(),
        unschedulable: false,
        roles: "worker".to_string(),
        instance_type: "g4dn.xlarge".to_string(),
        gpu_model: Some("Tesla T4".to_string()),
        gpu_driver_version: Some("535.129.03".to_string()),
        gpu_cuda_version: Some("12.2".to_string()),
        gpu_capacity: 10,
        gpu_allocatable: 10,
        gpu_requests: 0,
        vram_per_gpu_mib: Some(15360),
        vram_capacity_total_mib: Some(15360),
        vram_requests_total_mib: 0,
        pods: vec![],
        is_virtual_gpu: true,
        physical_gpu_count: 0, // Unreported physical GPU count
        physical_vram_total_mib: None,
    };
    let info = srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 0,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 0,
        total_gpu_pods: 0,
    };
    let mut state = srectl::views::gpu_view::GpuViewState::new();
    state.set_info(info);

    let text = render_gpu(160, 40, &state);
    // Header must not guess "1x":
    assert!(text.contains("Model: Tesla T4 (HAMi 10 vGPUs)"), "{text}");
    assert!(!text.contains("1x Tesla T4"), "{text}");
}

#[test]
fn gpu_view_renders_hami_empty_node_free_message() {
    let _theme = common::theme::lock();
    let node = srelens_kube::gpu_info::GpuNodeInfo {
        name: "gpu-node-hami".to_string(),
        status: "Ready".to_string(),
        unschedulable: false,
        roles: "worker".to_string(),
        instance_type: "g4dn.xlarge".to_string(),
        gpu_model: Some("Tesla T4".to_string()),
        gpu_driver_version: Some("535.129.03".to_string()),
        gpu_cuda_version: Some("12.2".to_string()),
        gpu_capacity: 10,
        gpu_allocatable: 10,
        gpu_requests: 0,
        vram_per_gpu_mib: Some(15360),
        vram_capacity_total_mib: Some(15360),
        vram_requests_total_mib: 0,
        pods: vec![],
        is_virtual_gpu: true,
        physical_gpu_count: 1,
        physical_vram_total_mib: Some(15360),
    };

    let info = srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 0,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 0,
        total_gpu_pods: 0,
    };

    let mut state = srectl::views::gpu_view::GpuViewState::new();
    state.set_info(info);

    let text = render_gpu(160, 40, &state);
    assert!(
        text.contains("All 10 vGPUs (15 GiB vVRAM) are free and ready to accept workloads."),
        "{text}"
    );
}

#[test]
fn gpu_view_renders_compact_vram_gauge_on_narrow_terminal() {
    let _theme = common::theme::lock();
    let mut node = srelens_kube::gpu_info::GpuNodeInfo {
        name: "gpu-node-hami".to_string(),
        status: "Ready".to_string(),
        unschedulable: false,
        roles: "worker".to_string(),
        instance_type: "g4dn.xlarge".to_string(),
        gpu_model: Some("Tesla T4".to_string()),
        gpu_driver_version: Some("535.129.03".to_string()),
        gpu_cuda_version: Some("12.2".to_string()),
        gpu_capacity: 10,
        gpu_allocatable: 10,
        gpu_requests: 3,
        vram_per_gpu_mib: Some(15360),
        vram_capacity_total_mib: Some(15360),
        vram_requests_total_mib: 15360,
        pods: vec![],
        is_virtual_gpu: true,
        physical_gpu_count: 1,
        physical_vram_total_mib: Some(15360),
    };

    let info = srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node.clone()],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 3,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 15360,
        total_gpu_pods: 0,
    };

    let mut state = srectl::views::gpu_view::GpuViewState::new();
    state.set_info(info);

    // Terminal width 85: right pane will be around 41 cols (< 50)
    let text_narrow = render_gpu(85, 30, &state);
    assert!(
        text_narrow.contains("Phys: 15/15G (100%) • vPool: 15/15G"),
        "{text_narrow}"
    );

    // Verify small request (e.g. 512 MiB = 0.5 GiB) is not rounded down to 0G:
    node.vram_requests_total_mib = 512;
    let mut small_state = srectl::views::gpu_view::GpuViewState::new();
    small_state.set_info(srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node.clone()],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 1,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 512,
        total_gpu_pods: 0,
    });
    let text_small = render_gpu(85, 30, &small_state);
    assert!(
        text_small.contains("Phys: 0.5/15G (3%) • vPool: 0.5/15G"),
        "{text_small}"
    );

    // Verify fractional request >= 10 GiB (e.g. 10752 MiB = 10.5 GiB) preserves .5 decimal precision:
    node.vram_requests_total_mib = 10752;
    let mut frac_state = srectl::views::gpu_view::GpuViewState::new();
    frac_state.set_info(srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node.clone()],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 1,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 10752,
        total_gpu_pods: 0,
    });
    let text_frac = render_gpu(85, 30, &frac_state);
    assert!(
        text_frac.contains("Phys: 10.5/15G (70%) • vPool: 10.5/15G"),
        "{text_frac}"
    );

    // Verify sub-0.1 GiB request (e.g. 51 MiB) renders as 0.05G without rounding to 0G:
    node.vram_requests_total_mib = 51;
    let mut tiny_state = srectl::views::gpu_view::GpuViewState::new();
    tiny_state.set_info(srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node.clone()],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 1,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 51,
        total_gpu_pods: 0,
    });
    let text_tiny = render_gpu(85, 30, &tiny_state);
    assert!(
        text_tiny.contains("Phys: 0.05/15G (0%) • vPool: 0.05/15G"),
        "{text_tiny}"
    );

    // Verify near-1 GiB fractional request (1000 MiB) renders as 1.0G without rounding to integer 1G:
    node.vram_requests_total_mib = 1000;
    let mut near_one_state = srectl::views::gpu_view::GpuViewState::new();
    near_one_state.set_info(srelens_kube::gpu_info::GpuClusterInfo {
        nodes: vec![node],
        total_gpu_nodes: 1,
        total_gpus: 10,
        total_allocated_gpus: 1,
        total_vram_mib: 15360,
        total_allocated_vram_mib: 1000,
        total_gpu_pods: 0,
    });
    let text_near_one = render_gpu(85, 30, &near_one_state);
    assert!(
        text_near_one.contains("Phys: 1.0/15G (7%) • vPool: 1.0/15G"),
        "{text_near_one}"
    );

    // Terminal width 110: right pane will be around 64 cols (< 70)
    let text_mid = render_gpu(110, 30, &state);
    assert!(
        text_mid.contains("Phys: 15 GiB/15 GiB (100%) • vPool: 15 GiB/15 GiB"),
        "{text_mid}"
    );
}
