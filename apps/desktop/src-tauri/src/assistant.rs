//! The in-app AI assistant: detect agent CLIs, spawn the chosen one against our
//! own MCP server, and stream normalized events to the WebView.

use std::sync::Arc;

use srelens_agent::adapter::{AgentInfo, AgentKind};
use srelens_agent::event::AgentEvent;
use srelens_agent::turn::{
    prepare_turn, sweep_cursor_chats, valid_resume_id, write_private_file, TempFile, TurnSpec,
};
use srelens_streams::sink::EventSink;

const CLAUDE_INSTALL: &str = "https://docs.anthropic.com/en/docs/claude-code/setup";
const CODEX_INSTALL: &str = "https://developers.openai.com/codex/cli/";
const CURSOR_INSTALL: &str = "https://docs.cursor.com/en/cli/overview";
const COPILOT_INSTALL: &str = "https://docs.github.com/copilot/how-tos/copilot-cli";

fn install_url(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => CLAUDE_INSTALL,
        AgentKind::Codex => CODEX_INSTALL,
        AgentKind::Cursor => CURSOR_INSTALL,
        AgentKind::Copilot => COPILOT_INSTALL,
        // The native agent installs nothing — it needs an API key, not a CLI.
        AgentKind::Srelens => "",
    }
}

/// No agent is gated: Claude, Codex, Cursor and Copilot are each boxed to srelens's
/// own MCP tools (see `srelens_agent::turn::prepare_turn`) and all four connect
/// and are selectable. Kept as a function (rather than deleted) so a future
/// agent that isn't ready can gate from here again.
fn is_gated(_kind: AgentKind) -> bool {
    false
}

/// Build an `AgentInfo`, resolving availability through the injected `resolve`
/// (real code passes a PATH lookup; tests pass a stub).
fn detect(kind: AgentKind, resolve: impl Fn(&str) -> Option<String>) -> AgentInfo {
    // The native agent has no binary to resolve; CLI kinds look theirs up.
    let path = kind.binary().and_then(&resolve);
    AgentInfo {
        kind,
        label: kind.label().to_string(),
        available: path.is_some(),
        path,
        version: None,
        install_url: install_url(kind).to_string(),
        gated: is_gated(kind),
    }
}

/// Enumerate every agent with its availability, for the picker: the four CLIs
/// (resolved on PATH) plus srelens's native agent (always listed, "available"
/// once a key is configured for the default provider).
#[tauri::command]
pub async fn agent_list(app: tauri::AppHandle) -> Result<Vec<AgentInfo>, String> {
    let paths = srelens_kube::toolbox::SearchPaths::from_env();
    let resolve = |bin: &str| resolve_agent(bin, &paths);
    Ok(vec![
        native_agent_info(&app),
        detect(AgentKind::Claude, resolve),
        detect(AgentKind::Codex, resolve),
        detect(AgentKind::Cursor, resolve),
        detect(AgentKind::Copilot, resolve),
    ])
}

/// The native agent's picker entry. It resolves no binary; it's "available"
/// once the default provider has an API key, otherwise it's shown but not
/// selectable (the composer points the user to Settings → Assistant).
fn native_agent_info(app: &tauri::AppHandle) -> AgentInfo {
    use tauri::Manager;
    let vault = app.state::<std::sync::Arc<crate::vault::Vault>>();
    let available = crate::llm_agent::llm_dir(app)
        .map(|dir| {
            let settings = crate::llm_config::load_settings(&dir.join("settings.json"));
            crate::llm_config::has_key(&vault, settings.default_provider)
        })
        .unwrap_or(false);
    AgentInfo {
        kind: AgentKind::Srelens,
        label: AgentKind::Srelens.label().to_string(),
        available,
        path: None,
        version: None,
        install_url: String::new(),
        gated: false,
    }
}

/// Locate an agent binary across both search paths: the app's own PATH first
/// (post `fix-path-env`, plus srelens's managed dirs), then broader system
/// locations the app doesn't search. This closes the prod gap where a CLI
/// installed under `~/.local/bin` — in `system_path` but not `app_path` — was
/// invisible to a packaged build even though a dev shell's inherited PATH
/// happened to cover it.
///
/// Each directory is resolved the way the OS would run the name, so on Windows
/// that is the `.cmd`/`.exe` shim and never npm's extensionless sh script beside
/// it, and on Unix a file this user may execute.
fn resolve_agent(bin: &str, paths: &srelens_kube::toolbox::SearchPaths) -> Option<String> {
    use srelens_kube::path_lookup::find_executable;
    find_executable(bin, &paths.app_path)
        .or_else(|| find_executable(bin, &paths.system_path))
        .map(|found| found.to_string_lossy().into_owned())
}

/// Map a sequence of raw stream-json lines to channel emits, returning whether
/// a `TurnDone` event was among them. Pure over the sink, so the parse→emit
/// path is unit-tested without spawning a process; `chat_send` also drives its
/// streaming loop through this so the tested contract is the one actually run.
/// `parse` is the agent-specific line parser (`claude::parse_line` or
/// `codex::parse_line`) — kept as a parameter rather than hardcoded so this
/// stays agent-agnostic and testable against either shape.
fn emit_events(
    sink: Arc<dyn EventSink>,
    channel: &str,
    lines: impl IntoIterator<Item = String>,
    parse: fn(&str) -> Vec<AgentEvent>,
) -> bool {
    let mut saw_done = false;
    for line in lines {
        for event in parse(&line) {
            saw_done |= matches!(event, AgentEvent::TurnDone);
            sink.emit(channel, serde_json::to_value(&event).unwrap());
        }
    }
    saw_done
}

/// Last non-empty line of a byte buffer, trimmed — used to turn a raw stderr
/// tail into a one-line error message instead of dumping a whole traceback
/// into the transcript.
fn last_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Close out a turn whose stdout stream ended without a `TurnDone`: if the
/// child also exited non-zero, that's a crash, not a clean finish, so an
/// `Error` (carrying the stderr tail) is emitted before the synthetic
/// `TurnDone` that always re-enables the drawer's input. A stream that DID
/// see `TurnDone` needs nothing further — the agent already closed its own
/// turn. Pure over the sink, so the crash-reporting decision is unit-tested
/// without spawning a process.
fn finish_turn(sink: &dyn EventSink, channel: &str, saw_done: bool, crashed: bool, stderr_tail: &[u8]) {
    if saw_done {
        return;
    }
    if crashed {
        let tail = last_line(stderr_tail);
        let message = if tail.is_empty() {
            "the agent process exited unexpectedly".to_string()
        } else {
            tail
        };
        sink.emit(
            channel,
            serde_json::to_value(srelens_agent::event::AgentEvent::Error { message }).unwrap(),
        );
    }
    sink.emit(
        channel,
        serde_json::to_value(srelens_agent::event::AgentEvent::TurnDone).unwrap(),
    );
}

/// Decode one attached image's base64 body (no `data:image/...;base64,`
/// prefix — the WebView strips that before sending) into raw bytes. A thin
/// wrapper so `chat_send` can decode without a fallible call inline, and so
/// both directions (valid → bytes, invalid → error) are unit-tested without
/// touching the filesystem.
fn decode_base64_image(data: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    STANDARD.decode(data)
}

/// Tauri-managed state owning the running chat turns, keyed by session id, so
/// `chat_cancel` can find and kill the right child process.
#[derive(Default)]
pub struct ChatManager {
    children: std::sync::Mutex<std::collections::HashMap<String, tokio::process::Child>>,
    /// The native (in-process) agent has no child process to kill; instead its
    /// turn runs as a task whose `AbortHandle` is parked here so `chat_cancel`
    /// can stop it the same way it kills a CLI child.
    natives: std::sync::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>>,
    /// Sessions whose `chat_cancel` arrived while nothing cancellable was
    /// registered — a Stop can reach the backend before `chat_send` even
    /// starts (the frontend awaits channel subscription in between), or during
    /// `chat_send`'s prep (spawning the child, writing config/image files).
    /// The value is the turn generation the Stop was aimed at (the frontend's
    /// turn nonce), so `chat_send` can consume a Stop meant for ITS turn while
    /// dropping a stale one left over from a previous turn.
    pending_cancels: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    pub(crate) cursor_chats: CursorChatsInUse,
}

impl ChatManager {
    /// Record that a cancel for the given turn generation arrived before
    /// anything cancellable was registered.
    pub fn arm_pending_cancel(&self, session: String, turn: u64) {
        self.pending_cancels.lock().unwrap().insert(session, turn);
    }

    /// Take a session's pending cancel — true only if one was armed for this
    /// turn generation. A mismatched (stale) entry is dropped, not honored, so
    /// a Stop that landed just after a previous turn ended can't kill this one.
    pub fn take_pending_cancel(&self, session: &str, turn: u64) -> bool {
        self.pending_cancels.lock().unwrap().remove(session) == Some(turn)
    }
}

/// Kill a child that has been taken OUT of `ChatManager` and reap it in the
/// background. `chat_send`'s cleanup only `wait()`s children still in the map,
/// and tokio reaps a dropped `Child` on a best-effort basis only — so without
/// this, every Stop could leave a zombie in the process table.
fn kill_and_reap(mut child: tokio::process::Child) {
    srelens_agent::turn::kill_tree(&mut child);
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
}

/// Spawn a prepared agent command in `cwd`, its stdout and stderr piped for
/// the stream loop. What the command carries for stdin is written from a task
/// of its own and the pipe then closed, so a child that reads it slowly can't
/// hold up the stream loop; with nothing to write, stdin is closed from the
/// start.
fn spawn_agent(
    cmd: &srelens_agent::adapter::AgentCommand,
    cwd: &std::path::Path,
) -> std::io::Result<tokio::process::Child> {
    let mut child = tokio::process::Command::new(&cmd.program)
        .args(&cmd.args)
        // Required so Codex's MCP bearer token (carried in `cmd.env`, never
        // argv) actually reaches the child; harmless for Claude, whose `env`
        // is always empty (its token travels via the `--mcp-config` file).
        .envs(cmd.env.iter().map(|(k, v)| (k.clone(), v.clone())))
        .current_dir(cwd)
        .stdin(if cmd.stdin.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    if let (Some(input), Some(mut stdin)) = (cmd.stdin.clone(), child.stdin.take()) {
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            // A child that exits before reading it all fails on its own, and
            // its exit status says so; there is nothing to add here.
            let _ = stdin.write_all(input.as_bytes()).await;
            // `stdin` is dropped here, and the child reads the end of it.
        });
    }
    Ok(child)
}

impl ChatManager {
    /// Park a native turn's task handle so `chat_cancel` can abort it.
    pub fn register_native(&self, session: String, handle: tokio::task::AbortHandle) {
        self.natives.lock().unwrap().insert(session, handle);
    }

    /// Drop a finished native turn's handle (a no-op if `chat_cancel` already
    /// took it).
    pub fn unregister_native(&self, session: &str) {
        self.natives.lock().unwrap().remove(session);
    }
}

/// Whether a turn may start (#968): not while the AI Assistant is off in
/// Settings, nor when that setting cannot be read. A cluster switched off on
/// its own does not stop a turn — the turn names no cluster; its tool calls do,
/// and the MCP server refuses those.
fn chat_allowed(settings: Option<&std::path::Path>) -> Result<(), String> {
    let (enabled, _) = srelens_registry::assistant::read_assistant(settings)?;
    if enabled {
        Ok(())
    } else {
        Err("The srelens AI Assistant is turned off in Settings.".into())
    }
}

/// Begin a conversation. Returns a fresh session id; the WebView subscribes to
/// `chat://<id>` before its first `chat_send`.
#[tauri::command]
pub async fn chat_start() -> Result<String, String> {
    chat_allowed(srelens_registry::default_settings_path().as_deref())?;
    Ok(uuid::Uuid::new_v4().to_string())
}

/// Where Cursor's chats live (see `prepare_cursor_turn`): the per-user data
/// dir, never the shared temp dir, and not the cache dir either — a saved
/// conversation's chat must outlive the run, and goes only with the chat
/// (`chat_history_delete`, #952).
pub(crate) fn cursor_state_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    use tauri::Manager;
    Ok(app.path().app_local_data_dir().map_err(|e| e.to_string())?.join("cursor-chats"))
}

/// At launch, before any turn runs: see `sweep_cursor_chats`.
pub fn sweep_cursor_state(app: &tauri::AppHandle) {
    let dirs = cursor_state_dir(app).and_then(|root| Ok((root, crate::assistant_history::resolve_sessions_dir(app)?)));
    match dirs {
        Ok((root, sessions)) => sweep_cursor_chats(&root, |id| crate::assistant_history::is_saved(&sessions, id)),
        Err(error) => log::warn!("could not find the Cursor chats to sweep them: {error}"),
    }
}

pub(crate) use srelens_agent::turn::CursorChatsInUse;
pub(crate) use srelens_agent::{cursor_chat_dir, next_resume_id, remove_cursor_chats};

/// Parse the frontend's serialized `AgentKind` tag — the exact camelCase
/// string serde emits for the enum ("claude"/"codex"/"cursor"/"copilot") — back into
/// the enum. Errors on anything else rather than silently defaulting: an
/// unrecognized value is a frontend/backend skew bug, not something to paper
/// over by falling back to some default agent.
fn parse_agent_kind(kind: &str) -> Result<AgentKind, String> {
    match kind {
        "claude" => Ok(AgentKind::Claude),
        "codex" => Ok(AgentKind::Codex),
        "cursor" => Ok(AgentKind::Cursor),
        "copilot" => Ok(AgentKind::Copilot),
        "srelens" => Ok(AgentKind::Srelens),
        _ => Err("unknown agent".to_string()),
    }
}

/// Send one user turn. Spawns the agent against our running MCP server and
/// streams `AgentEvent`s on `chat://<session>`.
///
/// `resume` is the agent CLI's OWN session id from a previous turn of this
/// conversation (what this function returned last time), passed to the CLI's
/// `--resume` so follow-up turns keep their context. Returns what the caller
/// should now store as the conversation's id (see `next_resume_id`): the id
/// captured from this turn's stream, the echoed `resume` when the turn ran
/// clean or was cancelled without yielding one, or `None` — meaning CLEAR —
/// for a crashed resume, so a dead session id can't wedge the conversation
/// in a retry loop. The native agent's id names its own kept history (see
/// `llm_agent::prior_history`).
///
/// `conversation` is the saved conversation's chat-history id, when the caller
/// has one. Cursor keeps its chat under it rather than under `session`, which
/// is new each time a conversation is reopened (#952).
#[tauri::command]
pub async fn chat_send(
    session: String,
    prompt: String,
    images: Vec<String>,
    agent_path: String,
    agent_kind: String,
    turn: Option<u64>,
    resume: Option<String>,
    conversation: Option<String>,
    app: tauri::AppHandle,
    mcp: tauri::State<'_, crate::mcp::McpHttpManager>,
    chats: tauri::State<'_, ChatManager>,
) -> Result<Option<String>, String> {
    // The turn generation the frontend stamped this send with; a Stop for the
    // same turn arms `pending_cancels` under this value. Optional so callers
    // that never cancel (e.g. one-shot generation turns) can omit it.
    let turn = turn.unwrap_or(0);
    use tauri::Manager;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

    chat_allowed(srelens_registry::default_settings_path().as_deref())?;
    let kind = parse_agent_kind(&agent_kind)?;

    // The session id (from IPC) becomes a `chat://` channel AND temp-path
    // components (`srelens-agent-cwd-<id>`, config/image files). A crafted id
    // with `/`, `\`, or `..` would let `create_dir_all` — and the turn's
    // guard's later `remove_dir_all` — resolve OUTSIDE the temp dir, so validate it to
    // a bare component before it touches any path. Real ids are startChat uuids.
    if session.is_empty()
        || !session.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("invalid session id {session:?}"));
    }
    // The saved conversation's id names a directory too (Cursor's chat, see
    // `prepare_cursor_turn`). It is a chat-history id, so it is checked as one.
    if let Some(id) = &conversation {
        crate::assistant_history::validate_id(id)?;
    }

    // The resume id lands in the agent's argv (`--resume <id>`). Real ids are
    // CLI-minted uuids, but this one round-trips through the persisted
    // session file on disk, so a tampered store must not be able to smuggle a
    // flag-shaped or whitespace-carrying token into the command line (see
    // `valid_resume_id`). Invalid → dropped (fresh session), not an error:
    // continuity is best-effort by design.
    let resume = resume.filter(|id| valid_resume_id(id));

    // The native agent takes an entirely different path from the CLI spawns
    // below: no process, no PATH binary, no loopback HTTP. It runs the loop
    // in-process against a provider API and drives MCP tools directly through
    // the same consent/audit server the CLIs reach over HTTP. Handle it here so
    // the CLI machinery below only ever sees the three CLI kinds.
    if matches!(kind, AgentKind::Srelens) {
        // The native agent keeps its own conversation history, under the
        // saved conversation, and its id is the resume id it returns (see
        // `llm_agent::prior_history`).
        return crate::llm_agent::run_native_agent(app, &chats, session, conversation, resume, prompt, !images.is_empty(), turn)
            .await;
    }

    let channel = format!("chat://{session}");
    let sink: Arc<dyn EventSink> = Arc::new(crate::sink::TauriSink(app.clone()));

    // A Stop aimed at THIS turn can beat us here: the frontend awaits channel
    // subscription between its own cancel check and invoking `chat_send`, and
    // a `chat_cancel` in that window finds nothing registered and arms a
    // pending cancel. Honor it — don't launch — but still close the turn with
    // a `TurnDone`: the frontend only settles (and persists) the turn on a
    // terminal event, so a bare return would strand its empty placeholder. A
    // stale entry from a previous turn has a different generation and is
    // dropped by the same take.
    if chats.take_pending_cancel(&session, turn) {
        sink.emit(&channel, serde_json::to_value(AgentEvent::TurnDone).unwrap());
        // Echo the resume id back: nothing ran, the stored session is intact,
        // and the caller stores exactly what's returned — a bare `None` here
        // would read as "clear it" (the failed-resume signal from
        // `next_resume_id`) and needlessly drop continuity on a cancel.
        return Ok(resume);
    }

    // A token of this turn's own (#393), held to the end of this function so
    // it dies with the turn: a gate the CLI raises is recorded in THIS chat,
    // and an external client presenting the Settings token is never mistaken
    // for it.
    let turn_token = mcp.mint_turn_token(&session).await?;
    let token = turn_token.token().to_string();
    let url = mcp.status_url().ok_or("MCP server URL unavailable")?;

    let dir = app.path().temp_dir().map_err(|e| e.to_string())?;

    // Decode each attached image to its own temp file under the same dir,
    // guarded by a `TempFile` per image so every one is cleaned up on any
    // exit from this function. A decode or write failure is reported as an
    // `Error` event and that image is skipped rather than aborting the whole
    // turn. Only CODEX and COPILOT can actually use an attached image — they
    // take image files natively (`-i`, `--attachment`; see
    // `AgentKind::takes_images`). Claude and Cursor CANNOT: both have their
    // file-read tool denied by the sandbox (Claude's `Read` is in
    // `DISALLOWED_TOOLS`, Cursor's by `cursor_cli_config_json`), so a path
    // folded into the prompt is unreadable dead text. A Claude/Cursor turn with
    // attachments emits one note and proceeds text-only instead.
    let mut image_guards: Vec<TempFile> = Vec::new();
    let mut image_paths: Vec<String> = Vec::new();
    if !kind.takes_images() {
        if !images.is_empty() {
            sink.emit(
                &channel,
                serde_json::to_value(AgentEvent::Error {
                    message: "image attachments are only supported with the Codex and GitHub Copilot agents".to_string(),
                })
                .unwrap(),
            );
        }
    } else {
        for (i, data) in images.iter().enumerate() {
            let bytes = match decode_base64_image(data) {
                Ok(bytes) => bytes,
                Err(e) => {
                    sink.emit(
                        &channel,
                        serde_json::to_value(AgentEvent::Error {
                            message: format!("could not decode attached image {i}: {e}"),
                        })
                        .unwrap(),
                    );
                    continue;
                }
            };
            let image_path = dir.join(format!("srelens-img-{session}-{i}.png"));
            // Guard the path before writing to it, not after: a `write` that
            // fails partway through still leaves a (possibly partial) file on
            // disk, and only a guard pushed before the call runs its `Drop` to
            // clean that up. Pushing after `write` would only ever guard a fully
            // successful write, leaking a partial file on the error path below.
            image_guards.push(TempFile(image_path.clone()));
            // Owner-only: the path is exposed in the agent's argv, so another
            // local account could otherwise read the attachment from the shared
            // temp dir.
            if let Err(e) = write_private_file(&image_path, &bytes) {
                sink.emit(
                    &channel,
                    serde_json::to_value(AgentEvent::Error {
                        message: format!("could not save attached image {i}: {e}"),
                    })
                    .unwrap(),
                );
                continue;
            }
            image_paths.push(image_path.to_string_lossy().into_owned());
        }
    }

    // The agent's empty working directory, the files carrying its bearer
    // token, and its command (see `prepare_turn`). Held to the end of this
    // function, so all of it is removed on every exit, including an early `?`.
    // Only a Cursor turn keeps state under `cursor_root`.
    let cursor_root = if kind == AgentKind::Cursor { cursor_state_dir(&app)? } else { std::path::PathBuf::new() };
    let prepared = prepare_turn(&TurnSpec {
        kind,
        binary: &agent_path,
        prompt: &prompt,
        mcp_url: &url,
        token: &token,
        resume: resume.as_deref(),
        model: None,
        session: &session,
        conversation: conversation.as_deref(),
        cursor_root: &cursor_root,
        cursor_chats: &chats.cursor_chats,
        temp_dir: &dir,
        image_paths: &image_paths,
    })?;

    let parse_line: fn(&str) -> Vec<AgentEvent> = match kind {
        AgentKind::Claude => srelens_agent::claude::parse_line,
        AgentKind::Codex => srelens_agent::codex::parse_line,
        AgentKind::Cursor => srelens_agent::cursor::parse_line,
        AgentKind::Copilot => srelens_agent::copilot::parse_line,
        AgentKind::Srelens => unreachable!("native agent dispatched before the CLI path"),
    };

    let mut child =
        spawn_agent(&prepared.cmd, &prepared.cwd).map_err(|e| format!("could not start the agent: {e}"))?;

    // `spawn_agent`'s `Stdio::piped()` guarantees this is `Some`; still handled rather
    // than unwrapped so a future refactor that drops the `piped()` call
    // degrades to a clean turn-ending error instead of a silently hung UI —
    // every post-spawn exit re-enables input via a `TurnDone`.
    let Some(stdout) = child.stdout.take() else {
        srelens_agent::turn::kill_tree(&mut child);
        let message = "the agent process had no stdout".to_string();
        sink.emit(
            &channel,
            serde_json::to_value(AgentEvent::Error { message: message.clone() }).unwrap(),
        );
        sink.emit(&channel, serde_json::to_value(AgentEvent::TurnDone).unwrap());
        return Err(message);
    };

    // Drain stderr concurrently with the stdout loop below: it's piped but
    // otherwise unread, so once the agent writes past the OS pipe buffer it
    // would block on write() and wedge stdout along with it. Keep only a
    // bounded tail, surfaced as an `error` event below if the child exits
    // non-zero.
    let stderr_task = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            const TAIL_CAP: usize = 8 * 1024;
            let mut tail: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        tail.extend_from_slice(&buf[..n]);
                        if tail.len() > TAIL_CAP {
                            let excess = tail.len() - TAIL_CAP;
                            tail.drain(0..excess);
                        }
                    }
                }
            }
            tail
        })
    });

    chats.children.lock().unwrap().insert(session.clone(), child);

    // Honor a Stop that landed while we were preparing (before the child was
    // registered, so `chat_cancel` armed a pending flag instead of killing
    // anything): now that the child exists, kill it. The stream loop below then
    // reads EOF and `finish_turn` emits the closing `TurnDone`.
    if chats.take_pending_cancel(&session, turn) {
        if let Some(child) = chats.children.lock().unwrap().remove(&session) {
            kill_and_reap(child);
        }
    }

    let mut lines = BufReader::new(stdout).lines();
    let mut saw_done = false;
    // The CLI's own session id for this turn, captured from the stream so the
    // NEXT turn can resume it. Claude and Cursor stamp it on every line;
    // Codex names its thread on the first (`thread.started`). Captured fresh
    // each turn rather than reusing `resume`: Claude forks a resumed session
    // under a NEW id, so the stored id must follow the stream, not the input.
    let mut agent_session: Option<String> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if agent_session.is_none() {
            agent_session = srelens_agent::stream_session_id(&line);
        }
        saw_done |= emit_events(sink.clone(), &channel, std::iter::once(line), parse_line);
    }

    // Taken out of the map either here, or already by `chat_cancel` (a
    // user-initiated kill, which is not a crash worth reporting below).
    let removed_child = chats.children.lock().unwrap().remove(&session);

    let stderr_tail = match stderr_task {
        Some(task) => task.await.unwrap_or_default(),
        None => Vec::new(),
    };

    // Wait for the actual exit and reap the process — a well-behaved agent
    // that closes stdout just before exiting would otherwise leave a zombie —
    // and use the status to tell a crash from a clean finish.
    let crashed = match removed_child {
        Some(mut child) => !child.wait().await.map(|s| s.success()).unwrap_or(false),
        None => false,
    };

    finish_turn(sink.as_ref(), &channel, saw_done, crashed, &stderr_tail);

    Ok(next_resume_id(agent_session, resume, crashed))
}

/// Kill a running turn's agent process, if any. `turn` is the frontend's turn
/// generation for the send being stopped, so a cancel that lands before that
/// send reaches the backend is honored by it — and only by it.
#[tauri::command]
pub async fn chat_cancel(
    session: String,
    turn: Option<u64>,
    chats: tauri::State<'_, ChatManager>,
    pending: tauri::State<'_, Arc<crate::mcp_confirm::Pending>>,
) -> Result<(), String> {
    // A killed agent's connection usually closes and takes its prompt with
    // it, but one that outlives the kill (a wrapper's child on macOS/Linux)
    // would leave it open to a late Approve.
    pending.deny_chat(&session);
    let mut stopped = false;
    if let Some(child) = chats.children.lock().unwrap().remove(&session) {
        kill_and_reap(child);
        stopped = true;
    }
    // The native agent's turn is a task, not a child process.
    if let Some(handle) = chats.natives.lock().unwrap().remove(&session) {
        handle.abort();
        stopped = true;
    }
    // Nothing running yet — the turn hasn't reached the backend or is mid-
    // preparation. Arm a pending cancel under this turn's generation so
    // `chat_send` for the same turn stops at entry or the moment the
    // child/task is registered, instead of this Stop being lost.
    if !stopped {
        chats.arm_pending_cancel(session, turn.unwrap_or(0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #968: a turn is refused while the AI Assistant is off, so a window
    /// that has not caught up with the switch cannot start one.
    mod assistant_switch {
        use super::*;

        fn settings_with(dir: &std::path::Path, value: &str) -> std::path::PathBuf {
            let path = dir.join("settings.json");
            std::fs::write(&path, format!(r#"{{"schema_version":1,"values":{{"srelens.assistant":{value}}}}}"#))
                .unwrap();
            path
        }

        #[test]
        fn chat_is_refused_when_the_assistant_is_off() {
            let dir = tempfile::tempdir().unwrap();
            let path = settings_with(dir.path(), r#"{"enabled":false,"disabledClusters":[]}"#);
            assert_eq!(
                chat_allowed(Some(&path)),
                Err("The srelens AI Assistant is turned off in Settings.".to_string())
            );
        }

        #[test]
        fn chat_is_allowed_by_default() {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(chat_allowed(Some(&dir.path().join("settings.json"))), Ok(()));
            assert_eq!(chat_allowed(None), Ok(()));
            // A cluster switched off alone does not stop a turn: its calls are refused one by one.
            let path = settings_with(dir.path(), r#"{"enabled":true,"disabledClusters":["/k#prod"]}"#);
            assert_eq!(chat_allowed(Some(&path)), Ok(()));
        }

        #[test]
        fn an_unreadable_setting_refuses_chat() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            std::fs::write(&path, "{ not json").unwrap();
            assert!(chat_allowed(Some(&path)).is_err());
        }
    }

    #[test]
    fn a_found_binary_is_available_with_its_path() {
        let info = detect(AgentKind::Claude, |_| Some("/usr/bin/claude".into()));
        assert!(info.available);
        assert_eq!(info.path.as_deref(), Some("/usr/bin/claude"));
    }

    #[test]
    fn a_missing_binary_is_unavailable_with_an_install_link() {
        let info = detect(AgentKind::Codex, |_| None);
        assert!(!info.available);
        assert!(info.path.is_none());
        assert!(info.install_url.contains("codex"));
    }

    #[test]
    fn no_agent_is_gated_claude_codex_and_cursor_are_all_selectable() {
        let info = detect(AgentKind::Cursor, |_| Some("/usr/bin/cursor-agent".into()));
        assert!(info.available);
        assert!(!info.gated);

        let info = detect(AgentKind::Claude, |_| Some("/usr/bin/claude".into()));
        assert!(info.available);
        assert!(!info.gated);

        let info = detect(AgentKind::Codex, |_| Some("/usr/bin/codex".into()));
        assert!(info.available);
        assert!(!info.gated);
    }

    #[test]
    fn copilot_is_listed_with_its_install_page_and_is_not_gated() {
        let info = detect(AgentKind::Copilot, |bin| (bin == "copilot").then(|| "/usr/bin/copilot".into()));
        assert!(info.available && !info.gated);
        assert_eq!(info.label, "GitHub Copilot");
        assert_eq!(info.install_url, "https://docs.github.com/copilot/how-tos/copilot-cli");
    }

    #[test]
    fn parse_agent_kind_maps_each_serialized_tag_to_its_enum_variant() {
        assert_eq!(parse_agent_kind("claude"), Ok(AgentKind::Claude));
        assert_eq!(parse_agent_kind("codex"), Ok(AgentKind::Codex));
        assert_eq!(parse_agent_kind("cursor"), Ok(AgentKind::Cursor));
        assert_eq!(parse_agent_kind("copilot"), Ok(AgentKind::Copilot));
        assert_eq!(parse_agent_kind("srelens"), Ok(AgentKind::Srelens));
    }

    #[test]
    fn a_pending_cancel_is_consumed_only_by_its_own_turn_generation() {
        let chats = ChatManager::default();
        assert!(!chats.take_pending_cancel("s1", 1), "nothing armed yet");
        // A Stop during turn 1's prep arms it; turn 1 consumes it exactly once.
        chats.arm_pending_cancel("s1".into(), 1);
        assert!(chats.take_pending_cancel("s1", 1));
        assert!(!chats.take_pending_cancel("s1", 1), "consumed on first take");
        // A stale Stop aimed at turn 1 (it landed after that turn had already
        // finished) must not kill turn 2 — and taking it also drops it.
        chats.arm_pending_cancel("s2".into(), 1);
        assert!(!chats.take_pending_cancel("s2", 2));
        assert!(!chats.take_pending_cancel("s2", 1), "mismatch drops the entry");
    }

    #[test]
    fn parse_agent_kind_rejects_anything_else() {
        assert_eq!(parse_agent_kind("gpt5"), Err("unknown agent".to_string()));
        assert_eq!(parse_agent_kind(""), Err("unknown agent".to_string()));
        assert_eq!(parse_agent_kind("Claude"), Err("unknown agent".to_string()));
    }

    /// Builds a temp dir under `std::env::temp_dir()` holding the one file the
    /// OS would run as `bin` (`bin` with the execute bit on Unix, `bin.cmd` on
    /// Windows), cleaned up on drop — the fixture `resolve_agent` tests use to
    /// prove the search actually walks `system_path`, not just `app_path`.
    struct BinDir {
        dir: std::path::PathBuf,
        /// The runnable file, which is what `resolve_agent` should return.
        file: std::path::PathBuf,
    }

    impl BinDir {
        fn new(bin: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("srelens-resolve-agent-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            #[cfg(windows)]
            let file = dir.join(format!("{bin}.cmd"));
            #[cfg(not(windows))]
            let file = dir.join(bin);
            std::fs::write(&file, b"#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&file).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&file, perms).unwrap();
            }
            BinDir { dir, file }
        }

        fn path(&self) -> String {
            self.dir.to_string_lossy().into_owned()
        }
    }

    impl Drop for BinDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn resolve_agent_finds_a_binary_only_present_on_the_system_path() {
        let bin_dir = BinDir::new("x");
        let paths = srelens_kube::toolbox::SearchPaths {
            app_path: "/nope".to_string(),
            system_path: bin_dir.path(),
        };
        let resolved = resolve_agent("x", &paths).expect("should find x via system_path");
        assert_eq!(resolved, bin_dir.file.to_string_lossy());
    }

    /// npm installs a POSIX sh script named `claude` beside `claude.cmd`.
    /// Windows cannot start the script, so it must never be the agent.
    #[cfg(windows)]
    #[test]
    fn on_windows_the_npm_sh_script_beside_the_shim_is_never_the_agent() {
        let bin_dir = BinDir::new("claude");
        std::fs::write(bin_dir.dir.join("claude"), b"#!/bin/sh\n").unwrap();
        let paths = srelens_kube::toolbox::SearchPaths {
            app_path: bin_dir.path(),
            system_path: "/nope".to_string(),
        };
        let resolved = resolve_agent("claude", &paths).expect("should find the .cmd shim");
        assert_eq!(resolved, bin_dir.file.to_string_lossy());
    }

    #[cfg(unix)]
    #[test]
    fn on_unix_a_file_without_the_execute_bit_is_not_the_agent() {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = BinDir::new("claude");
        let paths = srelens_kube::toolbox::SearchPaths {
            app_path: bin_dir.path(),
            system_path: "/nope".to_string(),
        };
        // A plain 0644 file named `claude` must NOT be reported as the agent:
        // spawning it would fail with EACCES.
        std::fs::set_permissions(&bin_dir.file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(resolve_agent("claude", &paths), None);
        // Once it carries an execute bit, it resolves.
        std::fs::set_permissions(&bin_dir.file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve_agent("claude", &paths).as_deref(), bin_dir.file.to_str());
    }

    #[test]
    fn resolve_agent_returns_none_when_absent_from_both_paths() {
        let paths = srelens_kube::toolbox::SearchPaths {
            app_path: "/nope".to_string(),
            system_path: "/also/nope".to_string(),
        };
        assert!(resolve_agent("x", &paths).is_none());
    }

    #[test]
    fn resolve_agent_prefers_app_path_when_present_in_both() {
        let app_dir = BinDir::new("x");
        let system_dir = BinDir::new("x");
        let paths = srelens_kube::toolbox::SearchPaths {
            app_path: app_dir.path(),
            system_path: system_dir.path(),
        };
        let resolved = resolve_agent("x", &paths).unwrap();
        assert_eq!(resolved, app_dir.file.to_string_lossy());
    }

    struct RecordingSink(std::sync::Mutex<Vec<(String, serde_json::Value)>>);
    impl srelens_streams::sink::EventSink for RecordingSink {
        fn emit(&self, channel: &str, payload: serde_json::Value) {
            self.0.lock().unwrap().push((channel.to_string(), payload));
        }
    }

    #[test]
    fn each_parsed_event_is_emitted_on_the_session_channel() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        let lines = [
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}"#,
            r#"{"type":"result","subtype":"success"}"#,
        ];
        emit_events(
            sink.clone(),
            "chat://s1",
            lines.iter().map(|s| s.to_string()),
            srelens_agent::claude::parse_line,
        );
        let got = sink.0.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "chat://s1");
        assert_eq!(got[0].1["type"], "textDelta");
        assert_eq!(got[1].1["type"], "turnDone");
    }

    /// Same contract as `each_parsed_event_is_emitted_on_the_session_channel`
    /// above, but driven through Codex's own JSONL shape and parser — proves
    /// `emit_events` is genuinely agent-agnostic, not accidentally coupled to
    /// Claude's line format via a hardcoded parser.
    #[test]
    fn emit_events_with_the_codex_parser_emits_a_text_delta_then_turn_done() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        let lines = [
            r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"hi"}}"#,
            r#"{"type":"turn.completed","usage":{}}"#,
        ];
        emit_events(
            sink.clone(),
            "chat://s1",
            lines.iter().map(|s| s.to_string()),
            srelens_agent::codex::parse_line,
        );
        let got = sink.0.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "chat://s1");
        assert_eq!(got[0].1["type"], "textDelta");
        assert_eq!(got[0].1["text"], "hi");
        assert_eq!(got[1].1["type"], "turnDone");
    }

    /// Same contract again, driven through Cursor's stream-json shape and
    /// parser — proves `emit_events` handles all three agent line formats,
    /// not just Claude's and Codex's.
    #[test]
    fn emit_events_with_the_cursor_parser_emits_a_text_delta_then_turn_done() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        let lines = [
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ];
        emit_events(
            sink.clone(),
            "chat://s1",
            lines.iter().map(|s| s.to_string()),
            srelens_agent::cursor::parse_line,
        );
        let got = sink.0.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "chat://s1");
        assert_eq!(got[0].1["type"], "textDelta");
        assert_eq!(got[0].1["text"], "hi");
        assert_eq!(got[1].1["type"], "turnDone");
    }

    #[test]
    fn a_clean_turn_that_already_saw_turn_done_emits_nothing_further() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        finish_turn(sink.as_ref(), "chat://s1", true, true, b"ignored, moot: saw_done wins");
        assert!(sink.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_stream_that_ends_cleanly_without_turn_done_gets_only_a_synthetic_one() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        finish_turn(sink.as_ref(), "chat://s1", false, false, b"");
        let got = sink.0.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1["type"], "turnDone");
    }

    #[test]
    fn a_crash_emits_an_error_with_the_stderr_tail_before_the_synthetic_turn_done() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        finish_turn(
            sink.as_ref(),
            "chat://s1",
            false,
            true,
            b"Traceback (most recent call last)\nRuntimeError: boom\n",
        );
        let got = sink.0.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1["type"], "error");
        assert_eq!(got[0].1["message"], "RuntimeError: boom");
        assert_eq!(got[1].1["type"], "turnDone");
    }

    #[test]
    fn a_crash_with_no_stderr_still_gets_a_generic_error_message() {
        let sink = std::sync::Arc::new(RecordingSink(Default::default()));
        finish_turn(sink.as_ref(), "chat://s1", false, true, b"");
        let got = sink.0.lock().unwrap();
        assert_eq!(got[0].1["type"], "error");
        assert_eq!(got[0].1["message"], "the agent process exited unexpectedly");
    }

    #[test]
    fn last_line_trims_and_skips_trailing_blank_lines() {
        assert_eq!(last_line(b"first\nsecond\n\n"), "second");
        assert_eq!(last_line(b"  only  \n"), "only");
        assert_eq!(last_line(b""), "");
    }

    /// What an agent command carries for stdin reaches the child, and the
    /// pipe is then closed: `sort` prints nothing until its input ends.
    #[tokio::test]
    async fn an_agent_gets_its_stdin_and_then_the_end_of_it() {
        use tokio::io::AsyncReadExt;
        let cmd = srelens_agent::adapter::AgentCommand {
            program: "sort".into(),
            args: Vec::new(),
            env: Vec::new(),
            stdin: Some("in which node is that pod running?\n".into()),
        };
        let mut child = spawn_agent(&cmd, &std::env::temp_dir()).unwrap();
        let mut out = String::new();
        let mut stdout = child.stdout.take().unwrap();
        let read = tokio::time::timeout(std::time::Duration::from_secs(10), stdout.read_to_string(&mut out)).await;
        let _ = child.start_kill();
        read.expect("the agent's stdin was never closed").unwrap();
        assert!(out.contains("in which node is that pod running?"), "got {out:?}");
    }

    /// Stop on an agent installed as a Windows `.cmd` shim: ending only the
    /// shim left the agent behind holding the stdout pipe, so the stream loop
    /// never read the end of it.
    #[cfg(windows)]
    #[tokio::test]
    async fn stopping_a_turn_ends_the_program_its_shim_started() {
        use std::time::Duration;
        use tokio::io::AsyncReadExt;
        let cmd = srelens_agent::adapter::AgentCommand {
            program: "cmd".into(),
            args: ["/c", "ping", "-n", "30", "127.0.0.1"].map(String::from).into(),
            env: Vec::new(),
            stdin: None,
        };
        let mut child = spawn_agent(&cmd, &std::env::temp_dir()).unwrap();
        let mut stdout = child.stdout.take().unwrap();
        // Its first line says ping is running, so there is a tree to end.
        let mut first = [0u8; 64];
        let read = tokio::time::timeout(Duration::from_secs(5), stdout.read(&mut first)).await;
        assert!(read.expect("the shim started nothing").unwrap() > 0);

        kill_and_reap(child);

        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), stdout.read_to_end(&mut rest))
            .await
            .expect("the program the shim started still holds its stdout open")
            .unwrap();
    }

    /// With nothing to write, the agent's stdin is closed from the start, not
    /// the app's own: `sort` reads the end of it at once and prints nothing.
    #[tokio::test]
    async fn an_agent_with_nothing_for_stdin_reads_the_end_of_it_at_once() {
        use tokio::io::AsyncReadExt;
        // Re-run under a stdin held open, so the guard doesn't depend on how
        // the runner's own stdin was handed over (often already closed).
        if std::env::var_os("SRELENS_STDIN_PROBE_CHILD").is_none() {
            let mut probe = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "assistant::tests::an_agent_with_nothing_for_stdin_reads_the_end_of_it_at_once",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("SRELENS_STDIN_PROBE_CHILD", "1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            // Never written, and held until the probe exits.
            let _stdin = probe.stdin.take();
            let output = tokio::time::timeout(std::time::Duration::from_secs(20), probe.wait_with_output())
                .await
                .expect("the probe hung on an open stdin")
                .unwrap();
            assert!(
                output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let cmd = srelens_agent::adapter::AgentCommand {
            program: "sort".into(),
            args: Vec::new(),
            env: Vec::new(),
            stdin: None,
        };
        let mut child = spawn_agent(&cmd, &std::env::temp_dir()).unwrap();
        let mut out = String::new();
        let mut stdout = child.stdout.take().unwrap();
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), stdout.read_to_string(&mut out)).await;
        let _ = child.start_kill();
        read.expect("the agent's stdin was left open").unwrap();
        assert_eq!(out, "");
    }

    #[test]
    fn decode_base64_image_recovers_the_original_bytes() {
        // "hello" base64-encoded, hand-written rather than produced by encoding
        // "hello" ourselves in the test.
        let bytes = decode_base64_image("aGVsbG8=").expect("valid base64");
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn decode_base64_image_rejects_invalid_base64() {
        assert!(decode_base64_image("not-valid-base64!!!").is_err());
    }

    #[test]
    fn a_decoded_image_written_to_a_temp_file_reads_back_byte_identical() {
        let bytes = decode_base64_image("aGVsbG8=").expect("valid base64");
        let path = std::env::temp_dir().join(format!("srelens-assistant-image-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, &bytes).unwrap();
        let read_back = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read_back, bytes);
        assert_eq!(read_back, b"hello");
    }

    /// The assistant must not stand up its own MCP server or policy — that would
    /// be a consent bypass. It only borrows the running server's token/url, so a
    /// gated call still hits the GUI's PromptUser. This guards against a refactor
    /// that gives the assistant its own server.
    #[test]
    fn the_assistant_module_wires_no_confirm_policy_of_its_own() {
        let src = include_str!("assistant.rs");
        let needle1 = ["McpServer", "::", "new"].join("");
        let needle2 = ["Flag", "Gated"].join("");
        let needle3 = ["Always", "Allow"].join("");
        assert!(!src.contains(&needle1), "assistant must reuse the running server");
        assert!(!src.contains(&needle2), "assistant must not introduce a headless policy");
        assert!(!src.contains(&needle3), "assistant must never bypass consent");
    }
}
