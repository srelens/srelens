//! Journeys with GitHub Copilot as the Assistant's agent (#1120): choosing its
//! model in `:settings`, and what starting a conversation over leaves in
//! Copilot's own session store.
//!
//! Dimensions not covered here, and why:
//! - D3 (Temporal & Asynchrony): Copilot's model list is fixed, so nothing
//!   arrives late in its picker. A session named after the person has quit is
//!   the turn runner's, outside `App`'s input handling; `agent_bridge_tests`
//!   covers it (`a_copilot_session_named_by_a_turn_is_removed_when_srectl_exits`).
//! - D4 (Boundary & Scale Extremes): the row and its picker are the other
//!   agents'; `ai_settings` covers a 128-character model id.
use crossterm::event::KeyCode;
use srectl::app::{ActiveView, App};
use srectl::views::settings_view::PickerTarget;
use srectl::views::SettingsViewState;
use srelens_agent::adapter::AgentKind;

use crate::common::{self, ch, ctrl, key, press, type_str};

fn settings(app: &App) -> &SettingsViewState {
    match &app.active_view {
        ActiveView::Settings(s) => s,
        _ => panic!("expected the settings view"),
    }
}

/// `:settings`, up from the first provider to the last agent (Copilot), across
/// to its Model field, and Enter: Copilot's picker, with its list arrived.
async fn open_copilot_model_picker(app: &mut App) {
    if !matches!(app.active_view, ActiveView::Settings(_)) {
        press(app, ch(':')).await;
        type_str(app, "settings").await;
        press(app, key(KeyCode::Enter)).await;
        press(app, ch('k')).await;
        press(app, key(KeyCode::Tab)).await;
    }
    assert_eq!(settings(app).focused_agent(), AgentKind::Copilot);
    press(app, key(KeyCode::Enter)).await;
    let picker = settings(app).picker.as_ref().expect("Copilot's picker");
    assert_eq!(picker.target, PickerTarget::Agent(AgentKind::Copilot));
    let list_key = picker.key.clone();
    // What the listing task sends back; Copilot's needs no CLI.
    let models = srectl::model_list::agent_models(AgentKind::Copilot, None, None).await;
    app.handle_models_loaded(&list_key, models);
}

/// D1: Input Disorder & Interleaving, D2: Ambiguity & Collisions,
/// D7: Visual & Perceptual Reality.
/// Copilot lists no models, so the person wanders the two rows there are,
/// then types the id their plan has. It is kept as typed and shown on the
/// row. Back in the picker they type `AUTO`: that is the listed `auto`, not a
/// second id of its own.
#[tokio::test]
async fn journey_copilot_a_typed_model_id_is_kept_and_auto_is_the_listed_one() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    open_copilot_model_picker(&mut app).await;
    let ids: Vec<String> = settings(&app)
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(
        ids,
        ["", "auto"],
        "Default, then the one id Copilot's help names"
    );

    for k in [KeyCode::Down, KeyCode::Down, KeyCode::Up] {
        press(&mut app, key(k)).await;
    }
    type_str(&mut app, "my-plan-model-7").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert!(settings(&app).picker.is_none());
    assert_eq!(
        app.ai_settings
            .get_agent_model(AgentKind::Copilot)
            .as_deref(),
        Some("my-plan-model-7")
    );
    let screen = common::render_app(&mut app, 80, 24);
    assert!(screen.contains("Model:   my-plan-model-7"), "{screen}");

    open_copilot_model_picker(&mut app).await;
    type_str(&mut app, "AUTO").await;
    press(&mut app, key(KeyCode::Enter)).await;
    assert_eq!(
        app.ai_settings
            .get_agent_model(AgentKind::Copilot)
            .as_deref(),
        Some("auto")
    );
}

/// D6: Feedback & Truthfulness.
/// A typed id that could reach Copilot's command line as a flag is refused
/// and said to be: the model that was set stays, and the picker stays open
/// for another try.
#[tokio::test]
async fn journey_copilot_a_model_id_that_could_pass_for_a_flag_is_refused_out_loud() {
    let _settings = common::env::isolate_settings();
    let (mut app, _rx) = common::app().await;
    open_copilot_model_picker(&mut app).await;
    type_str(&mut app, "--allow-all").await;
    press(&mut app, key(KeyCode::Enter)).await;

    assert_eq!(app.ai_settings.get_agent_model(AgentKind::Copilot), None);
    let screen = common::render_app(&mut app, 160, 40);
    assert!(screen.contains("not a model id: --allow-all"), "{screen}");
}

/// D5: State Transitions & Re-Entry (with D1's rapid double key).
/// The person has a Copilot conversation, clears it with Ctrl+L, twice in a
/// hurry, and carries on. The session it was held in is gone from Copilot's
/// store; a Codex conversation cleared the same way takes nothing from there,
/// though a Codex thread id is a UUID too.
#[tokio::test]
async fn journey_copilot_clearing_the_conversation_removes_its_session_and_no_other_agents() {
    let mut env = common::env::isolate_settings();
    let home = tempfile::tempdir().unwrap();
    env.set_env("COPILOT_HOME", home.path());
    let (mut app, _rx) = common::app().await;
    app.active_view = ActiveView::Assistant;
    let session = "a4f16191-3faf-498d-88d0-f62020151070";
    let dir = home.path().join("session-state").join(session);

    for (agent, gone) in [(AgentKind::Codex, false), (AgentKind::Copilot, true)] {
        std::fs::create_dir_all(&dir).unwrap();
        // Where a finished turn leaves the conversation.
        app.assistant_state.chat_agent = Some(agent);
        app.assistant_state.cli_resume_id = Some(session.to_string());
        let before = app.assistant_state.conversation_id.clone();

        press(&mut app, ctrl('l')).await;
        press(&mut app, ctrl('l')).await;

        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(!dir.exists(), gone, "{agent:?}");
        assert_ne!(app.assistant_state.conversation_id, before);
        assert_eq!(app.assistant_state.cli_resume_id, None);
        let screen = common::render_app(&mut app, 120, 30);
        assert!(screen.contains("Conversation cleared"), "{screen}");
    }
}
