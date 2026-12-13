//! Disk-backed chat-session store for the in-app AI assistant.
//!
//! Sessions live one-per-file under `<config>/assistant/sessions/<id>.json`,
//! with a small `index.json` alongside carrying just the picker metadata
//! (`SessionMeta`) so `chat_history_list` doesn't need to read and parse
//! every full session — `messages` can grow arbitrarily large — just to
//! render a list of titles.
//!
//! The `#[tauri::command]` wrappers at the bottom only resolve the app
//! config dir and delegate; every real decision lives in the pure `fn`s
//! above them, which take a `base`/`dir: &Path` so tests can drive them
//! against a throwaway temp directory without touching the real app config.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

/// A full chat session, including its message transcript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub contexts: Vec<String>,
    /// Active skill names (Task 23). Defaulted so session files written
    /// before this field existed still deserialize.
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub cli_session_id: Option<String>,
    /// The agent CLI this conversation used (e.g. "claude"/"codex"), so
    /// reopening it restores the same agent in the picker. Defaulted for
    /// session files written before this field existed.
    #[serde(default)]
    pub agent_kind: Option<String>,
    /// Every Copilot session the conversation has been held in (#1125), kept
    /// by `save_session` across agent switches and fresh sessions, which save
    /// over `cli_session_id`: deleting the chat removes them all. The
    /// frontend never sends it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copilot_sessions: Vec<String>,
    /// How many tool calls the conversation made, written by the frontend at
    /// save time (#386). Absent for sessions saved before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u32>,
    /// How long srelens spent answering, in ms (#386). Absent when nothing
    /// could be measured, and for sessions saved before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Opaque to the backend — the frontend owns the message shape. Stored
    /// and returned verbatim.
    pub messages: Vec<serde_json::Value>,
}

/// Lightweight metadata for the session picker — everything but `messages`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// The session's own figures, so a rail row can draw them without loading
    /// the transcript (#386). Absent in index entries written before them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// `<base>/assistant/sessions` — where session files and `index.json` live.
fn sessions_dir(base: &Path) -> PathBuf {
    base.join("assistant").join("sessions")
}

fn index_path(dir: &Path) -> PathBuf {
    dir.join("index.json")
}

/// Reject a session id that isn't a bare `[A-Za-z0-9._-]+` filename component,
/// so an id arriving over IPC (or read back from a crafted `index.json` entry)
/// can never resolve outside the sessions directory via `/`, `\`, or an
/// absolute path — the same guard `assistant_skills::validate_name` gives
/// skill names. Real ids are `startChat`-minted uuids, which pass.
pub(crate) fn validate_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid session id {id:?}: must match ^[A-Za-z0-9._-]+$ (no `/`, `\\`, or other separators)"
        ))
    }
}

fn session_path(dir: &Path, id: &str) -> Result<PathBuf, String> {
    validate_id(id)?;
    Ok(dir.join(format!("{id}.json")))
}

/// Read `index.json`, treating a missing file as an empty index — the state
/// before the very first session has ever been saved.
fn read_index(dir: &Path) -> Result<Vec<SessionMeta>, String> {
    let path = index_path(dir);
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map_err(|e| format!("corrupt session index {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("could not read session index {}: {e}", path.display())),
    }
}

/// Persist `metas` as `index.json`, atomically (`.tmp` write + rename).
fn write_index(dir: &Path, metas: &[SessionMeta]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let path = index_path(dir);
    let tmp = dir.join("index.json.tmp");
    let raw = serde_json::to_string_pretty(metas).map_err(|e| e.to_string())?;
    // Owner-only: the index holds session titles derived from the first user
    // prompt, which can name clusters/resources/incidents.
    write_private(&tmp, &raw).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("could not finalize {}: {e}", path.display()))
}

/// Insert or update `meta` in `index.json` by id, then persist atomically.
/// A second upsert for the same id replaces its entry in place rather than
/// appending a duplicate.
fn upsert_index(dir: &Path, meta: &SessionMeta) -> Result<(), String> {
    let mut metas = read_index(dir)?;
    match metas.iter_mut().find(|m| m.id == meta.id) {
        Some(existing) => *existing = meta.clone(),
        None => metas.push(meta.clone()),
    }
    write_index(dir, &metas)
}

/// Write `contents` to `path` with owner-only permissions (`0600` on Unix).
/// A saved transcript can contain secrets returned by the consent-gated
/// `k8s.getSecret` tool (plus logs/manifests), so on a shared Unix host it must
/// not be left world-readable by the default `022`-umask `0644`. On non-Unix
/// the default per-user permissions apply. Shared with `overview_snapshot`,
/// whose file names contexts and carries warning-event messages.
pub(crate) fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(contents.as_bytes())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, contents)
    }
}

/// Write `<id>.json.tmp` then rename onto `<id>.json` — a crash mid-write (or
/// a concurrent read) never observes a half-written session file. The tmp file
/// is created `0600` and `rename` preserves that mode onto the final file.
fn write_session_atomic(dir: &Path, session: &Session) -> Result<(), String> {
    let path = session_path(dir, &session.id)?;
    fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let raw = serde_json::to_string_pretty(session).map_err(|e| e.to_string())?;
    write_private_atomic(&path, &raw).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// `write_private` to `<path>.tmp`, then rename it onto `path`, so the file is
/// replaced in one step: a reader, or a crash, finds the old contents or the
/// new, never a truncated file. Shared with the srelens agent's history.
pub(crate) fn write_private_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    write_private(&tmp, contents)?;
    fs::rename(&tmp, path)
}

/// Read one session's full file back off disk. A missing file (unknown id)
/// is reported as a clear, id-carrying `Err` rather than a raw IO message.
fn read_session(dir: &Path, id: &str) -> Result<Session, String> {
    let path = session_path(dir, id)?;
    let raw = fs::read_to_string(&path).map_err(|_| format!("no chat session found for id {id:?}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("corrupt session {}: {e}", path.display()))
}

/// The Copilot sessions a saved chat was held in: what `chat_history_delete`
/// removes from Copilot's own store with the chat.
fn copilot_sessions_of(dir: &Path, id: &str) -> Vec<String> {
    read_session(dir, id).map(|session| held_copilot_sessions(&session)).unwrap_or_default()
}

/// The Copilot sessions the saved file of chat `id` names, for a save to keep.
/// Only a missing file names none: one that cannot be read fails the save
/// rather than lose them. A corrupt one names none it can give.
fn saved_copilot_sessions(dir: &Path, id: &str) -> Result<Vec<String>, String> {
    let path = session_path(dir, id)?;
    match fs::read_to_string(&path) {
        Ok(raw) => Ok(serde_json::from_str(&raw).map(|session| held_copilot_sessions(&session)).unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

/// `session.copilot_sessions`, plus the one it is held in now if Copilot is
/// its agent.
fn held_copilot_sessions(session: &Session) -> Vec<String> {
    let mut held = session.copilot_sessions.clone();
    if session.agent_kind.as_deref() == Some("copilot") {
        held.extend(session.cli_session_id.clone().filter(|id| !held.contains(id)));
    }
    held
}

/// Remove `session` from Copilot's store under `home`, unless a turn is
/// running in `chat` (another window's): that turn keeps its session, as it
/// keeps its Cursor chat. If it saves the chat back, deleting that removes
/// the session; if not, the session stays in Copilot's store. A failure is
/// logged, not returned: the chat itself is already deleted.
fn remove_idle_copilot_session(in_use: &crate::assistant::CursorChatsInUse, home: &Path, chat: &str, session: &str) {
    // Held while removing, so no turn starts in a session half-deleted.
    let Some(_claim) = in_use.claim(chat) else {
        log::warn!("kept the Copilot session of chat {chat} for the turn running in it");
        return;
    };
    if let Err(e) = srelens_agent::remove_copilot_session(home, session) {
        log::warn!("chat {chat}: {e}");
    }
}

/// Whether a session with this id is saved — what keeps its Cursor chat
/// across a restart (`assistant::sweep_cursor_state`).
pub(crate) fn is_saved(dir: &Path, id: &str) -> bool {
    session_path(dir, id).is_ok_and(|path| path.exists())
}

/// Remove a session's file, its `index.json` entry, the srelens agent's
/// history kept for it under `native_chats` (#215), and the Cursor chat kept
/// for it under `cursor_chats` (#952) — each agent's own store of the
/// conversation, tool results included, lasts exactly as long as the saved
/// chat. Removing an id that has no file is not an error — deleting is
/// idempotent.
///
/// Except while another window has a turn running in that chat: its Cursor
/// files stay with the turn, and the launch sweep removes them (and any
/// history that turn writes back) once no saved session holds them.
fn delete_session(
    dir: &Path,
    cursor_chats: &Path,
    native_chats: &Path,
    in_use: &crate::assistant::CursorChatsInUse,
    id: &str,
) -> Result<(), String> {
    let path = session_path(dir, id)?;
    // Before anything goes: `.` and `..` pass `validate_id`.
    let cursor_chat = crate::assistant::cursor_chat_dir(cursor_chats, id)?;
    for file in [path, crate::llm_agent::native_chat_path(native_chats, id)] {
        if let Err(e) = fs::remove_file(&file) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("could not delete {}: {e}", file.display()));
            }
        }
    }
    let mut metas = read_index(dir)?;
    metas.retain(|m| m.id != id);
    write_index(dir, &metas)?;
    // Held while removing, so no turn starts in the chat half-deleted.
    let Some(_claim) = in_use.claim(id) else {
        log::warn!("kept {} for the turn running in it", cursor_chat.display());
        return Ok(());
    };
    crate::assistant::remove_cursor_chats(&cursor_chat)
        .map_err(|e| format!("could not delete {}: {e}", cursor_chat.display()))
}

/// Metas sorted newest-first by `updated_at`, for the session picker.
fn list_sessions(dir: &Path) -> Result<Vec<SessionMeta>, String> {
    let mut metas = read_index(dir)?;
    metas.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(metas)
}

/// Write the full session, then upsert its metadata into the index. Order
/// matters: if the process dies between the two, `index.json` at worst
/// lags a session file that's already safely on disk, rather than pointing
/// at an id with no backing file.
fn save_session(dir: &Path, session: &Session) -> Result<(), String> {
    // The Copilot sessions saved before, which this save may name no longer.
    let mut held = saved_copilot_sessions(dir, &session.id)?;
    for id in held_copilot_sessions(session) {
        if !held.contains(&id) {
            held.push(id);
        }
    }
    let session = &Session { copilot_sessions: held, ..session.clone() };
    write_session_atomic(dir, session)?;
    let meta = SessionMeta {
        id: session.id.clone(),
        title: session.title.clone(),
        created_at: session.created_at,
        updated_at: session.updated_at,
        calls: session.calls,
        duration_ms: session.duration_ms,
    };
    upsert_index(dir, &meta)
}

/// Resolve `<app config dir>/assistant/sessions`, creating it if needed —
/// the one bit of app-specific wiring the pure helpers above don't do.
pub(crate) fn resolve_sessions_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let dir = sessions_dir(&base);
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// List saved chat sessions, newest first.
#[tauri::command]
pub fn chat_history_list(app: AppHandle) -> Result<Vec<SessionMeta>, String> {
    list_sessions(&resolve_sessions_dir(&app)?)
}

/// Load one full chat session (including its message transcript) by id.
#[tauri::command]
pub fn chat_history_load(app: AppHandle, id: String) -> Result<Session, String> {
    read_session(&resolve_sessions_dir(&app)?, &id)
}

/// Persist a chat session, creating or updating both its file and index
/// entry.
#[tauri::command]
pub fn chat_history_save(app: AppHandle, session: Session) -> Result<(), String> {
    save_session(&resolve_sessions_dir(&app)?, &session)
}

/// Delete a chat session's file, its index entry, its Cursor chat, and the
/// Copilot session it was held in (#1120).
#[tauri::command]
pub fn chat_history_delete(
    app: AppHandle,
    id: String,
    chats: tauri::State<'_, crate::assistant::ChatManager>,
) -> Result<(), String> {
    let dir = resolve_sessions_dir(&app)?;
    // Read before the file that names it goes.
    let copilot_sessions = copilot_sessions_of(&dir, &id);
    delete_session(
        &dir,
        &crate::assistant::cursor_state_dir(&app)?,
        &crate::llm_agent::native_state_dir(&app)?,
        &chats.cursor_chats,
        &id,
    )?;
    if let Some(home) = srelens_agent::copilot_home() {
        for session in copilot_sessions {
            remove_idle_copilot_session(&chats.cursor_chats, &home, &id, &session);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty directory under the OS temp dir, unique per test so
    /// parallel test runs never collide. Removed on drop so a test's fixture
    /// files don't linger.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("srelens-assistant-history-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample_session(id: &str, updated_at: i64) -> Session {
        Session {
            id: id.to_string(),
            title: format!("session {id}"),
            created_at: 1_000,
            updated_at,
            contexts: vec!["ctx-a".to_string()],
            skills: vec!["skill-a".to_string()],
            cli_session_id: Some("cli-123".to_string()),
            agent_kind: Some("codex".to_string()),
            copilot_sessions: Vec::new(),
            calls: None,
            duration_ms: None,
            messages: vec![serde_json::json!({"role": "user", "text": "hi"})],
        }
    }

    /// #386: the figures a rail row draws are in the index, so listing does not
    /// mean loading every transcript.
    #[test]
    fn a_session_saved_with_figures_lists_them() {
        let dir = TempDir::new();
        let mut s = sample_session("fig", 5);
        s.calls = Some(7);
        s.duration_ms = Some(11_200);
        save_session(dir.path(), &s).unwrap();
        let metas = list_sessions(dir.path()).unwrap();
        assert_eq!(metas[0].calls, Some(7));
        assert_eq!(metas[0].duration_ms, Some(11_200));
    }

    /// An index written before the figures existed still reads, figure-less.
    #[test]
    fn an_index_entry_without_figures_still_reads() {
        let meta: SessionMeta =
            serde_json::from_str(r#"{"id":"old","title":"t","createdAt":1,"updatedAt":2}"#).unwrap();
        assert_eq!((meta.calls, meta.duration_ms), (None, None));
    }

    /// And a session without them writes no keys for them.
    #[test]
    fn a_session_without_figures_writes_no_figure_keys() {
        let raw = serde_json::to_string(&sample_session("nofig", 1)).unwrap();
        assert!(!raw.contains("\"calls\"") && !raw.contains("\"durationMs\""), "got {raw}");
    }

    #[test]
    fn sessions_dir_joins_assistant_sessions_under_base() {
        let base = Path::new("/some/config/dir");
        assert_eq!(sessions_dir(base), base.join("assistant").join("sessions"));
    }

    #[test]
    fn session_round_trips_through_serde_with_camel_case_keys() {
        let session = sample_session("abc", 42);
        let raw = serde_json::to_string(&session).unwrap();

        // The wire format is camelCase, not the Rust snake_case field names.
        assert!(raw.contains("\"createdAt\""));
        assert!(raw.contains("\"updatedAt\""));
        assert!(raw.contains("\"cliSessionId\""));
        assert!(!raw.contains("created_at"));

        let round_tripped: Session = serde_json::from_str(&raw).unwrap();
        assert_eq!(round_tripped, session);
    }

    #[test]
    fn session_missing_optional_fields_defaults_them() {
        // An older session file written before `skills`/`contexts`/
        // `cliSessionId` existed must still deserialize.
        let raw = serde_json::json!({
            "id": "old",
            "title": "legacy",
            "createdAt": 1,
            "updatedAt": 2,
            "messages": [],
        })
        .to_string();

        let session: Session = serde_json::from_str(&raw).unwrap();
        assert_eq!(session.contexts, Vec::<String>::new());
        assert_eq!(session.skills, Vec::<String>::new());
        assert_eq!(session.cli_session_id, None);
        assert_eq!(session.agent_kind, None);
    }

    #[test]
    fn save_then_load_returns_an_equal_session() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let session = sample_session("s1", 100);

        save_session(&dir, &session).unwrap();
        let loaded = read_session(&dir, "s1").unwrap();

        assert_eq!(loaded, session);
    }

    #[test]
    fn save_upserts_index_in_place_without_duplicating() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());

        let first = sample_session("dup", 100);
        save_session(&dir, &first).unwrap();

        let mut updated = sample_session("dup", 200);
        updated.title = "renamed".to_string();
        save_session(&dir, &updated).unwrap();

        let metas = read_index(&dir).unwrap();
        assert_eq!(metas.len(), 1, "expected the second save to update in place, not duplicate");
        assert_eq!(metas[0].title, "renamed");
        assert_eq!(metas[0].updated_at, 200);
    }

    #[test]
    fn list_returns_metas_sorted_by_updated_at_descending() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());

        // Inserted out of chronological order on purpose: if `list_sessions`
        // merely echoed insertion order, this would fail.
        save_session(&dir, &sample_session("mid", 50)).unwrap();
        save_session(&dir, &sample_session("newest", 300)).unwrap();
        save_session(&dir, &sample_session("oldest", 10)).unwrap();

        let ids: Vec<String> = list_sessions(&dir).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["newest", "mid", "oldest"]);
    }

    #[test]
    fn delete_removes_both_the_file_and_the_index_entry() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        save_session(&dir, &sample_session("gone", 1)).unwrap();
        save_session(&dir, &sample_session("stays", 2)).unwrap();

        delete_session(&dir, &tmp.path().join("cursor-chats"), &tmp.path().join("native-chats"), &crate::assistant::CursorChatsInUse::default(), "gone").unwrap();

        assert!(!session_path(&dir, "gone").unwrap().exists(), "session file should be removed");
        let remaining_ids: Vec<String> = read_index(&dir).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(remaining_ids, vec!["stays"]);
    }

    #[test]
    fn deleting_a_chat_deletes_the_cursor_chat_kept_for_it() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let cursor_chats = tmp.path().join("cursor-chats");
        for id in ["gone", "stays"] {
            save_session(&dir, &sample_session(id, 1)).unwrap();
            fs::create_dir_all(cursor_chats.join(id).join("config")).unwrap();
        }

        delete_session(&dir, &cursor_chats, &tmp.path().join("native-chats"), &crate::assistant::CursorChatsInUse::default(), "gone").unwrap();

        assert!(!cursor_chats.join("gone").exists(), "Cursor's store, tool results and all, goes with the chat (#952)");
        assert!(cursor_chats.join("stays").exists());
    }

    /// Only a Copilot chat names a Copilot session to remove with it: another
    /// agent's id is not one, and Codex's is a UUID too.
    #[test]
    fn only_a_copilot_chat_names_a_copilot_session() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let mut copilot = sample_session("mine", 1);
        copilot.agent_kind = Some("copilot".to_string());
        copilot.cli_session_id = Some("a4f16191-3faf-498d-88d0-f62020151070".to_string());
        save_session(&dir, &copilot).unwrap();
        save_session(&dir, &sample_session("codex", 1)).unwrap();

        assert_eq!(copilot_sessions_of(&dir, "mine"), ["a4f16191-3faf-498d-88d0-f62020151070"]);
        assert!(copilot_sessions_of(&dir, "codex").is_empty());
        assert!(copilot_sessions_of(&dir, "never-saved").is_empty());
        assert!(copilot_sessions_of(&dir, "..").is_empty());
    }

    /// #1125: a switch away from Copilot, or a fresh Copilot session, saves
    /// over the id the chat was held in. Deleting the chat still finds it.
    #[test]
    fn a_chat_names_every_copilot_session_it_was_held_in() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let mut chat = sample_session("mine", 1);
        chat.agent_kind = Some("copilot".to_string());
        chat.cli_session_id = Some("first".to_string());
        save_session(&dir, &chat).unwrap();
        chat.cli_session_id = Some("second".to_string());
        save_session(&dir, &chat).unwrap();
        // Switched to Codex: the frontend saves the chat without either id.
        save_session(&dir, &sample_session("mine", 2)).unwrap();

        assert_eq!(copilot_sessions_of(&dir, "mine"), ["first", "second"]);
    }

    /// PR #1126 review: a save that cannot read the chat it replaces would
    /// drop the Copilot sessions it names, so it fails instead. A chat never
    /// saved names none, and one whose file is corrupt names none it can give.
    #[test]
    fn a_save_reads_the_copilot_sessions_it_replaces_or_fails() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        fs::create_dir_all(dir.join("unreadable.json")).unwrap();
        fs::write(dir.join("corrupt.json"), "{").unwrap();

        assert!(saved_copilot_sessions(&dir, "unreadable").is_err());
        assert_eq!(saved_copilot_sessions(&dir, "never-saved"), Ok(Vec::new()));
        assert_eq!(saved_copilot_sessions(&dir, "corrupt"), Ok(Vec::new()));
    }

    /// A turn answering in the chat from another window still needs its
    /// Copilot session: on Unix the directory would go from under it.
    #[test]
    fn a_copilot_session_is_removed_with_its_chat_unless_a_turn_is_running_in_it() {
        let tmp = TempDir::new();
        let session = "a4f16191-3faf-498d-88d0-f62020151070";
        let dir = tmp.path().join("session-state").join(session);
        fs::create_dir_all(&dir).unwrap();
        let in_use = crate::assistant::CursorChatsInUse::default();

        let turn = in_use.claim("chat").unwrap();
        remove_idle_copilot_session(&in_use, tmp.path(), "chat", session);
        assert!(dir.exists(), "the running turn keeps its session");

        drop(turn);
        remove_idle_copilot_session(&in_use, tmp.path(), "chat", session);
        assert!(!dir.exists());
        assert!(in_use.claim("chat").is_some(), "the delete's own claim is released");
    }

    #[test]
    fn deleting_a_chat_deletes_the_srelens_agent_history_kept_for_it() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let cursor_chats = tmp.path().join("cursor-chats");
        let native_chats = tmp.path().join("native-chats");
        fs::create_dir_all(&native_chats).unwrap();
        for id in ["gone", "stays"] {
            save_session(&dir, &sample_session(id, 1)).unwrap();
            fs::write(crate::llm_agent::native_chat_path(&native_chats, id), "[]").unwrap();
        }

        delete_session(&dir, &cursor_chats, &native_chats, &crate::assistant::CursorChatsInUse::default(), "gone").unwrap();

        assert!(
            !crate::llm_agent::native_chat_path(&native_chats, "gone").exists(),
            "the srelens agent's history, tool results and all, goes with the chat (#215)"
        );
        assert!(crate::llm_agent::native_chat_path(&native_chats, "stays").exists());
    }

    #[test]
    fn deleting_a_chat_mid_turn_leaves_the_turn_its_cursor_chat() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let cursor_chats = tmp.path().join("cursor-chats");
        save_session(&dir, &sample_session("busy", 1)).unwrap();
        fs::create_dir_all(cursor_chats.join("busy").join("workspace")).unwrap();
        let in_use = crate::assistant::CursorChatsInUse::default();
        // Another window is answering in it.
        let _turn = in_use.claim("busy").unwrap();

        delete_session(&dir, &cursor_chats, &tmp.path().join("native-chats"), &in_use, "busy").unwrap();

        assert!(!session_path(&dir, "busy").unwrap().exists());
        assert!(
            cursor_chats.join("busy").join("workspace").exists(),
            "the running turn keeps its files; the next launch sweeps them"
        );
    }

    #[test]
    fn a_chat_id_cannot_take_a_delete_out_of_the_cursor_chats_root() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let cursor_chats = tmp.path().join("cursor-chats");
        fs::create_dir_all(&cursor_chats).unwrap();
        // Both pass `validate_id`'s charset, and joined to the root they name
        // the root itself and the app's whole data dir.
        for id in [".", ".."] {
            assert!(delete_session(&dir, &cursor_chats, &tmp.path().join("native-chats"), &crate::assistant::CursorChatsInUse::default(), id).is_err(), "{id:?} must be refused");
        }
        assert!(cursor_chats.exists());
    }

    #[test]
    fn load_of_unknown_id_returns_a_clear_err() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        fs::create_dir_all(&dir).unwrap();

        let err = read_session(&dir, "does-not-exist").unwrap_err();
        assert!(err.contains("does-not-exist"), "error should name the missing id, got: {err}");
    }

    /// Security: a session id from IPC (or a crafted `index.json` entry) that
    /// isn't a bare filename component must be rejected everywhere it becomes a
    /// path, so it can never read/write/delete `.json` files outside the
    /// sessions directory.
    #[test]
    fn a_session_id_with_traversal_or_separators_is_rejected_everywhere() {
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        fs::create_dir_all(&dir).unwrap();

        for bad in ["../evil", "a/b", "a\\b", "/etc/passwd", "../../secret", ""] {
            assert!(read_session(&dir, bad).is_err(), "read({bad:?}) must be rejected");
            assert!(
                delete_session(&dir, &tmp.path().join("cursor-chats"), &tmp.path().join("native-chats"), &crate::assistant::CursorChatsInUse::default(), bad).is_err(),
                "delete({bad:?}) must be rejected"
            );
            let mut s = sample_session("valid", 1);
            s.id = bad.to_string();
            assert!(write_session_atomic(&dir, &s).is_err(), "save({bad:?}) must be rejected");
        }
        // A normal uuid-shaped id is accepted.
        assert!(session_path(&dir, "0b3e97f0-1234-4abc-9def-000000000000").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_session_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new();
        let dir = sessions_dir(tmp.path());
        let session = sample_session("0b3e97f0-1234-4abc-9def-000000000000", 1);
        write_session_atomic(&dir, &session).unwrap();
        let path = session_path(&dir, &session.id).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        // Transcripts can contain k8s.getSecret output — never world/group readable.
        assert_eq!(mode & 0o777, 0o600, "saved session must be 0600, got {:o}", mode & 0o777);
    }
}
