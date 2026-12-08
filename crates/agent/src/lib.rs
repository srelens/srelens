//! Agent-CLI bridge: normalize each supported agent CLI's streaming output
//! into a common `AgentEvent` stream, and set up each turn for the apps that
//! drive them. No Tauri and no cluster I/O: [`turn`] writes a turn's private
//! files and directories and can end an agent's process tree, but spawning
//! the agent is each app's.

pub mod adapter;
pub mod claude;
pub mod codex;
pub mod copilot;
pub mod cursor;
pub mod event;
pub mod turn;

/// The agent CLI's own session id, if `line` (one stream-json line) carries
/// one. Claude Code and Cursor both stamp a top-level `session_id` string on
/// every stream-json line (verified live against both CLIs), so the first
/// line of a turn is enough to learn the id that `--resume` needs on the
/// next turn. Codex names its thread once, as `thread_id` on the turn's
/// `thread.started` line — the id `codex_command` resumes (#215). Never
/// Copilot names its session as `data.sessionId` on a new session's first line
/// (`session.start`) and as a top-level `sessionId` on every turn's last
/// (`result`); a resumed turn's `session.resume` line carries no id, so that
/// turn is named only when it ends (#1120, verified live). Never
/// errors: a non-JSON or id-less line yields `None`, matching the parsers'
/// tolerance above.
pub fn stream_session_id(line: &str) -> Option<String> {
    let v = serde_json::from_str::<serde_json::Value>(line.trim()).ok()?;
    let id = match v.get("type").and_then(|t| t.as_str()) {
        Some("thread.started") => v.get("thread_id"),
        Some("session.start") => v.get("data").and_then(|d| d.get("sessionId")),
        Some("result") => v.get("session_id").or_else(|| v.get("sessionId")),
        _ => v.get("session_id"),
    };
    id.and_then(|s| s.as_str()).map(str::to_string)
}

/// What the caller should store as the conversation's CLI session id after a
/// turn: the id captured from the stream when there is one, else the id we
/// resumed FROM (a clean-but-drifty stream, or a cancel) — EXCEPT after a crash
/// that yielded no id. That is the signature of the `--resume` itself failing
/// (the CLI GC'd or never had the session), and echoing "old" back would retry
/// the same failing resume with no way out short of a new chat. `None` there
/// tells the next turn to start clean.
pub fn next_resume_id(
    agent_session: Option<String>,
    resume: Option<String>,
    crashed: bool,
) -> Option<String> {
    match agent_session {
        Some(session) => Some(session),
        None if crashed => None,
        None => resume,
    }
}

/// The directory under `root` that one Cursor chat is kept in. Its workspace
/// is emptied before each turn and the whole of it removed with the chat, so
/// `chat` must be one plain component — never `.` or `..`.
pub fn cursor_chat_dir(root: &std::path::Path, chat: &str) -> Result<std::path::PathBuf, String> {
    if !is_one_name(chat) {
        return Err(format!("invalid session id {chat:?}"));
    }
    Ok(root.join(chat))
}

/// Whether `name` is one plain path component: not empty, `.`, `..`, a root,
/// or several components, so joining it onto a directory stays in it.
pub(crate) fn is_one_name(name: &str) -> bool {
    matches!(
        std::path::Path::new(name).components().collect::<Vec<_>>()[..],
        [std::path::Component::Normal(_)]
    )
}

/// Remove one Cursor chat's directory tree under `dir`. Tolerates `NotFound`.
pub fn remove_cursor_chats(dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Where the Copilot CLI keeps its state: `COPILOT_HOME`, else `.copilot` in
/// the user's home directory.
pub fn copilot_home() -> Option<std::path::PathBuf> {
    copilot_home_in(std::env::var_os("COPILOT_HOME"), std::env::home_dir())
}

fn copilot_home_in(
    copilot_home: Option<std::ffi::OsString>,
    user_home: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    match copilot_home.filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(dir.into()),
        None => user_home.map(|home| home.join(".copilot")),
    }
}

/// Remove one Copilot session's directory (`session-state/<id>` under
/// `home`: its event log, tool results included, and its checkpoints), so it
/// lasts as long as the srelens chat it belongs to. Tolerates `NotFound`.
///
/// `id` comes from a saved file, so it must be a plain hyphenated UUID, as
/// every Copilot session id is: `..` would otherwise remove the user's whole
/// Copilot home.
///
/// ponytail: Copilot's `session-store.db` (SQLite) keeps a row per turn with
/// the user's message and the reply, and the CLI has no command that deletes
/// a session. Those rows stay; removing them means editing Copilot's own
/// database, to be done only if the CLI grows a delete command.
pub fn remove_copilot_session(home: &std::path::Path, id: &str) -> Result<(), String> {
    if id.len() != 36 || uuid::Uuid::try_parse(id).is_err() {
        return Err("invalid Copilot session id".into());
    }
    // The id stays out of the error: callers log it.
    remove_cursor_chats(&home.join("session-state").join(id)).map_err(|e| format!("could not delete a Copilot session: {e}"))
}

#[cfg(test)]
mod session_id_tests {
    use super::stream_session_id;

    #[test]
    fn claude_shaped_lines_yield_the_session_id() {
        // Abridged from a real `claude -p --output-format stream-json` init line.
        let line = r#"{"type":"system","subtype":"init","cwd":"/tmp","session_id":"ee637368-ca14-4420-b431-e346fc3877b5","model":"m"}"#;
        assert_eq!(
            stream_session_id(line).as_deref(),
            Some("ee637368-ca14-4420-b431-e346fc3877b5")
        );
    }

    #[test]
    fn cursor_shaped_lines_yield_the_session_id() {
        // Abridged from a real `cursor-agent -p --output-format stream-json` line.
        let line = r#"{"type":"user","message":{"role":"user","content":[]},"session_id":"ea50278e-075d-4b80-849e-f7c952ed74b1"}"#;
        assert_eq!(
            stream_session_id(line).as_deref(),
            Some("ea50278e-075d-4b80-849e-f7c952ed74b1")
        );
    }

    #[test]
    fn a_codex_thread_started_line_yields_the_thread_id() {
        // Verbatim first line of a real `codex exec --json` turn (0.149.1).
        let line =
            r#"{"type":"thread.started","thread_id":"01a15e55-92e4-7cb3-81c4-9688adf89849"}"#;
        assert_eq!(
            stream_session_id(line).as_deref(),
            Some("01a15e55-92e4-7cb3-81c4-9688adf89849")
        );
    }

    #[test]
    fn copilot_names_its_session_when_it_starts_and_again_on_its_result_line() {
        // Abridged from real `copilot --output-format=json` lines (1.0.122).
        let start = r#"{"type":"session.start","data":{"sessionId":"a4f16191-3faf-498d-88d0-f62020151070","version":1,"producer":"copilot-agent"},"id":"d8","parentId":null}"#;
        let result = r#"{"type":"result","timestamp":"2026-12-08T16:52:35.274Z","sessionId":"a4f16191-3faf-498d-88d0-f62020151070","exitCode":0,"usage":{"premiumRequests":0}}"#;
        for line in [start, result] {
            assert_eq!(stream_session_id(line).as_deref(), Some("a4f16191-3faf-498d-88d0-f62020151070"));
        }
    }

    #[test]
    fn a_thread_id_on_any_other_codex_line_is_not_the_conversation() {
        assert_eq!(
            stream_session_id(r#"{"type":"item.completed","thread_id":"x"}"#),
            None
        );
    }

    #[test]
    fn idless_nonjson_and_nonstring_lines_yield_none() {
        assert_eq!(stream_session_id(r#"{"type":"turn.started"}"#), None);
        assert_eq!(stream_session_id("not json"), None);
        assert_eq!(stream_session_id(""), None);
        // A non-string session_id (future shape drift) is ignored, not coerced.
        assert_eq!(stream_session_id(r#"{"session_id":42}"#), None);
    }

    #[test]
    fn next_resume_id_clean_stream_and_crashes() {
        use super::next_resume_id;

        // When stream emitted a session id, use it
        assert_eq!(
            next_resume_id(Some("new".into()), Some("old".into()), false),
            Some("new".into())
        );
        assert_eq!(
            next_resume_id(Some("new".into()), None, false),
            Some("new".into())
        );
        // Even on crash, if an id was seen before the crash, keep it
        assert_eq!(
            next_resume_id(Some("new".into()), Some("old".into()), true),
            Some("new".into())
        );

        // A clean turn without an id echoes resume back (or None if none)
        assert_eq!(
            next_resume_id(None, Some("old".into()), false),
            Some("old".into())
        );
        assert_eq!(next_resume_id(None, None, false), None);

        // A crash without an id clears the resume (stale/broken session)
        assert_eq!(next_resume_id(None, Some("old".into()), true), None);
        assert_eq!(next_resume_id(None, None, true), None);
    }

    #[test]
    fn cursor_chat_dir_rejects_path_traversal() {
        use super::cursor_chat_dir;
        let root = std::path::Path::new("/tmp/test-chats");

        assert_eq!(
            cursor_chat_dir(root, "valid-uuid-123").unwrap(),
            root.join("valid-uuid-123")
        );
        assert!(cursor_chat_dir(root, ".").is_err());
        assert!(cursor_chat_dir(root, "..").is_err());
        assert!(cursor_chat_dir(root, "foo/bar").is_err());
        assert!(cursor_chat_dir(root, "/absolute").is_err());
    }

    #[test]
    fn copilot_home_is_copilot_home_when_set_else_dot_copilot_under_the_users_home() {
        use super::copilot_home_in;
        let home = Some(std::path::PathBuf::from("/home/u"));
        assert_eq!(copilot_home_in(Some("/x/copilot".into()), home.clone()), Some("/x/copilot".into()));
        assert_eq!(copilot_home_in(None, home.clone()), Some(std::path::Path::new("/home/u").join(".copilot")));
        assert_eq!(copilot_home_in(Some("".into()), home), Some(std::path::Path::new("/home/u").join(".copilot")));
        assert_eq!(copilot_home_in(None, None), None);
    }

    #[test]
    fn removing_a_copilot_session_removes_its_directory_and_nothing_beside_it() {
        use super::remove_copilot_session;
        let home = std::env::temp_dir().join(format!("srelens-copilot-home-{}", uuid::Uuid::new_v4()));
        let state = home.join("session-state");
        let (mine, other) = ("a4f16191-3faf-498d-88d0-f62020151070", "8d9c6120-8070-4229-9146-7460f1faa612");
        for id in [mine, other] {
            std::fs::create_dir_all(state.join(id).join("checkpoints")).unwrap();
            std::fs::write(state.join(id).join("events.jsonl"), "{}").unwrap();
        }
        std::fs::write(home.join("config.json"), "{}").unwrap();

        assert_eq!(remove_copilot_session(&home, mine), Ok(()));
        assert!(!state.join(mine).exists());
        assert!(state.join(other).join("events.jsonl").exists());
        assert!(home.join("config.json").exists());
        // Gone already: deleting is idempotent.
        assert_eq!(remove_copilot_session(&home, mine), Ok(()));

        // The id comes from a saved file. Anything but a UUID is refused, so
        // no id can name the store itself or a directory outside it.
        for bad in ["", ".", "..", "../..", "a/b", "checkpoints", "{a4f16191-3faf-498d-88d0-f62020151070}", "a4f161913faf498d88d0f62020151070"] {
            assert!(remove_copilot_session(&home, bad).is_err(), "{bad:?}");
        }
        // The error is logged, so it does not repeat the id it was given.
        assert!(!remove_copilot_session(&home, "checkpoints").unwrap_err().contains("checkpoints"));
        assert!(state.join(other).join("events.jsonl").exists());
        assert!(home.join("config.json").exists());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn remove_cursor_chats_tolerates_not_found() {
        use super::remove_cursor_chats;
        let non_existent = std::path::Path::new("/tmp/definitely-not-existent-123456789");
        assert!(remove_cursor_chats(non_existent).is_ok());
    }
}
