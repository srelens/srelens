//! Parse GitHub Copilot CLI (`copilot --output-format=json`) lines into
//! `AgentEvent`s.

use crate::event::{AgentEvent, ToolStatus};

/// Parse one Copilot JSONL line: `{"type": …, "data": {…}}`. Never errors: an
/// unrecognized, malformed, or non-JSON line yields an empty vec, so a future
/// line type the CLI adds is ignored rather than aborting the turn.
///
/// Text and reasoning are read from their `_delta` lines only
/// (`copilot_command` passes `--stream=on`); the whole `assistant.message` and
/// `assistant.reasoning` that follow repeat them.
pub fn parse_line(line: &str) -> Vec<AgentEvent> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return Vec::new();
    };
    let data = &v["data"];
    let text = |key: &str| data[key].as_str().unwrap_or("").to_string();
    match v["type"].as_str() {
        Some("assistant.message_delta") => vec![AgentEvent::TextDelta { text: text("deltaContent") }],
        Some("assistant.reasoning_delta") => vec![AgentEvent::Thinking { text: text("deltaContent") }],
        Some("tool.execution_start") => vec![AgentEvent::ToolCallStart {
            id: text("toolCallId"),
            // An MCP tool as Codex names one, `server.tool`; Copilot's own
            // name for it is `server-tool`.
            tool: match (data["mcpServerName"].as_str(), data["mcpToolName"].as_str()) {
                (Some(server), Some(tool)) => format!("{server}.{tool}"),
                _ => text("toolName"),
            },
            args: data["arguments"].clone(),
        }],
        Some("tool.execution_complete") => {
            let error = data["error"]["message"].as_str().unwrap_or("");
            let content = data["result"]["content"].as_str().unwrap_or("");
            let status = if data["success"].as_bool() == Some(true) {
                ToolStatus::Ok
            // Copilot's own refusal, or the user's "no" at srelens's consent
            // gate (see `DENIED_PREFIX`): neither is a failed execution.
            } else if data["error"]["code"].as_str() == Some("denied")
                || crate::event::is_denial_text(error)
                || crate::event::is_denial_text(content)
            {
                ToolStatus::Denied
            } else {
                ToolStatus::Error
            };
            let failed = status != ToolStatus::Ok;
            // A failed call reads its error first: it decided the status.
            let said = if failed && !error.trim().is_empty() { error } else { content };
            vec![AgentEvent::ToolResult {
                id: text("toolCallId"),
                status,
                summary: crate::event::summarize_result(said, failed),
            }]
        }
        // Auth, quota and provider failures. The `result` line still follows.
        Some("session.error") => vec![AgentEvent::Error { message: text("message") }],
        Some("result") => vec![AgentEvent::TurnDone],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every line below is from a real `copilot` 1.0.122 turn (#1120), with
    // only ids shortened and telemetry fields dropped.

    #[test]
    fn a_blank_unknown_or_bookkeeping_line_yields_nothing() {
        assert!(parse_line("").is_empty());
        assert!(parse_line("not json").is_empty());
        assert!(parse_line(r#"{"type":"something.new","data":{}}"#).is_empty());
        assert!(parse_line(
            r#"{"type":"session.start","data":{"sessionId":"a4f16191-3faf-498d-88d0-f62020151070","version":1,"producer":"copilot-agent","copilotVersion":"1.0.122","selectedModel":"gpt-4.1"},"id":"d8","parentId":null}"#
        )
        .is_empty());
        assert!(parse_line(r#"{"type":"user.message","data":{"content":"hi","turnId":"0"},"id":"24"}"#).is_empty());
    }

    #[test]
    fn a_message_delta_is_text_and_the_whole_message_after_it_is_not_repeated() {
        assert_eq!(
            parse_line(
                r#"{"type":"assistant.message_delta","data":{"messageId":"4f33","deltaContent":"Hello from"},"ephemeral":true,"id":"b4"}"#
            ),
            vec![AgentEvent::TextDelta { text: "Hello from".into() }]
        );
        assert!(parse_line(
            r#"{"type":"assistant.message","data":{"messageId":"4f33","model":"gpt-4.1","content":"Hello from the model.","toolRequests":[],"outputTokens":5,"turnId":"0"},"id":"83"}"#
        )
        .is_empty());
    }

    #[test]
    fn a_reasoning_delta_is_thinking() {
        assert_eq!(
            parse_line(
                r#"{"type":"assistant.reasoning_delta","data":{"reasoningId":"0034","deltaContent":"First list the pods"},"ephemeral":true,"id":"d6"}"#
            ),
            vec![AgentEvent::Thinking { text: "First list the pods".into() }]
        );
        // The whole block that follows repeats the deltas.
        assert!(parse_line(
            r#"{"type":"assistant.reasoning","data":{"reasoningId":"0034","content":"First list the pods","turnId":"0"},"ephemeral":true,"id":"42"}"#
        )
        .is_empty());
    }

    const START: &str = r#"{"type":"tool.execution_start","data":{"toolCallId":"call_1","toolName":"srelens-k8s_deletePod","toolTitle":"k8s_deletePod","arguments":{"name":"web-1"},"model":"gpt-4.1","mcpServerName":"srelens","mcpConfigServerName":"srelens","mcpToolName":"k8s_deletePod","mcpTransport":"http","mcpConfigSource":"user","turnId":"0"},"id":"68"}"#;

    #[test]
    fn an_mcp_tool_start_names_the_server_and_tool_as_codex_does() {
        assert_eq!(
            parse_line(START),
            vec![AgentEvent::ToolCallStart {
                id: "call_1".into(),
                tool: "srelens.k8s_deletePod".into(),
                args: serde_json::json!({ "name": "web-1" }),
            }]
        );
    }

    #[test]
    fn a_tool_that_is_not_an_mcp_tool_keeps_its_own_name() {
        let out = parse_line(
            r#"{"type":"tool.execution_start","data":{"toolCallId":"call_1","toolName":"powershell","arguments":{"command":"whoami"},"model":"gpt-4.1","turnId":"0"},"id":"93"}"#,
        );
        assert!(matches!(&out[..], [AgentEvent::ToolCallStart { tool, .. }] if tool == "powershell"));
    }

    #[test]
    fn a_successful_tool_result_is_ok_with_a_summary_of_its_text() {
        assert_eq!(
            parse_line(
                r#"{"type":"tool.execution_complete","data":{"toolCallId":"call_1","success":true,"model":"gpt-4.1","result":{"content":"pod web-1 deleted","detailedContent":"pod web-1 deleted","contents":[{"type":"text","text":"pod web-1 deleted"}]},"turnId":"0"},"id":"8c"}"#
            ),
            vec![AgentEvent::ToolResult {
                id: "call_1".into(),
                status: ToolStatus::Ok,
                summary: Some("pod web-1 deleted".into()),
            }]
        );
    }

    /// The box: a tool outside `--available-tools` does not exist.
    #[test]
    fn a_call_to_a_tool_outside_the_box_is_an_error() {
        assert_eq!(
            parse_line(
                r#"{"type":"tool.execution_complete","data":{"toolCallId":"call_1","success":false,"model":"gpt-4.1","result":{"content":"Tool 'powershell' does not exist. Available tools that can be called are srelens-k8s_deletePod, srelens-k8s_listPods."},"error":{"message":"Tool 'powershell' does not exist.","code":"failure"},"turnId":"0"},"id":"b2"}"#
            ),
            vec![AgentEvent::ToolResult {
                id: "call_1".into(),
                status: ToolStatus::Error,
                summary: Some("Tool 'powershell' does not exist.".into()),
            }]
        );
    }

    #[test]
    fn copilots_own_permission_refusal_is_denied() {
        let out = parse_line(
            r#"{"type":"tool.execution_complete","data":{"toolCallId":"call_1","success":false,"model":"gpt-4.1","error":{"message":"Permission denied because no interactive user response was available. Retry in an interactive session so the user can approve it, or try an alternative that does not require this permission.","code":"denied"},"turnId":"0"},"id":"1e"}"#,
        );
        assert!(matches!(&out[..], [AgentEvent::ToolResult { status: ToolStatus::Denied, .. }]));
    }

    /// srelens's own consent gate answers through the MCP result's text.
    #[test]
    fn a_srelens_consent_refusal_is_denied_not_failed() {
        let out = parse_line(
            r#"{"type":"tool.execution_complete","data":{"toolCallId":"call_1","success":false,"result":{"content":"consent denied: the user declined"},"error":{"message":"consent denied: the user declined","code":"failure"},"turnId":"0"},"id":"1e"}"#,
        );
        assert!(matches!(&out[..], [AgentEvent::ToolResult { status: ToolStatus::Denied, .. }]));
    }

    #[test]
    fn a_session_error_is_shown_and_the_result_line_ends_the_turn() {
        assert_eq!(
            parse_line(
                r#"{"type":"session.error","data":{"errorType":"query","message":"Could not connect to local model provider at http://127.0.0.1:18099/v1.\n  Check that the service is running and the port is correct.","turnId":"0"},"id":"6d"}"#
            ),
            vec![AgentEvent::Error {
                message: "Could not connect to local model provider at http://127.0.0.1:18099/v1.\n  Check that the service is running and the port is correct.".into()
            }]
        );
        assert_eq!(
            parse_line(
                r#"{"type":"result","timestamp":"2026-12-08T16:55:14.099Z","sessionId":"8d9c6120-8070-4229-9146-7460f1faa612","exitCode":1,"usage":{"premiumRequests":0,"totalApiDurationMs":0,"sessionDurationMs":36219}}"#
            ),
            vec![AgentEvent::TurnDone]
        );
    }
}
