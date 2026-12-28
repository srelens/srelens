use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};

use crate::theme::Theme;

#[derive(Debug, Clone, PartialEq)]
pub struct ContextChipInfo {
    pub name: String,
    pub is_current: bool,
    pub is_local: bool,
    pub index: usize,
}

/// The unread-alert badge at the right edge of the header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlertBadge {
    pub count: usize,
    /// At least one unread alert is an error: red instead of yellow.
    pub has_error: bool,
}

pub struct HeaderProps<'a> {
    pub context: &'a str,
    pub cluster: &'a str,
    pub server: &'a str,
    pub namespace: &'a str,
    pub version: &'a str,
    pub node_count: usize,
    pub pod_count: usize,
    pub is_connected: bool,
    pub active_view_name: &'a str,
    pub contexts: &'a [ContextChipInfo],
    pub context_chip_rects: Option<&'a std::cell::RefCell<Vec<(Rect, String)>>>,
    pub update_available: Option<&'a str>,
    pub alert_badge: AlertBadge,
}

pub fn render_header(f: &mut Frame, area: Rect, props: HeaderProps) {
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(Theme::border()));

    let inner = block.inner(area);
    f.render_widget(block, area);

    if let Some(rects) = props.context_chip_rects {
        rects.borrow_mut().clear();
    }

    let header_style = Theme::header_style();

    if inner.height >= 2 {
        let v_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Row 0: Brand | Context Hotbar Chips | Stats
                Constraint::Length(1), // Row 1: Active Ctx / NS / View | Hints
            ])
            .split(inner);

        // Prepare Brand spans based on HeaderStyle
        let brand_spans = match header_style {
            crate::theme::HeaderStyle::FinoTime => {
                let mut s = vec![
                    Span::styled("╭─[ ", Style::default().fg(Theme::dim())),
                    Span::styled(
                        "SRELENS",
                        Style::default()
                            .fg(Theme::accent())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" ]", Style::default().fg(Theme::dim())),
                ];
                if Theme::show_live_clock() {
                    let time_str = chrono::Local::now().format("%H:%M:%S").to_string();
                    s.push(Span::styled("──[ ", Style::default().fg(Theme::dim())));
                    s.push(Span::styled(time_str, Style::default().fg(Theme::cyan())));
                    s.push(Span::styled(" ]", Style::default().fg(Theme::dim())));
                }
                s
            }
            crate::theme::HeaderStyle::Minimal => vec![Span::styled(
                "SRELENS",
                Style::default()
                    .fg(Theme::accent())
                    .add_modifier(Modifier::BOLD),
            )],
            crate::theme::HeaderStyle::TurboVision => {
                let mut s = vec![
                    Span::styled(
                        "╔═[ ",
                        Style::default()
                            .fg(Theme::accent())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "SRELENS: CONTROL",
                        Style::default()
                            .fg(Theme::fg())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        " ]═",
                        Style::default()
                            .fg(Theme::accent())
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if Theme::show_live_clock() {
                    let time_str = chrono::Local::now().format("%H:%M:%S").to_string();
                    s.push(Span::styled("═[ ", Style::default().fg(Theme::accent())));
                    s.push(Span::styled(
                        time_str,
                        Style::default()
                            .fg(Theme::cyan())
                            .add_modifier(Modifier::BOLD),
                    ));
                    s.push(Span::styled(" ]═", Style::default().fg(Theme::accent())));
                }
                s
            }
            crate::theme::HeaderStyle::NocDeck => {
                let mut s = vec![
                    Span::styled(
                        "◈ ",
                        Style::default()
                            .fg(Theme::cyan())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "SRELENS // NOC",
                        Style::default()
                            .fg(Theme::fg())
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if Theme::show_live_clock() {
                    let time_str = chrono::Utc::now().format("%H:%M:%S UTC").to_string();
                    s.push(Span::styled("  │  ", Style::default().fg(Theme::border())));
                    s.push(Span::styled(time_str, Style::default().fg(Theme::cyan())));
                }
                s
            }
            crate::theme::HeaderStyle::Standard => vec![
                Span::styled(Theme::brand_icon(), Style::default().fg(Theme::yellow())),
                Span::styled(
                    "SRELENS",
                    Style::default()
                        .fg(Theme::accent())
                        .add_modifier(Modifier::BOLD),
                ),
            ],
        };

        let brand_line = Line::from(brand_spans);
        let brand_w =
            (unicode_width::UnicodeWidthStr::width(brand_line.to_string().as_str()) as u16).max(9);
        let stats_line = build_stats_line(&props);
        let stats_line_w =
            unicode_width::UnicodeWidthStr::width(stats_line.to_string().as_str()) as u16;
        let base_stats_w = if header_style == crate::theme::HeaderStyle::FinoTime
            || header_style == crate::theme::HeaderStyle::TurboVision
            || header_style == crate::theme::HeaderStyle::NocDeck
        {
            44
        } else {
            34
        };
        let update_extra = if props.update_available.is_some() {
            if header_style == crate::theme::HeaderStyle::FinoTime
                || header_style == crate::theme::HeaderStyle::TurboVision
                || header_style == crate::theme::HeaderStyle::NocDeck
            {
                24
            } else {
                20
            }
        } else {
            0
        };
        let stats_w = stats_line_w.max(base_stats_w + update_extra);

        // Row 0:
        let r0_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(brand_w + 1), // Brand
                Constraint::Min(20),             // Context Hotbar Chips
                Constraint::Length(stats_w),     // Stats
            ])
            .split(v_rows[0]);

        f.render_widget(Paragraph::new(brand_line), r0_chunks[0]);

        // Contexts Hotbar
        render_context_chips(f, r0_chunks[1], props.contexts, props.context_chip_rects);

        // Stats
        render_stats(f, r0_chunks[2], stats_line);

        // Row 1: Active context details & navigation hints
        let hints_w = if inner.width >= 95 { 38 } else { 0 };
        let r1_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(35),         // Active Ctx / NS / View
                Constraint::Length(hints_w), // Hints
            ])
            .split(v_rows[1]);

        let ns_display = if props.namespace.is_empty() {
            "all"
        } else {
            props.namespace
        };

        let active_ctx_color = Theme::context_color(
            props.context,
            props
                .contexts
                .iter()
                .find(|c| c.name == props.context)
                .map(|c| c.is_local)
                .unwrap_or(false),
        );

        let active_line = match header_style {
            crate::theme::HeaderStyle::FinoTime => Line::from(vec![
                Span::styled("╰─[ ", Style::default().fg(Theme::dim())),
                Span::styled("ctx: ", Theme::header_label()),
                Span::styled(
                    props.context,
                    Style::default()
                        .fg(active_ctx_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ]──[ ", Style::default().fg(Theme::dim())),
                Span::styled("ns: ", Theme::header_label()),
                Span::styled(
                    ns_display,
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ]──[ ", Style::default().fg(Theme::dim())),
                Span::styled("view: ", Theme::header_label()),
                Span::styled(
                    props.active_view_name,
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ]", Style::default().fg(Theme::dim())),
            ]),
            crate::theme::HeaderStyle::Minimal => Line::from(vec![
                Span::styled("ctx: ", Theme::header_label()),
                Span::styled(
                    props.context,
                    Style::default()
                        .fg(active_ctx_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled("ns: ", Theme::header_label()),
                Span::styled(
                    format!("[{}]", ns_display),
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled("view: ", Theme::header_label()),
                Span::styled(
                    props.active_view_name,
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            crate::theme::HeaderStyle::TurboVision => Line::from(vec![
                Span::styled("╔═[ ", Style::default().fg(Theme::accent())),
                Span::styled("CTX: ", Theme::header_label()),
                Span::styled(
                    props.context,
                    Style::default()
                        .fg(active_ctx_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ]═[ ", Style::default().fg(Theme::accent())),
                Span::styled("NS: ", Theme::header_label()),
                Span::styled(
                    ns_display,
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ]═[ ", Style::default().fg(Theme::accent())),
                Span::styled("VIEW: ", Theme::header_label()),
                Span::styled(
                    props.active_view_name,
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ]═", Style::default().fg(Theme::accent())),
            ]),
            crate::theme::HeaderStyle::NocDeck => Line::from(vec![
                Span::styled("TARGET: ", Theme::header_label()),
                Span::styled(
                    props.context,
                    Style::default()
                        .fg(active_ctx_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  //  NS: ", Theme::header_label()),
                Span::styled(
                    ns_display.to_uppercase(),
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  //  SURFACE: ", Theme::header_label()),
                Span::styled(
                    props.active_view_name.to_uppercase(),
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            crate::theme::HeaderStyle::Standard => Line::from(vec![
                Span::styled("Ctx: ", Theme::header_label()),
                Span::styled(
                    props.context,
                    Style::default()
                        .fg(active_ctx_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled("NS: ", Theme::header_label()),
                Span::styled(
                    format!("[{}]", ns_display),
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled("View: ", Theme::header_label()),
                Span::styled(
                    props.active_view_name,
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
        };
        f.render_widget(Paragraph::new(active_line), r1_chunks[0]);

        if hints_w > 0 {
            let hints_line = Line::from(vec![
                Span::styled(
                    "<:ctx>",
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" All Ctx  ", Theme::header_label()),
                Span::styled(
                    "<F1-F10>",
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Hotkeys  ", Theme::header_label()),
                Span::styled(
                    "<?>",
                    Style::default()
                        .fg(Theme::cyan())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Help", Theme::header_label()),
            ]);
            f.render_widget(
                Paragraph::new(hints_line).alignment(ratatui::layout::Alignment::Right),
                r1_chunks[1],
            );
        }
    } else {
        // Fallback for compact single-row header
        let stats_line = build_stats_line(&props);
        let stats_line_w =
            unicode_width::UnicodeWidthStr::width(stats_line.to_string().as_str()) as u16;
        let stats_w = stats_line_w.max(if props.update_available.is_some() {
            34 + 20
        } else {
            34
        });
        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(11),
                Constraint::Min(25),
                Constraint::Length(stats_w),
            ])
            .split(inner);

        let brand = Paragraph::new(Line::from(vec![
            Span::styled(Theme::brand_icon(), Style::default().fg(Theme::yellow())),
            Span::styled(
                "SRELENS",
                Style::default()
                    .fg(Theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        f.render_widget(brand, chunks[0]);

        let ns_display = if props.namespace.is_empty() {
            "all"
        } else {
            props.namespace
        };
        let active_ctx_color = Theme::context_color(props.context, false);
        let cluster_line = Line::from(vec![
            Span::styled("Ctx: ", Theme::header_label()),
            Span::styled(
                props.context,
                Style::default()
                    .fg(active_ctx_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled("NS: ", Theme::header_label()),
            Span::styled(
                format!("[{}]", ns_display),
                Style::default()
                    .fg(Theme::cyan())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled("View: ", Theme::header_label()),
            Span::styled(
                props.active_view_name,
                Style::default()
                    .fg(Theme::yellow())
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        f.render_widget(Paragraph::new(cluster_line), chunks[1]);
        render_stats(f, chunks[2], stats_line);
    }
}

/// The stats line with the alert badge on its right edge, where it stays put
/// as the other numbers change width.
pub fn build_stats_line(props: &HeaderProps) -> Line<'static> {
    let mut line = build_stats_core(props);
    let AlertBadge { count, has_error } = props.alert_badge;
    if count > 0 {
        let shown = if count > 99 {
            "99+".to_string()
        } else {
            count.to_string()
        };
        let bg = if has_error { Theme::red() } else { Theme::yellow() };
        line.spans.push(Span::raw("  "));
        line.spans.push(Span::styled(
            format!(" ! {shown} "),
            Style::default()
                .bg(bg)
                .fg(ratatui::style::Color::Black)
                .add_modifier(Modifier::BOLD),
        ));
    }
    line
}

fn build_stats_core(props: &HeaderProps) -> Line<'static> {
    let header_style = Theme::header_style();
    let bullet = Theme::bullet_glyph();
    let status_color = if props.is_connected {
        Theme::green()
    } else {
        Theme::red()
    };

    let version_clean = if props.version.starts_with('v') {
        props.version.to_string()
    } else if props.version.contains('.') {
        format!("v{}", props.version)
    } else {
        props.version.to_string()
    };

    match header_style {
        crate::theme::HeaderStyle::FinoTime => {
            let mut spans = vec![
                Span::styled("[ ", Style::default().fg(Theme::dim())),
                Span::styled(format!("{} ", bullet), Style::default().fg(status_color)),
                Span::styled(version_clean, Theme::header_label()),
                Span::styled(" ]──[ ", Style::default().fg(Theme::dim())),
                Span::styled("nodes: ", Theme::header_label()),
                Span::styled(format!("{}", props.node_count), Theme::header_val()),
                Span::styled(" ]──[ ", Style::default().fg(Theme::dim())),
                Span::styled("pods: ", Theme::header_label()),
                Span::styled(format!("{}", props.pod_count), Theme::header_val()),
                Span::styled(" ]", Style::default().fg(Theme::dim())),
            ];
            if let Some(upd) = props.update_available {
                let tag = if upd.starts_with('v') {
                    upd.to_string()
                } else {
                    format!("v{}", upd)
                };
                spans.push(Span::styled("──[ ", Style::default().fg(Theme::dim())));
                spans.push(Span::styled(
                    "▲ ",
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!("Update: {}", tag),
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(" ]", Style::default().fg(Theme::dim())));
            }
            Line::from(spans)
        }
        crate::theme::HeaderStyle::Minimal => {
            let mut spans = vec![
                Span::styled(format!("{} ", bullet), Style::default().fg(status_color)),
                Span::styled(format!("{} ", version_clean), Theme::header_label()),
                Span::styled(format!("{} nodes  ", props.node_count), Theme::header_val()),
                Span::styled(format!("{} pods", props.pod_count), Theme::header_val()),
            ];
            if let Some(upd) = props.update_available {
                let tag = if upd.starts_with('v') {
                    upd.to_string()
                } else {
                    format!("v{}", upd)
                };
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    "▲ ",
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!("Update: {}", tag),
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        }
        crate::theme::HeaderStyle::TurboVision => {
            let conn_status = if props.is_connected {
                "ONLINE"
            } else {
                "OFFLINE"
            };
            let mut spans = vec![
                Span::styled("[ ", Style::default().fg(Theme::accent())),
                Span::styled(format!("{} ", bullet), Style::default().fg(status_color)),
                Span::styled(
                    format!("{} {}", conn_status, version_clean),
                    Theme::header_label(),
                ),
                Span::styled(" ]═[ ", Style::default().fg(Theme::accent())),
                Span::styled("NODES: ", Theme::header_label()),
                Span::styled(format!("{}", props.node_count), Theme::header_val()),
                Span::styled(" ]═[ ", Style::default().fg(Theme::accent())),
                Span::styled("PODS: ", Theme::header_label()),
                Span::styled(format!("{}", props.pod_count), Theme::header_val()),
                Span::styled(" ]", Style::default().fg(Theme::accent())),
            ];
            if let Some(upd) = props.update_available {
                let tag = if upd.starts_with('v') {
                    upd.to_string()
                } else {
                    format!("v{}", upd)
                };
                spans.push(Span::styled("═[ ", Style::default().fg(Theme::accent())));
                spans.push(Span::styled(
                    "▲ ",
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!("Update: {}", tag),
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(" ]", Style::default().fg(Theme::accent())));
            }
            Line::from(spans)
        }
        crate::theme::HeaderStyle::NocDeck => {
            let conn_status = if props.is_connected {
                "ONLINE"
            } else {
                "OFFLINE"
            };
            let mut spans = vec![
                Span::styled(format!("{} ", bullet), Style::default().fg(status_color)),
                Span::styled(
                    format!("{} // {}  │  ", conn_status, version_clean),
                    Theme::header_label(),
                ),
                Span::styled("NODES: ", Theme::header_label()),
                Span::styled(format!("{}  │  ", props.node_count), Theme::header_val()),
                Span::styled("PODS: ", Theme::header_label()),
                Span::styled(format!("{}", props.pod_count), Theme::header_val()),
            ];
            if let Some(upd) = props.update_available {
                let tag = if upd.starts_with('v') {
                    upd.to_string()
                } else {
                    format!("v{}", upd)
                };
                spans.push(Span::raw("  │  "));
                spans.push(Span::styled(
                    format!("UPDATE AVAILABLE: {}", tag),
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        }
        crate::theme::HeaderStyle::Standard => {
            let mut spans = vec![
                Span::styled(format!("{} ", bullet), Style::default().fg(status_color)),
                Span::styled(format!("{} ", version_clean), Theme::header_label()),
                Span::styled("Nodes: ", Theme::header_label()),
                Span::styled(format!("{} ", props.node_count), Theme::header_val()),
                Span::styled("Pods: ", Theme::header_label()),
                Span::styled(format!("{}", props.pod_count), Theme::header_val()),
            ];
            if let Some(upd) = props.update_available {
                let tag = if upd.starts_with('v') {
                    upd.to_string()
                } else {
                    format!("v{}", upd)
                };
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    "▲ ",
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!("Update: {}", tag),
                    Style::default()
                        .fg(Theme::yellow())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        }
    }
}

fn render_stats(f: &mut Frame, area: Rect, stats_line: Line) {
    f.render_widget(
        Paragraph::new(stats_line).alignment(ratatui::layout::Alignment::Right),
        area,
    );
}

fn render_context_chips(
    f: &mut Frame,
    area: Rect,
    contexts: &[ContextChipInfo],
    rects: Option<&std::cell::RefCell<Vec<(Rect, String)>>>,
) {
    if contexts.is_empty() || area.width < 5 {
        return;
    }

    let mut spans = Vec::new();
    let mut current_col: u16 = area.x;
    let max_x = area.x + area.width;

    for (idx, ctx) in contexts.iter().enumerate() {
        let color = Theme::context_color(&ctx.name, ctx.is_local);
        let chip_label = if ctx.is_current {
            format!("[● {}: {}]", ctx.index, ctx.name)
        } else {
            format!("[{}: {}]", ctx.index, ctx.name)
        };

        let chip_w = unicode_width::UnicodeWidthStr::width(chip_label.as_str()) as u16;

        if current_col + chip_w > max_x {
            let remaining = contexts.len().saturating_sub(idx);
            let overflow_label = format!("[+{} (:ctx)]", remaining);
            let overflow_w = unicode_width::UnicodeWidthStr::width(overflow_label.as_str()) as u16;
            if current_col + overflow_w <= max_x {
                if let Some(r) = rects {
                    r.borrow_mut().push((
                        Rect {
                            x: current_col,
                            y: area.y,
                            width: overflow_w,
                            height: 1,
                        },
                        ":ctx".to_string(),
                    ));
                }
                spans.push(Span::styled(
                    overflow_label,
                    Style::default()
                        .fg(Theme::CYAN)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            break;
        }

        if let Some(r) = rects {
            r.borrow_mut().push((
                Rect {
                    x: current_col,
                    y: area.y,
                    width: chip_w,
                    height: 1,
                },
                ctx.name.clone(),
            ));
        }

        if ctx.is_current {
            spans.push(Span::styled(
                chip_label,
                Style::default()
                    .fg(color)
                    .bg(Color::Rgb(35, 40, 50))
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(chip_label, Style::default().fg(color)));
        }

        spans.push(Span::raw(" "));
        current_col += chip_w + 1;
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
