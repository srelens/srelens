use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};
use srelens_kube::topology::{
    EdgeKind, Health, Lane, Provenance, TopologyEdge, TopologyGraphOut, TopologyNode,
};
use std::collections::{HashMap, HashSet};

use crate::theme::Theme;

#[derive(Debug, Clone)]
pub struct LaneColumn {
    pub lane: Lane,
    pub title: &'static str,
    pub node_indices: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct TopologyViewState {
    pub namespaces: Vec<String>,
    pub graph: Option<TopologyGraphOut>,
    pub lanes: Vec<LaneColumn>,
    pub selected_lane: usize,
    pub selected_in_lane: usize,
    pub lane_scroll: Vec<usize>,
    pub is_loading: bool,
    pub error: Option<String>,
}

impl TopologyViewState {
    pub fn new(namespaces: Vec<String>) -> Self {
        Self {
            namespaces,
            graph: None,
            lanes: Vec::new(),
            selected_lane: 0,
            selected_in_lane: 0,
            lane_scroll: Vec::new(),
            is_loading: true,
            error: None,
        }
    }

    pub fn set_graph(&mut self, graph: TopologyGraphOut) {
        let mut lane_map: HashMap<Lane, Vec<usize>> = HashMap::new();
        for (idx, node) in graph.nodes.iter().enumerate() {
            lane_map.entry(node.lane).or_default().push(idx);
        }

        // We organize lanes into logical flow order:
        // 1. Routes (Ingresses)
        // 2. Services
        // 3. Workloads (Deployments, StatefulSets, DaemonSets)
        // 4. Revisions (ReplicaSets - only if present)
        // 5. External Dependencies (Databases, Third-party APIs)
        let mut lanes = Vec::new();
        // 0. Gateway API gateways, ahead of the routes they carry (#1089).
        if let Some(gateways) = lane_map.remove(&Lane::Gateway) {
            lanes.push(LaneColumn {
                lane: Lane::Gateway,
                title: "GATEWAYS",
                node_indices: gateways,
            });
        }
        lanes.push(LaneColumn {
            lane: Lane::Route,
            title: "ROUTES (INGRESS)",
            node_indices: lane_map.remove(&Lane::Route).unwrap_or_default(),
        });
        lanes.push(LaneColumn {
            lane: Lane::Service,
            title: "SERVICES",
            node_indices: lane_map.remove(&Lane::Service).unwrap_or_default(),
        });
        lanes.push(LaneColumn {
            lane: Lane::Workload,
            title: "WORKLOADS",
            node_indices: lane_map.remove(&Lane::Workload).unwrap_or_default(),
        });

        if let Some(replicas) = lane_map.remove(&Lane::ReplicaSet) {
            if !replicas.is_empty() {
                lanes.push(LaneColumn {
                    lane: Lane::ReplicaSet,
                    title: "REVISIONS",
                    node_indices: replicas,
                });
            }
        }

        lanes.push(LaneColumn {
            lane: Lane::External,
            title: "DEPENDENCIES / EGRESS",
            node_indices: lane_map.remove(&Lane::External).unwrap_or_default(),
        });

        self.lane_scroll = vec![0; lanes.len()];
        self.lanes = lanes;
        self.graph = Some(graph);
        self.is_loading = false;
        self.error = None;

        // Auto-select the first non-empty lane (preferring Workloads or Services)
        if let Some(pos) = self
            .lanes
            .iter()
            .position(|l| l.lane == Lane::Workload && !l.node_indices.is_empty())
        {
            self.selected_lane = pos;
            self.selected_in_lane = 0;
        } else if let Some(pos) = self.lanes.iter().position(|l| !l.node_indices.is_empty()) {
            self.selected_lane = pos;
            self.selected_in_lane = 0;
        } else {
            self.selected_lane = 0;
            self.selected_in_lane = 0;
        }
    }

    pub fn set_error(&mut self, err: String) {
        self.is_loading = false;
        self.error = Some(err);
    }

    pub fn selected_node(&self) -> Option<&TopologyNode> {
        let graph = self.graph.as_ref()?;
        let lane = self.lanes.get(self.selected_lane)?;
        let &node_idx = lane.node_indices.get(self.selected_in_lane)?;
        graph.nodes.get(node_idx)
    }

    pub fn select_next_lane(&mut self) {
        if self.lanes.is_empty() {
            return;
        }
        let start = self.selected_lane;
        for i in 1..=self.lanes.len() {
            let next = (start + i) % self.lanes.len();
            if !self.lanes[next].node_indices.is_empty() {
                self.selected_lane = next;
                let max_in_lane = self.lanes[next].node_indices.len().saturating_sub(1);
                self.selected_in_lane = self.selected_in_lane.min(max_in_lane);
                return;
            }
        }
    }

    pub fn select_prev_lane(&mut self) {
        if self.lanes.is_empty() {
            return;
        }
        let start = self.selected_lane;
        for i in 1..=self.lanes.len() {
            let prev = (start + self.lanes.len() - (i % self.lanes.len())) % self.lanes.len();
            if !self.lanes[prev].node_indices.is_empty() {
                self.selected_lane = prev;
                let max_in_lane = self.lanes[prev].node_indices.len().saturating_sub(1);
                self.selected_in_lane = self.selected_in_lane.min(max_in_lane);
                return;
            }
        }
    }

    pub fn select_next_node(&mut self) {
        if let Some(lane) = self.lanes.get(self.selected_lane) {
            if !lane.node_indices.is_empty() && self.selected_in_lane + 1 < lane.node_indices.len()
            {
                self.selected_in_lane += 1;
            }
        }
    }

    pub fn select_prev_node(&mut self) {
        self.selected_in_lane = self.selected_in_lane.saturating_sub(1);
    }

    pub fn select_first_node(&mut self) {
        self.selected_in_lane = 0;
    }

    pub fn select_last_node(&mut self) {
        if let Some(lane) = self.lanes.get(self.selected_lane) {
            if !lane.node_indices.is_empty() {
                self.selected_in_lane = lane.node_indices.len() - 1;
            }
        }
    }

    /// Trace the full connected path for the currently selected node:
    /// returns set of all node IDs that are upstream ancestors or downstream targets.
    pub fn connected_path_node_ids(
        &self,
    ) -> (HashSet<String>, Vec<&TopologyEdge>, Vec<&TopologyEdge>) {
        let mut connected = HashSet::new();
        let mut incoming_edges = Vec::new();
        let mut outgoing_edges = Vec::new();

        let Some(sel_node) = self.selected_node() else {
            return (connected, incoming_edges, outgoing_edges);
        };
        let target_id = &sel_node.id;
        connected.insert(target_id.clone());

        let Some(graph) = &self.graph else {
            return (connected, incoming_edges, outgoing_edges);
        };

        // 1. Direct incoming edges to target
        for edge in &graph.edges {
            if edge.to == *target_id {
                incoming_edges.push(edge);
                connected.insert(edge.from.clone());
            }
            if edge.from == *target_id {
                outgoing_edges.push(edge);
                connected.insert(edge.to.clone());
            }
        }

        // 2. Upstream transitive search (e.g. Ingress -> Service -> Workload)
        let mut frontier: Vec<String> = incoming_edges.iter().map(|e| e.from.clone()).collect();
        while let Some(current) = frontier.pop() {
            for edge in &graph.edges {
                if edge.to == current && !connected.contains(&edge.from) {
                    connected.insert(edge.from.clone());
                    frontier.push(edge.from.clone());
                }
            }
        }

        // 3. Downstream transitive search (e.g. Workload -> Dependency)
        let mut down_frontier: Vec<String> = outgoing_edges.iter().map(|e| e.to.clone()).collect();
        while let Some(current) = down_frontier.pop() {
            for edge in &graph.edges {
                if edge.from == current && !connected.contains(&edge.to) {
                    connected.insert(edge.to.clone());
                    down_frontier.push(edge.to.clone());
                }
            }
        }

        (connected, incoming_edges, outgoing_edges)
    }
}

/// The `group/version` to open a Gateway API node at (#1089), so a CRD of the
/// same kind in another group is never read in its place. `None` for every
/// other node: those keep the built-in kind lookup.
pub fn pinned_api_version(
    node: &TopologyNode,
    crds: &[crate::commands::CrdMeta],
) -> Option<String> {
    use srelens_kube::topology::GATEWAY_API_GROUP;
    let gateway_api = node.lane == Lane::Gateway
        || (node.lane == Lane::Route && matches!(node.kind.as_str(), "HTTPRoute" | "GRPCRoute"));
    if !gateway_api {
        return None;
    }
    let version = crds
        .iter()
        .find(|c| c.group == GATEWAY_API_GROUP && c.kind == node.kind)
        .map_or("v1", |c| c.version.as_str());
    Some(format!("{GATEWAY_API_GROUP}/{version}"))
}

pub fn render_topology_view(f: &mut Frame, area: Rect, state: &TopologyViewState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Theme::border()))
        .title(Span::styled(
            format!(
                " Workload & Traffic Topology Flow [{}] ",
                if state.namespaces.is_empty() {
                    "all namespaces".to_string()
                } else {
                    state.namespaces.join(", ")
                }
            ),
            Theme::title(),
        ));

    let inner = block.inner(area);
    f.render_widget(block, area);

    if state.is_loading {
        let msg = Paragraph::new(Line::from(vec![
            Span::styled(
                "⚡ Building topology graph ",
                Style::default()
                    .fg(Theme::cyan())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "resolving ingresses, services, selectors & dependencies...",
                Style::default().fg(Theme::dim()),
            ),
        ]))
        .wrap(Wrap { trim: true });
        f.render_widget(msg, inner);
        return;
    }

    if let Some(err) = &state.error {
        let msg = Paragraph::new(vec![
            Line::from(Span::styled(
                "✖ Failed to build topology graph:",
                Theme::status_error().add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(err.clone(), Style::default().fg(Theme::fg()))),
            Line::from(""),
            Line::from(Span::styled(
                "Press <r> to retry or <Esc> to return.",
                Style::default().fg(Theme::dim()),
            )),
        ])
        .wrap(Wrap { trim: true });
        f.render_widget(msg, inner);
        return;
    }

    let Some(graph) = &state.graph else {
        let msg = Paragraph::new("No topology graph available.").wrap(Wrap { trim: true });
        f.render_widget(msg, inner);
        return;
    };

    // Gateway API kinds the graph could not read (#1089): said on a line of
    // their own above the graph, so their missing gateways and routes are not
    // taken for a cluster that has none.
    let mut inner = inner;
    if !graph.unread.is_empty() {
        // The hint first, so a long reason can never push it off the row; then
        // each source on its own wrapped line, so every one stays readable.
        let n = graph.unread.len();
        let mut lines = vec![Line::from(vec![
            Span::styled(
                format!(
                    "⚠ Could not read {n} Gateway API {}",
                    if n == 1 { "list" } else { "lists" }
                ),
                Theme::status_warn(),
            ),
            Span::styled("  — press <r> to retry", Style::default().fg(Theme::dim())),
        ])];
        lines.extend(graph.unread.iter().map(|u| {
            Line::from(Span::styled(
                format!("  {} in {}: {}", u.kind, u.namespace, u.reason),
                Style::default().fg(Theme::fg()),
            ))
        }));
        let width = inner.width.max(1) as usize;
        let wrapped: usize = lines.iter().map(|l| l.width().max(1).div_ceil(width)).sum();
        // Never more than half the view: the graph is still the point.
        let height = wrapped.min((inner.height / 2).max(1) as usize) as u16;
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(height), Constraint::Min(0)])
            .split(inner);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[0]);
        inner = rows[1];
    }

    if graph.nodes.is_empty() {
        let msg = Paragraph::new(Line::from(vec![Span::styled(
            "No workloads, services or ingresses found in this namespace scope.",
            Style::default().fg(Theme::dim()),
        )]))
        .wrap(Wrap { trim: true });
        f.render_widget(msg, inner);
        return;
    }

    // Split inner area into:
    // 1. Lanes columns (main flow)
    // 2. Bottom detail & path inspector (6-8 rows)
    let has_detail = inner.height >= 14;
    let chunks = if has_detail {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(7)])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4)])
            .split(inner)
    };

    let (connected_ids, in_edges, out_edges) = state.connected_path_node_ids();
    let sel_node_opt = state.selected_node();

    // Render lane columns
    let lane_count = state.lanes.len();
    if lane_count > 0 {
        let lane_constraints: Vec<Constraint> =
            vec![Constraint::Ratio(1, lane_count as u32); lane_count];
        let lane_areas = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(lane_constraints)
            .split(chunks[0]);

        for (lane_idx, lane_col) in state.lanes.iter().enumerate() {
            let lane_area = lane_areas[lane_idx];
            let is_lane_focused = lane_idx == state.selected_lane;

            let lane_border_color = if is_lane_focused {
                Theme::accent()
            } else {
                Theme::border()
            };

            let lane_title = format!(" {} [{}] ", lane_col.title, lane_col.node_indices.len());
            let lane_block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(lane_border_color))
                .title(Span::styled(
                    lane_title,
                    if is_lane_focused {
                        Style::default()
                            .fg(Theme::accent())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Theme::dim())
                    },
                ));

            let lane_inner = lane_block.inner(lane_area);
            f.render_widget(lane_block, lane_area);

            if lane_col.node_indices.is_empty() {
                let empty_msg =
                    Paragraph::new(Span::styled(" (none)", Style::default().fg(Theme::dim())))
                        .wrap(Wrap { trim: true });
                f.render_widget(empty_msg, lane_inner);
                continue;
            }

            // Each node card takes 3 rows:
            // ┌ Kind: Name ──┐
            // │ ● 3/3 ready  │
            // └──────────────┘
            let card_height = 4usize;
            let visible_cards = (lane_inner.height as usize) / card_height;
            let sel_in_lane = if is_lane_focused {
                state.selected_in_lane
            } else {
                0
            };

            // Compute windowed scroll for this lane
            let scroll_offset = if sel_in_lane >= visible_cards {
                sel_in_lane.saturating_sub(visible_cards.saturating_sub(1))
            } else {
                0
            };

            for (slot_idx, &node_idx) in lane_col
                .node_indices
                .iter()
                .skip(scroll_offset)
                .take(visible_cards)
                .enumerate()
            {
                let node = &graph.nodes[node_idx];
                let is_node_selected =
                    is_lane_focused && (scroll_offset + slot_idx == state.selected_in_lane);
                let is_in_path = connected_ids.contains(&node.id);

                let card_y = lane_inner.y + (slot_idx * card_height) as u16;
                let card_area = Rect {
                    x: lane_inner.x,
                    y: card_y,
                    width: lane_inner.width,
                    height: card_height as u16,
                };

                let (health_dot, health_style) = match node.health {
                    Health::Ok => ("●", Theme::status_ok()),
                    Health::Degraded => ("▲", Theme::status_warn()),
                    Health::Failing => ("✖", Theme::status_error()),
                    Health::Unknown => ("○", Theme::status_dim()),
                };

                let card_border_style = if is_node_selected {
                    Style::default()
                        .fg(Theme::sel_fg())
                        .add_modifier(Modifier::BOLD)
                } else if is_in_path {
                    Style::default().fg(Theme::cyan())
                } else {
                    Style::default().fg(Theme::dim())
                };

                let card_bg = if is_node_selected {
                    Theme::selected_row().bg.unwrap_or(Color::Reset)
                } else if is_in_path {
                    if Theme::active_palette().is_light {
                        Color::Rgb(235, 243, 250)
                    } else {
                        Color::Rgb(28, 35, 45)
                    }
                } else {
                    Color::Reset
                };

                let card_title = format!(" {} ", node.kind);
                let card_block = Block::default()
                    .borders(Borders::ALL)
                    .border_style(card_border_style)
                    .style(Style::default().bg(card_bg))
                    .title(Span::styled(
                        card_title,
                        if is_node_selected {
                            Style::default()
                                .fg(Theme::sel_fg())
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(Theme::dim())
                        },
                    ));

                let card_inner = card_block.inner(card_area);
                f.render_widget(card_block, card_area);

                // Line 1: Name and optional path marker
                let path_marker = if is_node_selected {
                    "▶ "
                } else if is_in_path {
                    "⚡ "
                } else {
                    ""
                };

                let name_line = Line::from(vec![
                    Span::styled(
                        path_marker,
                        if is_node_selected {
                            Style::default().fg(Theme::accent())
                        } else {
                            Style::default().fg(Theme::cyan())
                        },
                    ),
                    Span::styled(
                        crate::views::sanitize_span_text(&node.name),
                        if is_node_selected {
                            Style::default()
                                .fg(Theme::sel_fg())
                                .add_modifier(Modifier::BOLD)
                        } else if is_in_path {
                            Style::default()
                                .fg(Theme::fg())
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(Theme::fg())
                        },
                    ),
                ]);

                // Line 2: Health dot + detail (e.g. 3/3 ready, :80 -> :8080)
                let detail_text = if !node.detail.is_empty() {
                    format!(" {}", node.detail)
                } else if let (Some(r), Some(d)) = (node.ready, node.desired) {
                    format!(" {}/{} ready", r, d)
                } else {
                    String::new()
                };

                let status_line = Line::from(vec![
                    Span::styled(format!("{} ", health_dot), health_style),
                    Span::styled(
                        crate::views::sanitize_span_text(&detail_text),
                        Style::default().fg(Theme::dim()),
                    ),
                ]);

                let card_content =
                    Paragraph::new(vec![name_line, status_line]).wrap(Wrap { trim: true });
                f.render_widget(card_content, card_inner);
            }
        }
    }

    // Render Bottom Detail & Path Inspector
    if has_detail && chunks.len() > 1 {
        let inspector_area = chunks[1];
        let inspector_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Theme::border_focus()))
            .title(Span::styled(
                " Flow & Dependency Inspector ",
                Theme::title(),
            ));

        let inspector_inner = inspector_block.inner(inspector_area);
        f.render_widget(inspector_block, inspector_area);

        if let Some(node) = sel_node_opt {
            let (health_label, health_style) = match node.health {
                Health::Ok => ("Ok", Theme::status_ok()),
                Health::Degraded => ("Degraded", Theme::status_warn()),
                Health::Failing => ("Failing", Theme::status_error()),
                Health::Unknown => ("Unknown", Theme::status_dim()),
            };

            let ready_str = if let (Some(r), Some(d)) = (node.ready, node.desired) {
                format!("  Replicas: {}/{} ready", r, d)
            } else if !node.detail.is_empty() {
                format!("  Config: {}", node.detail)
            } else {
                String::new()
            };

            // Format line 1: Target Identity & Health
            let l1 = Line::from(vec![
                Span::styled(" Selected: ", Style::default().fg(Theme::dim())),
                Span::styled(
                    format!("[{}] ", node.kind),
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{} ", node.name),
                    Style::default()
                        .fg(Theme::sel_fg())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("({})", node.namespace),
                    Style::default().fg(Theme::dim()),
                ),
                Span::styled("   Health: ", Style::default().fg(Theme::dim())),
                Span::styled(
                    format!("● {}", health_label),
                    health_style.add_modifier(Modifier::BOLD),
                ),
                Span::styled(ready_str, Style::default().fg(Theme::fg())),
            ]);

            // Format line 2: Incoming Routes / Sources
            let in_summary = if in_edges.is_empty() {
                "none (direct entry point)".to_string()
            } else {
                in_edges
                    .iter()
                    .map(|e| {
                        let name = e.from.split('/').nth(2).unwrap_or(&e.from);
                        let prov = match e.provenance {
                            Provenance::Topology => "API",
                            Provenance::Declared => "Config",
                            Provenance::Allowed => "Policy",
                            Provenance::Observed => "Observed",
                        };
                        format!("{} ──► [{} ({})]", name, node.name, prov)
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };

            let l2 = Line::from(vec![
                Span::styled(
                    " Incoming: ",
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    crate::views::sanitize_span_text(&in_summary),
                    Style::default().fg(Theme::fg()),
                ),
            ]);

            // Format line 3: Outgoing Dependencies / Backings
            let out_summary = if out_edges.is_empty() {
                "none (leaf workload)".to_string()
            } else {
                out_edges
                    .iter()
                    .map(|e| {
                        let target = e.to.split('/').nth(2).unwrap_or(&e.to);
                        let prov = match e.provenance {
                            Provenance::Topology => "API",
                            Provenance::Declared => "Config",
                            Provenance::Allowed => "Policy",
                            Provenance::Observed => "Observed",
                        };
                        let detail = if !e.detail.is_empty() {
                            format!(" ({})", e.detail)
                        } else {
                            String::new()
                        };
                        format!("{} ──► {}{} [{}]", node.name, target, detail, prov)
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };

            let l3 = Line::from(vec![
                Span::styled(
                    " Outgoing: ",
                    Style::default()
                        .fg(Theme::green())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    crate::views::sanitize_span_text(&out_summary),
                    Style::default().fg(Theme::fg()),
                ),
            ]);

            let inspector_content = Paragraph::new(vec![l1, l2, l3]).wrap(Wrap { trim: true });
            f.render_widget(inspector_content, inspector_inner);
        } else {
            let msg = Paragraph::new(Span::styled(
                "Select a node above to inspect its traffic path and dependencies.",
                Style::default().fg(Theme::dim()),
            ))
            .wrap(Wrap { trim: true });
            f.render_widget(msg, inspector_inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_graph() -> TopologyGraphOut {
        let nodes = vec![
            TopologyNode {
                id: "Ingress/prod/web-ingress".to_string(),
                kind: "Ingress".to_string(),
                name: "web-ingress".to_string(),
                namespace: "prod".to_string(),
                lane: Lane::Route,
                detail: ":80, :443".to_string(),
                ready: None,
                desired: None,
                health: Health::Ok,
            },
            TopologyNode {
                id: "Service/prod/checkout-svc".to_string(),
                kind: "Service".to_string(),
                name: "checkout-svc".to_string(),
                namespace: "prod".to_string(),
                lane: Lane::Service,
                detail: ":80 -> :8080".to_string(),
                ready: None,
                desired: None,
                health: Health::Ok,
            },
            TopologyNode {
                id: "Deployment/prod/checkout-api".to_string(),
                kind: "Deployment".to_string(),
                name: "checkout-api".to_string(),
                namespace: "prod".to_string(),
                lane: Lane::Workload,
                detail: "3/3 ready".to_string(),
                ready: Some(3),
                desired: Some(3),
                health: Health::Ok,
            },
            TopologyNode {
                id: "External//postgres-primary:5432".to_string(),
                kind: "External".to_string(),
                name: "postgres-primary:5432".to_string(),
                namespace: String::new(),
                lane: Lane::External,
                detail: "postgres-primary:5432".to_string(),
                ready: None,
                desired: None,
                health: Health::Ok,
            },
        ];

        let edges = vec![
            TopologyEdge {
                from: "Ingress/prod/web-ingress".to_string(),
                to: "Service/prod/checkout-svc".to_string(),
                kind: EdgeKind::Routes,
                provenance: Provenance::Topology,
                detail: String::new(),
                weight: None,
                unit: None,
                health: Health::Ok,
            },
            TopologyEdge {
                from: "Service/prod/checkout-svc".to_string(),
                to: "Deployment/prod/checkout-api".to_string(),
                kind: EdgeKind::Routes,
                provenance: Provenance::Topology,
                detail: String::new(),
                weight: None,
                unit: None,
                health: Health::Ok,
            },
            TopologyEdge {
                from: "Deployment/prod/checkout-api".to_string(),
                to: "External//postgres-primary:5432".to_string(),
                kind: EdgeKind::Calls,
                provenance: Provenance::Declared,
                detail: String::new(),
                weight: None,
                unit: None,
                health: Health::Ok,
            },
        ];

        TopologyGraphOut {
            nodes,
            edges,
            probe: None,
            unread: Vec::new(),
        }
    }

    /// What the view draws at 120x30, as one string.
    fn drawn(state: &TopologyViewState) -> String {
        use ratatui::{backend::TestBackend, Terminal};
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|f| render_topology_view(f, f.area(), state))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    fn crd(group: &str, version: &str, kind: &str) -> crate::commands::CrdMeta {
        serde_json::from_value(serde_json::json!({
            "crd_name": format!("{}s.{group}", kind.to_lowercase()), "group": group, "version": version,
            "kind": kind, "plural": format!("{}s", kind.to_lowercase()), "singular": kind.to_lowercase(),
            "namespaced": true, "short_names": [],
        }))
        .unwrap()
    }

    #[test]
    fn a_gateway_api_node_opens_in_its_own_group_not_a_same_named_kind() {
        // acme.io sorts first; a bare "Gateway" would resolve to it (#1089).
        let crds = vec![
            crd("acme.io", "v1", "Gateway"),
            crd("gateway.networking.k8s.io", "v1beta1", "Gateway"),
            crd("gateway.networking.k8s.io", "v1beta1", "HTTPRoute"),
        ];
        let node = |kind: &str, lane| TopologyNode {
            id: format!("{kind}/shop/edge"),
            kind: kind.to_string(),
            name: "edge".to_string(),
            namespace: "shop".to_string(),
            lane,
            detail: String::new(),
            ready: None,
            desired: None,
            health: Health::Ok,
        };
        assert_eq!(
            pinned_api_version(&node("Gateway", Lane::Gateway), &crds).as_deref(),
            Some("gateway.networking.k8s.io/v1beta1")
        );
        assert_eq!(
            pinned_api_version(&node("HTTPRoute", Lane::Route), &crds).as_deref(),
            Some("gateway.networking.k8s.io/v1beta1")
        );
        // Not discovered yet: still the Gateway API's, at its stable version.
        assert_eq!(
            pinned_api_version(&node("GRPCRoute", Lane::Route), &crds).as_deref(),
            Some("gateway.networking.k8s.io/v1")
        );
        // Everything else keeps the built-in lookup.
        assert_eq!(
            pinned_api_version(&node("Ingress", Lane::Route), &crds),
            None
        );
        assert_eq!(
            pinned_api_version(&node("Service", Lane::Service), &crds),
            None
        );
    }

    #[test]
    fn gateway_api_kinds_it_could_not_read_are_said_not_left_out() {
        // AGENTS.md: a failed read must not pass for "there are none" (#1089).
        let unread = vec![srelens_kube::topology::UnreadSource {
            namespace: "shop".to_string(),
            kind: "HTTPRoute".to_string(),
            reason: "forbidden".to_string(),
        }];
        let mut with_nodes = TopologyViewState::new(vec!["shop".to_string()]);
        with_nodes.set_graph(TopologyGraphOut {
            unread: unread.clone(),
            ..sample_graph()
        });
        let screen = drawn(&with_nodes);
        assert!(screen.contains("HTTPRoute in shop: forbidden"), "{screen}");
        assert!(screen.contains("<r> to retry"), "{screen}");

        // A real permission error is longer than a row: the retry hint and
        // every later kind must still be on screen.
        let long = "httproutes.gateway.networking.k8s.io is forbidden: User \"system:serviceaccount:team:reader\" cannot list resource \"httproutes\" in API group \"gateway.networking.k8s.io\" in the namespace \"shop\"";
        let mut wordy = TopologyViewState::new(vec!["shop".to_string()]);
        wordy.set_graph(TopologyGraphOut {
            unread: vec![
                srelens_kube::topology::UnreadSource {
                    namespace: "shop".into(),
                    kind: "HTTPRoute".into(),
                    reason: long.into(),
                },
                srelens_kube::topology::UnreadSource {
                    namespace: "shop".into(),
                    kind: "GRPCRoute".into(),
                    reason: "timed out".into(),
                },
            ],
            ..sample_graph()
        });
        let screen = drawn(&wordy);
        assert!(screen.contains("<r> to retry"), "{screen}");
        assert!(screen.contains("GRPCRoute in shop: timed out"), "{screen}");

        // Nothing else drawn is still not "nothing found".
        let mut empty = TopologyViewState::new(vec!["shop".to_string()]);
        empty.set_graph(TopologyGraphOut {
            nodes: vec![],
            edges: vec![],
            probe: None,
            unread,
        });
        let screen = drawn(&empty);
        assert!(screen.contains("HTTPRoute in shop: forbidden"), "{screen}");
        assert!(screen.contains("<r> to retry"), "{screen}");
    }

    #[test]
    fn gateways_get_a_lane_of_their_own_ahead_of_routes() {
        // #1089: a shared backend now sends Gateway nodes; a lane left out of
        // the fixed list was never drawn, and Gateway→Route edges dangled.
        let mut graph = sample_graph();
        graph.nodes.push(TopologyNode {
            id: "Gateway/prod/edge".to_string(),
            kind: "Gateway".to_string(),
            name: "edge".to_string(),
            namespace: "prod".to_string(),
            lane: Lane::Gateway,
            detail: "HTTP:80".to_string(),
            ready: None,
            desired: None,
            health: Health::Ok,
        });
        let mut state = TopologyViewState::new(vec!["prod".to_string()]);
        state.set_graph(graph);
        assert_eq!(state.lanes[0].lane, Lane::Gateway);
        assert_eq!(state.lanes[0].title, "GATEWAYS");
        assert_eq!(state.lanes[0].node_indices.len(), 1);
        assert_eq!(state.lanes[1].lane, Lane::Route);

        // No gateways, no empty column.
        let mut plain = TopologyViewState::new(vec!["prod".to_string()]);
        plain.set_graph(sample_graph());
        assert!(plain.lanes.iter().all(|l| l.lane != Lane::Gateway));
    }

    #[test]
    fn test_topology_state_lanes_and_path_tracing() {
        let mut state = TopologyViewState::new(vec!["prod".to_string()]);
        state.set_graph(sample_graph());

        // Verify 4 lanes categorized correctly
        assert_eq!(state.lanes.len(), 4);
        assert_eq!(state.lanes[0].lane, Lane::Route);
        assert_eq!(state.lanes[1].lane, Lane::Service);
        assert_eq!(state.lanes[2].lane, Lane::Workload);
        assert_eq!(state.lanes[3].lane, Lane::External);

        // Auto-selects Workloads lane
        assert_eq!(state.selected_lane, 2);
        let sel = state.selected_node().expect("selected node");
        assert_eq!(sel.name, "checkout-api");

        // Verify connected path tracing:
        // checkout-api connects upstream to checkout-svc and web-ingress, and downstream to postgres-primary
        let (connected_ids, in_edges, out_edges) = state.connected_path_node_ids();
        assert_eq!(connected_ids.len(), 4);
        assert!(connected_ids.contains("Ingress/prod/web-ingress"));
        assert!(connected_ids.contains("Service/prod/checkout-svc"));
        assert!(connected_ids.contains("Deployment/prod/checkout-api"));
        assert!(connected_ids.contains("External//postgres-primary:5432"));

        assert_eq!(in_edges.len(), 1);
        assert_eq!(in_edges[0].from, "Service/prod/checkout-svc");

        assert_eq!(out_edges.len(), 1);
        assert_eq!(out_edges[0].to, "External//postgres-primary:5432");

        // Test navigation
        state.select_next_lane();
        assert_eq!(state.selected_lane, 3); // Moves to External
        assert_eq!(state.selected_node().unwrap().name, "postgres-primary:5432");

        state.select_prev_lane();
        assert_eq!(state.selected_lane, 2); // Moves back to Workloads

        // Test node selection within lane
        state.select_next_node();
        state.select_prev_node();
        state.select_last_node();
        state.select_first_node();
        assert_eq!(state.selected_in_lane, 0);

        // Test empty / None edge cases
        let empty_state = TopologyViewState::new(vec![]);
        let (conn, in_e, out_e) = empty_state.connected_path_node_ids();
        assert!(conn.is_empty());
        assert!(in_e.is_empty());
        assert!(out_e.is_empty());

        let mut error_state = TopologyViewState::new(vec!["test".to_string()]);
        error_state.set_error("Connection refused".to_string());
        assert_eq!(error_state.error, Some("Connection refused".to_string()));
        assert!(!error_state.is_loading);
    }

    #[test]
    fn test_render_topology_view_states_and_branches() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        // 1. Loading state
        let loading_state = TopologyViewState::new(vec!["prod".to_string()]);
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &loading_state);
            })
            .unwrap();

        // 2. Error state
        let mut error_state = TopologyViewState::new(vec!["prod".to_string()]);
        error_state.set_error("Cluster timeout".to_string());
        terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &error_state);
            })
            .unwrap();

        // 3. No graph
        let mut no_graph = TopologyViewState::new(vec!["prod".to_string()]);
        no_graph.is_loading = false;
        terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &no_graph);
            })
            .unwrap();

        // 4. Empty graph
        let mut empty_graph = TopologyViewState::new(vec![]);
        empty_graph.set_graph(TopologyGraphOut {
            nodes: vec![],
            edges: vec![],
            probe: None,
            unread: Vec::new(),
        });
        terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &empty_graph);
            })
            .unwrap();

        // 5. Populated graph with all health variants and replica lane
        let mut full_state =
            TopologyViewState::new(vec!["prod".to_string(), "staging".to_string()]);
        let mut graph = sample_graph();
        // Add a ReplicaSet node to exercise the Revisions lane
        graph.nodes.push(TopologyNode {
            id: "ReplicaSet/prod/checkout-api-rs1".to_string(),
            kind: "ReplicaSet".to_string(),
            name: "checkout-api-rs1".to_string(),
            namespace: "prod".to_string(),
            lane: Lane::ReplicaSet,
            detail: String::new(),
            ready: Some(3),
            desired: Some(3),
            health: Health::Degraded,
        });
        // Add another node with Health::Failing and another with Health::Unknown
        graph.nodes.push(TopologyNode {
            id: "Deployment/prod/failing-worker".to_string(),
            kind: "Deployment".to_string(),
            name: "failing-worker".to_string(),
            namespace: "prod".to_string(),
            lane: Lane::Workload,
            detail: "CrashLoopBackOff".to_string(),
            ready: Some(0),
            desired: Some(2),
            health: Health::Failing,
        });
        graph.nodes.push(TopologyNode {
            id: "Deployment/prod/unknown-svc".to_string(),
            kind: "Deployment".to_string(),
            name: "unknown-svc".to_string(),
            namespace: "prod".to_string(),
            lane: Lane::Workload,
            detail: String::new(),
            ready: None,
            desired: None,
            health: Health::Unknown,
        });
        // Add edges with Provenance::Allowed and Observed
        graph.edges.push(TopologyEdge {
            from: "Deployment/prod/checkout-api".to_string(),
            to: "Deployment/prod/failing-worker".to_string(),
            kind: EdgeKind::Calls,
            provenance: Provenance::Allowed,
            detail: "internal-rpc".to_string(),
            weight: None,
            unit: None,
            health: Health::Degraded,
        });
        graph.edges.push(TopologyEdge {
            from: "Deployment/prod/unknown-svc".to_string(),
            to: "Deployment/prod/checkout-api".to_string(),
            kind: EdgeKind::Calls,
            provenance: Provenance::Observed,
            detail: String::new(),
            weight: None,
            unit: None,
            health: Health::Ok,
        });
        full_state.set_graph(graph);

        // Render with full detail (height >= 14)
        terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &full_state);
            })
            .unwrap();

        // Render with small height (height < 14) to test no-detail branch
        let small_backend = TestBackend::new(100, 10);
        let mut small_terminal = Terminal::new(small_backend).unwrap();
        small_terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &full_state);
            })
            .unwrap();

        // Test scrolling inside a lane with many nodes
        let mut scroll_state = TopologyViewState::new(vec!["prod".to_string()]);
        let mut many_nodes_graph = TopologyGraphOut {
            nodes: Vec::new(),
            edges: Vec::new(),
            probe: None,
            unread: Vec::new(),
        };
        for i in 0..15 {
            many_nodes_graph.nodes.push(TopologyNode {
                id: format!("Deployment/prod/app-{}", i),
                kind: "Deployment".to_string(),
                name: format!("app-{}", i),
                namespace: "prod".to_string(),
                lane: Lane::Workload,
                detail: format!("{}/1 ready", i),
                ready: Some(i),
                desired: Some(1),
                health: Health::Ok,
            });
        }
        scroll_state.set_graph(many_nodes_graph);
        // Select deep node to trigger scrolling logic
        scroll_state.selected_in_lane = 10;
        terminal
            .draw(|f| {
                render_topology_view(f, f.area(), &scroll_state);
            })
            .unwrap();
    }
}
