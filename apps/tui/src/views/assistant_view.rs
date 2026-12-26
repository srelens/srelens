use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap},
    Frame,
};

use crate::theme::Theme;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallStatus {
    Running,
    Success,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct ToolCallRecord {
    pub id: String,
    pub tool: String,
    pub args_summary: String,
    pub status: ToolCallStatus,
}

#[derive(Debug, Clone, Default)]
pub struct TokenUsage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    pub total_tokens: usize,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: String, // "user", "assistant", "system"
    pub content: String,
    pub timestamp: String,
    pub tool_calls: Vec<ToolCallRecord>,
    pub token_usage: Option<TokenUsage>,
}

pub fn current_timestamp() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn format_number(n: usize) -> String {
    let s = n.to_string();
    let mut result = String::new();
    let len = s.len();
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            result.push(',');
        }
        result.push(ch);
    }
    result
}

use std::cell::{Cell, RefCell};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextPosition {
    pub line: usize,
    pub col: usize,
}

impl PartialOrd for TextPosition {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TextPosition {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match self.line.cmp(&other.line) {
            std::cmp::Ordering::Equal => self.col.cmp(&other.col),
            ord => ord,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionRange {
    pub start: TextPosition,
    pub end: TextPosition,
}

impl SelectionRange {
    pub fn normalized(&self) -> (TextPosition, TextPosition) {
        if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragScrollZone {
    Up { ticks: usize },
    Down { ticks: usize },
}

pub struct AssistantViewState {
    pub context_name: String,
    pub messages: Vec<ChatMessage>,
    pub input: String,
    pub input_cursor: Option<usize>,
    pub is_busy: bool,
    pub busy_status: String,
    pub busy_start: Option<std::time::Instant>,
    pub spinner_frame: usize,
    pub scroll_offset: usize,
    pub auto_scroll: bool,
    pub last_max_scroll: Cell<usize>,
    pub last_total_lines: Cell<usize>,
    pub native_history: std::sync::Arc<tokio::sync::Mutex<Vec<srelens_llm::types::Turn>>>,
    pub prompt_history: Vec<String>,
    pub history_cursor: Option<usize>,
    pub history_draft: String,
    pub expand_tools: bool,
    pub selection: Option<SelectionRange>,
    pub is_selecting: bool,
    pub drag_scroll: Option<DragScrollZone>,
    pub last_viewport_rect: Cell<Rect>,
    pub plain_lines: RefCell<Vec<String>>,
    pub tool_chip_lines: RefCell<Vec<usize>>,
    pub slash_suggestions: Vec<crate::ai_skills::SkillDef>,
    pub slash_suggestion_idx: usize,
    pub caveman_level: Option<crate::ai_skills::CavemanLevel>,
    pub task: Option<tokio::task::AbortHandle>,
    /// Unique identifier for the current active conversation. Assigned lazily on
    /// turn 1 to prevent orphan directories on context switches.
    pub conversation_id: String,
    /// Latest session ID returned by a local agent CLI (Claude Code, Codex or
    /// Cursor) for its multi-turn resume.
    pub cli_resume_id: Option<String>,
    /// The agent this conversation's resume id belongs to; `None` before the
    /// first turn. A different agent cannot resume it, so a switch starts over.
    pub chat_agent: Option<srelens_agent::adapter::AgentKind>,
}

pub fn is_internal_meta_tool(tool: &str) -> bool {
    matches!(
        tool,
        "hookAdditionalContexts" | "getMcpTools" | "listMcpTools" | "list_tools" | "tools/list"
    ) || (tool.starts_with("hook") && !tool.starts_with("hook-"))
}

impl AssistantViewState {
    pub fn new() -> Self {
        Self::for_context("")
    }

    pub fn for_context(context_name: &str) -> Self {
        let content = if context_name.is_empty() {
            "Hello! I am your SRElens AI Assistant. Type '/' for SRE playbooks or '/caveman' for token compression, or ask any question:".to_string()
        } else {
            format!(
                "Hello! I am your SRElens AI Assistant for context '{}'. Type '/' for SRE playbooks or '/caveman' for token compression, or ask any question:",
                context_name
            )
        };
        Self {
            context_name: context_name.to_string(),
            messages: vec![ChatMessage {
                role: "assistant".to_string(),
                content,
                timestamp: current_timestamp(),
                tool_calls: Vec::new(),
                token_usage: None,
            }],
            input: String::new(),
            input_cursor: None,
            is_busy: false,
            busy_status: String::new(),
            busy_start: None,
            spinner_frame: 0,
            scroll_offset: 0,
            auto_scroll: true,
            last_max_scroll: Cell::new(0),
            last_total_lines: Cell::new(0),
            native_history: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
            prompt_history: Vec::new(),
            history_cursor: None,
            history_draft: String::new(),
            expand_tools: false,
            selection: None,
            is_selecting: false,
            drag_scroll: None,
            last_viewport_rect: Cell::new(Rect::default()),
            plain_lines: RefCell::new(Vec::new()),
            tool_chip_lines: RefCell::new(Vec::new()),
            slash_suggestions: Vec::new(),
            slash_suggestion_idx: 0,
            caveman_level: None,
            task: None,
            conversation_id: uuid::Uuid::new_v4().to_string(),
            cli_resume_id: None,
            chat_agent: None,
        }
    }

    pub fn update_slash_suggestions(&mut self) {
        if self.input.starts_with('/') && !self.input.contains(' ') {
            self.slash_suggestions = crate::ai_skills::match_slash_commands(&self.input);
            if self.slash_suggestion_idx >= self.slash_suggestions.len() {
                self.slash_suggestion_idx = 0;
            }
        } else {
            self.slash_suggestions.clear();
            self.slash_suggestion_idx = 0;
        }
    }

    pub fn slash_suggestion_up(&mut self) {
        if self.slash_suggestions.is_empty() {
            return;
        }
        if self.slash_suggestion_idx == 0 {
            self.slash_suggestion_idx = self.slash_suggestions.len().saturating_sub(1);
        } else {
            self.slash_suggestion_idx -= 1;
        }
    }

    pub fn slash_suggestion_down(&mut self) {
        if self.slash_suggestions.is_empty() {
            return;
        }
        self.slash_suggestion_idx = (self.slash_suggestion_idx + 1) % self.slash_suggestions.len();
    }

    pub fn apply_selected_slash_suggestion(&mut self) -> bool {
        if self.slash_suggestions.is_empty() {
            return false;
        }
        let chosen = self.slash_suggestions[self.slash_suggestion_idx].clone();
        self.input = format!("/{} ", chosen.command);
        self.input_cursor = None;
        self.slash_suggestions.clear();
        self.slash_suggestion_idx = 0;
        true
    }

    pub fn cursor_pos(&self) -> usize {
        let len = self.input.chars().count();
        match self.input_cursor {
            Some(pos) => pos.min(len),
            None => len,
        }
    }

    pub fn move_cursor_left(&mut self) {
        let pos = self.cursor_pos();
        if pos > 0 {
            self.input_cursor = Some(pos - 1);
        } else {
            self.input_cursor = Some(0);
        }
    }

    pub fn move_cursor_right(&mut self) {
        let pos = self.cursor_pos();
        let len = self.input.chars().count();
        if pos < len {
            self.input_cursor = Some(pos + 1);
        } else {
            self.input_cursor = Some(len);
        }
    }

    pub fn move_cursor_word_left(&mut self) {
        let pos = self.cursor_pos();
        if pos == 0 {
            return;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = pos;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        self.input_cursor = Some(i);
    }

    pub fn move_cursor_word_right(&mut self) {
        let pos = self.cursor_pos();
        let chars: Vec<char> = self.input.chars().collect();
        let len = chars.len();
        if pos >= len {
            return;
        }
        let mut i = pos;
        while i < len && !chars[i].is_whitespace() {
            i += 1;
        }
        while i < len && chars[i].is_whitespace() {
            i += 1;
        }
        self.input_cursor = Some(i);
    }

    pub fn move_cursor_home(&mut self) {
        self.input_cursor = Some(0);
    }

    pub fn move_cursor_end(&mut self) {
        self.input_cursor = None;
    }

    pub fn insert_char(&mut self, c: char) {
        let pos = self.cursor_pos();
        let mut chars: Vec<char> = self.input.chars().collect();
        chars.insert(pos, c);
        self.input = chars.into_iter().collect();
        self.input_cursor = Some(pos + 1);
        self.update_slash_suggestions();
    }

    pub fn insert_str(&mut self, s: &str) {
        let pos = self.cursor_pos();
        let mut chars: Vec<char> = self.input.chars().collect();
        let added_len = s.chars().count();
        for (i, c) in s.chars().enumerate() {
            chars.insert(pos + i, c);
        }
        self.input = chars.into_iter().collect();
        self.input_cursor = Some(pos + added_len);
        self.update_slash_suggestions();
    }

    pub fn backspace(&mut self) {
        let pos = self.cursor_pos();
        if pos > 0 {
            let mut chars: Vec<char> = self.input.chars().collect();
            chars.remove(pos - 1);
            self.input = chars.into_iter().collect();
            self.input_cursor = Some(pos - 1);
            self.update_slash_suggestions();
        }
    }

    pub fn delete(&mut self) {
        let pos = self.cursor_pos();
        let mut chars: Vec<char> = self.input.chars().collect();
        if pos < chars.len() {
            chars.remove(pos);
            self.input = chars.into_iter().collect();
            self.input_cursor = Some(pos);
            self.update_slash_suggestions();
        }
    }

    pub fn delete_word_back(&mut self) {
        let pos = self.cursor_pos();
        if pos == 0 {
            return;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = pos;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let mut new_chars = chars[..i].to_vec();
        new_chars.extend_from_slice(&chars[pos..]);
        self.input = new_chars.into_iter().collect();
        self.input_cursor = Some(i);
        self.update_slash_suggestions();
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.input_cursor = None;
        self.update_slash_suggestions();
    }

    pub fn start_selection(&mut self, line: usize, col: usize) {
        self.is_selecting = true;
        self.drag_scroll = None;
        self.selection = Some(SelectionRange {
            start: TextPosition { line, col },
            end: TextPosition { line, col },
        });
    }

    pub fn update_selection(&mut self, line: usize, col: usize) {
        if self.is_selecting {
            if let Some(sel) = &mut self.selection {
                sel.end = TextPosition { line, col };
            }
        }
    }

    pub fn finish_selection(&mut self, line: usize, col: usize) {
        if self.is_selecting {
            self.is_selecting = false;
            self.drag_scroll = None;
            if let Some(sel) = &mut self.selection {
                sel.end = TextPosition { line, col };
                if sel.start == sel.end {
                    self.selection = None;
                }
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.is_selecting = false;
        self.selection = None;
        self.drag_scroll = None;
    }

    pub fn mouse_down(&mut self, row: u16, col: u16) -> bool {
        let vp = self.last_viewport_rect.get();
        if row < vp.y || row >= vp.y + vp.height {
            return false;
        }
        let screen_row = row.saturating_sub(vp.y) as usize;
        let screen_col = col.saturating_sub(vp.x + 1) as usize;
        let line_idx = self.effective_scroll() + screen_row;

        if self.tool_chip_lines.borrow().contains(&line_idx) {
            self.toggle_tools_expansion();
            return true;
        }

        self.start_selection(line_idx, screen_col);
        true
    }

    pub fn mouse_drag(&mut self, row: u16, col: u16) {
        if !self.is_selecting {
            return;
        }
        let vp = self.last_viewport_rect.get();
        if row < vp.y {
            let distance = vp.y.saturating_sub(row) as usize;
            let step = distance.clamp(1, 4);
            self.scroll_up(step);
            self.drag_scroll = Some(DragScrollZone::Up { ticks: 0 });
            let cur_line = self.effective_scroll();
            if let Some(sel) = &mut self.selection {
                sel.end = TextPosition {
                    line: cur_line,
                    col: 0,
                };
            }
        } else if row >= vp.y + vp.height {
            let distance = row.saturating_sub(vp.y + vp.height).saturating_add(1) as usize;
            let step = distance.clamp(1, 4);
            self.scroll_down(step);
            self.drag_scroll = Some(DragScrollZone::Down { ticks: 0 });
            let plain = self.plain_lines.borrow();
            let max_line = plain
                .iter()
                .rposition(|l| !l.trim().is_empty())
                .unwrap_or_else(|| plain.len().saturating_sub(1));
            let cur_line =
                (self.effective_scroll() + vp.height.saturating_sub(1) as usize).min(max_line);
            if let Some(sel) = &mut self.selection {
                sel.end = TextPosition {
                    line: cur_line,
                    col: usize::MAX,
                };
            }
        } else {
            self.drag_scroll = None;
            let screen_row = row.saturating_sub(vp.y) as usize;
            let screen_col = col.saturating_sub(vp.x + 1) as usize;
            let line_idx = self.effective_scroll() + screen_row;
            self.update_selection(line_idx, screen_col);
        }
    }

    pub fn mouse_up(&mut self, row: u16, col: u16) -> Option<String> {
        self.drag_scroll = None;
        if !self.is_selecting {
            return None;
        }
        self.is_selecting = false;

        let vp = self.last_viewport_rect.get();
        if row >= vp.y && row < vp.y + vp.height {
            let screen_row = row.saturating_sub(vp.y) as usize;
            let screen_col = col.saturating_sub(vp.x + 1) as usize;
            let line_idx = self.effective_scroll() + screen_row;
            if let Some(sel) = &mut self.selection {
                sel.end = TextPosition {
                    line: line_idx,
                    col: screen_col,
                };
            }
        }

        if let Some(sel) = &self.selection {
            if sel.start == sel.end {
                self.selection = None;
                return None;
            }
        }

        self.get_selected_text()
            .map(|s| s.trim_end_matches('\n').to_string())
    }

    pub fn finish_implicit_release(&mut self) -> Option<String> {
        self.drag_scroll = None;
        if !self.is_selecting {
            return None;
        }
        self.is_selecting = false;

        if let Some(sel) = &self.selection {
            if sel.start == sel.end {
                self.selection = None;
                return None;
            }
        }

        self.get_selected_text()
            .map(|s| s.trim_end_matches('\n').to_string())
    }

    pub fn tick_drag_scroll(&mut self) {
        if !self.is_selecting || self.selection.is_none() {
            self.drag_scroll = None;
            return;
        }
        let vp = self.last_viewport_rect.get();
        match self.drag_scroll {
            Some(DragScrollZone::Up { ref mut ticks }) => {
                *ticks = ticks.saturating_add(1);
                let step = (1 + *ticks / 2).min(8);
                self.scroll_up(step);
                let cur_line = self.effective_scroll();
                if let Some(sel) = &mut self.selection {
                    sel.end = TextPosition {
                        line: cur_line,
                        col: 0,
                    };
                }
            }
            Some(DragScrollZone::Down { ref mut ticks }) => {
                *ticks = ticks.saturating_add(1);
                let step = (1 + *ticks / 2).min(8);
                self.scroll_down(step);
                let plain = self.plain_lines.borrow();
                let max_line = plain
                    .iter()
                    .rposition(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| plain.len().saturating_sub(1));
                let cur_line =
                    (self.effective_scroll() + vp.height.saturating_sub(1) as usize).min(max_line);
                if let Some(sel) = &mut self.selection {
                    sel.end = TextPosition {
                        line: cur_line,
                        col: usize::MAX,
                    };
                }
            }
            None => {}
        }
    }

    pub fn get_selected_text(&self) -> Option<String> {
        let sel = self.selection.as_ref()?;
        let (start, end) = sel.normalized();
        let plain = self.plain_lines.borrow();

        if start == end || plain.is_empty() {
            return None;
        }

        let mut extracted = String::new();
        let end_line = end.line.min(plain.len().saturating_sub(1));
        let start_line = start.line.min(end_line);

        for l in start_line..=end_line {
            if let Some(line) = plain.get(l) {
                let char_indices: Vec<(usize, char)> = line.char_indices().collect();
                let char_count = char_indices.len();

                let (col_s, col_e) = if start_line == end_line {
                    (start.col.min(char_count), end.col.min(char_count))
                } else if l == start_line {
                    (start.col.min(char_count), char_count)
                } else if l == end_line {
                    (0, end.col.min(char_count))
                } else {
                    (0, char_count)
                };

                if col_s < col_e {
                    let byte_start = char_indices[col_s].0;
                    let byte_end = if col_e < char_count {
                        char_indices[col_e].0
                    } else {
                        line.len()
                    };
                    extracted.push_str(&line[byte_start..byte_end]);
                }
                if l < end_line {
                    extracted.push('\n');
                }
            }
        }

        if extracted.is_empty() {
            None
        } else {
            Some(extracted)
        }
    }

    pub fn history_up(&mut self) {
        if self.prompt_history.is_empty() {
            for msg in &self.messages {
                if msg.role == "user" {
                    let trimmed = msg.content.trim();
                    if !trimmed.is_empty()
                        && self.prompt_history.last().map(|s| s.as_str()) != Some(trimmed)
                    {
                        self.prompt_history.push(trimmed.to_string());
                    }
                }
            }
            if self.prompt_history.is_empty() {
                return;
            }
        }
        match self.history_cursor {
            None => {
                self.history_draft = self.input.clone();
                let last_idx = self.prompt_history.len() - 1;
                self.history_cursor = Some(last_idx);
                self.input = self.prompt_history[last_idx].clone();
                self.input_cursor = None;
            }
            Some(idx) => {
                if idx > 0 {
                    let new_idx = idx - 1;
                    self.history_cursor = Some(new_idx);
                    self.input = self.prompt_history[new_idx].clone();
                    self.input_cursor = None;
                }
            }
        }
        self.update_slash_suggestions();
    }

    pub fn history_down(&mut self) {
        if let Some(idx) = self.history_cursor {
            if idx + 1 < self.prompt_history.len() {
                let new_idx = idx + 1;
                self.history_cursor = Some(new_idx);
                self.input = self.prompt_history[new_idx].clone();
                self.input_cursor = None;
            } else {
                self.history_cursor = None;
                self.input = self.history_draft.clone();
                self.history_draft.clear();
                self.input_cursor = None;
            }
            self.update_slash_suggestions();
        }
    }

    pub fn toggle_tools_expansion(&mut self) {
        self.expand_tools = !self.expand_tools;
    }

    pub fn start_turn(&mut self, text: String) {
        let trimmed = text.trim();
        if !trimmed.is_empty() && self.prompt_history.last().map(|s| s.as_str()) != Some(trimmed) {
            self.prompt_history.push(text.clone());
        }
        self.history_cursor = None;
        self.history_draft.clear();

        self.messages.push(ChatMessage {
            role: "user".to_string(),
            content: text,
            timestamp: current_timestamp(),
            tool_calls: Vec::new(),
            token_usage: None,
        });
        self.input.clear();
        self.input_cursor = None;
        self.is_busy = true;
        self.busy_status = "Consulting AI provider & cluster state...".to_string();
        self.busy_start = Some(std::time::Instant::now());
        self.spinner_frame = 0;
        self.auto_scroll = true;
        self.scroll_offset = self.last_max_scroll.get();
    }

    pub fn add_user_message(&mut self, text: String) {
        self.start_turn(text);
    }

    pub fn add_assistant_message(&mut self, text: String) {
        self.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: text,
            timestamp: current_timestamp(),
            tool_calls: Vec::new(),
            token_usage: None,
        });
        self.is_busy = false;
        self.busy_start = None;
        self.auto_scroll = true;
        self.scroll_offset = self.last_max_scroll.get();
    }

    pub fn append_stream_chunk(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        if let Some(last) = self.messages.last_mut() {
            if last.role == "assistant" {
                // Collapse excessive consecutive newlines between agent stream steps
                let chunk_to_add = if last.content.ends_with("\n\n") {
                    chunk.trim_start_matches('\n')
                } else if last.content.ends_with('\n') && chunk.starts_with("\n\n") {
                    &chunk[1..]
                } else {
                    chunk
                };
                last.content.push_str(chunk_to_add);
                return;
            }
        }
        self.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: chunk.to_string(),
            timestamp: current_timestamp(),
            tool_calls: Vec::new(),
            token_usage: None,
        });
    }

    pub fn add_tool_call_start(&mut self, id: String, tool: String, args_summary: String) {
        if let Some(last) = self.messages.last_mut() {
            if last.role == "assistant" {
                last.tool_calls.push(ToolCallRecord {
                    id,
                    tool,
                    args_summary,
                    status: ToolCallStatus::Running,
                });
                return;
            }
        }
        self.messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: String::new(),
            timestamp: current_timestamp(),
            tool_calls: vec![ToolCallRecord {
                id,
                tool,
                args_summary,
                status: ToolCallStatus::Running,
            }],
            token_usage: None,
        });
    }

    pub fn finish_tool_call(&mut self, id: &str, status: ToolCallStatus) {
        if let Some(last) = self.messages.last_mut() {
            if let Some(tc) = last.tool_calls.iter_mut().find(|tc| tc.id == id) {
                tc.status = status;
            }
        }
    }

    pub fn set_token_usage(&mut self, usage: TokenUsage) {
        if let Some(last_asst) = self
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.role == "assistant")
        {
            last_asst.token_usage = Some(usage);
        }
    }

    pub fn set_status(&mut self, status: String) {
        self.busy_status = status;
    }

    pub fn finish_turn(&mut self) {
        self.task = None;
        self.is_busy = false;
        self.busy_start = None;
    }

    pub fn cancel_turn(&mut self) {
        if !self.is_busy && self.task.is_none() {
            return;
        }
        if let Some(h) = self.task.take() {
            h.abort();
        }
        self.is_busy = false;
        self.busy_status.clear();
        self.busy_start = None;
        if let Some(last) = self.messages.last_mut() {
            for tc in &mut last.tool_calls {
                if tc.status == ToolCallStatus::Running {
                    tc.status = ToolCallStatus::Error("Cancelled by user".to_string());
                }
            }
            if last.role == "assistant" {
                if !last.content.is_empty() {
                    last.content.push_str("\n\n*[Cancelled by user]*");
                } else {
                    last.content = "*[Cancelled by user]*".to_string();
                }
            } else {
                self.messages.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: "*[Cancelled by user]*".to_string(),
                    timestamp: current_timestamp(),
                    tool_calls: Vec::new(),
                    token_usage: None,
                });
            }
        }
    }

    /// Start the agent's side of the conversation over: a new conversation id,
    /// no resume id, no owning agent, a fresh history for srelens's own agent,
    /// and the old Cursor chat directory and Copilot session removed. The
    /// transcript on screen stays. Returns the old conversation id.
    pub fn reset_agent_chat(&mut self) -> String {
        self.reset_agent_chat_in(srelens_agent::copilot_home())
    }

    /// The Copilot session this conversation is held in, if Copilot is its
    /// agent: what goes from Copilot's own store with the conversation.
    pub fn copilot_session(&self) -> Option<&str> {
        (self.chat_agent == Some(srelens_agent::adapter::AgentKind::Copilot))
            .then_some(self.cli_resume_id.as_deref())?
    }

    /// [`Self::reset_agent_chat`], with Copilot's home given.
    pub fn reset_agent_chat_in(&mut self, copilot_home: Option<std::path::PathBuf>) -> String {
        let old_id = std::mem::replace(&mut self.conversation_id, uuid::Uuid::new_v4().to_string());
        // The session a Copilot conversation was held in, and where it is kept.
        let copilot = copilot_home.zip(self.copilot_session().map(str::to_string));
        self.cli_resume_id = None;
        self.chat_agent = None;
        // A new Arc, not the old one emptied: a native turn that was aborted
        // but still writes lands in the old history, not the new conversation.
        self.native_history = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let chat_root = crate::agent::process_cursor_chats_root();
        let old_id_clone = old_id.clone();
        let remove = move || {
            if let Ok(dir) = srelens_agent::cursor_chat_dir(&chat_root, &old_id_clone) {
                let _ = srelens_agent::remove_cursor_chats(&dir);
            }
            if let Some((home, session)) = copilot {
                let _ = srelens_agent::remove_copilot_session(&home, &session);
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let lock_id = old_id.clone();
            handle.spawn(async move {
                let lock = crate::agent::conversation_lock(&lock_id);
                let _guard = lock.lock().await;
                remove();
            });
        } else {
            remove();
        }
        old_id
    }

    pub fn clear_conversation(&mut self) -> String {
        if let Some(h) = self.task.take() {
            h.abort();
        }
        let old_id = self.reset_agent_chat();

        let content = if self.context_name.is_empty() {
            "Hello! I am your SRElens AI Assistant. I can analyze pod crashes, diagnose cluster events, inspect configurations, and suggest Kubernetes remediation actions. Type your prompt below:".to_string()
        } else {
            format!(
                "Hello! I am your SRElens AI Assistant for context '{}'. I can analyze pod crashes, diagnose cluster events, inspect configurations, and suggest Kubernetes remediation actions. Type your prompt below:",
                self.context_name
            )
        };
        self.messages = vec![ChatMessage {
            role: "assistant".to_string(),
            content,
            timestamp: current_timestamp(),
            tool_calls: Vec::new(),
            token_usage: None,
        }];
        self.input.clear();
        self.input_cursor = None;
        self.is_busy = false;
        self.busy_status.clear();
        self.busy_start = None;
        self.scroll_offset = 0;
        self.auto_scroll = true;
        old_id
    }

    pub fn export_to_markdown(&self, provider_name: &str, model_name: &str) -> String {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let mut md = String::new();
        md.push_str("# SRElens AI Assistant Conversation Export\n\n");
        md.push_str(&format!("- **Exported At**: {}\n", now));
        md.push_str(&format!("- **Provider**: {}\n", provider_name));
        md.push_str(&format!("- **Model**: {}\n\n", model_name));
        md.push_str("---\n\n");

        for msg in &self.messages {
            let role_label = match msg.role.as_str() {
                "user" => "### 👤 You",
                "assistant" => "### 🤖 SRElens Assistant",
                _ => "### ℹ️ System",
            };

            let time_str = if !msg.timestamp.is_empty() {
                format!(" [{}]", msg.timestamp)
            } else {
                String::new()
            };

            md.push_str(&format!("{}{}\n\n", role_label, time_str));

            let visible_tools: Vec<_> = msg
                .tool_calls
                .iter()
                .filter(|tc| !is_internal_meta_tool(&tc.tool))
                .collect();

            if !visible_tools.is_empty() {
                md.push_str("#### Executed Tools:\n");
                for tc in visible_tools {
                    let status = match &tc.status {
                        ToolCallStatus::Running => "running",
                        ToolCallStatus::Success => "ok",
                        ToolCallStatus::Error(e) => e.as_str(),
                    };
                    md.push_str(&format!(
                        "- `{}`: `{}` [{}]\n",
                        tc.tool, tc.args_summary, status
                    ));
                }
                md.push_str("\n");
            }

            if !msg.content.trim().is_empty() {
                md.push_str(&msg.content);
                md.push_str("\n\n");
            }

            if let Some(usage) = &msg.token_usage {
                let duration_str = usage
                    .duration_ms
                    .map(|ms| {
                        if ms >= 1000 {
                            format!("{:.1}s", ms as f64 / 1000.0)
                        } else {
                            format!("{}ms", ms)
                        }
                    })
                    .unwrap_or_default();

                let cached_str = if usage.cached_tokens > 0 {
                    format!(" • {} cached", format_number(usage.cached_tokens))
                } else {
                    String::new()
                };

                let duration_badge = if !duration_str.is_empty() {
                    format!(" • {}", duration_str)
                } else {
                    String::new()
                };

                md.push_str(&format!(
                    "*⚡ {} tokens ({} prompt, {} completion{}){}*\n\n",
                    format_number(usage.total_tokens),
                    format_number(usage.prompt_tokens),
                    format_number(usage.completion_tokens),
                    cached_str,
                    duration_badge
                ));
            }

            md.push_str("---\n\n");
        }

        md
    }

    pub fn save_conversation_to_file(
        &self,
        provider_name: &str,
        model_name: &str,
        custom_path: Option<&str>,
    ) -> Result<std::path::PathBuf, String> {
        let md_content = self.export_to_markdown(provider_name, model_name);

        let path = if let Some(p) = custom_path {
            std::path::PathBuf::from(p)
        } else {
            let base_dir = dirs::config_dir()
                .map(|d| d.join("srelens").join("conversations"))
                .unwrap_or_else(|| std::path::PathBuf::from("srelens_conversations"));
            std::fs::create_dir_all(&base_dir)
                .map_err(|e| format!("Failed to create export directory: {}", e))?;
            let filename = format!(
                "srelens_ai_{}.md",
                chrono::Local::now().format("%Y%m%d_%H%M%S")
            );
            base_dir.join(filename)
        };

        std::fs::write(&path, md_content)
            .map_err(|e| format!("Failed to save conversation: {}", e))?;
        Ok(path)
    }

    pub fn tick(&mut self) {
        if self.is_busy {
            self.spinner_frame = (self.spinner_frame + 1) % 10;
        }
        if self.is_selecting && self.selection.is_some() {
            self.tick_drag_scroll();
        }
    }

    pub fn scroll_up(&mut self, n: usize) {
        let max_scroll = self.last_max_scroll.get();
        let current = if self.auto_scroll {
            max_scroll
        } else {
            self.scroll_offset.min(max_scroll)
        };
        self.scroll_offset = current.saturating_sub(n);
        self.auto_scroll = false;
    }

    pub fn scroll_down(&mut self, n: usize) {
        let max_scroll = self.last_max_scroll.get();
        if self.auto_scroll {
            return;
        }
        let next = self.scroll_offset.saturating_add(n);
        if next >= max_scroll {
            self.scroll_offset = max_scroll;
            self.auto_scroll = true;
        } else {
            self.scroll_offset = next;
        }
    }

    pub fn scroll_to_top(&mut self) {
        self.auto_scroll = false;
        self.scroll_offset = 0;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.auto_scroll = true;
        self.scroll_offset = self.last_max_scroll.get();
    }

    pub fn effective_scroll(&self) -> usize {
        if self.auto_scroll {
            self.last_max_scroll.get()
        } else {
            self.scroll_offset.min(self.last_max_scroll.get())
        }
    }
}

pub fn wrap_line(line: Line<'static>, max_width: usize) -> Vec<Line<'static>> {
    if max_width == 0 {
        return vec![line];
    }

    // Never wrap box-drawing table rows
    let is_table = line.spans.iter().any(|s| {
        s.content.contains('│')
            || s.content.contains('┌')
            || s.content.contains('└')
            || s.content.contains('├')
    });
    if is_table {
        return vec![line];
    }

    let total_width: usize = line
        .spans
        .iter()
        .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if total_width <= max_width {
        return vec![line];
    }

    let mut result: Vec<Line<'static>> = Vec::new();
    let mut current_spans: Vec<Span<'static>> = Vec::new();
    let mut current_line_width = 0;

    for span in line.spans {
        let span_style = span.style;
        let content = span.content.into_owned();

        let mut chunks: Vec<String> = Vec::new();
        let mut cur_chunk = String::new();
        let mut is_space = false;

        for ch in content.chars() {
            let ch_is_space = ch == ' ';
            if cur_chunk.is_empty() {
                cur_chunk.push(ch);
                is_space = ch_is_space;
            } else if ch_is_space == is_space {
                cur_chunk.push(ch);
            } else {
                chunks.push(cur_chunk);
                cur_chunk = String::new();
                cur_chunk.push(ch);
                is_space = ch_is_space;
            }
        }
        if !cur_chunk.is_empty() {
            chunks.push(cur_chunk);
        }

        for chunk in chunks {
            let chunk_width = unicode_width::UnicodeWidthStr::width(chunk.as_str());
            let is_whitespace = chunk.chars().all(|c| c == ' ');

            if current_line_width + chunk_width <= max_width {
                current_spans.push(Span::styled(chunk, span_style));
                current_line_width += chunk_width;
            } else if is_whitespace {
                if !current_spans.is_empty() {
                    result.push(Line::from(std::mem::take(&mut current_spans)));
                    current_line_width = 0;
                }
            } else {
                if current_line_width > 0 {
                    result.push(Line::from(std::mem::take(&mut current_spans)));
                    current_line_width = 0;
                }

                if chunk_width > max_width {
                    let mut sub = String::new();
                    let mut sub_w = 0;
                    for ch in chunk.chars() {
                        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                        if sub_w + cw > max_width && sub_w > 0 {
                            result.push(Line::from(vec![Span::styled(sub, span_style)]));
                            sub = String::new();
                            sub_w = 0;
                        }
                        sub.push(ch);
                        sub_w += cw;
                    }
                    if !sub.is_empty() {
                        current_spans.push(Span::styled(sub, span_style));
                        current_line_width = sub_w;
                    }
                } else {
                    current_spans.push(Span::styled(chunk, span_style));
                    current_line_width = chunk_width;
                }
            }
        }
    }

    if !current_spans.is_empty() {
        result.push(Line::from(current_spans));
    }

    if result.is_empty() {
        vec![Line::from("")]
    } else {
        result
    }
}

fn highlight_line_selection<'a>(line: &Line<'a>, c_start: usize, c_end: usize) -> Line<'a> {
    let sel_style = Style::default()
        .bg(Theme::CYAN)
        .fg(Color::Black)
        .add_modifier(Modifier::BOLD);
    let mut new_spans = Vec::new();
    let mut current_col = 0;

    for span in &line.spans {
        let span_len = span.content.chars().count();
        let span_end = current_col + span_len;

        if span_end <= c_start || current_col >= c_end {
            new_spans.push(span.clone());
        } else {
            let chars: Vec<char> = span.content.chars().collect();
            let sel_s = c_start.saturating_sub(current_col).min(span_len);
            let sel_e = c_end.saturating_sub(current_col).min(span_len);

            if sel_s > 0 {
                let before: String = chars[0..sel_s].iter().collect();
                new_spans.push(Span::styled(before, span.style));
            }
            if sel_s < sel_e {
                let middle: String = chars[sel_s..sel_e].iter().collect();
                new_spans.push(Span::styled(middle, sel_style));
            }
            if sel_e < span_len {
                let after: String = chars[sel_e..span_len].iter().collect();
                new_spans.push(Span::styled(after, span.style));
            }
        }
        current_col = span_end;
    }

    Line::from(new_spans)
}

pub fn render_assistant_view(
    f: &mut Frame,
    area: Rect,
    state: &AssistantViewState,
    settings: &crate::ai_config::AiSettings,
) {
    let agent = settings.agent;
    // A local agent has its own model (or Default); srelens's own agent runs
    // on the chosen provider.
    let route = if agent == srelens_agent::adapter::AgentKind::Srelens {
        let prov = settings.default_provider;
        format!(
            "{} · {} · {}",
            agent.label(),
            crate::ai_config::provider_display_name(prov),
            settings.get_model(prov)
        )
    } else {
        format!(
            "{} · {}",
            agent.label(),
            settings
                .get_agent_model(agent)
                .unwrap_or_else(|| "Default".to_string())
        )
    };
    let token_hint = state
        .messages
        .iter()
        .rev()
        .find_map(|m| m.token_usage.as_ref())
        .map(|u| format!("⚡ {} tokens, ", format_number(u.total_tokens)))
        .unwrap_or_default();
    let tools_hint = if state.expand_tools {
        "<Ctrl+t> Fold Tools"
    } else {
        "<Ctrl+t> Tools"
    };
    let copy_hint = if state.selection.is_some() {
        "<Ctrl+c> Copy Selection"
    } else {
        "<Ctrl+c> Copy"
    };
    let cluster_tag = if !state.context_name.is_empty() {
        format!(" @{} ", state.context_name)
    } else {
        String::new()
    };
    let caveman_tag = match state.caveman_level {
        Some(lvl) => format!(" [🦖 CAVEMAN: {}]", lvl.display_name().to_uppercase()),
        None => String::new(),
    };
    let persona_tag = match settings.persona.as_deref().and_then(crate::ai_personas::find) {
        Some(p) if p.read_only => format!(" [{} · read-only]", p.name),
        Some(p) => format!(" [{}]", p.name),
        None => String::new(),
    };
    let back_or_cancel = if state.is_busy {
        "<Ctrl+c> Cancel, <Esc> Back"
    } else {
        "<Esc> Back"
    };
    let title = format!(
        " SRElens AI Assistant{}{}{}[{}] [{}{}, {}, <Ctrl+o> Save, <Ctrl+l> Clear, <Ctrl+s> Settings, {}] ",
        cluster_tag, persona_tag, caveman_tag, route, token_hint, copy_hint, tools_hint, back_or_cancel
    );

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Theme::BORDER_FOCUS));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let header_width = (inner.width as usize).saturating_sub(2).max(10);
    let header_line = Line::from(vec![Span::styled(title, Theme::title())]);
    let raw_wrapped_header = wrap_line(header_line, header_width);
    let mut wrapped_header = Vec::new();
    for (i, mut line) in raw_wrapped_header.into_iter().enumerate() {
        if i > 0 {
            let starts_with_space = line
                .spans
                .first()
                .map(|s| s.content.starts_with(' '))
                .unwrap_or(false);
            if !starts_with_space {
                line.spans.insert(0, Span::styled(" ", Theme::title()));
            }
        }
        wrapped_header.push(line);
    }
    let header_height = (wrapped_header.len() as u16).clamp(1, 4);

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header_height), Constraint::Min(4)])
        .split(inner);
    let header_area = split[0];
    let body_area = split[1];
    f.render_widget(Paragraph::new(wrapped_header), header_area);

    // Calculate dynamic input box height based on wrapped lines
    let input_inner_width = (body_area.width.saturating_sub(2).max(10)) as usize;
    let cursor_idx = state.cursor_pos();
    let chars: Vec<char> = state.input.chars().collect();
    let before: String = chars[..cursor_idx].iter().collect();
    let after: String = chars[cursor_idx..].iter().collect();
    let input_full_text = format!("{}█{}", before, after);

    let mut input_lines = 0;
    for raw_line in input_full_text.split('\n') {
        let line = Line::from(raw_line.to_string());
        input_lines += wrap_line(line, input_inner_width).len().max(1);
    }
    let input_lines = input_lines.max(1);

    let before_with_cursor = format!("{}█", before);
    let mut cursor_row = 0;
    for raw_line in before_with_cursor.split('\n') {
        let line = Line::from(raw_line.to_string());
        cursor_row += wrap_line(line, input_inner_width).len().max(1);
    }
    let cursor_row = cursor_row.saturating_sub(1) as u16;

    let max_box_height = (body_area.height / 3).clamp(3, 8);
    let input_box_height = ((input_lines as u16) + 2).min(max_box_height).max(3);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5),                   // Messages history
            Constraint::Length(1), // Blank separator between chat history and input window
            Constraint::Length(input_box_height), // Dynamic input prompt
        ])
        .split(body_area);

    // 1. Message history
    state.tool_chip_lines.borrow_mut().clear();
    let content_width = (chunks[0].width as usize).saturating_sub(2).max(20);
    let mut rendered_lines = Vec::new();

    for msg in &state.messages {
        let (role_label, role_style) = match msg.role.as_str() {
            "user" => (
                "You",
                Style::default()
                    .fg(Theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            "assistant" => (
                "SRElens",
                Style::default()
                    .fg(Theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            _ => (
                "System",
                Style::default()
                    .fg(Theme::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
        };

        let mut header_spans = vec![Span::styled(role_label, role_style)];

        if !msg.timestamp.is_empty() {
            header_spans.push(Span::raw(" "));
            header_spans.push(Span::styled(
                format!("[{}]", msg.timestamp),
                Style::default().fg(Theme::DIM),
            ));
        }
        header_spans.push(Span::styled(":", role_style));

        rendered_lines.push(Line::from(header_spans));

        // 1a. Render tool calls (if any)
        let visible_tools: Vec<_> = msg
            .tool_calls
            .iter()
            .filter(|tc| !is_internal_meta_tool(&tc.tool))
            .collect();
        if !visible_tools.is_empty() {
            let total_tools = visible_tools.len();
            let any_running = visible_tools
                .iter()
                .any(|tc| matches!(tc.status, ToolCallStatus::Running));
            let any_error = visible_tools
                .iter()
                .any(|tc| matches!(tc.status, ToolCallStatus::Error(_)));

            let (overall_badge, overall_style) = if any_running {
                ("[⠋ running]", Theme::status_warn())
            } else if any_error {
                ("[✗ error]", Theme::status_error())
            } else {
                ("[✓ ok]", Theme::status_ok())
            };

            // Group consecutive identical tool names (e.g. getObject × 4)
            let mut grouped_names: Vec<(String, usize)> = Vec::new();
            for tc in &visible_tools {
                let clean = tc
                    .tool
                    .strip_prefix("srelens-k8s.")
                    .or_else(|| tc.tool.strip_prefix("k8s_"))
                    .unwrap_or(&tc.tool);
                if let Some(last) = grouped_names.last_mut() {
                    if last.0 == clean {
                        last.1 += 1;
                        continue;
                    }
                }
                grouped_names.push((clean.to_string(), 1));
            }
            let summary_list: Vec<String> = grouped_names
                .iter()
                .map(|(name, count)| {
                    if *count > 1 {
                        format!("{} (×{})", name, count)
                    } else {
                        name.clone()
                    }
                })
                .collect();
            let summary_str = summary_list.join(", ");

            let chip_line = if !state.expand_tools {
                // Collapsed mode: sleek 1-line chip
                Line::from(vec![
                    Span::styled(
                        "  ▶ ⚙ ",
                        Style::default()
                            .fg(Theme::CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{} tools queried: ", total_tools),
                        Style::default().fg(Theme::DIM),
                    ),
                    Span::styled(summary_str, Style::default().fg(Theme::ACCENT)),
                    Span::styled(format!(" {}", overall_badge), overall_style),
                    Span::styled(
                        "  (click or <Ctrl+t> to expand)",
                        Style::default().fg(Theme::DIM),
                    ),
                ])
            } else {
                // Expanded mode: header + compact 1-line chips per tool
                Line::from(vec![
                    Span::styled(
                        "  ▼ ⚙ ",
                        Style::default()
                            .fg(Theme::CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "{} tools queried (click or <Ctrl+t> to collapse):",
                            total_tools
                        ),
                        Style::default().fg(Theme::DIM),
                    ),
                    Span::styled(format!(" {}", overall_badge), overall_style),
                ])
            };

            let chip_start = rendered_lines.len();
            let wrapped_chip = wrap_line(chip_line, content_width);
            for idx in chip_start..(chip_start + wrapped_chip.len()) {
                state.tool_chip_lines.borrow_mut().push(idx);
            }
            rendered_lines.extend(wrapped_chip);

            if state.expand_tools {
                for tc in visible_tools {
                    let (status_badge, status_style) = match &tc.status {
                        ToolCallStatus::Running => ("[⠋ running]", Theme::status_warn()),
                        ToolCallStatus::Success => ("[✓ ok]", Theme::status_ok()),
                        ToolCallStatus::Error(_err) => ("[✗ error]", Theme::status_error()),
                    };

                    let clean_name = tc
                        .tool
                        .strip_prefix("srelens-k8s.")
                        .or_else(|| tc.tool.strip_prefix("k8s_"))
                        .unwrap_or(&tc.tool);
                    let arg_preview = if tc.args_summary.len() > 65 {
                        format!("{}...", &tc.args_summary[..62])
                    } else {
                        tc.args_summary.clone()
                    };

                    let mut spans = vec![
                        Span::styled("    ⚙ ", Style::default().fg(Theme::CYAN)),
                        Span::styled(
                            clean_name.to_string(),
                            Style::default()
                                .fg(Theme::ACCENT)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];
                    if !arg_preview.is_empty() {
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(arg_preview, Style::default().fg(Theme::DIM)));
                    }
                    spans.push(Span::styled(format!(" {}", status_badge), status_style));

                    let wrapped_tc = wrap_line(Line::from(spans), content_width);
                    rendered_lines.extend(wrapped_tc);
                }
            }
            rendered_lines.push(Line::from(""));
        }

        // 1b. Format message body (rich rendered markdown)
        if !msg.content.trim().is_empty() {
            let mut msg_lines = Vec::new();
            format_message_content_with_width(&mut msg_lines, &msg.content, Some(content_width));
            for l in msg_lines {
                let wrapped = wrap_line(l, content_width);
                rendered_lines.extend(wrapped);
            }
        }

        // 1c. Render token usage footer (if any)
        if let Some(usage) = &msg.token_usage {
            let duration_str = usage
                .duration_ms
                .map(|ms| {
                    if ms >= 1000 {
                        format!("{:.1}s", ms as f64 / 1000.0)
                    } else {
                        format!("{}ms", ms)
                    }
                })
                .unwrap_or_default();

            let cached_str = if usage.cached_tokens > 0 {
                format!(" • {} cached", format_number(usage.cached_tokens))
            } else {
                String::new()
            };

            let duration_badge = if !duration_str.is_empty() {
                format!(" • {}", duration_str)
            } else {
                String::new()
            };

            let usage_line = Line::from(vec![
                Span::styled(
                    "  ⚡ ",
                    Style::default()
                        .fg(Theme::YELLOW)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "{} tokens ({} prompt, {} completion{}){}",
                        format_number(usage.total_tokens),
                        format_number(usage.prompt_tokens),
                        format_number(usage.completion_tokens),
                        cached_str,
                        duration_badge
                    ),
                    Style::default()
                        .fg(Theme::DIM)
                        .add_modifier(Modifier::ITALIC),
                ),
            ]);
            let wrapped_usage = wrap_line(usage_line, content_width);
            rendered_lines.extend(wrapped_usage);
        }

        rendered_lines.push(Line::from(""));
    }

    if state.is_busy {
        let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let spinner = frames[state.spinner_frame % frames.len()];
        let elapsed_secs = state.busy_start.map(|t| t.elapsed().as_secs()).unwrap_or(0);

        let status_text = if state.busy_status.is_empty() {
            "Consulting AI provider & cluster state..."
        } else {
            &state.busy_status
        };

        let busy_line = Line::from(vec![
            Span::styled(
                format!("  {} ", spinner),
                Style::default()
                    .fg(Theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{} ", status_text),
                Style::default()
                    .fg(Theme::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("({}s elapsed)", elapsed_secs),
                Style::default().fg(Theme::DIM),
            ),
        ]);
        let wrapped_busy = wrap_line(busy_line, content_width);
        rendered_lines.extend(wrapped_busy);
    }

    // Add breathing room of two empty lines between generated text and the input window
    rendered_lines.push(Line::from(""));
    rendered_lines.push(Line::from(""));

    // Cache plain text lines for selection extraction (1:1 with visual screen rows)
    let plain: Vec<String> = rendered_lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    *state.plain_lines.borrow_mut() = plain;
    state.last_viewport_rect.set(chunks[0]);

    // Apply visual selection highlight if active
    if let Some(sel) = &state.selection {
        let (start, end) = sel.normalized();
        for (l_idx, line) in rendered_lines.iter_mut().enumerate() {
            if l_idx >= start.line && l_idx <= end.line {
                let c_start = if l_idx == start.line { start.col } else { 0 };
                let c_end = if l_idx == end.line {
                    end.col
                } else {
                    usize::MAX
                };
                if c_start < c_end {
                    *line = highlight_line_selection(line, c_start, c_end);
                }
            }
        }
    }

    let total_lines = rendered_lines.len();
    let viewport_height = chunks[0].height as usize;
    let max_scroll = total_lines.saturating_sub(viewport_height);
    state.last_max_scroll.set(max_scroll);
    state.last_total_lines.set(total_lines);

    let effective_scroll = state.effective_scroll();

    let history_widget = Paragraph::new(rendered_lines)
        .scroll((effective_scroll as u16, 0))
        .block(Block::default().padding(ratatui::widgets::Padding::new(1, 1, 0, 0)));
    f.render_widget(history_widget, chunks[0]);

    // 2. Input box
    let input_title = if state.is_busy {
        " Assistant is thinking... (<Ctrl+c> to Cancel, <Esc> to leave it running) ".to_string()
    } else if !state.slash_suggestions.is_empty() {
        " Ask Assistant (⚡ SRE Playbooks: <Tab>/<Enter> Apply, ↑/↓ Select, <Esc> Dismiss) "
            .to_string()
    } else if !state.auto_scroll && effective_scroll < max_scroll {
        format!(
            " Ask Assistant (<End> Follow bottom, <PageUp>/<PageDown> Scroll) [Line {}/{}] ",
            effective_scroll + 1,
            total_lines
        )
    } else {
        " Ask Assistant (Type '/' for SRE Playbooks, <Ctrl+Enter> New line, ↑/↓ History, <Ctrl+c> Copy, <Ctrl+s> Settings) ".to_string()
    };
    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if !state.slash_suggestions.is_empty() {
            Theme::ACCENT
        } else {
            Theme::CYAN
        }))
        .title(input_title);
    let visible_input_rows = input_box_height.saturating_sub(2);
    let scroll_y = if cursor_row >= visible_input_rows {
        (cursor_row + 1)
            .saturating_sub(visible_input_rows)
            .min((input_lines as u16).saturating_sub(visible_input_rows))
    } else {
        0
    };

    let input_widget = Paragraph::new(input_full_text)
        .block(input_block)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y, 0));
    f.render_widget(input_widget, chunks[2]);

    // 3. Floating Slash Command Suggestions Popup
    if !state.slash_suggestions.is_empty() {
        let max_visible = 7.min(state.slash_suggestions.len());
        let popup_height = (max_visible as u16) + 2; // borders
        let popup_y = chunks[2].y.saturating_sub(popup_height);
        let popup_width = chunks[2].width.saturating_sub(2).max(40);
        let popup_x = chunks[2].x + 1;
        let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

        f.render_widget(Clear, popup_area);

        // Window the suggestions if there are more than max_visible
        let sel_idx = state.slash_suggestion_idx;
        let start_idx = if sel_idx >= max_visible {
            sel_idx + 1 - max_visible
        } else {
            0
        };
        let end_idx = (start_idx + max_visible).min(state.slash_suggestions.len());

        let items: Vec<ListItem> = state.slash_suggestions[start_idx..end_idx]
            .iter()
            .enumerate()
            .map(|(rel_idx, skill)| {
                let actual_idx = start_idx + rel_idx;
                let is_selected = actual_idx == sel_idx;

                let prefix = if is_selected { " ▶ " } else { "   " };
                let cmd_display = format!("/{}", skill.command);
                let target_hint = if !skill.target_placeholder().is_empty() {
                    format!(" [{}]", skill.target_placeholder())
                } else {
                    String::new()
                };

                let row_style = if is_selected {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Theme::CYAN)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Theme::FG)
                };

                let mut spans = vec![
                    Span::styled(prefix, row_style),
                    Span::styled(
                        cmd_display,
                        if is_selected {
                            row_style
                        } else {
                            Style::default()
                                .fg(Theme::CYAN)
                                .add_modifier(Modifier::BOLD)
                        },
                    ),
                ];
                if !target_hint.is_empty() {
                    spans.push(Span::styled(
                        target_hint,
                        if is_selected {
                            row_style
                        } else {
                            Style::default().fg(Theme::YELLOW)
                        },
                    ));
                }
                spans.push(Span::styled(
                    format!(" - {}", skill.description),
                    if is_selected {
                        row_style
                    } else {
                        Style::default().fg(Theme::DIM)
                    },
                ));

                ListItem::new(Line::from(spans))
            })
            .collect();

        let popup_title = format!(
            " ⚡ SRE Playbooks & Slash Commands ({}/{}) [<Tab>/<Enter>: Apply, ↑/↓: Select] ",
            sel_idx + 1,
            state.slash_suggestions.len()
        );

        let popup_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Theme::BORDER_FOCUS))
            .title(Span::styled(
                popup_title,
                Style::default()
                    .fg(Theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ));

        let list_widget = List::new(items).block(popup_block);
        f.render_widget(list_widget, popup_area);
    }
}

/// Formats message text lines, detecting and rendering Markdown structures:
/// - Aligned box-drawing tables
/// - Framed code blocks (```lang ... ```)
/// - Bold colored headings (#, ##, ###, ####)
/// - Bullet and numbered lists (•, ◦, 1.)
/// - Blockquotes (▎)
/// - Horizontal dividers (───)
/// - Inline markdown: `code`, **bold**, *italic*, [link](url), ~~strikethrough~~
pub fn format_message_content(out: &mut Vec<Line<'static>>, content: &str) {
    format_message_content_with_width(out, content, None);
}

pub fn format_message_content_with_width(
    out: &mut Vec<Line<'static>>,
    content: &str,
    max_width: Option<usize>,
) {
    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        // 1. Fenced Code Block: ```lang
        if trimmed.starts_with("```") {
            let lang = trimmed.trim_start_matches('`').trim();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() && lines[i].trim().starts_with("```") {
                i += 1; // skip closing ```
            }
            render_code_block(out, lang, &code_lines, max_width);
            continue;
        }

        // 2. Markdown Table
        if is_table_row(line) && i + 1 < lines.len() && is_table_separator(lines[i + 1]) {
            let header_line = lines[i];
            i += 2; // skip header and separator
            let mut row_lines = Vec::new();
            while i < lines.len() && is_table_row(lines[i]) && !is_table_separator(lines[i]) {
                row_lines.push(lines[i]);
                i += 1;
            }
            render_markdown_table(out, header_line, &row_lines, max_width);
            continue;
        }

        // 3. Horizontal Rule: --- or *** or ___
        if (trimmed.starts_with("---") || trimmed.starts_with("***") || trimmed.starts_with("___"))
            && trimmed
                .chars()
                .all(|c| c == '-' || c == '*' || c == '_' || c.is_whitespace())
            && trimmed.len() >= 3
        {
            let hr_len = max_width.map(|w| w.saturating_sub(4).max(10)).unwrap_or(72);
            out.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("─".repeat(hr_len), Style::default().fg(Theme::BORDER)),
            ]));
            i += 1;
            continue;
        }

        // 4. Headings: #, ##, ###, ####
        if trimmed.starts_with("# ") {
            let heading_text = trimmed[2..].trim();
            out.push(Line::from(""));
            let mut spans = vec![Span::styled(
                "  ▌ ",
                Style::default()
                    .fg(Theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            )];
            spans.extend(parse_inline_markdown_with_base_style(
                heading_text,
                Style::default()
                    .fg(Theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ));
            out.push(Line::from(spans));
            i += 1;
            continue;
        } else if trimmed.starts_with("## ") {
            let heading_text = trimmed[3..].trim();
            out.push(Line::from(""));
            let mut spans = vec![Span::styled(
                "  ▌ ",
                Style::default()
                    .fg(Theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            )];
            spans.extend(parse_inline_markdown_with_base_style(
                heading_text,
                Style::default()
                    .fg(Theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
            out.push(Line::from(spans));
            i += 1;
            continue;
        } else if trimmed.starts_with("### ") {
            let heading_text = trimmed[4..].trim();
            let mut spans = vec![Span::styled(
                "  ● ",
                Style::default()
                    .fg(Theme::YELLOW)
                    .add_modifier(Modifier::BOLD),
            )];
            spans.extend(parse_inline_markdown_with_base_style(
                heading_text,
                Style::default()
                    .fg(Theme::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ));
            out.push(Line::from(spans));
            i += 1;
            continue;
        } else if trimmed.starts_with("#### ") {
            let heading_text = trimmed[5..].trim();
            let mut spans = vec![Span::styled(
                "    ",
                Style::default().fg(Theme::FG).add_modifier(Modifier::BOLD),
            )];
            spans.extend(parse_inline_markdown_with_base_style(
                heading_text,
                Style::default().fg(Theme::FG).add_modifier(Modifier::BOLD),
            ));
            out.push(Line::from(spans));
            i += 1;
            continue;
        }

        // 5. Blockquote: > text
        if trimmed.starts_with('>') {
            let quote_text = trimmed.trim_start_matches('>').trim();
            let mut spans = vec![
                Span::raw("  "),
                Span::styled("▎ ", Style::default().fg(Theme::YELLOW)),
            ];
            spans.extend(parse_inline_markdown_with_base_style(
                quote_text,
                Style::default()
                    .fg(Theme::DIM)
                    .add_modifier(Modifier::ITALIC),
            ));
            out.push(Line::from(spans));
            i += 1;
            continue;
        }

        // 6. Bullet lists: - , * , +
        let leading_spaces = line.len() - line.trim_start().len();
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
            let item_text = &trimmed[2..];
            let bullet_symbol = if leading_spaces >= 2 { "◦ " } else { "• " };
            let bullet_color = if leading_spaces >= 2 {
                Theme::YELLOW
            } else {
                Theme::CYAN
            };
            let indent = " ".repeat(leading_spaces + 2);
            let mut spans = vec![
                Span::raw(indent),
                Span::styled(
                    bullet_symbol,
                    Style::default()
                        .fg(bullet_color)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            let normalized_item = ensure_spacing_after_periods(item_text);
            spans.extend(parse_inline_markdown(&normalized_item));
            out.push(Line::from(spans));
            i += 1;
            continue;
        }

        // 7. Numbered lists: 1. , 2.
        if let Some(dot_pos) = trimmed.find(". ") {
            let prefix = &trimmed[..dot_pos];
            if !prefix.is_empty() && prefix.chars().all(|c| c.is_numeric()) {
                let item_text = &trimmed[dot_pos + 2..];
                let indent = " ".repeat(leading_spaces + 2);
                let mut spans = vec![
                    Span::raw(indent),
                    Span::styled(
                        format!("{}. ", prefix),
                        Style::default()
                            .fg(Theme::YELLOW)
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                let normalized_item = ensure_spacing_after_periods(item_text);
                spans.extend(parse_inline_markdown(&normalized_item));
                out.push(Line::from(spans));
                i += 1;
                continue;
            }
        }

        // 8. Normal text paragraph
        render_text_line(out, line);
        i += 1;
    }
}

fn wrap_code_line(line: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let total_w = unicode_width::UnicodeWidthStr::width(line);
    if total_w <= width {
        return vec![line.to_string()];
    }

    let leading_spaces = line.len() - line.trim_start().len();
    let indent_str = &line[..leading_spaces];
    let content = &line[leading_spaces..];

    let mut result = Vec::new();
    let mut current_line = indent_str.to_string();
    let mut current_w = unicode_width::UnicodeWidthStr::width(indent_str);

    // Tokenize content by whitespace and common punctuation delimiters
    let mut tokens = Vec::new();
    let mut cur_token = String::new();
    for ch in content.chars() {
        cur_token.push(ch);
        if ch == ' ' || ch == ',' || ch == '/' || ch == '-' || ch == ';' {
            tokens.push(cur_token.clone());
            cur_token.clear();
        }
    }
    if !cur_token.is_empty() {
        tokens.push(cur_token);
    }

    let cont_indent = if leading_spaces > 0 {
        indent_str.to_string()
    } else {
        "  ".to_string()
    };
    let cont_indent_w = unicode_width::UnicodeWidthStr::width(cont_indent.as_str());

    for token in tokens {
        let token_w = unicode_width::UnicodeWidthStr::width(token.as_str());
        if current_w + token_w <= width {
            current_line.push_str(&token);
            current_w += token_w;
        } else {
            if current_w > unicode_width::UnicodeWidthStr::width(indent_str)
                && !current_line.trim().is_empty()
            {
                result.push(current_line);
                current_line = cont_indent.clone();
                current_w = cont_indent_w;
            }

            let token_trimmed = if current_line == cont_indent {
                token.trim_start()
            } else {
                token.as_str()
            };
            let token_trimmed_w = unicode_width::UnicodeWidthStr::width(token_trimmed);

            if current_w + token_trimmed_w <= width {
                current_line.push_str(token_trimmed);
                current_w += token_trimmed_w;
            } else {
                for ch in token_trimmed.chars() {
                    let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                    if current_w + ch_w > width && !current_line.trim().is_empty() {
                        result.push(current_line);
                        current_line = cont_indent.clone();
                        current_w = cont_indent_w;
                    }
                    current_line.push(ch);
                    current_w += ch_w;
                }
            }
        }
    }

    if !current_line.trim().is_empty() || result.is_empty() {
        result.push(current_line);
    }

    result
}

fn render_code_block(
    out: &mut Vec<Line<'static>>,
    lang: &str,
    code_lines: &[&str],
    max_width: Option<usize>,
) {
    let border_style = Style::default().fg(Theme::BORDER);
    let lang_display = if lang.is_empty() { "code" } else { lang };

    let box_w = max_width.map(|w| w.saturating_sub(2).max(20)).unwrap_or(67);
    let inner_w = box_w.saturating_sub(2).max(10);

    // Header border: ┌── lang ────────────────────────────────────────
    let header_prefix = format!("── {} ", lang_display);
    let bar_len = (box_w.saturating_sub(2)).saturating_sub(header_prefix.len());
    let top_line = format!("┌{}{}", header_prefix, "─".repeat(bar_len));
    out.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(top_line, border_style),
    ]));

    // Code lines with prefix "│ "
    for code_line in code_lines {
        if code_line.trim().is_empty() {
            out.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("│", border_style),
            ]));
            continue;
        }

        let wrapped_sub_lines = wrap_code_line(code_line, inner_w);
        let trimmed_code = code_line.trim_start();
        let is_comment = trimmed_code.starts_with('#') || trimmed_code.starts_with("//");
        let is_kv = trimmed_code.contains(':') && !trimmed_code.starts_with("http");

        for (idx, sub_line) in wrapped_sub_lines.into_iter().enumerate() {
            let mut spans = vec![Span::raw("  "), Span::styled("│ ", border_style)];

            if is_comment {
                spans.push(Span::styled(
                    sub_line,
                    Style::default()
                        .fg(Theme::DIM)
                        .add_modifier(Modifier::ITALIC),
                ));
            } else if is_kv && idx == 0 {
                if let Some(colon_idx) = sub_line.find(':') {
                    let key = &sub_line[..=colon_idx];
                    let val = &sub_line[colon_idx + 1..];
                    spans.push(Span::styled(
                        key.to_string(),
                        Style::default().fg(Theme::CYAN),
                    ));
                    spans.push(Span::styled(
                        val.to_string(),
                        Style::default().fg(Theme::FG),
                    ));
                } else {
                    spans.push(Span::styled(sub_line, Style::default().fg(Theme::FG)));
                }
            } else {
                spans.push(Span::styled(sub_line, Style::default().fg(Theme::FG)));
            }
            out.push(Line::from(spans));
        }
    }

    // Bottom border: └────────────────────────────────────────────────
    let bot_bar_len = box_w.saturating_sub(1);
    out.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(format!("└{}", "─".repeat(bot_bar_len)), border_style),
    ]));
}

fn is_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.matches('|').count() >= 2
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') || !trimmed.ends_with('|') {
        return false;
    }
    trimmed
        .chars()
        .all(|c| c == '|' || c == '-' || c == ':' || c.is_whitespace())
}

fn parse_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 2 {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    inner.split('|').map(|c| c.trim().to_string()).collect()
}

fn clean_cell_text(s: &str) -> String {
    let mut cleaned = s.trim().to_string();
    if cleaned.contains('`') {
        cleaned = cleaned.replace('`', "");
    }
    if (cleaned.starts_with('\'') && cleaned.ends_with('\''))
        || (cleaned.starts_with('"') && cleaned.ends_with('"'))
    {
        if cleaned.len() >= 2 {
            cleaned = cleaned[1..cleaned.len() - 1].trim().to_string();
        }
    }
    cleaned
}

fn wrap_cell_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(3);
    if text.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let trimmed = paragraph.trim();
        if trimmed.is_empty() {
            lines.push(String::new());
            continue;
        }

        let mut tokens = Vec::new();
        let mut current_token = String::new();
        for ch in trimmed.chars() {
            current_token.push(ch);
            if ch == ' ' || ch == ',' || ch == '/' || ch == '-' {
                tokens.push(current_token.clone());
                current_token.clear();
            }
        }
        if !current_token.is_empty() {
            tokens.push(current_token);
        }

        let mut current_line = String::new();
        let mut current_len = 0;

        for token in tokens {
            let token_w = unicode_width::UnicodeWidthStr::width(token.as_str());
            if current_len == 0 {
                if token_w <= width {
                    current_line.push_str(&token);
                    current_len += token_w;
                } else {
                    for ch in token.chars() {
                        let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                        if current_len + ch_w > width && !current_line.is_empty() {
                            lines.push(current_line);
                            current_line = String::new();
                            current_len = 0;
                        }
                        current_line.push(ch);
                        current_len += ch_w;
                    }
                }
            } else if current_len + token_w <= width {
                current_line.push_str(&token);
                current_len += token_w;
            } else {
                let trimmed_line = current_line.trim_end().to_string();
                if !trimmed_line.is_empty() {
                    lines.push(trimmed_line);
                }
                current_line = String::new();
                current_len = 0;
                let token_trimmed = token.trim_start();
                let token_trimmed_w = unicode_width::UnicodeWidthStr::width(token_trimmed);
                if token_trimmed_w <= width {
                    current_line.push_str(token_trimmed);
                    current_len += token_trimmed_w;
                } else {
                    for ch in token_trimmed.chars() {
                        let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1);
                        if current_len + ch_w > width && !current_line.is_empty() {
                            lines.push(current_line);
                            current_line = String::new();
                            current_len = 0;
                        }
                        current_line.push(ch);
                        current_len += ch_w;
                    }
                }
            }
        }

        let final_line = current_line.trim_end().to_string();
        if !final_line.is_empty() {
            lines.push(final_line);
        }
    }

    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub fn render_markdown_table(
    out: &mut Vec<Line<'static>>,
    header_line: &str,
    row_lines: &[&str],
    max_width: Option<usize>,
) {
    let raw_headers = parse_cells(header_line);
    let headers: Vec<String> = raw_headers
        .into_iter()
        .map(|h| clean_cell_text(&h))
        .collect();
    if headers.is_empty() {
        return;
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    for r in row_lines {
        let cells: Vec<String> = parse_cells(r)
            .into_iter()
            .map(|c| clean_cell_text(&c))
            .collect();
        if !cells.is_empty() {
            rows.push(cells);
        }
    }

    let num_cols = headers.len();
    let mut col_widths: Vec<usize> = headers
        .iter()
        .map(|h| unicode_width::UnicodeWidthStr::width(h.as_str()).max(3))
        .collect();

    for r in &rows {
        for (c_idx, cell) in r.iter().enumerate() {
            if c_idx < col_widths.len() {
                col_widths[c_idx] =
                    col_widths[c_idx].max(unicode_width::UnicodeWidthStr::width(cell.as_str()));
            }
        }
    }

    // Overhead: "  " (2) + "┌" (1) + per col: "──" (2 padding) + "┬" (1 border) => 2 + 1 + num_cols * 3
    let overhead = 2 + 1 + num_cols * 3;
    if let Some(max_w) = max_width {
        let available = max_w.saturating_sub(overhead);
        if available >= num_cols * 4 {
            while col_widths.iter().sum::<usize>() > available {
                let max_width_val = *col_widths.iter().max().unwrap_or(&0);
                if max_width_val <= 6 {
                    break;
                }
                if let Some(idx) = col_widths.iter().position(|&w| w == max_width_val) {
                    col_widths[idx] -= 1;
                }
            }
        }
    }

    let border_style = Style::default().fg(Theme::BORDER);
    let header_style = Style::default()
        .fg(Theme::CYAN)
        .add_modifier(Modifier::BOLD);

    // 1. Top border: ┌────────┬────────┐
    let mut top_spans = vec![Span::raw("  "), Span::styled("┌", border_style)];
    for (i, w) in col_widths.iter().enumerate() {
        top_spans.push(Span::styled("─".repeat(*w + 2), border_style));
        if i + 1 < col_widths.len() {
            top_spans.push(Span::styled("┬", border_style));
        } else {
            top_spans.push(Span::styled("┐", border_style));
        }
    }
    out.push(Line::from(top_spans));

    // 2. Header row (multi-line wrapped if needed)
    let header_cells_lines: Vec<Vec<String>> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| wrap_cell_text(h, col_widths.get(i).copied().unwrap_or(10)))
        .collect();
    let header_height = header_cells_lines
        .iter()
        .map(|lines| lines.len())
        .max()
        .unwrap_or(1);

    for sub_idx in 0..header_height {
        let mut hdr_spans = vec![Span::raw("  "), Span::styled("│", border_style)];
        for (i, w) in col_widths.iter().enumerate() {
            let title = header_cells_lines
                .get(i)
                .and_then(|lines| lines.get(sub_idx))
                .map(String::as_str)
                .unwrap_or("");
            let title_len = unicode_width::UnicodeWidthStr::width(title);
            let pad = w.saturating_sub(title_len);
            hdr_spans.push(Span::raw(" "));
            hdr_spans.push(Span::styled(title.to_string(), header_style));
            hdr_spans.push(Span::raw(" ".repeat(pad + 1)));
            hdr_spans.push(Span::styled("│", border_style));
        }
        out.push(Line::from(hdr_spans));
    }

    // 3. Header-Data divider: ├────────┼────────┤
    let mut mid_spans = vec![Span::raw("  "), Span::styled("├", border_style)];
    for (i, w) in col_widths.iter().enumerate() {
        mid_spans.push(Span::styled("─".repeat(*w + 2), border_style));
        if i + 1 < col_widths.len() {
            mid_spans.push(Span::styled("┼", border_style));
        } else {
            mid_spans.push(Span::styled("┤", border_style));
        }
    }
    out.push(Line::from(mid_spans));

    // 4. Data rows (multi-line wrapped)
    for row in rows {
        let row_cells_lines: Vec<Vec<String>> = col_widths
            .iter()
            .enumerate()
            .map(|(i, &w)| {
                let cell_raw = row.get(i).map(String::as_str).unwrap_or("");
                wrap_cell_text(cell_raw, w)
            })
            .collect();
        let row_height = row_cells_lines
            .iter()
            .map(|lines| lines.len())
            .max()
            .unwrap_or(1);

        for sub_idx in 0..row_height {
            let mut row_spans = vec![Span::raw("  "), Span::styled("│", border_style)];
            for (i, w) in col_widths.iter().enumerate() {
                let val = row_cells_lines
                    .get(i)
                    .and_then(|lines| lines.get(sub_idx))
                    .map(String::as_str)
                    .unwrap_or("");
                let val_len = unicode_width::UnicodeWidthStr::width(val);
                let pad = w.saturating_sub(val_len);
                row_spans.push(Span::raw(" "));

                let cell_style = if val.chars().all(|c| c.is_numeric() || c == '.') {
                    Style::default().fg(Theme::YELLOW)
                } else if val.ends_with("GiB")
                    || val.ends_with("MiB")
                    || val.ends_with("GB")
                    || val.ends_with("MB")
                {
                    Style::default().fg(Theme::GREEN)
                } else if val.contains('/') || val.starts_with("data-") || val.starts_with("gpu-") {
                    Style::default().fg(Theme::CYAN)
                } else if val == "Ready" || val == "True" {
                    Style::default().fg(Theme::GREEN)
                } else {
                    Style::default().fg(Theme::FG)
                };

                row_spans.push(Span::styled(val.to_string(), cell_style));
                row_spans.push(Span::raw(" ".repeat(pad + 1)));
                row_spans.push(Span::styled("│", border_style));
            }
            out.push(Line::from(row_spans));
        }
    }

    // 5. Bottom border: └────────┴────────┘
    let mut bot_spans = vec![Span::raw("  "), Span::styled("└", border_style)];
    for (i, w) in col_widths.iter().enumerate() {
        bot_spans.push(Span::styled("─".repeat(*w + 2), border_style));
        if i + 1 < col_widths.len() {
            bot_spans.push(Span::styled("┴", border_style));
        } else {
            bot_spans.push(Span::styled("┘", border_style));
        }
    }
    out.push(Line::from(bot_spans));
}

/// Ensures that sentences separated by a period have a space after the period.
/// Handles cases where multi-part assistant outputs or separate stream blocks are concatenated without spaces (e.g. `deployed.HAMi`, `doing.ArgoCD`, `GPUs.I`).
/// Preserves code spans within backticks (`...`), URLs, decimal numbers, and abbreviations (e.g. U.S.A.).
pub fn ensure_spacing_after_periods(text: &str) -> String {
    let mut result = String::with_capacity(text.len() + 8);
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut in_code_span = false;

    let mut i = 0;
    while i < len {
        let c = chars[i];
        if c == '`' {
            in_code_span = !in_code_span;
            result.push(c);
            i += 1;
            continue;
        }

        result.push(c);

        if !in_code_span && c == '.' && i + 1 < len {
            let next_char = chars[i + 1];
            // If next char is an uppercase letter, and previous char is an alphabetic character
            if next_char.is_ascii_uppercase() && i > 0 && chars[i - 1].is_alphabetic() {
                // Check that it's not an abbreviation like U.S.A. or St.
                let prev_prev_is_dot = i >= 2 && chars[i - 2] == '.';
                let next_next_is_dot = i + 2 < len && chars[i + 2] == '.';
                if !prev_prev_is_dot && !next_next_is_dot {
                    result.push(' ');
                }
            }
        }
        i += 1;
    }

    result
}

fn is_line_blank(line: &Line<'_>) -> bool {
    line.spans.is_empty() || line.spans.iter().all(|s| s.content.trim().is_empty())
}

pub fn push_blank_line_if_needed(out: &mut Vec<Line<'static>>) {
    if !out.is_empty() && !is_line_blank(out.last().unwrap()) {
        out.push(Line::from(""));
    }
}

fn render_text_line(out: &mut Vec<Line<'static>>, line: &str) {
    if line.trim().is_empty() {
        push_blank_line_if_needed(out);
        return;
    }
    let normalized = ensure_spacing_after_periods(line);
    let spans = parse_inline_markdown(&normalized);
    out.push(Line::from(spans));
}

pub fn parse_inline_markdown(line: &str) -> Vec<Span<'static>> {
    parse_inline_markdown_with_base_style(line, Style::default().fg(Theme::FG))
}

pub fn parse_inline_markdown_with_base_style(line: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut text_buf = String::new();

    let flush_buf = |buf: &mut String, out: &mut Vec<Span<'static>>, style: Style| {
        if !buf.is_empty() {
            out.push(Span::styled(std::mem::take(buf), style));
        }
    };

    while i < chars.len() {
        // 1. Inline Code: `code`
        if chars[i] == '`' {
            flush_buf(&mut text_buf, &mut spans, base);
            i += 1;
            let mut code_buf = String::new();
            while i < chars.len() && chars[i] != '`' {
                code_buf.push(chars[i]);
                i += 1;
            }
            if i < chars.len() && chars[i] == '`' {
                i += 1; // skip closing `
            }
            spans.push(Span::styled(
                code_buf,
                Style::default()
                    .fg(Theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
            continue;
        }

        // 2. Bold + Italic: ***text***
        if i + 2 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' && chars[i + 2] == '*' {
            flush_buf(&mut text_buf, &mut spans, base);
            i += 3;
            let mut inner = String::new();
            while i + 2 < chars.len()
                && !(chars[i] == '*' && chars[i + 1] == '*' && chars[i + 2] == '*')
            {
                inner.push(chars[i]);
                i += 1;
            }
            if i + 2 < chars.len() {
                i += 3; // skip closing ***
            }
            spans.push(Span::styled(
                inner,
                base.add_modifier(Modifier::BOLD | Modifier::ITALIC)
                    .fg(Theme::YELLOW),
            ));
            continue;
        }

        // 3. Bold: **text**
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            flush_buf(&mut text_buf, &mut spans, base);
            i += 2;
            let mut inner = String::new();
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '*') {
                inner.push(chars[i]);
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2; // skip closing **
            }
            spans.push(Span::styled(
                inner,
                base.add_modifier(Modifier::BOLD).fg(Theme::YELLOW),
            ));
            continue;
        }

        // 4. Italic: *text* (single asterisk)
        if chars[i] == '*' && (i == 0 || chars[i - 1] != '\\') {
            flush_buf(&mut text_buf, &mut spans, base);
            i += 1;
            let mut inner = String::new();
            while i < chars.len() && chars[i] != '*' {
                inner.push(chars[i]);
                i += 1;
            }
            if i < chars.len() && chars[i] == '*' {
                i += 1; // skip closing *
            }
            spans.push(Span::styled(inner, base.add_modifier(Modifier::ITALIC)));
            continue;
        }

        // 5. Link: [label](url)
        if chars[i] == '[' {
            if let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']') {
                let bracket_end = i + 1 + close_bracket;
                if bracket_end + 1 < chars.len() && chars[bracket_end + 1] == '(' {
                    if let Some(close_paren) =
                        chars[bracket_end + 2..].iter().position(|&c| c == ')')
                    {
                        let paren_end = bracket_end + 2 + close_paren;
                        flush_buf(&mut text_buf, &mut spans, base);
                        let label: String = chars[i + 1..bracket_end].iter().collect();
                        let url: String = chars[bracket_end + 2..paren_end].iter().collect();
                        spans.push(Span::styled(
                            label,
                            Style::default()
                                .fg(Theme::CYAN)
                                .add_modifier(Modifier::UNDERLINED),
                        ));
                        spans.push(Span::styled(
                            format!(" ({})", url),
                            Style::default().fg(Theme::DIM),
                        ));
                        i = paren_end + 1;
                        continue;
                    }
                }
            }
        }

        // 6. Strikethrough: ~~text~~
        if i + 1 < chars.len() && chars[i] == '~' && chars[i + 1] == '~' {
            flush_buf(&mut text_buf, &mut spans, base);
            i += 2;
            let mut inner = String::new();
            while i + 1 < chars.len() && !(chars[i] == '~' && chars[i + 1] == '~') {
                inner.push(chars[i]);
                i += 1;
            }
            if i + 1 < chars.len() {
                i += 2; // skip closing ~~
            }
            spans.push(Span::styled(
                inner,
                base.add_modifier(Modifier::CROSSED_OUT).fg(Theme::DIM),
            ));
            continue;
        }

        text_buf.push(chars[i]);
        i += 1;
    }

    flush_buf(&mut text_buf, &mut spans, base);
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_message_content_with_table() {
        let content = "\
Here are the nodes with GPUs:

| Node | Physical GPUs | Allocatable | Memory each |
|---|---|---|---|
| `gpu-node-1` | 1 | 10 | 15 GiB |
| `gpu-node-2` | 2 | 20 | 15 GiB |

All nodes nominal.";

        let mut lines = Vec::new();
        format_message_content(&mut lines, content);

        let text_dump: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text_dump.contains("┌"));
        assert!(text_dump.contains("┬"));
        assert!(text_dump.contains("┐"));
        assert!(text_dump.contains("│ Node"));
        assert!(text_dump.contains("│ gpu-node-1"));
        assert!(text_dump.contains("15 GiB"));
        assert!(text_dump.contains("└"));
    }

    #[test]
    fn test_format_message_content_with_wide_table_wrapping_and_budget() {
        let content = "\
| Node | Node pool | Physical GPU | GPU model | 'nvidia.com/gpu' (allocatable) | Status | Taints |
|---|---|---|---|---|---|---|
| data-processing-prod-gpu-flink-t4x1-3ueps | data-processing-prod-gpu-flink-t4x1 | 1x T4 | NVIDIA Tesla T4 | 10 | Ready | `trivago.com/gpu=true`, `gpu.trivago.com/dedicated=true` |
";

        let mut lines = Vec::new();
        // Constrain table to 90 columns width
        format_message_content_with_width(&mut lines, content, Some(90));

        let text_dump: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        for l in &lines {
            let line_w: usize = l
                .spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(
                line_w <= 90,
                "line exceeded 90 chars: '{}' (width {})",
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>(),
                line_w
            );
        }

        assert!(text_dump.contains("trivago"));
        assert!(text_dump.contains("dedicated"));
        assert!(text_dump.contains("┐"));
        assert!(text_dump.contains("┘"));
    }

    #[test]
    fn test_format_message_content_with_code_block() {
        let content = "\
Example config:
```yaml
apiVersion: v1
kind: Pod
metadata:
  name: gpu-test
```
Done.";

        let mut lines = Vec::new();
        format_message_content(&mut lines, content);

        let text_dump: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text_dump.contains("┌── yaml"));
        assert!(text_dump.contains("│ apiVersion: v1"));
        assert!(text_dump.contains("│ kind: Pod"));
        assert!(text_dump.contains("└"));
        // Make sure no raw ``` remains
        assert!(!text_dump.contains("```"));
    }

    #[test]
    fn test_format_message_content_with_long_code_block_wrapping() {
        let content = "\
Events: FailedScheduling from optimize-scheduler:
```code
0/20 nodes are available: 1 node(s) were unschedulable, 11 node(s) didn't match Pod's node affinity/selector, 2 Insufficient cpu, 2 node(s) had untolerated taint(s), 6 Insufficient memory.
```";

        let mut lines = Vec::new();
        format_message_content_with_width(&mut lines, content, Some(80));

        for l in &lines {
            let line_w: usize = l
                .spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(
                line_w <= 80,
                "line exceeded 80 chars: '{}' (width {})",
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>(),
                line_w
            );
        }

        let code_box_lines: Vec<String> = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .filter(|s| s.contains('│'))
            .collect();

        // Ensure the long event wrapped across multiple boxed lines
        assert!(
            code_box_lines.len() >= 3,
            "expected at least 3 wrapped lines for long event, got {}",
            code_box_lines.len()
        );
        for line in &code_box_lines {
            assert!(
                line.starts_with("  │ "),
                "each wrapped code line must maintain left border prefix, got: '{}'",
                line
            );
        }
    }

    #[test]
    fn test_inline_markdown_rendering() {
        let line = "In the current context `data-processing-prod-eu-dus1`, **4 of 32 nodes** advertise a GPU.";
        let spans = parse_inline_markdown(line);
        let text_dump: String = spans.iter().map(|s| s.content.as_ref()).collect();

        // Ensure backticks and asterisks are stripped
        assert_eq!(
            text_dump,
            "In the current context data-processing-prod-eu-dus1, 4 of 32 nodes advertise a GPU."
        );
        assert!(!text_dump.contains('`'));
        assert!(!text_dump.contains('*'));
    }

    #[test]
    fn test_headings_and_lists() {
        let content = "\
### GPU Nodes Overview
- Node 1: T4
- Node 2: A100
> Important notice: check quotas.";

        let mut lines = Vec::new();
        format_message_content(&mut lines, content);

        let text_dump: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text_dump.contains("● GPU Nodes Overview"));
        assert!(text_dump.contains("• Node 1: T4"));
        assert!(text_dump.contains("• Node 2: A100"));
        assert!(text_dump.contains("▎ Important notice: check quotas."));
        // Make sure raw ### and - are not in the rendered output
        assert!(!text_dump.contains("###"));
    }

    #[test]
    fn test_timestamp_added_to_messages() {
        let mut state = AssistantViewState::new();
        assert!(!state.messages[0].timestamp.is_empty());

        state.add_user_message("test user question".to_string());
        assert_eq!(state.messages.len(), 2);
        assert!(!state.messages[1].timestamp.is_empty());

        state.add_assistant_message("test assistant reply".to_string());
        assert_eq!(state.messages.len(), 3);
        assert!(!state.messages[2].timestamp.is_empty());
    }

    #[test]
    fn test_ensure_spacing_after_periods() {
        let input = "deployed.HAMi is running. Next doing.ArgoCD owns it. GPUs.I have";
        let output = ensure_spacing_after_periods(input);
        assert_eq!(
            output,
            "deployed. HAMi is running. Next doing. ArgoCD owns it. GPUs. I have"
        );

        // Code spans preserved
        let code_input = "Use `pod.Status` to inspect.";
        assert_eq!(
            ensure_spacing_after_periods(code_input),
            "Use `pod.Status` to inspect."
        );

        // Domain names and versions preserved
        let domain_input = "Visit https://srelens.io or v1.31.7 with 10.240.0.1";
        assert_eq!(
            ensure_spacing_after_periods(domain_input),
            "Visit https://srelens.io or v1.31.7 with 10.240.0.1"
        );

        // Abbreviations preserved
        let abbrev_input = "Made in the U.S.A. today.";
        assert_eq!(
            ensure_spacing_after_periods(abbrev_input),
            "Made in the U.S.A. today."
        );
    }

    #[test]
    fn test_append_stream_chunk_preserves_tokens_and_handles_boundaries() {
        let mut state = AssistantViewState::new();
        state.add_user_message("check cluster".to_string());
        state.append_stream_chunk("Version v1.31.");
        state.append_stream_chunk("7 is deployed.");
        state.append_stream_chunk(" Visit https://srelens.");
        state.append_stream_chunk("io for docs.");
        state.append_stream_chunk(" Run script.");
        state.append_stream_chunk("sh now.");
        assert_eq!(
            state.messages.last().unwrap().content,
            "Version v1.31.7 is deployed. Visit https://srelens.io for docs. Run script.sh now."
        );
    }

    #[test]
    fn test_assistant_prompt_history_up_and_down() {
        let mut state = AssistantViewState::new();
        state.start_turn("first prompt".to_string());
        state.start_turn("second prompt".to_string());
        state.start_turn("third prompt".to_string());

        // Now user types a draft "new query"
        state.input = "new query".to_string();

        // Up navigates backwards: third -> second -> first
        state.history_up();
        assert_eq!(state.input, "third prompt");

        state.history_up();
        assert_eq!(state.input, "second prompt");

        state.history_up();
        assert_eq!(state.input, "first prompt");

        // Cannot go past top
        state.history_up();
        assert_eq!(state.input, "first prompt");

        // Down navigates forwards: second -> third -> restores draft "new query"
        state.history_down();
        assert_eq!(state.input, "second prompt");

        state.history_down();
        assert_eq!(state.input, "third prompt");

        state.history_down();
        assert_eq!(state.input, "new query");
    }

    #[test]
    fn test_internal_meta_tools_filtered_and_toggle_expansion() {
        assert!(is_internal_meta_tool("getMcpTools"));
        assert!(is_internal_meta_tool("listMcpTools"));
        assert!(is_internal_meta_tool("hookAdditionalContexts"));
        assert!(!is_internal_meta_tool("srelens-k8s.listNodes"));
        assert!(!is_internal_meta_tool("k8s_listPods"));
        assert!(!is_internal_meta_tool("getObject"));

        let mut state = AssistantViewState::new();
        assert!(!state.expand_tools);
        state.toggle_tools_expansion();
        assert!(state.expand_tools);
        state.toggle_tools_expansion();
        assert!(!state.expand_tools);
    }

    #[test]
    fn test_assistant_mouse_selection_and_text_extraction() {
        let mut state = AssistantViewState::new();
        *state.plain_lines.borrow_mut() = vec![
            "Line 0: First line of assistant reply.".to_string(),
            "Line 1: Second line with important pod error.".to_string(),
            "Line 2: Third line concluding analysis.".to_string(),
        ];

        // 1. Single-line selection
        state.start_selection(0, 8); // start at "First"
        state.update_selection(0, 18); // select "First line"
        state.finish_selection(0, 18);
        assert_eq!(state.get_selected_text().as_deref(), Some("First line"));

        // 2. Inverted selection (dragging backwards from col 18 to col 8)
        state.start_selection(0, 18);
        state.update_selection(0, 8);
        state.finish_selection(0, 8);
        assert_eq!(state.get_selected_text().as_deref(), Some("First line"));

        // 3. Multi-line selection spanning lines 0 to 1
        state.start_selection(0, 19); // start at "of assistant reply."
        state.update_selection(1, 24); // end at "Line 1: Second line with"
        state.finish_selection(1, 24);
        let extracted = state.get_selected_text().unwrap();
        assert_eq!(extracted, "of assistant reply.\nLine 1: Second line with");

        // 4. Clear selection
        state.clear_selection();
        assert_eq!(state.get_selected_text(), None);
    }

    #[test]
    fn test_wrap_line_and_mid_sentence_selection() {
        // 1. Short line is unchanged
        let short = Line::from("hello world");
        let wrapped = wrap_line(short, 20);
        assert_eq!(wrapped.len(), 1);

        // 2. Long line wraps at spaces
        let long = Line::from("That is scheduler allocation, not live SM utilization. srelens node metrics are CPU/memory only, so this does not show whether those Flink processes are currently driving the cards at 0% or 100%.");
        let wrapped = wrap_line(long, 50);
        assert!(wrapped.len() >= 3);
        for l in &wrapped {
            let width: usize = l
                .spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert!(width <= 50, "wrapped line width {} exceeds 50", width);
        }

        // 3. Table rows are preserved intact
        let table_row =
            Line::from("│ data-processing-prod-gpu-t4-jt8ld │ gpu-t4 │ 2x T4 (15 GiB each) │");
        let wrapped_table = wrap_line(table_row, 30);
        assert_eq!(wrapped_table.len(), 1);
    }

    #[test]
    fn test_assistant_long_input_prompt_wrapping_and_dynamic_box_height() {
        let prompt = "Investigate Pod 'istio-ingress-internal-79dfbc7c48-fzp4k' in namespace 'istio-system': what is its current health status, are there any errors, crash loops or restarts, and what are the recommended fixes?";
        let full_text = format!("{}█", prompt);
        let inner_width = 80;

        let mut input_lines = 0;
        for raw_line in full_text.split('\n') {
            let line = Line::from(raw_line.to_string());
            input_lines += wrap_line(line, inner_width).len().max(1);
        }

        // At 80 columns, the ~182 character prompt wraps across at least 3 lines
        assert!(input_lines >= 3);

        // Height is line count + 2 borders
        let max_box_height = 8;
        let input_box_height = ((input_lines as u16) + 2).min(max_box_height).max(3);
        assert!(input_box_height >= 5);
        assert!(input_box_height <= 8);
    }

    #[test]
    fn test_assistant_cursor_navigation_and_editing() {
        let mut state = AssistantViewState::new();
        assert_eq!(state.cursor_pos(), 0);

        // Typing characters
        state.insert_char('h');
        state.insert_char('i');
        assert_eq!(state.input, "hi");
        assert_eq!(state.cursor_pos(), 2);

        // Left arrow
        state.move_cursor_left();
        assert_eq!(state.cursor_pos(), 1);

        // Inserting character in between
        state.insert_char('a');
        assert_eq!(state.input, "hai");
        assert_eq!(state.cursor_pos(), 2);

        // Home
        state.move_cursor_home();
        assert_eq!(state.cursor_pos(), 0);

        // Insert at beginning
        state.insert_char('o');
        assert_eq!(state.input, "ohai");
        assert_eq!(state.cursor_pos(), 1);

        // End
        state.move_cursor_end();
        assert_eq!(state.cursor_pos(), 4);

        // Right arrow at end stays at end
        state.move_cursor_right();
        assert_eq!(state.cursor_pos(), 4);

        // Backspace at end
        state.backspace();
        assert_eq!(state.input, "oha");
        assert_eq!(state.cursor_pos(), 3);

        // Left, then Delete (forward delete)
        state.move_cursor_left(); // at pos 2 ('a')
        assert_eq!(state.cursor_pos(), 2);
        state.delete(); // deletes 'a'
        assert_eq!(state.input, "oh");
        assert_eq!(state.cursor_pos(), 2);

        // Insert string
        state.insert_str(" beautiful world");
        assert_eq!(state.input, "oh beautiful world");

        // Word navigation
        state.move_cursor_word_left(); // moves before "world"
        assert_eq!(state.cursor_pos(), 13);
        state.move_cursor_word_left(); // moves before "beautiful"
        assert_eq!(state.cursor_pos(), 3);
        state.move_cursor_word_right(); // moves after "beautiful "
        assert_eq!(state.cursor_pos(), 13);

        // Delete word back
        state.delete_word_back(); // deletes "beautiful "
        assert_eq!(state.input, "oh world");
        assert_eq!(state.cursor_pos(), 3);

        // Clear input
        state.clear_input();
        assert_eq!(state.input, "");
        assert_eq!(state.cursor_pos(), 0);
    }

    #[test]
    fn test_assistant_history_seeding_from_messages() {
        let mut state = AssistantViewState::new();
        // Prompt history is empty, but messages has user messages with whitespace and duplicates
        state.messages.push(ChatMessage {
            role: "user".to_string(),
            content: "  seeded query  ".to_string(),
            timestamp: "12:00:00".to_string(),
            tool_calls: Vec::new(),
            token_usage: None,
        });
        state.messages.push(ChatMessage {
            role: "user".to_string(),
            content: "seeded query".to_string(),
            timestamp: "12:00:05".to_string(),
            tool_calls: Vec::new(),
            token_usage: None,
        });

        // Pressing Up seeds prompt_history with trimmed content and deduplicates
        state.history_up();
        assert_eq!(state.prompt_history.len(), 1);
        assert_eq!(state.prompt_history[0], "seeded query");
        assert_eq!(state.input, "seeded query");
        assert_eq!(state.cursor_pos(), 12);
    }

    #[test]
    fn test_format_message_collapses_consecutive_blank_lines() {
        let content = "\n\nFirst paragraph.\n\n\n\n\nSecond paragraph.\n\n\n### Heading\n\n\nThird paragraph.\n\n";
        let mut lines = Vec::new();
        format_message_content(&mut lines, content);

        let text_dump: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert_eq!(
            text_dump,
            "First paragraph.\n\nSecond paragraph.\n\n  ● Heading\n\nThird paragraph.\n"
        );
    }

    #[test]
    fn test_append_stream_chunk_collapses_excessive_newlines() {
        let mut state = AssistantViewState::new();
        state.add_user_message("prompt".to_string());
        state.append_stream_chunk("Step 1 done.\n\n");
        state.append_stream_chunk("\n\nStep 2 done.\n\n");
        state.append_stream_chunk("\n\n\nFinal answer.");

        let last_msg = state.messages.last().unwrap();
        assert_eq!(
            last_msg.content,
            "Step 1 done.\n\nStep 2 done.\n\nFinal answer."
        );
    }

    #[test]
    fn test_mouse_down_and_drag_selection_lifecycle() {
        let mut state = AssistantViewState::new();
        state.last_viewport_rect.set(Rect::new(0, 5, 80, 20));
        *state.plain_lines.borrow_mut() = (0..50).map(|i| format!("Line {:02}", i)).collect();
        state.last_max_scroll.set(30);
        state.auto_scroll = false;
        state.scroll_offset = 0;

        // Click outside viewport returns false and does not start selection
        assert!(!state.mouse_down(2, 10));
        assert!(!state.is_selecting);

        // Click inside viewport starts selection
        assert!(state.mouse_down(10, 5)); // row 10 (vp.y=5, so screen_row 5)
        assert!(state.is_selecting);
        assert_eq!(state.drag_scroll, None);

        // Drag inside viewport updates selection
        state.mouse_drag(12, 10);
        assert_eq!(state.drag_scroll, None);
        let sel = state.selection.as_ref().unwrap();
        assert_eq!(sel.end.line, 7); // scroll 0 + screen_row (12 - 5) = 7

        // Drag above top boundary triggers scroll up and Up zone
        state.scroll_offset = 10;
        state.auto_scroll = false;
        state.mouse_drag(2, 5); // 3 rows above vp.y=5
        assert_eq!(state.drag_scroll, Some(DragScrollZone::Up { ticks: 0 }));
        assert_eq!(state.scroll_offset, 7); // 10 - clamp(3, 1, 4) = 7
        assert_eq!(state.selection.as_ref().unwrap().end.line, 7);
        assert_eq!(state.selection.as_ref().unwrap().end.col, 0);

        // Stationary hold: tick accelerates ramp
        state.tick();
        assert_eq!(state.drag_scroll, Some(DragScrollZone::Up { ticks: 1 }));
        assert_eq!(state.scroll_offset, 6); // step = 1 + 1/2 = 1

        state.tick();
        assert_eq!(state.drag_scroll, Some(DragScrollZone::Up { ticks: 2 }));
        assert_eq!(state.scroll_offset, 4); // step = 1 + 2/2 = 2

        // Mouse up outside keeps boundary end col
        let text = state.mouse_up(2, 5);
        assert!(!state.is_selecting);
        assert_eq!(state.drag_scroll, None);
        assert!(text.is_some());

        // Esc / clear_selection clears all state including drag_scroll
        state.start_selection(0, 0);
        state.drag_scroll = Some(DragScrollZone::Up { ticks: 5 });
        state.clear_selection();
        assert!(!state.is_selecting);
        assert_eq!(state.selection, None);
        assert_eq!(state.drag_scroll, None);
    }
}
