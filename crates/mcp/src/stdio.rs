//! Minimal MCP server over a newline-delimited JSON-RPC 2.0 stream (the MCP
//! stdio transport). Implements `initialize`, `tools/list`, and `tools/call`
//! against the capability registry — so an external MCP client (Claude
//! Desktop, agents, IDEs) can list and call every capability.

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::{McpServer, Transport};

// 2025-03-26: the Streamable HTTP revision. Chosen over staying on
// 2024-11-05 (whose HTTP transport is the legacy two-endpoint HTTP+SSE)
// because the HTTP push channel (#193) follows the Streamable HTTP shape —
// one /mcp endpoint, POST for requests, GET for the server->client SSE
// stream — which is ALSO what the real clients already speak against this
// server: the POST-only endpoint has been returning the Mcp-Session-Id
// header specifically because Codex's streamable_http transport requires
// it. Advertising the matching version makes the negotiated behaviour
// truthful rather than a legacy label on a modern transport. Stdio
// semantics are identical across the two revisions.
const PROTOCOL_VERSION: &str = "2025-03-26";

/// Revisions this server can truthfully serve. Initialize NEGOTIATES: a
/// client requesting one of these gets that revision echoed back (stdio
/// semantics are identical across them, and HTTP implements the Streamable
/// shape the newer one names); any other request — older, newer (e.g.
/// 2025-06-18, whose extra MUSTs this server doesn't implement), or absent —
/// gets the preferred `PROTOCOL_VERSION`, per the spec's "respond with the
/// latest version the server supports" rule, and the client decides.
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = ["2024-11-05", "2025-03-26"];

/// Stable prefix on the text of a consent-denied tool result. CLI transports
/// strip `_meta`, so this text is the only denial signal that survives the
/// round trip through an agent CLI's transcript. `srelens_agent` defines the
/// same constant for its parsers (neither crate depends on the other); the
/// desktop crate has a test pinning the two equal.
pub const DENIED_PREFIX: &str = "consent denied: ";

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A failed host preflight is still an attempted mutating tool call. Record the
/// refusal with the same redaction as the normal audited invocation.
/// What `extensions.validate` checks before an install is put to the user: the manifest,
/// grants and signature an `install` carries. A package (#562) is previewed from the
/// manifest, signature and digest list the host reads from it, never from anything the
/// caller says about it, and a catalog package must still be the one the caller named.
async fn install_preview(server: &McpServer, args: &Value) -> Result<Value, String> {
    let review = match args["action"].as_str() {
        Some("installPackage") => {
            server
                .call_tool(
                    "extensions.packageManifest",
                    json!({"package": args["package"]}),
                )
                .await
        }
        Some("installCatalogPackage") => {
            server
                .call_tool(
                    "extensions.catalogManifest",
                    json!({"id": args["id"], "sha256": args["sha256"]}),
                )
                .await
        }
        _ => {
            let mut preview = json!({"manifest": args["manifest"], "grants": args["grants"]});
            // The signature and the key it names (#559), so the preview checks the install
            // exactly as it will run.
            for field in ["signature", "keyId"] {
                if let Some(value) = args.get(field) {
                    preview[field] = value.clone();
                }
            }
            return Ok(preview);
        }
    }
    .map_err(|error| error.to_string())?;
    let package = review
        .get("package")
        .filter(|package| package.is_object())
        .ok_or("the host returned no package to review")?;
    if args["action"] == "installCatalogPackage" && package["sha256"] != args["packageSha256"] {
        return Err("the catalog release changed; review it again".into());
    }
    let mut preview = json!({
        "manifest": review["manifest"],
        "grants": args["grants"],
        "digests": package["digests"],
    });
    if review["signature"].is_array() {
        preview["signature"] = review["signature"].clone();
        if review["keyId"].is_string() {
            preview["keyId"] = review["keyId"].clone();
        }
    }
    Ok(preview)
}

/// What a rollback goes back from, as `extensions.list` reports it beside the kept version
/// (#563); `None` when it is not older, or no such version is kept, which the rollback
/// itself then refuses.
async fn rollback_downgrade(server: &McpServer, args: &Value) -> Result<Option<String>, String> {
    let listed = server
        .call_tool("extensions.list", json!({}))
        .await
        .map_err(|error| error.to_string())?;
    let find = |items: &Value, matches: &dyn Fn(&Value) -> bool| {
        items.as_array().and_then(|items| items.iter().find(|item| matches(item)).cloned())
    };
    Ok(find(&listed["plugins"], &|app| app["manifest"]["id"] == args["id"])
        .and_then(|app| find(&app["history"], &|kept| kept["revision"] == args["revision"]))
        .and_then(|kept| kept["downgradeFrom"].as_str().map(str::to_owned)))
}

/// Makes `args` consent to going back from `from`, the host's finding and never the
/// caller's, and returns what the prompt says about it: nothing when it is no downgrade.
fn name_downgrade(args: &mut Value, from: Option<&str>) -> String {
    if let Some(object) = args.as_object_mut() {
        object.remove("downgradeFrom");
    }
    let Some(from) = from else {
        return String::new();
    };
    args["downgradeFrom"] = json!(from);
    format!(
        " This version is older than {}, which this app is or has been on here, and may bring back security problems fixed since.",
        from.escape_default()
    )
}

fn rejected_tool_call(
    server: &McpServer,
    id: Value,
    transport: Transport,
    name: &str,
    args: &Value,
    sensitive: bool,
    message: String,
) -> Value {
    let redacted_args = crate::audit::redact(args, sensitive);
    let (app, cluster, resource) = crate::audit::describe_call_target(name, args, &redacted_args);
    server.audit().record(crate::audit::AuditRecord {
        result_bytes: None,
        source: transport.into(),
        tool: name.to_string(),
        app,
        cluster,
        resource,
        error: Some(crate::audit::redact_call_error(name, &message, args, &redacted_args)),
        args: redacted_args,
        decision: "auto",
        outcome: crate::audit::OUTCOME_REJECTED,
    });
    ok(id, json!({"content":[{"type":"text","text":message}],"isError":true}))
}

/// A `notifications/resources/updated` message. Carries only the URI — the
/// client re-reads to get content, which is what MCP specifies and what lets a
/// summary-level watch back a manifest subscription.
pub fn subscription_notification(uri: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/resources/updated",
        "params": { "uri": uri }
    })
}

/// A capability's input schema as MCP clients accept it (#920). MCP wants
/// `type: "object"` at the root and an object for every property, and the
/// TypeScript SDK's `ToolSchema` (which Cursor applies to the whole list)
/// rejects anything else. What schemars writes breaks both: a tagged enum's
/// root is a bare `oneOf`, a `serde_json::Value` field is `true`, and a
/// capability with no schema has `null`. MCP `arguments` are always an object,
/// so stating it narrows nothing, and `{}` is the same schema as `true`.
fn mcp_input_schema(schema: Value) -> Value {
    let mut schema = match schema {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    schema.entry("type").or_insert_with(|| json!("object"));
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        for property in properties.values_mut() {
            if *property == Value::Bool(true) {
                *property = json!({});
            }
        }
    }
    Value::Object(schema)
}

/// Whether `name`'s input schema has a `context`, so a call without one could
/// still reach a cluster (the current one).
fn takes_context(registry: &srelens_capability::Registry, name: &str) -> bool {
    registry
        .get(name)
        .is_some_and(|cap| cap.input_schema["properties"].get("context").is_some())
}

/// The AI Assistant setting as it is now, applied to one call (#968). A
/// setting that cannot be read refuses, with the reason.
async fn assistant_allows(
    server: &McpServer,
    tool: &str,
    args: &Value,
    schema_has_context: bool,
) -> Result<(), String> {
    let snapshot = server.assistant().snapshot().await?;
    crate::assistant::decide(&snapshot, tool, args, schema_has_context)
}

/// A subscription to a cluster the AI Assistant is off for, refused before the
/// transport registers its watch (#968). `None` lets it through. Here rather
/// than in `handle_subscription`, which must stay synchronous for the HTTP
/// transport's session lock; both serve loops call this first.
pub(crate) async fn assistant_refuses_subscription(
    server: &McpServer,
    req: &Value,
    transport: crate::Transport,
) -> Option<Value> {
    if req.get("method").and_then(Value::as_str) != Some("resources/subscribe") {
        return None;
    }
    let id = req.get("id").cloned()?;
    let uri = req.pointer("/params/uri").and_then(Value::as_str).unwrap_or("");
    let Ok(crate::resources::ResourceUri::Object { context, .. }) = crate::resources::ResourceUri::parse(uri) else {
        return None;
    };
    let refusal = assistant_allows(server, "resources/subscribe", &json!({ "context": context }), true)
        .await
        .err()?;
    server.audit().record(crate::audit::AuditRecord {
        result_bytes: None,
        source: transport.into(),
        app: None,
        cluster: Some(context),
        resource: None,
        tool: "resources/subscribe".to_string(),
        args: crate::audit::redact(&json!({ "uri": uri }), false),
        decision: "auto",
        outcome: crate::audit::OUTCOME_REJECTED,
        error: Some(refusal.clone()),
    });
    Some(err(id, -32602, &refusal))
}

/// [`handle_request_as`] for a request nobody can be named for: the stdio
/// transport, an in-process call with no chat behind it, and tests.
pub async fn handle_request(
    server: &McpServer,
    req: &Value,
    transport: Transport,
) -> Option<Value> {
    handle_request_as(server, req, transport, None).await
}

/// Handle a single JSON-RPC request. Returns `None` for notifications (no id),
/// which must not produce a response.
///
/// `caller` is who the transport authenticated the request as (#393) — never
/// anything read from the request itself — and it reaches the consent policy
/// with a gated call.
pub async fn handle_request_as(
    server: &McpServer,
    req: &Value,
    transport: Transport,
    caller: Option<crate::policy::Caller>,
) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned();

    match method {
        "initialize" => {
            let requested = req
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let version = requested
                .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(PROTOCOL_VERSION);
            // Installed apps' tools come and go while the server runs (#574); a
            // server that has them says so, and sends `tools/list_changed`.
            let tools = if server.app_tools().is_some() {
                json!({ "listChanged": true })
            } else {
                json!({})
            };
            Some(ok(
            id?,
            json!({
                "protocolVersion": version,
                // Both transports can push now: stdio on its own stdout, HTTP
                // on the GET /mcp SSE stream (#193) — so `subscribe` is
                // truthfully true everywhere. `listChanged` is false because
                // the resource list is two fixed entries plus templates and
                // never changes at runtime.
                "capabilities": {
                    "tools": tools,
                    "prompts": {},
                    "resources": {
                        "subscribe": true,
                        "listChanged": false
                    }
                },
                "serverInfo": { "name": "srelens", "version": env!("CARGO_PKG_VERSION") }
            }),
            ))
        }
        "ping" => Some(ok(id?, json!({}))),
        "notifications/initialized" | "initialized" => None,
        "tools/list" => {
            // The apps as they are now, including a change another process made.
            server.refresh_app_tools().await;
            let tools: Vec<Value> = server
                .list_tools()
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": mcp_input_schema(t.input_schema),
                        // MCP tool annotations. `readOnlyHint` lets a client
                        // (Cursor) auto-approve read-only calls in headless
                        // mode instead of rejecting them; destructive/consent-
                        // gated tools are `false` and stay gated by srelens's
                        // own confirm dialog.
                        "annotations": {
                            "readOnlyHint": t.read_only,
                            "destructiveHint": t.destructive,
                        },
                    })
                })
                .collect();
            Some(ok(id?, json!({ "tools": tools })))
        }
        "tools/call" => {
            let params = req.get("params");
            let name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut args = params
                .and_then(|p| p.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!({}));

            // `_confirm` is a caller-supplied hint, never authorization: strip it
            // before the tool sees it, and let the injected policy decide.
            if let Some(obj) = args.as_object_mut() {
                obj.remove("_confirm");
            }
            // Deliberately re-read from `params` rather than reusing `args`: the
            // policy (e.g. `FlagGated`) needs to see `_confirm` to make its
            // decision, but the tool must never receive it. Two views of the
            // same call, scoped to who is allowed to see what.
            let raw_args = params
                .and_then(|p| p.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!({}));

            // One registry for the whole call, consent included: an app's tool
            // is asked about and run in the same snapshot (#574).
            let registry = server.resolve(name).await;
            let sensitive = McpServer::is_sensitive_in(&registry, name);
            let mut decision = "auto";

            // #968: the AI Assistant switches, before any consent prompt is
            // raised. The setting guard first — it holds while the assistant
            // is on — then the setting as it is now.
            if let Some(refusal) = crate::assistant::guarded_setting(name, &args) {
                return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, refusal));
            }
            let schema_has_context = takes_context(&registry, name);
            if let Err(refusal) = assistant_allows(server, name, &args, schema_has_context).await {
                return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, refusal));
            }

            if let Some(mut request) = McpServer::consent_request_in(&registry, name, &raw_args) {
                // From the transport, never the arguments (#393).
                request.caller = caller.clone();
                if name == "extensions.configure"
                    && matches!(
                        args["action"].as_str(),
                        Some("install" | "installPackage" | "installCatalogPackage")
                    )
                {
                    // The host previews the exact manifest and current installed revision.
                    // Caller-supplied prose or revision is never used for consent.
                    let preview_args = match install_preview(server, &args).await {
                        Ok(preview_args) => preview_args,
                        Err(error) => return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, format!("Could not review app access: {error}"))),
                    };
                    let preview = match server.call_tool("extensions.validate", preview_args).await {
                        Ok(value) => value,
                        Err(error) => return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, format!("Could not review app access: {error}"))),
                    };
                    if preview["errors"].as_array().is_none_or(|errors| !errors.is_empty()) {
                        return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, format!("App validation failed: {}", preview["errors"])));
                    }
                    let Some(diff) = preview.get("permissionDiff") else {
                        return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, "Could not review app access: host returned no permission diff".into()));
                    };
                    if let Some(revision) = diff["previousRevision"].as_u64() {
                        args["reviewedRevision"] = json!(revision);
                    } else if let Some(object) = args.as_object_mut() {
                        object.remove("reviewedRevision");
                    }
                    let describe = |field: &str| diff[field].as_array().map(|items| items.iter().filter_map(Value::as_str)
                        .map(|item| item.chars().flat_map(char::escape_default).collect::<String>())
                        .collect::<Vec<_>>().join(", ")).unwrap_or_default();
                    let unchanged = diff["unchanged"].as_array().map_or(0, Vec::len);
                    request.confirm_text = Some(format!(
                        "Install app with access changes? Added: {}. Removed: {}. {unchanged} unchanged access item{}.{}",
                        describe("added"), describe("removed"),
                        if unchanged == 1 { "" } else { "s" },
                        name_downgrade(&mut args, preview["downgradeFrom"].as_str())
                    ));
                } else if name == "extensions.configure" && args["action"] == "rollback" {
                    let from = match rollback_downgrade(server, &args).await {
                        Ok(from) => from,
                        Err(error) => return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, format!("Could not review the rollback: {error}"))),
                    };
                    let downgrade = name_downgrade(&mut args, from.as_deref());
                    if !downgrade.is_empty() {
                        request.confirm_text = Some(format!("Roll the app back?{downgrade}"));
                    }
                }
                if let crate::policy::Decision::Denied(reason) =
                    server.confirm_policy().confirm(&request).await
                {
                    let redacted_args = crate::audit::redact(&args, sensitive);
                    let (app, cluster, resource) = crate::audit::describe_call_target(name, &args, &redacted_args);
                    server.audit().record(crate::audit::AuditRecord {
                        result_bytes: None,
                        source: transport.into(),
                        tool: name.to_string(),
                        app,
                        cluster,
                        resource,
                        error: Some(crate::audit::redact_call_error(name, &reason, &args, &redacted_args)),
                        args: redacted_args,
                        decision: "denied",
                        // Nothing ran: the refusal is the whole event.
                        outcome: crate::audit::OUTCOME_REJECTED,
                    });
                    // A result, not a transport error, so the agent can adapt.
                    // `_meta` (reserved by MCP for exactly this) marks the
                    // refusal so the in-process native agent can report "the
                    // user declined" rather than a failed execution; CLI
                    // clients strip it, which is why the text also carries
                    // `DENIED_PREFIX` — the only signal that survives a CLI's
                    // transcript for the srelens_agent parsers to match on.
                    return Some(ok(
                        id?,
                        json!({
                            "content": [{ "type": "text", "text": format!("{DENIED_PREFIX}{reason}") }],
                            "isError": true,
                            "_meta": { "srelens/denied": true }
                        }),
                    ));
                }
                // The prompt can stay open for a while: a switch flipped
                // meanwhile still wins over the approval.
                if let Err(refusal) = assistant_allows(server, name, &args, schema_has_context).await {
                    return Some(rejected_tool_call(server, id?, transport, name, &args, sensitive, refusal));
                }
                decision = "approved";
            }

            // The registry records it: redaction, the error scrub (a refused
            // argument is echoed by the refusal, and the log must not learn
            // from the message what it was denied from the arguments) and the
            // outcome all live there, so a UI-sourced call of the same
            // capability lands in the trail in the identical shape (#555).
            let called = server
                .call_tool_audited_in(&registry, name, args, transport, decision)
                .await;
            let result = match called {
                // Trimmed, and a read too large for the agent refused (`agent_text`).
                Ok(v) => {
                    let read_only = registry.get(name).is_some_and(|c| c.annotations.read_only);
                    let (text, is_error) = match crate::agent_text::render(v, read_only) {
                        Ok(text) => (text, false),
                        Err(refusal) => (refusal, true),
                    };
                    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
                }
                Err(e) => json!({
                    "content": [{ "type": "text", "text": e.to_string() }],
                    "isError": true
                }),
            };
            Some(ok(id?, result))
        }
        "prompts/list" => {
            let prompts: Vec<Value> = server
                .prompts()
                .list()
                .into_iter()
                .map(|p| {
                    let arguments: Vec<Value> = p
                        .arguments
                        .into_iter()
                        .map(|a| {
                            json!({
                                "name": a.name,
                                "description": a.description.unwrap_or_default(),
                                "required": a.required
                            })
                        })
                        .collect();
                    json!({
                        "name": p.name,
                        "description": p.description,
                        "arguments": arguments
                    })
                })
                .collect();
            Some(ok(id?, json!({ "prompts": prompts })))
        }
        "prompts/get" => {
            let params = req.get("params");
            let name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            // MCP prompt arguments are strings; anything else is stringified
            // rather than rejected, so a client sending a number still works.
            // A JSON `null`, though, is dropped instead of becoming the string
            // "null": null means the argument is absent, and inserting it as
            // a value would let it pass the required/target presence checks
            // it should fail.
            let supplied: std::collections::BTreeMap<String, String> = params
                .and_then(|p| p.get("arguments"))
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            let s = match v {
                                Value::Null => return None,
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            Some((k.clone(), s))
                        })
                        .collect()
                })
                .unwrap_or_default();

            match server.prompts().get(name, &supplied) {
                Ok(rendered) => Some(ok(
                    id?,
                    json!({
                        "description": rendered.description,
                        "messages": [{
                            "role": "user",
                            "content": { "type": "text", "text": rendered.text }
                        }]
                    }),
                )),
                // Invalid params, not a tool error: the client sent a name or an
                // argument set this server cannot serve.
                Err(message) => Some(err(id?, -32602, &message)),
            }
        }
        "resources/list" => Some(ok(
            id?,
            json!({ "resources": crate::resources::fixed_resources() }),
        )),
        "resources/templates/list" => Some(ok(
            id?,
            json!({ "resourceTemplates": crate::resources::templates() }),
        )),
        "resources/read" => {
            let uri_str = req
                .get("params")
                .and_then(|p| p.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or("");

            let planned = crate::resources::ResourceUri::parse(uri_str).and_then(|uri| {
                crate::resources::plan_read(&uri, server.kind_resolver().as_ref())
            });

            let read = match planned {
                Ok(r) => r,
                Err(message) => return Some(err(id?, -32602, &message)),
            };

            // `capability_id() == None` IS the in-process catalog (the enum
            // makes that a type-level fact, not a sentinel-string
            // comparison): it is assembled here rather than by invoking a
            // capability, because it describes this server, not the cluster.
            let text = if read.capability.capability_id().is_none() {
                json!({
                    "tools": server.list_tools().into_iter().map(|t| t.name).collect::<Vec<_>>(),
                    "prompts": server.prompts().list().into_iter().map(|p| p.name).collect::<Vec<_>>(),
                    "resourceTemplates": crate::resources::templates(),
                })
                .to_string()
            } else {
                let capability_id =
                    read.capability.capability_id().expect("the None arm returned above");
                // #968: a resource read reaches a cluster as surely as a tool call.
                let schema_has_context = takes_context(&*server.resolve(capability_id).await, capability_id);
                if let Err(refusal) = assistant_allows(server, capability_id, &read.args, schema_has_context).await {
                    let redacted_args = crate::audit::redact(&read.args, server.is_sensitive(capability_id));
                    let (app, cluster, resource) = crate::audit::describe_target(&redacted_args);
                    server.audit().record(crate::audit::AuditRecord {
                        result_bytes: None,
                        source: transport.into(),
                        tool: capability_id.to_string(),
                        app,
                        cluster,
                        resource,
                        args: redacted_args,
                        decision: "auto",
                        outcome: crate::audit::OUTCOME_REJECTED,
                        error: Some(refusal.clone()),
                    });
                    return Some(err(id?, -32602, &refusal));
                }
                // The gate is reproduced here so a resource read leaves the
                // same audit trail as the identical read via `tools/call`;
                // the recording of the call itself is the registry's, through
                // `call_tool_audited`.
                if server.consent_kind(capability_id).is_some() {
                    // Unreachable today: `plan_read` only ever names the
                    // unconditionally-read-only capabilities in the
                    // compiler-known `MappedCapability` set, none of which are consent-gated.
                    // Guarded explicitly anyway, fail-closed, rather than
                    // assuming that stays true — clients auto-fetch
                    // resources, so raising a confirm dialog here (as
                    // `tools/call` does) would be exactly the consent-fatigue
                    // vector the design avoids.
                    let message = format!(
                        "{capability_id} is consent-gated and must be called as a tool, not read as a resource"
                    );
                    let redacted_args =
                        crate::audit::redact(&read.args, server.is_sensitive(capability_id));
                    let (app, cluster, resource) = crate::audit::describe_target(&redacted_args);
                    server.audit().record(crate::audit::AuditRecord {
                        result_bytes: None,
                        source: transport.into(),
                        tool: capability_id.to_string(),
                        app,
                        cluster,
                        resource,
                        args: redacted_args,
                        decision: "denied",
                        outcome: crate::audit::OUTCOME_REJECTED,
                        error: Some(message.clone()),
                    });
                    return Some(err(id?, -32602, &message));
                }

                let called = server
                    .call_tool_audited(capability_id, read.args, transport, "auto")
                    .await;

                match called {
                    Ok(v) => match &v {
                        // `getManifest` returns `{ yaml }` and `podLogs`
                        // `{ logs }`; unwrap those so the client gets the
                        // document, not a wrapper object. Keyed on the
                        // planned mime rather than "one string-valued key":
                        // a future capability that returns a single-key JSON
                        // object (e.g. `{ "currentContext": "prod" }`) must
                        // pass through as JSON, not be silently stripped to
                        // a bare string.
                        Value::Object(m) if read.mime != "application/json" && m.len() == 1 => m
                            .values()
                            .next()
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string()),
                        _ => v.to_string(),
                    },
                    Err(e) => return Some(err(id?, -32603, &e.to_string())),
                }
            };

            Some(ok(
                id?,
                json!({ "contents": [{ "uri": uri_str, "mimeType": read.mime, "text": text }] }),
            ))
        }
        _ => id.map(|id| err(id, -32601, "method not found")),
    }
}

/// Subscription methods, handled in the serve loop rather than in
/// `handle_request` — that function is shared with the POST-only HTTP transport,
/// which must keep answering -32601 because it cannot push.
///
/// Synchronous: nothing here awaits. The watch it spawns signals changes by
/// sending the canonical URI on `tx`, which the loop selects on.
pub(crate) fn handle_subscription(
    server: &std::sync::Arc<McpServer>,
    subs: &std::sync::Arc<crate::subscriptions::SubscriptionRegistry>,
    dirty: &std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    wake: &tokio::sync::mpsc::Sender<()>,
    req: &Value,
    method: &str,
    // Both transports route subscriptions through here, so the caller's own
    // transport has to travel with them: an audit record naming the wrong
    // one misattributes the action, which is the whole point of the log.
    transport: crate::Transport,
) -> Option<Value> {
    let id = req.get("id").cloned()?;
    let uri_str = req
        .get("params")
        .and_then(|p| p.get("uri"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let uri = match crate::resources::ResourceUri::parse(uri_str) {
        Ok(u) => u,
        Err(message) => {
            server.audit().record(crate::audit::AuditRecord {
                result_bytes: None,
                source: transport.into(),
                app: None,
                cluster: None,
                resource: None,
                tool: method.to_string(),
                args: crate::audit::redact(&json!({"uri": uri_str}), false),
                decision: "auto",
                outcome: crate::audit::OUTCOME_REJECTED,
                error: Some(message.clone()),
            });
            return Some(err(id, -32602, &message));
        }
    };
    // Canonical form, so two spellings of one object cannot make two watches.
    let canonical = uri.to_string();

    if method == "resources/unsubscribe" {
        subs.remove(&canonical);
        server.audit().record(crate::audit::AuditRecord {
            result_bytes: None,
            source: transport.into(),
            app: None,
            cluster: None,
            resource: None,
            tool: method.to_string(),
            args: crate::audit::redact(&json!({"uri": uri_str}), false),
            decision: "auto",
            outcome: crate::audit::OUTCOME_OK,
            error: None,
        });
        return Some(ok(id, json!({})));
    }

    if let Err(message) = crate::resources::is_subscribable(&uri) {
        server.audit().record(crate::audit::AuditRecord {
            result_bytes: None,
            source: transport.into(),
            app: None,
            cluster: None,
            resource: None,
            tool: method.to_string(),
            args: crate::audit::redact(&json!({"uri": uri_str}), false),
            decision: "auto",
            outcome: crate::audit::OUTCOME_REJECTED,
            error: Some(message.clone()),
        });
        return Some(err(id, -32602, &message));
    }
    // `plan_read` is entirely offline: it validates the URI's shape, scope,
    // and kind (and refuses Secrets) without checking that the capability it
    // would invoke is actually registered on this server. So this guarantees
    // the URI is well-formed and addressable — not that a later read will
    // succeed; a subscription can still outlive a URI whose capability is
    // missing or fails at call time. `server.kind_resolver()` matches the
    // resolver `plan_read` and the real read path both use, so this and the
    // eventual read agree on what's addressable.
    if let Err(message) = crate::resources::plan_read(&uri, server.kind_resolver().as_ref()) {
        server.audit().record(crate::audit::AuditRecord {
            result_bytes: None,
            source: transport.into(),
            app: None,
            cluster: None,
            resource: None,
            tool: method.to_string(),
            args: crate::audit::redact(&json!({"uri": uri_str}), false),
            decision: "auto",
            outcome: crate::audit::OUTCOME_REJECTED,
            error: Some(message.clone()),
        });
        return Some(err(id, -32602, &message));
    }

    // Both callbacks below need the dirty set and wakeup sender; clone before
    // the first closure takes ownership of its pair.
    let (dead_dirty, dead_wake) = (dirty.clone(), wake.clone());

    // The callback is sync and owns only the dirty set and a wakeup sender,
    // so it needs no writer and no spawn. It never awaits, so the dirty
    // set's lock is only ever held for the insert itself — matching the
    // discipline in `subscriptions.rs`.
    let dirty = dirty.clone();
    let wake = wake.clone();
    let notify_uri = canonical.clone();
    let on_change = Box::new(move || {
        dirty
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(notify_uri.clone());
        // `try_send` never blocks, keeping this callback synchronous. If the
        // capacity-1 channel is already full, a wakeup is already pending —
        // dropping this one is correct, not a lost notification, because
        // that pending wakeup already guarantees `serve_loop` will come back
        // and drain the whole dirty set, which by then includes this URI too.
        let _ = wake.try_send(());
    });

    // Terminal-failure path (#195): a watch that dies — unknown context,
    // RBAC Forbidden, stream end — must not sit in the registry forever,
    // holding a slot and letting the client mistake silence for "nothing
    // changed". `on_dead` evicts the entry and, when one was actually
    // registered, marks the URI dirty so the client's re-read discovers the
    // terminal state through the existing notification channel.
    //
    // `on_dead` may fire at ANY point relative to this function — including
    // before `subs.insert` below has run, in which case its `remove` finds
    // nothing and the insert would park a dead handle. The shared `dead`
    // slot closes that race: the post-insert check sees the reason whichever
    // side wins, removes the entry, and turns the subscribe response itself
    // into an error — strictly better than accepting a subscription known to
    // be stillborn.
    let dead: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
    // This watch's registry generation, filled in right after `insert`. The
    // callback evicts through `remove_if` with THIS token only — a client may
    // re-subscribe the same URI while `on_dead` is in flight, and an
    // unconditional remove would abort the replacement watch, leaving the
    // client subscribed to nothing while believing otherwise. `None` means
    // the death beat the insert; the post-insert check below owns that case.
    let my_generation: std::sync::Arc<std::sync::Mutex<Option<u64>>> = Default::default();
    let on_dead = {
        let dead = dead.clone();
        let my_generation = my_generation.clone();
        let subs = subs.clone();
        let dead_uri = canonical.clone();
        Box::new(move |reason: String| {
            eprintln!("srelens: mcp watch {dead_uri} evicted: {reason}");
            *dead.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
            let generation = *my_generation.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(generation) = generation {
                if subs.remove_if(&dead_uri, generation) {
                    dead_dirty.lock().unwrap_or_else(|e| e.into_inner()).insert(dead_uri.clone());
                    let _ = dead_wake.try_send(());
                }
            }
        })
    };

    let handle = match server.watcher().watch(&uri, on_change, on_dead) {
        Ok(h) => h,
        Err(message) => {
            server.audit().record(crate::audit::AuditRecord {
                result_bytes: None,
                source: transport.into(),
                app: None,
                cluster: None,
                resource: None,
                tool: method.to_string(),
                args: crate::audit::redact(&json!({"uri": uri_str}), false),
                decision: "auto",
                outcome: crate::audit::OUTCOME_REJECTED,
                error: Some(message.clone()),
            });
            return Some(err(id, -32602, &message));
        }
    };
    // Death BEFORE commitment: check before `insert`, because on a
    // re-subscribe `insert` replaces AND ABORTS the prior still-live watch —
    // a replacement that was stillborn (the trait allows `on_dead` inside
    // `watch()` itself) must cost the client an error response, not the
    // working subscription they already had. The failed handle is aborted
    // here since it never reaches the registry's ownership.
    if let Some(reason) = dead.lock().unwrap_or_else(|e| e.into_inner()).take() {
        handle.abort();
        let message = format!("the watch ended immediately: {reason}");
        server.audit().record(crate::audit::AuditRecord {
            result_bytes: None,
            source: transport.into(),
            app: None,
            cluster: None,
            resource: None,
            tool: method.to_string(),
            args: crate::audit::redact(&json!({"uri": uri_str}), false),
            decision: "auto",
            // The subscribe was accepted; the watch behind it died.
            outcome: crate::audit::OUTCOME_FAILED,
            error: Some(message.clone()),
        });
        return Some(err(id, -32603, &message));
    }
    let generation = match subs.insert(canonical.clone(), handle) {
        Ok(generation) => generation,
        Err(message) => {
            server.audit().record(crate::audit::AuditRecord {
                result_bytes: None,
                source: transport.into(),
                app: None,
                cluster: None,
                resource: None,
                tool: method.to_string(),
                args: crate::audit::redact(&json!({"uri": uri_str}), false),
                decision: "auto",
                outcome: crate::audit::OUTCOME_REJECTED,
                error: Some(message.clone()),
            });
            return Some(err(id, -32602, &message));
        }
    };
    *my_generation.lock().unwrap_or_else(|e| e.into_inner()) = Some(generation);
    if let Some(reason) = dead.lock().unwrap_or_else(|e| e.into_inner()).take() {
        // A death that lost the race with the check above and landed after
        // the commit. Own generation only: a concurrent re-subscribe may
        // already have replaced this entry, and that newer watch is not ours
        // to evict. On a re-subscribe the prior watch is gone by now
        // (replaced at commit) — that residual few-instruction window is the
        // cost of `watch` being synchronous; the client still learns the
        // truth from the error response.
        subs.remove_if(&canonical, generation);
        let message = format!("the watch ended immediately: {reason}");
        server.audit().record(crate::audit::AuditRecord {
            result_bytes: None,
            source: transport.into(),
            app: None,
            cluster: None,
            resource: None,
            tool: method.to_string(),
            args: crate::audit::redact(&json!({"uri": uri_str}), false),
            decision: "auto",
            // The subscribe was accepted; the watch behind it died.
            outcome: crate::audit::OUTCOME_FAILED,
            error: Some(message.clone()),
        });
        return Some(err(id, -32603, &message));
    }
    server.audit().record(crate::audit::AuditRecord {
        result_bytes: None,
        source: transport.into(),
        app: None,
        cluster: None,
        resource: None,
        tool: method.to_string(),
        args: crate::audit::redact(&json!({"uri": uri_str}), false),
        decision: "auto",
        outcome: crate::audit::OUTCOME_OK,
        error: None,
    });
    Some(ok(id, json!({})))
}

/// Run the MCP stdio loop. Owns its writer and the subscription registry, so
/// no watch outlives this session — stdio's client spawned the process, so loop
/// exit *is* disconnect.
///
/// Watch callbacks are sync and cannot write asynchronously, so they cannot
/// hand the loop content directly. Instead they insert the changed URI into a
/// shared dirty set and signal a capacity-1 wakeup channel; this loop selects
/// on the wakeup alongside incoming requests and, once woken, drains the
/// whole dirty set. Because a notification carries only the URI (the client
/// re-reads for content), N queued changes to the same URI are indistinguishable
/// from one, so coalescing them is a strict improvement, not a tradeoff — it
/// also bounds pending memory at the number of distinct subscribed URIs
/// (at most `MAX_SUBSCRIPTIONS`) rather than growing without limit if the
/// client stops reading. Responses and notifications are still written by one
/// task and serialised by construction — no mutex around the writer, no
/// spawn, and the writer bound stays `AsyncWrite + Unpin`.
pub async fn serve<R, W>(server: McpServer, reader: R, mut writer: W) -> std::io::Result<()>
where
    R: AsyncBufReadExt + Unpin,
    W: AsyncWrite + Unpin,
{
    let server = std::sync::Arc::new(server);
    let subs = std::sync::Arc::new(crate::subscriptions::SubscriptionRegistry::new());
    let dirty: std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    let (wake_tx, mut wake_rx) = tokio::sync::mpsc::channel::<()>(1);

    let result =
        serve_loop(&server, &subs, &dirty, &wake_tx, &mut wake_rx, reader, &mut writer).await;
    // Release every watch however the loop ended — EOF or a write error. Doing
    // this here rather than inside the loop means the `?` error path cannot skip
    // it.
    subs.abort_all();
    result
}

async fn serve_loop<R, W>(
    server: &std::sync::Arc<McpServer>,
    subs: &std::sync::Arc<crate::subscriptions::SubscriptionRegistry>,
    dirty: &std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    wake_tx: &tokio::sync::mpsc::Sender<()>,
    wake_rx: &mut tokio::sync::mpsc::Receiver<()>,
    reader: R,
    writer: &mut W,
) -> std::io::Result<()>
where
    R: AsyncBufReadExt + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BoundedLines::new(reader, crate::MAX_REQUEST_BYTES);
    // Installed apps' tools (#574): told of every change this process makes, and
    // asked every so often, for the ones another process makes.
    let mut tool_changes = server.app_tools().map(|tools| tools.changes());
    let mut tool_poll = server.app_tools().map(|tools| {
        let period = tools.poll_interval();
        let mut poll = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        poll
    });

    loop {
        tokio::select! {
            // Biased so a pending request is always answered before
            // notifications, keeping request/response ordering deterministic.
            // The cost: `tokio::select!` with `biased` polls branches in
            // written order and returns on the first `Ready` one *without
            // polling the rest* — so whenever `lines.next_line()` resolves
            // immediately (a pipelined client, or several lines arriving in
            // one read), `rx.recv()` below is never polled that iteration,
            // and would starve every queued notification until EOF's drain.
            // The explicit `drain_notifications` call after each processed
            // line is what closes that gap; removing it silently turns
            // "pushed" notifications into "delivered whenever the client
            // happens to pause or disconnect".
            biased;

            line = lines.next_line() => {
                let Some(line) = line? else {
                    // EOF. Same starvation as above, one last time: drain
                    // whatever is already pending before leaving. No wakeup
                    // token is needed here — the dirty set is read directly.
                    drain_notifications(writer, dirty).await?;
                    drain_tool_changes(writer, &mut tool_changes).await?;
                    return Ok(());
                };
                let line = match line {
                    Line::Text(line) => line,
                    Line::TooLong => {
                        // The request was discarded unread, so its id is unknown.
                        write_line(writer, &request_too_large(lines.max)).await?;
                        drain_notifications(writer, dirty).await?;
                        drain_tool_changes(writer, &mut tool_changes).await?;
                        continue;
                    }
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(req) = serde_json::from_str::<Value>(trimmed) else { continue };

                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                // Subscription methods are handled here, not in
                // `handle_request`: that function is shared with the POST-only
                // HTTP transport, which has no channel to push notifications and
                // must keep answering -32601.
                let resp = if method == "resources/subscribe" || method == "resources/unsubscribe" {
                    match assistant_refuses_subscription(server, &req, crate::Transport::Stdio).await {
                        Some(refused) => Some(refused),
                        None => handle_subscription(server, subs, dirty, wake_tx, &req, method, crate::Transport::Stdio),
                    }
                } else {
                    handle_request(server, &req, crate::Transport::Stdio).await
                };
                if let Some(resp) = resp {
                    write_line(writer, &resp).await?;
                }
                // `biased` means `wake_rx.recv()` below is never polled while
                // a line is ready — a pipelined client (several requests in
                // one read, or a watch racing ahead) would starve every
                // pending notification until EOF's drain otherwise. Draining
                // here after every line bounds delivery to at most one
                // request and keeps ordering deterministic: a request's own
                // response is written before any notification a concurrent
                // watch queued during its handling.
                drain_notifications(writer, dirty).await?;
                // The same for the tools: a request that installed an app is
                // answered before the client hears the list changed.
                drain_tool_changes(writer, &mut tool_changes).await?;
            }

            Some(()) = wake_rx.recv() => {
                // The wakeup itself carries no payload — it only means "the
                // dirty set changed" — so draining reads the set directly
                // rather than the channel.
                drain_notifications(writer, dirty).await?;
            }

            changed = async {
                match tool_changes.as_mut() {
                    Some(changes) => changes.changed().await.is_ok(),
                    None => std::future::pending().await,
                }
            } => {
                if changed {
                    write_line(writer, &crate::tools_list_changed_notification()).await?;
                } else {
                    // The source is gone; nothing will change again.
                    tool_changes = None;
                }
            }

            _ = async {
                match tool_poll.as_mut() {
                    Some(poll) => poll.tick().await,
                    None => std::future::pending().await,
                }
            } => {
                // A change found here arrives on `tool_changes` like any other.
                server.refresh_app_tools().await;
            }
        }
    }
}

/// Write `notifications/tools/list_changed` once if the app tools changed since the
/// client was last told, however many times they did.
async fn drain_tool_changes<W>(
    writer: &mut W,
    changes: &mut Option<tokio::sync::watch::Receiver<u64>>,
) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let Some(changes) = changes.as_mut() else {
        return Ok(());
    };
    if changes.has_changed().unwrap_or(false) {
        changes.borrow_and_update();
        write_line(writer, &crate::tools_list_changed_notification()).await?;
    }
    Ok(())
}

/// Write one notification per URI currently in the dirty set, then clear it,
/// without waiting for more to arrive. Shared by the per-line and EOF paths
/// so `biased` select's starvation gap (see `serve_loop`) is closed the same
/// way in both places.
///
/// Takes the whole set under the lock via `mem::take` and releases the lock
/// before writing anything — the lock is never held across an await, matching
/// the discipline in `subscriptions.rs`. `BTreeSet` yields URIs in sorted
/// order rather than arrival order; that's fine, and deliberate: each
/// notification is independent and carries no ordering meaning, it only
/// tells the client to re-read that one URI.
async fn drain_notifications<W>(
    writer: &mut W,
    dirty: &std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let uris = {
        let mut guard = dirty.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    for uri in uris {
        write_line(writer, &subscription_notification(&uri)).await?;
    }
    Ok(())
}

/// One line read by [`BoundedLines`].
#[derive(Debug, PartialEq)]
enum Line {
    /// A line of at most `max` bytes, without its line ending.
    Text(String),
    /// A line over `max` bytes. Everything past the limit was discarded as it
    /// was read, never held.
    TooLong,
}

/// Newline-delimited lines of at most `max` bytes each, not counting the line
/// ending (`\n` or `\r\n`). Unlike
/// `AsyncBufReadExt::lines`, a client cannot make it buffer a line of any
/// length: once a line passes the limit, the rest of it is consumed and
/// dropped chunk by chunk, and the line is reported as [`Line::TooLong`].
///
/// `next_line` is cancel-safe, which `serve_loop`'s `select!` needs: the
/// partial line and the discarding flag live in the struct, and bytes are
/// consumed from the reader only after they have been recorded.
struct BoundedLines<R> {
    reader: R,
    max: usize,
    buf: Vec<u8>,
    discarding: bool,
}

impl<R: AsyncBufReadExt + Unpin> BoundedLines<R> {
    fn new(reader: R, max: usize) -> Self {
        Self {
            reader,
            max,
            buf: Vec::new(),
            discarding: false,
        }
    }

    /// The next line, or `None` at end of input. A line that is not UTF-8 is an
    /// `InvalidData` error, as with `AsyncBufReadExt::lines`.
    async fn next_line(&mut self) -> std::io::Result<Option<Line>> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if std::mem::take(&mut self.discarding) {
                    return Ok(Some(Line::TooLong));
                }
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return self.finish().map(Some);
            }
            let (chunk, used, ends) = match available.iter().position(|&b| b == b'\n') {
                Some(i) => (&available[..i], i + 1, true),
                None => (available, available.len(), false),
            };
            if !self.discarding {
                // One byte of headroom for a `\r` ending the line, which is
                // framing, not request: `finish` refuses the line if that
                // byte turns out to be anything else.
                if self.buf.len() + chunk.len() > self.max + 1 {
                    self.discarding = true;
                    self.buf = Vec::new();
                } else {
                    self.buf.extend_from_slice(chunk);
                }
            }
            self.reader.consume(used);
            if ends {
                if std::mem::take(&mut self.discarding) {
                    return Ok(Some(Line::TooLong));
                }
                return self.finish().map(Some);
            }
        }
    }

    fn finish(&mut self) -> std::io::Result<Line> {
        let mut raw = std::mem::take(&mut self.buf);
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
        if raw.len() > self.max {
            return Ok(Line::TooLong);
        }
        String::from_utf8(raw)
            .map(Line::Text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

/// The error answering a request line over the limit. JSON-RPC's "Invalid
/// Request", with a null id because the request was never parsed.
fn request_too_large(max: usize) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": {
            "code": -32600,
            "message": format!("request exceeds the {max}-byte limit on one stdio line"),
            "data": {"field": "request", "limit": max},
        }
    })
}

async fn write_line<W>(writer: &mut W, value: &Value) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let s = serde_json::to_string(value)?;
    writer.write_all(s.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use srelens_capability::{Capability, Registry};
    use std::sync::Arc;
    use tokio::io::BufReader;

    fn server_with_ping() -> McpServer {
        let mut reg = Registry::new();
        reg.register(Capability::read_only("ping", "health check", |v| async move {
            Ok(json!({ "echo": v }))
        }));
        McpServer::new(Arc::new(reg))
    }

    #[tokio::test]
    async fn initialize_returns_protocol_and_server_info() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(resp["result"]["serverInfo"]["name"], "srelens");
    }

    #[tokio::test]
    async fn tools_list_includes_registry_capabilities() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "ping");
        assert_eq!(tools[0]["inputSchema"]["type"], "object");
        // A read-only capability advertises `readOnlyHint: true` so MCP clients
        // (Cursor) can auto-approve the call in non-interactive mode.
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["annotations"]["destructiveHint"], false);
    }

    #[tokio::test]
    async fn tools_call_invokes_capability() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ping","arguments":"hi"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("echo"));
    }

    /// Where every tool result becomes text: a Node's noise is trimmed, a read
    /// too large for the agent is refused, and a mutation's answer of the same
    /// size is sent, because the change happened either way.
    #[tokio::test]
    async fn tools_call_trims_a_node_and_refuses_only_an_over_limit_read() {
        use srelens_capability::Annotations;
        struct Yes;
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Yes {
            async fn confirm(&self, _: &crate::policy::ConsentRequest) -> crate::policy::Decision {
                crate::policy::Decision::Approved
            }
        }
        let big = || json!({ "data": "x".repeat(crate::agent_text::MAX_RESULT_BYTES) });
        let mut reg = Registry::new();
        reg.register(Capability::read_only("node", "a node", |_| async {
            Ok(json!({
                "apiVersion": "v1",
                "kind": "Node",
                "metadata": { "name": "n1", "managedFields": [{ "manager": "kubelet" }] },
                "status": { "allocatable": { "cpu": "4" }, "images": [{ "names": ["a"] }] }
            }))
        }));
        reg.register(Capability::read_only("bigRead", "a big read", move |_| async move { Ok(big()) }));
        let mut write = Capability::read_only("bigWrite", "a big write", move |_| async move { Ok(big()) });
        write.annotations = Annotations::MUTATING;
        reg.register(write);
        let server = &McpServer::new(Arc::new(reg)).with_policy(Arc::new(Yes));
        let call = |name: &'static str| async move {
            handle_request(
                server,
                &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":{}}}),
                Transport::Stdio,
            )
            .await
            .unwrap()["result"]
                .clone()
        };

        let node = call("node").await;
        assert_eq!(node["isError"], false, "{node}");
        let node: Value = serde_json::from_str(node["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(node["metadata"].get("managedFields").is_none(), "{node}");
        assert!(node["status"]["images"].as_str().unwrap().contains("k8s.getManifest"));
        assert_eq!(node["status"]["allocatable"]["cpu"], "4");

        let read = call("bigRead").await;
        assert_eq!(read["isError"], true, "a read over the limit is refused");
        assert!(read["content"][0]["text"].as_str().unwrap().contains("narrow"), "{read}");

        let write = call("bigWrite").await;
        assert_eq!(write["isError"], false, "a mutation's answer is sent whatever its size");
        assert!(write["content"][0]["text"].as_str().unwrap().len() > crate::agent_text::MAX_RESULT_BYTES);
    }

    fn server_with_destructive() -> McpServer {
        use srelens_capability::{Annotations, Capability};
        let mut reg = Registry::new();
        let mut cap = Capability::read_only("danger", "destructive", |_| async {
            Ok(json!({ "done": true }))
        });
        cap.annotations = Annotations::DESTRUCTIVE;
        reg.register(cap);
        McpServer::new(Arc::new(reg))
    }

    // `Capability`'s field set in this codebase includes `output_schema`,
    // which the brief's literal omits — so this mirrors `server_with_destructive`
    // (build via `Capability::read_only`, then override only what differs)
    // rather than constructing the struct literal directly.
    fn server_with_readonly() -> McpServer {
        use srelens_capability::{Annotations, Capability};
        let mut reg = Registry::new();
        let mut cap = Capability::read_only("readit", "reads", |_| async {
            Ok(json!({ "ok": true }))
        });
        cap.annotations = Annotations::READ_ONLY;
        reg.register(cap);
        McpServer::new(Arc::new(reg))
    }

    #[tokio::test]
    async fn destructive_tool_is_gated_without_confirm() {
        let server = server_with_destructive();
        let resp = handle_request(
            &server,
            &json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"danger","arguments":{}}}),
            Transport::Http,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
    }

    /// The bug this closes: the gate used to read `_confirm` from the caller's
    /// own arguments, so any client could authorize itself.
    #[tokio::test]
    async fn caller_supplied_confirm_does_not_authorize() {
        let server = server_with_destructive();
        let resp = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "danger", "arguments": { "_confirm": true } }
            }),
            Transport::Http,
        )
        .await
        .expect("response");
        assert_eq!(resp["result"]["isError"], json!(true), "expected denial, got {resp}");
    }

    #[tokio::test]
    async fn destructive_denied_when_no_policy_wired() {
        let server = server_with_destructive(); // default policy = AlwaysDeny
        let resp = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "danger", "arguments": {} }
            }),
            Transport::Http,
        )
        .await
        .expect("response");
        assert_eq!(resp["result"]["isError"], json!(true));
        // The refusal marker that lets the native agent report "user declined"
        // instead of a failed execution.
        assert_eq!(resp["result"]["_meta"]["srelens/denied"], json!(true));
        // And the text marker that survives CLI transports (which strip _meta).
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with(DENIED_PREFIX), "got: {text}");
    }

    /// The pair of assertions here is the point: the tool must never see
    /// `_confirm`, while the policy must. A regression that reordered the
    /// strip, or that started passing the stripped `args` to the policy
    /// instead of `raw_args`, would silently break `FlagGated` in production
    /// with nothing else in this suite catching it.
    #[tokio::test]
    async fn approving_policy_lets_the_tool_run_and_strips_confirm() {
        use srelens_capability::Annotations;
        use std::sync::Mutex;

        // Captures what each side actually received, rather than trusting
        // that "the tool ran" and "the policy approved" implies either saw
        // the right shape of arguments.
        //
        // The policy records the *whole* `ConsentRequest`, not just its
        // arguments (PR #661 review): `impact` and `confirm_text` are the
        // host metadata #548 added, and recording only `args` would still
        // pass if `consent_request` hard-coded a level or dropped the
        // sentence on the floor. The capability below therefore carries a
        // level and wording no preset would produce by accident.
        let policy_saw: Arc<Mutex<Option<crate::policy::ConsentRequest>>> =
            Arc::new(Mutex::new(None));
        let tool_saw: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

        struct Yes(Arc<Mutex<Option<crate::policy::ConsentRequest>>>);
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Yes {
            async fn confirm(
                &self,
                request: &crate::policy::ConsentRequest,
            ) -> crate::policy::Decision {
                *self.0.lock().unwrap() = Some(request.clone());
                crate::policy::Decision::Approved
            }
        }

        let mut reg = Registry::new();
        let mut cap = {
            let tool_saw = tool_saw.clone();
            Capability::read_only("danger", "destructive", move |args| {
                let tool_saw = tool_saw.clone();
                async move {
                    *tool_saw.lock().unwrap() = Some(args.clone());
                    Ok(json!({ "done": true }))
                }
            })
        };
        cap.annotations = Annotations::MUTATING
            .with_impact(srelens_capability::Impact::High)
            .with_confirm("Recycle {resource} in cluster {cluster}?");
        reg.register(cap);
        let server =
            McpServer::new(Arc::new(reg)).with_policy(Arc::new(Yes(policy_saw.clone())));

        let resp = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "danger", "arguments": {
                    "_confirm": true,
                    "context": "cluster/prod",
                    "kind": "Deployment",
                    "namespace": "team",
                    "name": "api"
                } }
            }),
            Transport::Http,
        )
        .await
        .expect("response");
        assert_eq!(resp["result"]["isError"], json!(false), "got {resp}");

        let seen_by_tool = tool_saw.lock().unwrap().clone().expect("tool ran");
        assert!(
            seen_by_tool.get("_confirm").is_none(),
            "tool must not see _confirm, got {seen_by_tool}"
        );

        let seen_by_policy = policy_saw.lock().unwrap().clone().expect("policy consulted");
        assert_eq!(
            seen_by_policy.args.get("_confirm"),
            Some(&json!(true)),
            "policy must see _confirm, got {:?}",
            seen_by_policy.args
        );
        assert_eq!(seen_by_policy.tool, "danger");
        assert_eq!(seen_by_policy.kind, crate::policy::ConsentKind::Destructive);
        assert_eq!(
            seen_by_policy.impact,
            srelens_capability::Impact::High,
            "the policy gets the capability's own level, not one inferred \
             from its kind"
        );
        assert_eq!(
            seen_by_policy.confirm_text.as_deref(),
            Some("Recycle Deployment team/api in cluster cluster/prod?"),
            "the policy gets the host's sentence, rendered against these \
             arguments"
        );
    }

    #[tokio::test]
    async fn read_only_tool_never_consults_the_policy() {
        // AlwaysDeny is the default; a read-only tool must still work.
        let server = server_with_readonly();
        let resp = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "readit", "arguments": {} }
            }),
            Transport::Stdio,
        )
        .await
        .expect("response");
        assert_eq!(resp["result"]["isError"], json!(false), "got {resp}");
    }

    #[tokio::test]
    async fn extension_update_consent_uses_host_diff_and_executes_reviewed_revision() {
        use srelens_capability::Annotations;
        use std::sync::Mutex;
        struct Yes(Arc<Mutex<Option<crate::policy::ConsentRequest>>>);
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Yes {
            async fn confirm(&self, request: &crate::policy::ConsentRequest) -> crate::policy::Decision {
                *self.0.lock().unwrap() = Some(request.clone());
                crate::policy::Decision::Approved
            }
        }
        let seen = Arc::new(Mutex::new(None));
        let executed = Arc::new(Mutex::new(None));
        let mut reg = Registry::new();
        reg.register(Capability::read_only("extensions.validate", "preview", |_| async {
            Ok(json!({"errors":[],"permissionDiff":{"previousRevision":7,"added":["Action k8s.annotate on Deployment"],"removed":["Read k8s.listEvents on Pod"],"unchanged":["Grant k8s.listCustomResource"]}}))
        }));
        let capture = executed.clone();
        let mut configure = Capability::read_only("extensions.configure", "configure", move |args| {
            let capture = capture.clone();
            async move { *capture.lock().unwrap() = Some(args); Ok(json!({"done":true})) }
        });
        configure.annotations = Annotations::MUTATING;
        reg.register(configure);
        let server = McpServer::new(Arc::new(reg)).with_policy(Arc::new(Yes(seen.clone())));
        let response = handle_request(&server, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"extensions.configure","arguments":{"action":"install","manifest":"{}","grants":[],"reviewedRevision":999}}}), Transport::Stdio).await.unwrap();
        assert_eq!(response["result"]["isError"], false);
        let prompt = seen.lock().unwrap().clone().unwrap().prompt();
        assert!(prompt.contains("Action k8s.annotate on Deployment"), "{prompt}");
        assert!(prompt.contains("Read k8s.listEvents on Pod"), "{prompt}");
        assert!(prompt.contains("1 unchanged access item"), "{prompt}");
        assert!(!prompt.contains("Grant k8s.listCustomResource"), "{prompt}");
        assert_eq!(executed.lock().unwrap().as_ref().unwrap()["reviewedRevision"], 7);
    }

    /// Runs one `extensions.configure` call against a host whose validation report and app
    /// list are the ones given (`null` fails), approving it: the answer, the prompt shown
    /// and the arguments run.
    async fn configure_after(report: Value, listed: Value, arguments: Value) -> (Value, String, Option<Value>) {
        use srelens_capability::Annotations;
        use std::sync::Mutex;
        struct Yes(Arc<Mutex<Option<crate::policy::ConsentRequest>>>);
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Yes {
            async fn confirm(&self, request: &crate::policy::ConsentRequest) -> crate::policy::Decision {
                *self.0.lock().unwrap() = Some(request.clone());
                crate::policy::Decision::Approved
            }
        }
        let mut reg = Registry::new();
        for (tool, answer) in [("extensions.validate", report), ("extensions.list", listed)] {
            reg.register(Capability::read_only(tool, "answer", move |_| {
                let answer = answer.clone();
                async move {
                    if answer.is_null() {
                        return Err(srelens_capability::CapabilityError::Handler("unreadable".into()));
                    }
                    Ok(answer)
                }
            }));
        }
        let executed = Arc::new(Mutex::new(None));
        let capture = executed.clone();
        let mut configure = Capability::read_only("extensions.configure", "configure", move |args| {
            let capture = capture.clone();
            async move { *capture.lock().unwrap() = Some(args); Ok(json!({"done":true})) }
        });
        configure.annotations = Annotations::MUTATING;
        reg.register(configure);
        let seen = Arc::new(Mutex::new(None));
        let server = McpServer::new(Arc::new(reg)).with_policy(Arc::new(Yes(seen.clone())));
        let response = handle_request(&server, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"extensions.configure","arguments":arguments}}), Transport::Stdio).await.unwrap();
        let prompt = seen.lock().unwrap().take().map(|request| request.prompt()).unwrap_or_default();
        let ran = executed.lock().unwrap().take();
        (response, prompt, ran)
    }

    /// An agent's word is not consent to a downgrade (#563): the prompt names what the host
    /// found, and only that is passed on.
    #[tokio::test]
    async fn an_agents_downgrade_is_named_in_the_prompt_whatever_the_agent_says() {
        let access = json!({"previousRevision":7,"added":[],"removed":[],"unchanged":[]});
        let install = json!({"action":"install","manifest":"{}","grants":[],"downgradeFrom":"9.9.9"});
        let (_, prompt, ran) = configure_after(
            json!({"errors":[],"permissionDiff":access,"downgradeFrom":"0.3.0"}), json!({}), install.clone()).await;
        assert!(prompt.contains("older than 0.3.0"), "{prompt}");
        assert!(prompt.contains("security"), "{prompt}");
        assert_eq!(ran.unwrap()["downgradeFrom"], "0.3.0");
        let (_, prompt, ran) = configure_after(
            json!({"errors":[],"permissionDiff":access}), json!({}), install).await;
        assert!(!prompt.contains("older than"), "{prompt}");
        assert!(ran.unwrap().get("downgradeFrom").is_none());
    }

    #[tokio::test]
    async fn an_agents_rollback_to_an_older_version_is_named_in_the_prompt() {
        let listed = json!({"plugins":[
            {"manifest":{"id":"org.example.other"},"history":[{"revision":2,"downgradeFrom":"8.0.0"}]},
            {"manifest":{"id":"org.example.app"},"history":[
                {"revision":3,"manifest":{"version":"0.4.0"}},
                {"revision":2,"manifest":{"version":"0.2.0"},"downgradeFrom":"0.3.0"}]}]});
        let rollback = |revision: u64| json!({"action":"rollback","id":"org.example.app","revision":revision,"grants":[],"downgradeFrom":"9.9.9"});
        let (_, prompt, ran) = configure_after(json!({}), listed.clone(), rollback(2)).await;
        assert!(prompt.contains("older than 0.3.0"), "{prompt}");
        assert_eq!(ran.unwrap()["downgradeFrom"], "0.3.0");
        let (_, prompt, ran) = configure_after(json!({}), listed, rollback(3)).await;
        assert!(!prompt.contains("older than"), "{prompt}");
        assert!(ran.unwrap().get("downgradeFrom").is_none());
    }

    /// A rollback whose downgrade cannot be looked up is not offered for consent (#563):
    /// the prompt could not say what it risks.
    #[tokio::test]
    async fn an_agents_rollback_is_refused_when_the_apps_cannot_be_listed() {
        let rollback = json!({"action":"rollback","id":"org.example.app","revision":2,"grants":[]});
        let (response, prompt, ran) = configure_after(json!({}), Value::Null, rollback).await;
        assert!(response.to_string().contains("Could not review the rollback"), "{response}");
        assert_eq!(prompt, "");
        assert!(ran.is_none());
    }

    /// The consent preview validates the signature and the key it names (#559), so it
    /// cannot pass an install that then fails on its key, or the other way round.
    #[tokio::test]
    async fn extension_install_preview_checks_the_signature_and_key_the_install_names() {
        use srelens_capability::Annotations;
        use std::sync::Mutex;
        struct Yes;
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Yes {
            async fn confirm(&self, _: &crate::policy::ConsentRequest) -> crate::policy::Decision {
                crate::policy::Decision::Approved
            }
        }
        let previewed = Arc::new(Mutex::new(None));
        let mut reg = Registry::new();
        let capture = previewed.clone();
        reg.register(Capability::read_only("extensions.validate", "preview", move |args| {
            let capture = capture.clone();
            async move {
                *capture.lock().unwrap() = Some(args);
                Ok(json!({"errors":[],"permissionDiff":{"previousRevision":null,"added":[],"removed":[],"unchanged":[]}}))
            }
        }));
        let mut configure = Capability::read_only("extensions.configure", "configure", |_| async {
            Ok(json!({"done":true}))
        });
        configure.annotations = Annotations::MUTATING;
        reg.register(configure);
        let server = McpServer::new(Arc::new(reg)).with_policy(Arc::new(Yes));
        let key_id = "ab".repeat(32);
        let response = handle_request(&server, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"extensions.configure","arguments":{"action":"install","manifest":"{}","grants":[],"signature":[1,2,3],"keyId":key_id}}}), Transport::Stdio).await.unwrap();
        assert_eq!(response["result"]["isError"], false, "{response}");
        let previewed = previewed.lock().unwrap().clone().unwrap();
        assert_eq!(previewed["signature"], json!([1, 2, 3]));
        assert_eq!(previewed["keyId"], json!(key_id));
    }

    /// A package install over MCP (#562) is previewed as `install` is: from the manifest,
    /// signature and digest list the host reads from the package itself, with the access
    /// changes in the prompt and the reviewed revision the host's.
    #[tokio::test]
    async fn package_installs_preview_what_the_host_reads_from_the_package() {
        use srelens_capability::Annotations;
        use std::sync::Mutex;
        struct Yes(Arc<Mutex<Option<crate::policy::ConsentRequest>>>);
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Yes {
            async fn confirm(
                &self,
                request: &crate::policy::ConsentRequest,
            ) -> crate::policy::Decision {
                *self.0.lock().unwrap() = Some(request.clone());
                crate::policy::Decision::Approved
            }
        }
        let review = json!({"manifest": "{\"id\":\"org.example.packaged\"}", "signature": [7, 7],
            "package": {"sha256": "ab", "digests": "{\"format\":\"srelens-extension-package\"}", "files": []}});
        let previewed = Arc::new(Mutex::new(Vec::new()));
        let executed = Arc::new(Mutex::new(None));
        let mut reg = Registry::new();
        for tool in ["extensions.packageManifest", "extensions.catalogManifest"] {
            let review = review.clone();
            reg.register(Capability::read_only(tool, "review", move |_| {
                let review = review.clone();
                async move { Ok(review) }
            }));
        }
        let capture = previewed.clone();
        reg.register(Capability::read_only("extensions.validate", "preview", move |args| {
            let capture = capture.clone();
            async move {
                capture.lock().unwrap().push(args);
                Ok(json!({"errors":[],"permissionDiff":{"previousRevision":4,"added":["Grant k8s.listCustomResource"],"removed":[],"unchanged":[]}}))
            }
        }));
        let capture = executed.clone();
        let mut configure =
            Capability::read_only("extensions.configure", "configure", move |args| {
                let capture = capture.clone();
                async move {
                    *capture.lock().unwrap() = Some(args);
                    Ok(json!({"done":true}))
                }
            });
        configure.annotations = Annotations::MUTATING;
        reg.register(configure);
        let seen = Arc::new(Mutex::new(None));
        let server = McpServer::new(Arc::new(reg)).with_policy(Arc::new(Yes(seen.clone())));
        let call = |arguments: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"extensions.configure","arguments":arguments}});
        for arguments in [
            json!({"action":"installPackage","package":"H4sI","grants":["k8s.listCustomResource"],"reviewedRevision":99}),
            json!({"action":"installCatalogPackage","id":"org.example.packaged","sha256":"cd","packageSha256":"ab","grants":["k8s.listCustomResource"]}),
        ] {
            let response = handle_request(&server, &call(arguments.clone()), Transport::Stdio)
                .await
                .unwrap();
            assert_eq!(response["result"]["isError"], false, "{response}");
            let preview = previewed.lock().unwrap().pop().unwrap();
            assert_eq!(
                preview,
                json!({"manifest": review["manifest"], "grants": ["k8s.listCustomResource"],
                "signature": [7, 7], "digests": review["package"]["digests"]})
            );
            let prompt = seen.lock().unwrap().take().unwrap().prompt();
            assert!(
                prompt.contains("Added: Grant k8s.listCustomResource"),
                "{prompt}"
            );
            assert_eq!(
                executed.lock().unwrap().take().unwrap()["reviewedRevision"],
                4
            );
        }
        // A catalog package other than the one the catalog lists now is refused unrun.
        let response = handle_request(
            &server,
            &call(
                json!({"action":"installCatalogPackage","id":"org.example.packaged",
            "sha256":"cd","packageSha256":"stale","grants":[]}),
            ),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response.to_string().contains("catalog release changed"),
            "{response}"
        );
        assert!(executed.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn rejected_extension_preview_is_audited_without_running_install() {
        use srelens_capability::Annotations;
        use std::sync::Mutex;
        struct Spy {
            records: Mutex<Vec<crate::audit::AuditRecord>>,
            log: crate::audit::JsonlAuditLog,
        }
        impl crate::audit::AuditSink for Spy {
            fn record(&self, record: crate::audit::AuditRecord) {
                <crate::audit::JsonlAuditLog as crate::audit::AuditSink>::record(&self.log, record.clone());
                self.records.lock().unwrap().push(record);
            }
        }
        let mut reg = Registry::new();
        reg.register(Capability::read_only("extensions.validate", "preview", |_| async {
            Ok(json!({"errors":[{"code":"EXTENSION_INVALID_VALUE","path":"manifest","message":"invalid credential hunter2"}]}))
        }));
        let mut configure = Capability::read_only("extensions.configure", "configure", |_| async {
            panic!("install must not run after a failed preview");
            #[allow(unreachable_code)]
            Ok(json!({}))
        });
        configure.annotations = Annotations::MUTATING;
        reg.register(configure);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let spy = Arc::new(Spy {
            records: Mutex::new(Vec::new()),
            log: crate::audit::JsonlAuditLog::new(path.clone(), 1024 * 1024),
        });
        let server = McpServer::new(Arc::new(reg)).with_audit(spy.clone());
        let response = handle_request(&server, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"extensions.configure","arguments":{"action":"install","manifest":"{\"id\":\"org.example.app\",\"credential\":\"hunter2\"}","grants":[]}}}), Transport::Http).await.unwrap();
        assert_eq!(response["result"]["isError"], true);
        let records = spy.records.lock().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, crate::audit::OUTCOME_REJECTED);
        assert_eq!(records[0].tool, "extensions.configure");
        assert_eq!(records[0].args["manifest"], "<redacted>");
        assert_eq!(records[0].resource.as_deref(), Some("org.example.app"));
        assert!(!records[0].error.as_deref().unwrap_or("").contains("hunter2"));
        assert!(!std::fs::read_to_string(path).unwrap().contains("hunter2"));
    }

    #[tokio::test]
    async fn notification_produces_no_response() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            Transport::Stdio,
        )
        .await;
        assert!(resp.is_none());
    }

    #[tokio::test]
    async fn every_tool_call_is_audited_with_its_decision() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<Vec<(String, &'static str, &'static str)>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push((rec.tool, rec.decision, rec.outcome));
            }
        }
        let spy = Arc::new(Spy::default());
        let server = server_with_destructive().with_audit(spy.clone());

        let _ = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "danger", "arguments": {} }
            }),
            Transport::Http,
        )
        .await;

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].0, "danger");
        assert_eq!(seen[0].1, "denied");
    }

    /// Issue #605, end to end. `extensions.configure` is mutating, not
    /// sensitive, so its arguments reach the log through the key-name
    /// redaction — which knows nothing about `credential`. The denied path is
    /// the one exercised here because it is the one the issue calls out: a
    /// refused call is still recorded, arguments and all, before anything has
    /// looked at them.
    #[tokio::test]
    async fn a_denied_extension_settings_call_is_audited_without_its_setting_values() {
        use srelens_capability::Annotations;
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<Vec<crate::audit::AuditRecord>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push(rec);
            }
        }
        let mut reg = Registry::new();
        let mut cap =
            Capability::read_only("extensions.configure", "configure an app", |_| async {
                Ok(json!({}))
            });
        cap.annotations = Annotations::MUTATING;
        reg.register(cap);
        let spy = Arc::new(Spy::default());
        // The default policy is AlwaysDeny.
        let server = McpServer::new(Arc::new(reg)).with_audit(spy.clone());

        let resp = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "extensions.configure", "arguments": {
                    "action": "settings",
                    "id": "org.example.argocd",
                    "settings": { "credential": "hunter2" }
                } }
            }),
            Transport::Http,
        )
        .await
        .expect("response");
        assert_eq!(resp["result"]["isError"], json!(true), "got {resp}");

        let seen = spy.0.lock().unwrap();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        let rec = &seen[0];
        assert_eq!(rec.tool, "extensions.configure");
        assert_eq!(rec.decision, "denied");
        assert_eq!(rec.args["action"], json!("settings"));
        assert_eq!(rec.args["id"], json!("org.example.argocd"));
        assert!(
            rec.args["settings"].get("credential").is_some(),
            "setting keys survive: {rec:?}"
        );
        assert!(
            !rec.args.to_string().contains("hunter2"),
            "the setting value leaked: {rec:?}"
        );
    }

    /// PR #625 review. The arguments are redacted, but an approved call whose
    /// `settings` is a scalar is refused by the capability with serde's
    /// `invalid type: string "hunter2", expected a map` — the registry maps
    /// the error to a string as-is — and that message was recorded beside the
    /// redacted arguments, putting the value back in the log by another door.
    #[tokio::test]
    async fn an_approved_settings_call_refused_by_the_capability_is_audited_without_the_refused_value(
    ) {
        use srelens_capability::{Annotations, CapabilityError};
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<Vec<crate::audit::AuditRecord>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push(rec);
            }
        }
        struct Approve;
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Approve {
            async fn confirm(
                &self,
                _request: &crate::policy::ConsentRequest,
            ) -> crate::policy::Decision {
                crate::policy::Decision::Approved
            }
        }
        let mut reg = Registry::new();
        let mut cap = Capability::read_only(
            "extensions.configure",
            "configure an app",
            |args| async move {
                // What the registry does: deserialize, and report serde's
                // message verbatim.
                serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(
                    args["settings"].clone(),
                )
                .map(|_| json!({}))
                .map_err(|e| CapabilityError::InvalidInput(e.to_string()))
            },
        );
        cap.annotations = Annotations::MUTATING;
        reg.register(cap);
        let spy = Arc::new(Spy::default());
        let server = McpServer::new(Arc::new(reg))
            .with_policy(Arc::new(Approve))
            .with_audit(spy.clone());

        let resp = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "extensions.configure", "arguments": {
                    "action": "settings",
                    "id": "org.example.argocd",
                    "settings": "hunter2"
                } }
            }),
            Transport::Http,
        )
        .await
        .expect("response");
        assert_eq!(resp["result"]["isError"], json!(true), "got {resp}");

        let seen = spy.0.lock().unwrap();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        let rec = &seen[0];
        assert_eq!(rec.decision, "approved");
        assert_eq!(rec.outcome, crate::audit::OUTCOME_REJECTED);
        let error = rec.error.as_deref().expect("the refusal is recorded");
        assert!(
            error.contains("expected a map"),
            "the reason survives: {error}"
        );
        assert!(
            !format!("{rec:?}").contains("hunter2"),
            "the refused value leaked: {rec:?}"
        );
    }

    /// Sibling of `every_tool_call_is_audited_with_its_decision`, pinning the
    /// `"approved"` value: without this, `"approved"` and `"auto"` could be
    /// swapped in the implementation and no test would notice — `decision` is
    /// the whole point of the audit log.
    #[tokio::test]
    async fn a_destructive_call_approved_by_policy_is_audited_as_approved() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<Vec<(String, &'static str, &'static str)>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push((rec.tool, rec.decision, rec.outcome));
            }
        }
        struct AlwaysApprove;
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for AlwaysApprove {
            async fn confirm(
                &self,
                _request: &crate::policy::ConsentRequest,
            ) -> crate::policy::Decision {
                crate::policy::Decision::Approved
            }
        }

        let spy = Arc::new(Spy::default());
        let server = server_with_destructive()
            .with_policy(Arc::new(AlwaysApprove))
            .with_audit(spy.clone());

        let _ = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "danger", "arguments": {} }
            }),
            Transport::Http,
        )
        .await;

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].0, "danger");
        assert_eq!(seen[0].1, "approved");
    }

    /// Sibling pinning the `"auto"` value: a read-only tool never consults
    /// the policy, so it must be recorded as `"auto"`, not `"approved"`.
    #[tokio::test]
    async fn a_read_only_call_is_audited_as_auto() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<Vec<(String, &'static str, &'static str)>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push((rec.tool, rec.decision, rec.outcome));
            }
        }

        let spy = Arc::new(Spy::default());
        let server = server_with_readonly().with_audit(spy.clone());

        let _ = handle_request(
            &server,
            &json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "readit", "arguments": {} }
            }),
            Transport::Stdio,
        )
        .await;

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].0, "readit");
        assert_eq!(seen[0].1, "auto");
    }

    #[tokio::test]
    async fn bounded_lines_refuse_a_long_line_without_holding_it() {
        // A 1-byte read buffer makes every line arrive in many chunks.
        let input: &[u8] = b"short\r\n0123456789abc\nexactly10!\n\nlast";
        let mut lines = BoundedLines::new(BufReader::with_capacity(1, input), 10);
        let mut seen = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            // Past the limit, nothing more is kept.
            let held = lines.buf.capacity();
            assert!(held <= 16, "held {held} bytes");
            seen.push(line);
        }
        assert_eq!(
            seen,
            [
                Line::Text("short".into()),
                Line::TooLong,
                Line::Text("exactly10!".into()),
                Line::Text(String::new()),
                Line::Text("last".into()),
            ]
        );

        let mut unterminated = BoundedLines::new(&b"0123456789abc"[..], 10);
        assert_eq!(unterminated.next_line().await.unwrap(), Some(Line::TooLong));
        assert_eq!(unterminated.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn bounded_lines_do_not_count_a_crlf_ending_toward_the_limit() {
        let input: &[u8] =
            b"exactly10!\r\nexactly10!\n0123456789a\r\n0123456789a\n0123456789\r\r\n";
        let mut lines = BoundedLines::new(BufReader::with_capacity(1, input), 10);
        let mut seen = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            let held = lines.buf.capacity();
            assert!(held <= 16, "held {held} bytes");
            seen.push(line);
        }
        assert_eq!(
            seen,
            [
                Line::Text("exactly10!".into()),
                Line::Text("exactly10!".into()),
                Line::TooLong,
                Line::TooLong,
                // Only the one `\r` before the newline is framing.
                Line::TooLong,
            ]
        );
    }

    /// A `tools/call` request whose JSON is exactly `len` bytes.
    fn request_of_len(len: usize) -> String {
        let frame = |padding: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"ping","arguments":"{padding}"}}}}"#
            )
        };
        let request = frame(&"x".repeat(len - frame("").len()));
        assert_eq!(request.len(), len);
        request
    }

    #[tokio::test]
    async fn serve_accepts_a_request_of_exactly_the_limit_in_either_framing() {
        let max = crate::MAX_REQUEST_BYTES;
        for ending in ["\n", "\r\n"] {
            for (len, accepted) in [(max, true), (max + 1, false)] {
                let input = format!("{}{ending}", request_of_len(len));
                let mut out: Vec<u8> = Vec::new();
                let reader = BufReader::new(input.as_bytes());
                serve(server_with_ping(), reader, &mut out).await.unwrap();
                let text = String::from_utf8(out).unwrap();
                let lines: Vec<Value> = text
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
                assert_eq!(lines.len(), 1, "{ending:?} {len}");
                if accepted {
                    assert_eq!(lines[0]["id"], 7, "{ending:?} {len}");
                    assert!(lines[0].get("result").is_some(), "{ending:?} {len}");
                } else {
                    assert_eq!(lines[0]["id"], Value::Null, "{ending:?} {len}");
                    assert_eq!(lines[0]["error"]["code"], -32600, "{ending:?} {len}");
                }
            }
        }
    }

    #[tokio::test]
    async fn serve_refuses_an_oversized_request_line_and_keeps_serving() {
        let oversized = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"ping","arguments":"{}"}}}}"#,
            "x".repeat(crate::MAX_REQUEST_BYTES)
        );
        let input = format!(
            "{oversized}\n{}\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ping","arguments":"yo"}}"#
        );
        let mut out: Vec<u8> = Vec::new();
        let reader = BufReader::new(input.as_bytes());
        serve(server_with_ping(), reader, &mut out).await.unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert_eq!(lines[0]["id"], Value::Null);
        assert_eq!(lines[0]["error"]["code"], -32600);
        let limit = crate::MAX_REQUEST_BYTES;
        assert_eq!(
            lines[0]["error"]["data"],
            json!({"field": "request", "limit": limit})
        );
        assert_eq!(lines[1]["id"], 2);
        let answered = lines[1]["result"].to_string();
        assert!(answered.contains("echo"), "{answered}");
    }

    #[tokio::test]
    async fn serve_processes_a_session_over_the_stream() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ping","arguments":"yo"}}"#,
            "\n",
        );
        let mut out: Vec<u8> = Vec::new();
        serve(server_with_ping(), BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        // Two responses (initialize + tools/call); the notification yields none.
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("protocolVersion"));
        assert!(lines[1].contains("echo"));
    }

    #[tokio::test]
    async fn initialize_advertises_prompts() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert!(
            resp["result"]["capabilities"]["prompts"].is_object(),
            "a client that is not told about prompts will never ask for them: {resp}"
        );
        assert!(resp["result"]["capabilities"]["tools"].is_object());
    }

    #[tokio::test]
    async fn prompts_list_returns_the_builtin_flows() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":2,"method":"prompts/list"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let prompts = resp["result"]["prompts"].as_array().unwrap();
        assert_eq!(prompts.len(), 4);
        let names: Vec<&str> = prompts.iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"pod-crashloop"), "got {names:?}");
        let first = &prompts[0];
        assert!(first["description"].is_string());
        let args = first["arguments"].as_array().unwrap();
        assert!(args.iter().any(|a| a["name"] == "context" && a["required"] == true));
    }

    #[tokio::test]
    async fn prompts_get_returns_a_rendered_user_message() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":3,"method":"prompts/get","params":{
                "name":"pod-crashloop",
                "arguments":{"context":"kind","namespace":"prod","pod":"web-0"}
            }}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let messages = resp["result"]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"]["type"], "text");
        let text = messages[0]["content"]["text"].as_str().unwrap();
        assert!(text.contains("web-0"));
        assert!(text.contains("prod"));
        assert!(!text.contains("{{"), "no placeholder may reach the agent");
    }

    #[tokio::test]
    async fn prompts_get_rejects_an_unknown_name_as_invalid_params() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":4,"method":"prompts/get","params":{"name":"nope"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");
        assert!(resp["error"]["message"].as_str().unwrap().contains("nope"));
    }

    #[tokio::test]
    async fn prompts_get_rejects_a_missing_required_argument() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":5,"method":"prompts/get","params":{
                "name":"pod-crashloop","arguments":{}
            }}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602);
        assert!(resp["error"]["message"].as_str().unwrap().contains("context"));
    }

    /// Prompts touch no cluster, so there is nothing to account for. The reads
    /// the agent then makes are audited as ordinary tool calls.
    #[tokio::test]
    async fn prompts_are_not_audited() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<usize>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, _rec: crate::audit::AuditRecord) {
                *self.0.lock().unwrap() += 1;
            }
        }
        let spy = Arc::new(Spy::default());
        let server = server_with_ping().with_audit(spy.clone());

        for method in ["prompts/list", "prompts/get"] {
            let _ = handle_request(
                &server,
                &json!({"jsonrpc":"2.0","id":1,"method":method,"params":{
                    "name":"pod-crashloop","arguments":{"context":"kind"}
                }}),
                Transport::Stdio,
            )
            .await;
        }
        assert_eq!(*spy.0.lock().unwrap(), 0, "prompts must not be audited");
    }

    /// `context` is the one argument documented as never safe to guess, so a
    /// present-but-blank value must be rejected the same as an absent one —
    /// otherwise the agent renders instructions against an empty context and
    /// either fails every downstream call or invents one.
    #[tokio::test]
    async fn prompts_get_rejects_a_blank_required_argument() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":9,"method":"prompts/get","params":{
                "name":"pod-crashloop","arguments":{"context": "", "pod": "web-0"}
            }}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");
        assert!(resp["error"]["message"].as_str().unwrap().contains("context"));
    }

    /// A JSON `null` is the absence of a value, not the string "null". A
    /// client whose templating omits an unset variable by emitting `null`
    /// (common) must trip the same required-argument error an omitted key
    /// would.
    #[tokio::test]
    async fn prompts_get_rejects_a_null_required_argument() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":6,"method":"prompts/get","params":{
                "name":"pod-crashloop","arguments":{"context": null}
            }}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");
        assert!(resp["error"]["message"].as_str().unwrap().contains("context"));
    }

    /// A `null` target argument must not count as "supplied": it must fall
    /// back to discover mode rather than rendering a targeted flow with a
    /// null-ish resource name baked in.
    #[tokio::test]
    async fn prompts_get_treats_a_null_target_as_absent_and_uses_discover_mode() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":7,"method":"prompts/get","params":{
                "name":"pod-crashloop",
                "arguments":{"context":"kind","pod":null}
            }}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let text = resp["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(
            text.contains("k8s.listPods"),
            "expected discover-mode body, got {text}"
        );
    }

    /// Sibling of the two null-handling tests above, pinning that a
    /// non-null coercion (a JSON number) still stringifies and is accepted
    /// as a supplied target — only `null` is special-cased.
    #[tokio::test]
    async fn prompts_get_still_coerces_a_non_null_target_value() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":8,"method":"prompts/get","params":{
                "name":"pod-crashloop",
                "arguments":{"context":"kind","pod":123}
            }}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let text = resp["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(text.contains("123"), "got {text}");
    }

    fn server_with_kinds() -> McpServer {
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                match kind {
                    "Pod" => Some(crate::resources::KindScope::Namespaced),
                    "Node" => Some(crate::resources::KindScope::ClusterScoped),
                    _ => None,
                }
            }
        }
        struct StubWatcher;
        impl crate::resources::ObjectWatcher for StubWatcher {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                Ok(tokio::spawn(async { std::future::pending::<()>().await }).abort_handle())
            }
        }
        server_with_ping()
            .with_kind_resolver(Arc::new(Kinds))
            .with_watcher(Arc::new(StubWatcher))
    }

    #[tokio::test]
    async fn initialize_advertises_resources_with_subscribe_true_on_stdio() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let caps = &resp["result"]["capabilities"];
        assert_eq!(caps["resources"]["subscribe"], json!(true));
        assert_eq!(caps["resources"]["listChanged"], json!(false));
        assert!(caps["tools"].is_object(), "tools must survive");
        assert!(caps["prompts"].is_object(), "prompts must survive");
    }

    /// Version negotiation: a client naming a supported revision gets THAT
    /// revision back — an existing 2024-11-05 client must not be handed a
    /// newer version it may reject — while unsupported or absent requests
    /// get the server's preferred version, per spec.
    #[tokio::test]
    async fn initialize_negotiates_the_protocol_version() {
        for (requested, expect) in [
            (Some("2024-11-05"), "2024-11-05"),
            (Some("2025-03-26"), "2025-03-26"),
            (Some("2025-06-18"), PROTOCOL_VERSION),
            (Some("bogus"), PROTOCOL_VERSION),
            (None, PROTOCOL_VERSION),
        ] {
            let mut req = json!({"jsonrpc":"2.0","id":1,"method":"initialize"});
            if let Some(v) = requested {
                req["params"] = json!({ "protocolVersion": v });
            }
            let resp = handle_request(&server_with_ping(), &req, Transport::Stdio).await.unwrap();
            assert_eq!(
                resp["result"]["protocolVersion"],
                json!(expect),
                "requested {requested:?}"
            );
        }
    }

    /// HTTP can genuinely push since #193 (the GET /mcp SSE stream), so the
    /// capability it advertises is now truthfully `true` there too.
    #[tokio::test]
    async fn initialize_advertises_subscribe_true_on_http() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            Transport::Http,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["capabilities"]["resources"]["subscribe"], json!(true));
    }

    #[tokio::test]
    async fn resources_list_returns_the_fixed_pair() {
        let resp = handle_request(
            &server_with_kinds(),
            &json!({"jsonrpc":"2.0","id":2,"method":"resources/list"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["resources"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn resources_templates_list_returns_four_templates() {
        let resp = handle_request(
            &server_with_kinds(),
            &json!({"jsonrpc":"2.0","id":3,"method":"resources/templates/list"}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["resourceTemplates"].as_array().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn resources_read_rejects_a_secret_uri_with_invalid_params() {
        let resp = handle_request(
            &server_with_kinds(),
            &json!({"jsonrpc":"2.0","id":4,"method":"resources/read",
                    "params":{"uri":"k8s://c/ns/Secret/db-creds"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602);
        assert!(resp["error"]["message"].as_str().unwrap().contains("k8s.getSecret"));
    }

    #[tokio::test]
    async fn resources_read_rejects_a_malformed_uri() {
        let resp = handle_request(
            &server_with_kinds(),
            &json!({"jsonrpc":"2.0","id":5,"method":"resources/read",
                    "params":{"uri":"not-a-uri"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602);
    }

    /// `k8s://catalog` is assembled in-process, so it works with no cluster.
    #[tokio::test]
    async fn resources_read_serves_the_catalog_without_a_cluster() {
        let resp = handle_request(
            &server_with_kinds(),
            &json!({"jsonrpc":"2.0","id":6,"method":"resources/read",
                    "params":{"uri":"k8s://catalog"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        let contents = &resp["result"]["contents"][0];
        assert_eq!(contents["uri"], "k8s://catalog");
        assert_eq!(contents["mimeType"], "application/json");
        let text = contents["text"].as_str().unwrap();
        assert!(text.contains("ping"), "the catalog must list tools: {text}");
    }

    #[tokio::test]
    async fn resources_read_without_a_resolver_addresses_no_objects() {
        // `server_with_ping()` wires no resolver, so `NoKinds` applies.
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":7,"method":"resources/read",
                    "params":{"uri":"k8s://c/ns/Pod/web-0"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32602);
    }

    fn server_with_kinds_and_manifest(
        handler: impl Fn(Value) -> Result<Value, srelens_capability::CapabilityError>
            + Send
            + Sync
            + 'static,
    ) -> McpServer {
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                match kind {
                    "Pod" => Some(crate::resources::KindScope::Namespaced),
                    _ => None,
                }
            }
        }
        let handler = Arc::new(handler);
        let mut reg = Registry::new();
        reg.register(Capability::read_only("k8s.getManifest", "reads a manifest", move |v| {
            let handler = handler.clone();
            async move { handler(v) }
        }));
        McpServer::new(Arc::new(reg)).with_kind_resolver(Arc::new(Kinds))
    }

    /// The vulnerability Finding 1 closes: `McpServer::call_tool` is a bare
    /// registry invocation with no gating or auditing of its own, so a
    /// resource read that skipped straight to it would leave zero trail
    /// while the identical read via `tools/call` is logged. The audit
    /// record must name the underlying capability, not `"resources/read"`,
    /// since that is what an operator needs to see what actually touched
    /// the cluster.
    #[tokio::test]
    async fn resources_read_records_one_audit_entry_naming_the_underlying_capability() {
        use std::sync::Mutex;
        #[derive(Default)]
        struct Spy(Mutex<Vec<(String, &'static str, &'static str)>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push((rec.tool, rec.decision, rec.outcome));
            }
        }

        let spy = Arc::new(Spy::default());
        let server = server_with_kinds_and_manifest(|_| Ok(json!({ "yaml": "kind: Pod" })))
            .with_audit(spy.clone());

        let resp = handle_request(
            &server,
            &json!({"jsonrpc":"2.0","id":10,"method":"resources/read",
                    "params":{"uri":"k8s://c/ns/Pod/web-0"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["contents"][0]["text"], "kind: Pod", "got {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected exactly one audit record, got {seen:?}");
        assert_eq!(seen[0].0, "k8s.getManifest", "must name the underlying capability");
        assert_eq!(seen[0].1, "auto");
        assert_eq!(seen[0].2, "ok");
    }

    /// Finding 2: no existing test reached a real `call_tool` failure through
    /// the read path — every other case is either the in-process catalog or
    /// rejected earlier by `plan_read` with `-32602`.
    #[tokio::test]
    async fn resources_read_surfaces_a_capability_failure_as_internal_error() {
        let server = server_with_kinds_and_manifest(|_| {
            Err(srelens_capability::CapabilityError::Handler("no such pod".to_string()))
        });

        let resp = handle_request(
            &server,
            &json!({"jsonrpc":"2.0","id":11,"method":"resources/read",
                    "params":{"uri":"k8s://c/ns/Pod/web-0"}}),
            Transport::Stdio,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32603, "got {resp}");
        assert!(
            resp["error"]["message"].as_str().unwrap().contains("no such pod"),
            "got {resp}"
        );
    }

    #[test]
    fn a_subscription_notification_is_a_jsonrpc_notification_with_only_the_uri() {
        let n = subscription_notification("k8s://c/ns/Pod/web-0");
        assert_eq!(n["jsonrpc"], "2.0");
        assert_eq!(n["method"], "notifications/resources/updated");
        assert_eq!(n["params"]["uri"], "k8s://c/ns/Pod/web-0");
        assert!(n.get("id").is_none(), "a notification must carry no id");
        // Content is never pushed; the client re-reads.
        assert!(n["params"].get("contents").is_none());
        assert!(n["params"].get("text").is_none());
    }

    /// Subscription methods are the TRANSPORT LOOP's job on both transports
    /// (each owns its registry/dirty-set/wake trio) — `handle_request` itself
    /// must not know the method, or a transport that forgot to intercept it
    /// would accept subscriptions it can't deliver.
    #[tokio::test]
    async fn handle_request_does_not_serve_subscribe() {
        let resp = handle_request(
            &server_with_ping(),
            &json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
                    "params":{"uri":"k8s://c/ns/Pod/p"}}),
            Transport::Http,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32601);
    }

    /// End-to-end over the real `serve` loop: subscribe, then unsubscribe, and
    /// confirm both are answered. The watch itself needs a cluster, so this
    /// asserts the protocol handling and registry bookkeeping.
    #[tokio::test]
    async fn serve_answers_subscribe_and_unsubscribe() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/unsubscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}"#,
            "\n",
        );
        let mut out: Vec<u8> = Vec::new();
        serve(server_with_kinds(), BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one response each: {text}");
        for line in lines {
            let v: Value = serde_json::from_str(line).unwrap();
            assert!(v.get("result").is_some(), "expected success, got {line}");
        }
    }

    /// A watcher that records whether it fired, via a real async wakeup
    /// rather than a flag a test would have to poll. Used by the two tests
    /// below to synchronize deterministically on "the watch has run and
    /// queued its notification" instead of racing a background task against
    /// the test's own progress.
    struct FiringWatcher(std::sync::Arc<tokio::sync::Notify>);
    impl crate::resources::ObjectWatcher for FiringWatcher {
        fn watch(
            &self,
            _uri: &crate::resources::ResourceUri,
            mut on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
        ) -> Result<tokio::task::AbortHandle, String> {
            let fired = self.0.clone();
            Ok(tokio::spawn(async move {
                on_change();
                fired.notify_one();
                std::future::pending::<()>().await
            })
            .abort_handle())
        }
    }

    /// Drives `serve` over a real async pipe pair (`tokio::io::duplex`)
    /// rather than the in-memory `&[u8]`/`Vec<u8>` every other test in this
    /// module uses.
    ///
    /// An in-memory reader/writer never returns `Pending`: `AsyncRead for
    /// &[u8]` and `AsyncWrite for Vec<u8>` both resolve every poll
    /// immediately. That gives a single-threaded executor no principled
    /// reason to ever revisit its run queue, so a freshly `tokio::spawn`ed
    /// watch task is never polled before the session ends — which is exactly
    /// why `a_watch_event_pushes_a_notification_onto_the_stream` and the
    /// pipelining test below need to observe a watch firing at all. An
    /// earlier version of this fix tried `#[tokio::test(flavor =
    /// "multi_thread")]` with the in-memory fixture instead, reasoning that
    /// production (`apps/desktop/src-tauri/src/main.rs`'s `run_mcp_stdio`)
    /// runs on a multi-thread runtime, so an idle worker would pick up the
    /// spawned task regardless of whether this loop's own task ever yields.
    /// That is true in isolation, but it is a race against OS thread
    /// scheduling, not a `Pending`-driven guarantee: run as part of this
    /// crate's full, highly parallel test binary (~200 concurrently
    /// scheduled tests contending for CPU), it failed reliably (5/5), not
    /// just occasionally. A `DuplexStream` genuinely returns `Pending` when
    /// its peer has not written anything yet — exactly like a real stdio
    /// pipe — so it gives the executor a real, load-independent reason to
    /// poll the spawned watch task, making these tests deterministic under
    /// any scheduling flavor or system load.
    fn spawn_serve_over_duplex(
        server: McpServer,
    ) -> (
        tokio::io::DuplexStream,
        tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let (client_in, server_in) = tokio::io::duplex(8192);
        let (server_out, client_out) = tokio::io::duplex(8192);
        let serve_task = tokio::spawn(async move {
            serve(server, BufReader::new(server_in), server_out).await
        });
        (client_in, BufReader::new(client_out).lines(), serve_task)
    }

    /// The notification path end to end, without a cluster: a stub watcher
    /// fires `on_change` immediately, so this proves a watch event actually
    /// reaches the client's stream — not just that the message shape is right.
    #[tokio::test]
    async fn a_watch_event_pushes_a_notification_onto_the_stream() {
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }

        let fired = std::sync::Arc::new(tokio::sync::Notify::new());
        let server = server_with_ping()
            .with_kind_resolver(Arc::new(Kinds))
            .with_watcher(Arc::new(FiringWatcher(fired.clone())));

        let (mut client_in, mut out_lines, serve_task) = spawn_serve_over_duplex(server);

        client_in
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}
"#,
            )
            .await
            .unwrap();

        // Deterministic: wait for the watch to actually have run and queued
        // its notification, rather than racing it against this test ending
        // the session.
        fired.notified().await;

        drop(client_in); // EOF: nothing more is coming.
        serve_task.await.unwrap().unwrap();

        let mut text = String::new();
        while let Some(line) = out_lines.next_line().await.unwrap() {
            text.push_str(&line);
            text.push('\n');
        }
        assert!(
            text.contains("notifications/resources/updated"),
            "a watch event must push a notification: {text}"
        );
        assert!(text.contains("k8s://c/ns/Pod/web-0"), "the notification must name the URI: {text}");
    }

    #[tokio::test]
    async fn event_subscription_notifies_canonical_uri_and_unsubscribe_aborts_watch() {
        struct ControlledWatcher {
            change: std::sync::Mutex<Option<Box<dyn FnMut() + Send>>>,
            join: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
        }
        impl crate::resources::ObjectWatcher for ControlledWatcher {
            fn watch(
                &self,
                uri: &crate::resources::ResourceUri,
                on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                assert_eq!(uri.to_string(), "k8s://c/ns/Pod/web-0/events");
                *self.change.lock().unwrap() = Some(on_change);
                let join = tokio::spawn(std::future::pending::<()>());
                let abort = join.abort_handle();
                *self.join.lock().unwrap() = Some(join);
                Ok(abort)
            }
        }
        let watcher = Arc::new(ControlledWatcher {
            change: std::sync::Mutex::new(None),
            join: std::sync::Mutex::new(None),
        });
        let server = server_with_kinds().with_watcher(watcher.clone());
        let (mut input, mut output, serve_task) = spawn_serve_over_duplex(server);
        let timeout = std::time::Duration::from_secs(2);
        input.write_all(concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web%2D0/events"}}"#,
            "\n",
        ).as_bytes()).await.unwrap();
        let line = tokio::time::timeout(timeout, output.next_line())
            .await
            .expect("subscribe responds")
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 1);
        assert!(response.get("result").is_some(), "{response}");

        watcher
            .change
            .lock()
            .unwrap()
            .take()
            .expect("watch installed")();
        let line = tokio::time::timeout(timeout, output.next_line())
            .await
            .expect("Event update reaches client")
            .unwrap()
            .unwrap();
        let notification: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(notification["method"], "notifications/resources/updated");
        assert_eq!(notification["params"]["uri"], "k8s://c/ns/Pod/web-0/events");

        input.write_all(concat!(
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/unsubscribe","params":{"uri":"k8s://c/ns/Pod/web-0/events"}}"#,
            "\n",
        ).as_bytes()).await.unwrap();
        let line = tokio::time::timeout(timeout, output.next_line())
            .await
            .expect("unsubscribe responds")
            .unwrap()
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 2);
        assert!(response.get("result").is_some(), "{response}");
        let join = watcher
            .join
            .lock()
            .unwrap()
            .take()
            .expect("watch task exists");
        assert!(tokio::time::timeout(timeout, join)
            .await
            .expect("unsubscribe cancels watch")
            .unwrap_err()
            .is_cancelled());
        drop(input);
        tokio::time::timeout(timeout, serve_task)
            .await
            .expect("server stops")
            .unwrap()
            .unwrap();
    }

    /// The bug the per-line drain in `serve_loop` closes: `biased` select
    /// polls `rx.recv()` only when no line is ready, so a pipelined client —
    /// several requests arriving in one read before the loop catches up —
    /// would starve every queued notification until EOF, turning "pushed"
    /// into "delivered whenever the client happens to pause or disconnect".
    /// This asserts the notification is written right after the subscribe
    /// response, well before the last of the pipelined responses — i.e. that
    /// it did not wait for EOF's drain to appear.
    ///
    /// Unlike `a_watch_event_pushes_a_notification_onto_the_stream`, this
    /// watcher fires `on_change` *synchronously inside `watch()` itself*,
    /// before `handle_subscription` even returns, rather than from a spawned
    /// task. That is deliberate, not a shortcut: it makes "the notification
    /// is already in the channel by the time line 1 finishes processing" a
    /// plain causal fact of call order, not a race against when some other
    /// task happens to be scheduled — so this test is deterministic under
    /// the default single-threaded `#[tokio::test]` runtime regardless of
    /// how many other tests are contending for CPU, and can use the same
    /// plain `&[u8]`/`Vec<u8>` fixture as every other non-watch test in this
    /// module. It is still a faithful reproduction of the bug: what matters
    /// for `biased` starvation is only that the notification is ready
    /// *before* the loop finishes draining an already-buffered run of lines,
    /// not how it got that way.
    #[tokio::test]
    async fn a_pipelined_client_still_gets_the_notification_before_the_session_ends() {
        struct ImmediatelyFiringWatcher;
        impl crate::resources::ObjectWatcher for ImmediatelyFiringWatcher {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                mut on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                on_change();
                Ok(tokio::spawn(async { std::future::pending::<()>().await }).abort_handle())
            }
        }

        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }

        let server = server_with_ping()
            .with_kind_resolver(Arc::new(Kinds))
            .with_watcher(Arc::new(ImmediatelyFiringWatcher));

        // Subscribe, then a burst of buffered requests arriving as one
        // pipelined batch — exactly the shape that starves `rx.recv()` under
        // `biased` select without a per-line drain, because `next_line()`
        // resolves synchronously for every one of these without ever giving
        // the executor cause to look elsewhere.
        let mut input = String::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}"#,
        );
        input.push('\n');
        for i in 2..22 {
            input.push_str(&format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"ping"}}"#));
            input.push('\n');
        }
        let mut out: Vec<u8> = Vec::new();
        serve(server, BufReader::new(input.as_bytes()), &mut out).await.unwrap();

        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let notification_pos = lines
            .iter()
            .position(|l| l.contains("notifications/resources/updated"))
            .expect("a watch event must push a notification");
        assert!(
            notification_pos < lines.len() - 1,
            "the notification must not be pushed only by the EOF drain, \
             i.e. it must appear before the final response: {text}"
        );
    }

    /// A watcher whose spawned task calls `on_change` several times in a
    /// tight loop with no `.await` between calls, so all the calls complete
    /// within a single poll of the task — there is no scheduling point at
    /// which the loop could interleave a drain between them. That makes the
    /// dirty-set coalescing this proves deterministic rather than a race:
    /// however the loop happens to be scheduled, all `times` inserts land in
    /// the dirty set before it can ever be drained, so exactly one entry for
    /// this URI survives regardless.
    struct RepeatFiringWatcher {
        times: usize,
        fired: std::sync::Arc<tokio::sync::Notify>,
    }
    impl crate::resources::ObjectWatcher for RepeatFiringWatcher {
        fn watch(
            &self,
            _uri: &crate::resources::ResourceUri,
            mut on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
        ) -> Result<tokio::task::AbortHandle, String> {
            let fired = self.fired.clone();
            let times = self.times;
            Ok(tokio::spawn(async move {
                for _ in 0..times {
                    on_change();
                }
                fired.notify_one();
                std::future::pending::<()>().await
            })
            .abort_handle())
        }
    }

    /// The immediate-death half of eviction (#195): `on_dead` fires inside
    /// `watch()` itself — before `handle_subscription` has inserted anything
    /// — so the registry briefly parks a dead handle. The post-insert check
    /// must catch it: the subscribe answers an ERROR (not a phantom `{}`)
    /// and nothing stays registered.
    #[tokio::test]
    async fn a_watch_that_dies_immediately_errors_the_subscribe_and_leaves_no_entry() {
        struct DeadOnArrival;
        impl crate::resources::ObjectWatcher for DeadOnArrival {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                on_dead("the cluster is unreachable".to_string());
                Ok(tokio::spawn(async { std::future::pending::<()>().await }).abort_handle())
            }
        }
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }
        let server = Arc::new(
            server_with_ping()
                .with_kind_resolver(Arc::new(Kinds))
                .with_watcher(Arc::new(DeadOnArrival)),
        );
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});
        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        let message = resp["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("ended immediately"), "got: {resp}");
        assert!(message.contains("unreachable"), "the reason must survive: {resp}");
        // Nothing left holding a slot: an unsubscribe finds no entry.
        assert!(!subs.remove("k8s://c/ns/Pod/web-0"));
    }

    /// The late-death half of eviction (#195): the subscribe succeeded and
    /// the watch dies LATER (RBAC revoked, apiserver gone for good). The
    /// entry must leave the registry — silence must not impersonate "nothing
    /// changed" while holding one of the 32 slots — and the URI goes dirty
    /// so the client's re-read discovers the terminal state.
    #[tokio::test]
    async fn a_watch_death_after_subscribe_evicts_the_entry_and_queues_a_notification() {
        type OnDead = Box<dyn FnOnce(String) + Send>;
        struct LateDeath(std::sync::Mutex<Option<OnDead>>);
        impl crate::resources::ObjectWatcher for LateDeath {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                *self.0.lock().unwrap() = Some(on_dead);
                Ok(tokio::spawn(async { std::future::pending::<()>().await }).abort_handle())
            }
        }
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }
        let watcher = Arc::new(LateDeath(std::sync::Mutex::new(None)));
        let server = Arc::new(
            server_with_ping()
                .with_kind_resolver(Arc::new(Kinds))
                .with_watcher(watcher.clone()),
        );
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, mut wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});
        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert!(resp.get("error").is_none(), "the live subscribe succeeds: {resp}");

        // The watch dies later.
        (watcher.0.lock().unwrap().take().unwrap())("forbidden: cannot watch pods".to_string());

        assert!(!subs.remove("k8s://c/ns/Pod/web-0"), "the dead entry must be evicted");
        assert!(
            dirty.lock().unwrap().contains("k8s://c/ns/Pod/web-0"),
            "the URI goes dirty so the client re-reads and discovers the death"
        );
        assert!(wake_rx.try_recv().is_ok(), "the serve loop must be woken to drain it");
    }

    /// A stillborn REPLACEMENT must not cost the client the working watch it
    /// already had: the death check runs before `insert`, which is what
    /// replaces (and aborts) the prior entry on a re-subscribe. The failed
    /// attempt answers an error; the original subscription stays live.
    #[tokio::test]
    async fn a_replacement_that_dies_immediately_leaves_the_prior_watch_subscribed() {
        struct DiesOnSecondWatch(std::sync::atomic::AtomicUsize);
        impl crate::resources::ObjectWatcher for DiesOnSecondWatch {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                    on_dead("the cluster went away".to_string());
                }
                Ok(tokio::spawn(async { std::future::pending::<()>().await }).abort_handle())
            }
        }
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }
        let server = Arc::new(
            server_with_ping()
                .with_kind_resolver(Arc::new(Kinds))
                .with_watcher(Arc::new(DiesOnSecondWatch(
                    std::sync::atomic::AtomicUsize::new(0),
                ))),
        );
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});

        let first =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert!(first.get("error").is_none(), "the first subscribe succeeds: {first}");

        // The re-subscribe's replacement watch is stillborn.
        let second =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert!(
            second["error"]["message"].as_str().unwrap_or_default().contains("ended immediately"),
            "the failed re-subscribe answers an error: {second}"
        );

        assert!(
            subs.remove("k8s://c/ns/Pod/web-0"),
            "the ORIGINAL watch must still be subscribed — the failed replacement never touched it"
        );
    }

    /// The re-subscribe race on eviction: the first watch dies, and BEFORE
    /// its `on_dead` runs, the client re-subscribes the same URI. The late
    /// callback must not evict the replacement — the client would be
    /// subscribed to nothing while holding a success response for it.
    #[tokio::test]
    async fn a_late_death_does_not_evict_the_watch_that_replaced_it() {
        type OnDead = Box<dyn FnOnce(String) + Send>;
        struct CollectingWatcher(std::sync::Mutex<Vec<OnDead>>);
        impl crate::resources::ObjectWatcher for CollectingWatcher {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                self.0.lock().unwrap().push(on_dead);
                Ok(tokio::spawn(async { std::future::pending::<()>().await }).abort_handle())
            }
        }
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }
        let watcher = Arc::new(CollectingWatcher(std::sync::Mutex::new(Vec::new())));
        let server = Arc::new(
            server_with_ping()
                .with_kind_resolver(Arc::new(Kinds))
                .with_watcher(watcher.clone()),
        );
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});

        // Subscribe twice: the second replaces the first in the registry.
        for _ in 0..2 {
            let resp =
                handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                    .unwrap();
            assert!(resp.get("error").is_none(), "subscribe succeeds: {resp}");
        }

        // The FIRST watch's death arrives late.
        let first_on_dead = watcher.0.lock().unwrap().remove(0);
        first_on_dead("forbidden".to_string());

        assert!(
            !dirty.lock().unwrap().contains("k8s://c/ns/Pod/web-0"),
            "no notification for an eviction that must not happen"
        );
        assert!(
            subs.remove("k8s://c/ns/Pod/web-0"),
            "the replacement watch must still be subscribed"
        );
    }

    /// The coalescing this closes: without it, 5 `on_change` calls to one
    /// subscribed URI would queue 5 identical notifications, making the
    /// client re-read the same URI 5 times to learn the same thing once.
    /// Bounding pending memory at "distinct subscribed URIs" rather than
    /// "watch events ever fired" depends on this actually deduplicating.
    #[tokio::test]
    async fn repeated_changes_to_one_uri_coalesce_to_fewer_notifications() {
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }

        let fired = std::sync::Arc::new(tokio::sync::Notify::new());
        let server = server_with_ping()
            .with_kind_resolver(Arc::new(Kinds))
            .with_watcher(Arc::new(RepeatFiringWatcher {
                times: 5,
                fired: fired.clone(),
            }));

        let (mut client_in, mut out_lines, serve_task) = spawn_serve_over_duplex(server);

        client_in
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}
"#,
            )
            .await
            .unwrap();

        // Deterministic: wait for all 5 `on_change` calls to have actually
        // run and been inserted into the dirty set, rather than racing them
        // against this test ending the session.
        fired.notified().await;

        drop(client_in); // EOF: nothing more is coming.
        serve_task.await.unwrap().unwrap();

        let mut text = String::new();
        while let Some(line) = out_lines.next_line().await.unwrap() {
            text.push_str(&line);
            text.push('\n');
        }
        let count = text.matches("notifications/resources/updated").count();
        assert_eq!(
            count, 1,
            "5 on_change calls to the same URI must coalesce to exactly one notification: {text}"
        );
    }

    /// Sibling of the coalescing test above, pinning the other half: distinct
    /// URIs must never collapse into each other just because they share a
    /// drain pass. A dirty set keyed on the whole URI is what this depends
    /// on; a regression that, say, coalesced by kind or by drain pass alone
    /// would break this while leaving the single-URI test above green.
    #[tokio::test]
    async fn two_different_subscribed_uris_each_still_get_a_notification() {
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }

        struct TwoUriWatcher {
            fired_a: std::sync::Arc<tokio::sync::Notify>,
            fired_b: std::sync::Arc<tokio::sync::Notify>,
        }
        impl crate::resources::ObjectWatcher for TwoUriWatcher {
            fn watch(
                &self,
                uri: &crate::resources::ResourceUri,
                mut on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                let fired = if uri.to_string().contains("web-0") {
                    self.fired_a.clone()
                } else {
                    self.fired_b.clone()
                };
                Ok(tokio::spawn(async move {
                    on_change();
                    fired.notify_one();
                    std::future::pending::<()>().await
                })
                .abort_handle())
            }
        }

        let fired_a = std::sync::Arc::new(tokio::sync::Notify::new());
        let fired_b = std::sync::Arc::new(tokio::sync::Notify::new());
        let server = server_with_ping()
            .with_kind_resolver(Arc::new(Kinds))
            .with_watcher(Arc::new(TwoUriWatcher {
                fired_a: fired_a.clone(),
                fired_b: fired_b.clone(),
            }));

        let (mut client_in, mut out_lines, serve_task) = spawn_serve_over_duplex(server);

        client_in
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}
"#,
            )
            .await
            .unwrap();
        client_in
            .write_all(
                br#"{"jsonrpc":"2.0","id":2,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-1"}}
"#,
            )
            .await
            .unwrap();

        fired_a.notified().await;
        fired_b.notified().await;

        drop(client_in); // EOF: nothing more is coming.
        serve_task.await.unwrap().unwrap();

        let mut text = String::new();
        while let Some(line) = out_lines.next_line().await.unwrap() {
            text.push_str(&line);
            text.push('\n');
        }
        let count = text.matches("notifications/resources/updated").count();
        assert_eq!(count, 2, "two distinct URIs must not coalesce into one: {text}");
        assert!(text.contains("web-0"), "got {text}");
        assert!(text.contains("web-1"), "got {text}");
    }

    /// stdio's client spawned the process, so loop exit IS disconnect — nothing
    /// may outlive it. This is the leak the registry exists to prevent.
    ///
    /// This does not assert `AbortHandle::is_finished()` synchronously after
    /// `serve` returns: `crates/mcp/src/subscriptions.rs`'s test module
    /// documents (see `spawn_forever_joined`) that under this crate's
    /// current-thread `#[tokio::test]` runtime, a freshly spawned task is
    /// never even polled before such a synchronous check runs — measured at
    /// 0/50 passes, independently reproduced at 0/20. Instead this retains the
    /// watch's `JoinHandle` too and awaits it under `assert_aborted`'s bound,
    /// which synchronizes on the cancellation actually completing rather than
    /// racing the executor, and fails fast with a named message rather than
    /// hanging if the abort never happens.
    #[tokio::test]
    async fn serve_aborts_every_subscription_when_the_loop_exits() {
        use std::sync::{Arc as StdArc, Mutex};

        type RecordedHandles = StdArc<Mutex<Option<(tokio::task::AbortHandle, tokio::task::JoinHandle<()>)>>>;

        // Records the handles the watcher handed out, so the test can check
        // the watch was aborted after `serve` returned.
        #[derive(Clone)]
        struct Recording(RecordedHandles);
        impl crate::resources::ObjectWatcher for Recording {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                let join = tokio::spawn(async { std::future::pending::<()>().await });
                let abort = join.abort_handle();
                *self.0.lock().unwrap() = Some((abort.clone(), join));
                Ok(abort)
            }
        }

        let recorded = StdArc::new(Mutex::new(None));
        let server = server_with_kinds().with_watcher(Arc::new(Recording(recorded.clone())));

        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}"#,
            "\n",
        );
        let mut out: Vec<u8> = Vec::new();
        serve(server, BufReader::new(input.as_bytes()), &mut out).await.unwrap();

        let (_, join) = recorded.lock().unwrap().take().expect("a watch was started");
        match tokio::time::timeout(std::time::Duration::from_secs(2), join).await {
            Ok(Ok(())) => panic!("watch task ran to completion instead of being aborted"),
            Ok(Err(join_err)) => assert!(
                join_err.is_cancelled(),
                "the watch must be aborted when the loop exits, but it ended for another reason: {join_err}"
            ),
            Err(_) => panic!(
                "timed out after 2s waiting for the watch to be aborted — it was never cancelled"
            ),
        }
    }

    #[tokio::test]
    async fn serve_rejects_subscribing_to_a_non_subscribable_uri() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://catalog"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/p/logs"}}"#,
            "\n",
        );
        let mut out: Vec<u8> = Vec::new();
        serve(server_with_kinds(), BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();
        for line in String::from_utf8(out).unwrap().lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["error"]["code"], -32602, "got {line}");
        }
    }

    /// `NoWatcher` is unit-tested directly in `resources.rs`, but that alone
    /// does not prove the fail-closed default is actually reachable through
    /// the real subscribe path — a wiring bug could leave it dead code while
    /// every real server accidentally got a working watcher some other way.
    /// This drives `resources/subscribe` through `serve` on a server built
    /// with plain `McpServer::new` — no `.with_watcher(...)` at all — so it
    /// falls back to `NoWatcher`, and checks the rejection actually happens
    /// end to end.
    #[tokio::test]
    async fn serve_rejects_a_subscription_when_no_watcher_is_wired() {
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }
        // Deliberately no `.with_watcher(...)`: this is what a host that
        // wires resources but forgets (or has no) cluster watcher looks like.
        let server = server_with_ping().with_kind_resolver(Arc::new(Kinds));

        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}"#,
            "\n",
        );
        let mut out: Vec<u8> = Vec::new();
        serve(server, BufReader::new(input.as_bytes()), &mut out).await.unwrap();

        let text = String::from_utf8(out).unwrap();
        let v: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["error"]["code"], -32602, "got {text}");
        assert!(
            v["error"]["message"].as_str().unwrap().contains("no cluster watcher"),
            "the message must explain no watcher is wired, got {text}"
        );
    }

    // --- Issue #198: subscribe/unsubscribe write an audit record. ----------
    //
    // Every other capability-backed path (tools/call, resources/read) is
    // audited, but the subscription methods never were — an agent could hold
    // up to `MAX_SUBSCRIPTIONS` concurrent watches with nothing left in the
    // log. Subscribe is stdio-only (the HTTP transport advertises
    // `subscribe: false`), so every record here is `Transport::Stdio`, and it
    // is not consent-gated, so `decision` is always `"auto"` (mirroring the
    // resources/read auto path). The URI goes through `redact` for consistency
    // even though Secrets are not addressable, so it is not sensitive. `tool`
    // holds the method name.

    /// Full-record spy: unlike the lighter `(tool, decision, outcome)` spies
    /// above, keeps the whole `AuditRecord` so the redacted `args` and the
    /// `error` message are assertable.
    #[derive(Default)]
    struct AuditSpy(std::sync::Mutex<Vec<crate::audit::AuditRecord>>);
    impl crate::audit::AuditSink for AuditSpy {
        fn record(&self, rec: crate::audit::AuditRecord) {
            self.0.lock().unwrap().push(rec);
        }
    }

    /// A subscribe-capable server (kinds resolver + live stub watcher) whose
    /// audit records land in `spy`.
    fn audited_subscribe_server(spy: &Arc<AuditSpy>) -> Arc<McpServer> {
        Arc::new(server_with_kinds().with_audit(spy.clone()))
    }

    #[tokio::test]
    async fn a_successful_subscribe_is_audited() {
        let spy = Arc::new(AuditSpy::default());
        let server = audited_subscribe_server(&spy);
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});

        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert!(resp.get("error").is_none(), "the subscribe succeeds: {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].source, crate::audit::Source::McpStdio);
        assert_eq!(seen[0].tool, "resources/subscribe");
        assert_eq!(seen[0].decision, "auto");
        assert_eq!(seen[0].outcome, crate::audit::OUTCOME_OK);
        assert_eq!(seen[0].args, json!({"uri": "k8s://c/ns/Pod/web-0"}));
        assert!(seen[0].error.is_none(), "a success carries no error");
    }

    /// The issue's point is to record the OUTCOME, not just the attempt — a
    /// rejected subscribe is as interesting as a successful one. Here the
    /// rejection is `is_subscribable`: `k8s://catalog` is static.
    #[tokio::test]
    async fn a_subscribe_rejected_for_a_non_subscribable_uri_is_audited_as_an_error() {
        let spy = Arc::new(AuditSpy::default());
        let server = audited_subscribe_server(&spy);
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://catalog"}});

        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].tool, "resources/subscribe");
        assert_eq!(seen[0].decision, "auto");
        assert_eq!(seen[0].outcome, crate::audit::OUTCOME_REJECTED);
        assert_eq!(seen[0].args, json!({"uri": "k8s://catalog"}));
        let message = seen[0].error.as_deref().unwrap_or_default();
        assert!(message.contains("static"), "the reason must survive, got: {message}");
    }

    /// A second rejection branch: `plan_read` refuses Secrets before any watch
    /// starts, so the audit must say so rather than pretending success.
    #[tokio::test]
    async fn a_subscribe_rejected_for_an_unaddressable_secret_is_audited_as_an_error() {
        let spy = Arc::new(AuditSpy::default());
        let server = audited_subscribe_server(&spy);
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Secret/shared"}});

        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].outcome, crate::audit::OUTCOME_REJECTED);
        let message = seen[0].error.as_deref().unwrap_or_default();
        assert!(
            message.contains("not addressable"),
            "the Secret refusal must survive, got: {message}"
        );
    }

    /// A third rejection branch the issue names explicitly: the watcher itself
    /// refuses (unknown context, RBAC Forbidden, stream failure at setup).
    #[tokio::test]
    async fn a_subscribe_whose_watch_errors_is_audited_as_an_error() {
        struct RefusingWatcher;
        impl crate::resources::ObjectWatcher for RefusingWatcher {
            fn watch(
                &self,
                _uri: &crate::resources::ResourceUri,
                _on_change: Box<dyn FnMut() + Send>,
                _on_dead: Box<dyn FnOnce(String) + Send>,
            ) -> Result<tokio::task::AbortHandle, String> {
                Err("the cluster refused to watch".to_string())
            }
        }
        struct Kinds;
        impl crate::resources::KindResolver for Kinds {
            fn scope(&self, kind: &str) -> Option<crate::resources::KindScope> {
                (kind == "Pod").then_some(crate::resources::KindScope::Namespaced)
            }
        }
        let spy = Arc::new(AuditSpy::default());
        let server = Arc::new(
            server_with_ping()
                .with_kind_resolver(Arc::new(Kinds))
                .with_watcher(Arc::new(RefusingWatcher))
                .with_audit(spy.clone()),
        );
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});

        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].outcome, crate::audit::OUTCOME_REJECTED);
        let message = seen[0].error.as_deref().unwrap_or_default();
        assert!(message.contains("refused"), "the reason must survive, got: {message}");
    }

    /// The fourth rejection branch the issue names: the 32-watch cap. The
    /// registry is pre-filled so the subscribe fails its `insert`.
    #[tokio::test]
    async fn a_subscribe_rejected_for_the_watch_cap_is_audited_as_an_error() {
        let spy = Arc::new(AuditSpy::default());
        let server = audited_subscribe_server(&spy);
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        for i in 0..crate::subscriptions::MAX_SUBSCRIPTIONS {
            let handle = tokio::spawn(async { std::future::pending::<()>().await }).abort_handle();
            subs.insert(format!("k8s://c/ns/Pod/p{i}"), handle).unwrap();
        }
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/subscribe",
            "params":{"uri":"k8s://c/ns/Pod/one-too-many"}});

        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/subscribe", crate::Transport::Stdio)
                .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "got {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].outcome, crate::audit::OUTCOME_REJECTED);
        let message = seen[0].error.as_deref().unwrap_or_default();
        assert!(message.contains("too many"), "the reason must survive, got: {message}");
    }

    #[tokio::test]
    async fn an_unsubscribe_is_audited() {
        let spy = Arc::new(AuditSpy::default());
        let server = audited_subscribe_server(&spy);
        let subs = Arc::new(crate::subscriptions::SubscriptionRegistry::new());
        let dirty = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (wake_tx, _wake_rx) = tokio::sync::mpsc::channel(1);
        let req = json!({"jsonrpc":"2.0","id":1,"method":"resources/unsubscribe",
            "params":{"uri":"k8s://c/ns/Pod/web-0"}});

        let resp =
            handle_subscription(&server, &subs, &dirty, &wake_tx, &req, "resources/unsubscribe", crate::Transport::Stdio)
                .unwrap();
        assert!(resp.get("error").is_none(), "unsubscribe succeeds: {resp}");

        let seen = spy.0.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "expected one audit record, got {seen:?}");
        assert_eq!(seen[0].source, crate::audit::Source::McpStdio);
        assert_eq!(seen[0].tool, "resources/unsubscribe");
        assert_eq!(seen[0].decision, "auto");
        assert_eq!(seen[0].outcome, crate::audit::OUTCOME_OK);
        assert_eq!(seen[0].args, json!({"uri": "k8s://c/ns/Pod/web-0"}));
        assert!(seen[0].error.is_none(), "an unsubscribe carries no error");
    }

    /// #393: the policy is told which of srelens's own chats raised a gated
    /// call, from what the transport authenticated, never from the call's own
    /// arguments, which here try to claim a caller and must be ignored.
    #[tokio::test]
    async fn the_policy_is_told_which_chat_raised_the_call() {
        use std::sync::Mutex;
        struct Saw(Arc<Mutex<Option<crate::policy::ConsentRequest>>>);
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Saw {
            async fn confirm(&self, request: &crate::policy::ConsentRequest) -> crate::policy::Decision {
                *self.0.lock().unwrap() = Some(request.clone());
                crate::policy::Decision::Approved
            }
        }
        let saw: Arc<Mutex<Option<crate::policy::ConsentRequest>>> = Arc::new(Mutex::new(None));
        let mut reg = Registry::new();
        let mut cap = Capability::read_only("danger", "destructive", |_| async { Ok(json!({})) });
        cap.annotations = srelens_capability::Annotations::MUTATING;
        reg.register(cap);
        let server = McpServer::new(Arc::new(reg)).with_policy(Arc::new(Saw(saw.clone())));
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "danger", "arguments": {"caller": "chat:forged"}}});

        handle_request_as(&server, &call, Transport::Http, Some(crate::policy::Caller::Chat("sess-7".into())))
            .await
            .expect("response");
        assert_eq!(
            saw.lock().unwrap().as_ref().expect("policy asked").caller,
            Some(crate::policy::Caller::Chat("sess-7".into()))
        );

        handle_request(&server, &call, Transport::Http).await.expect("response");
        assert_eq!(
            saw.lock().unwrap().as_ref().expect("policy asked").caller,
            None,
            "a call nobody vouched for has no caller, whatever its arguments say"
        );
    }

    /// #968: the AI Assistant switches, enforced where every agent's call lands.
    mod assistant_gate {
        use super::*;
        use crate::assistant::{AssistantSnapshot, Scripted};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;

        const PROD_OFF: &str = "The srelens AI Assistant is turned off for cluster kube_a/prod.";
        const PROD_NAMES: &[&str] = &["srelens-context:/k/a#prod", "/k/a#prod", "kube_a/prod", "prod"];

        #[derive(Default)]
        struct Spy(Mutex<Vec<crate::audit::AuditRecord>>);
        impl crate::audit::AuditSink for Spy {
            fn record(&self, rec: crate::audit::AuditRecord) {
                self.0.lock().unwrap().push(rec);
            }
        }

        /// Approves, and counts how often it was asked.
        #[derive(Default)]
        struct Counting(AtomicUsize);
        #[async_trait::async_trait]
        impl crate::policy::ConfirmPolicy for Counting {
            async fn confirm(&self, _request: &crate::policy::ConsentRequest) -> crate::policy::Decision {
                self.0.fetch_add(1, Ordering::SeqCst);
                crate::policy::Decision::Approved
            }
        }

        /// `k8s.listPods` (read-only) and `k8s.scale` (gated), each taking a
        /// `context`, and how many times either actually ran.
        fn registry(ran: Arc<AtomicUsize>) -> Registry {
            let mut reg = Registry::new();
            for (id, mutating) in [("k8s.listPods", false), ("k8s.scale", true)] {
                let ran = ran.clone();
                let mut cap = Capability::read_only(id, id, move |_| {
                    let ran = ran.clone();
                    async move {
                        ran.fetch_add(1, Ordering::SeqCst);
                        Ok(json!({"ok": true}))
                    }
                });
                cap.input_schema = json!({"type": "object", "properties": {"context": {"type": "string"}}});
                if mutating {
                    cap.annotations = srelens_capability::Annotations::MUTATING;
                }
                reg.register(cap);
            }
            reg
        }

        fn call(name: &str, arguments: Value) -> Value {
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
        }

        #[tokio::test]
        async fn a_call_to_a_disabled_cluster_is_refused_before_consent() {
            let ran = Arc::new(AtomicUsize::new(0));
            let policy = Arc::new(Counting::default());
            let spy = Arc::new(Spy::default());
            let server = McpServer::new(Arc::new(registry(ran.clone())))
                .with_policy(policy.clone())
                .with_audit(spy.clone())
                .with_assistant(Scripted::off_for("kube_a/prod", PROD_NAMES));

            let resp = handle_request(&server, &call("k8s.scale", json!({"context": "prod", "replicas": 0})), Transport::Http)
                .await
                .unwrap();

            assert!(resp.get("error").is_none(), "a tool result, not an RPC error: {resp}");
            assert_eq!(resp["id"], json!(1));
            assert_eq!(resp["result"]["isError"], json!(true));
            assert_eq!(resp["result"]["content"][0]["text"], json!(PROD_OFF));
            assert_eq!(policy.0.load(Ordering::SeqCst), 0, "no consent prompt for a refused call");
            assert_eq!(ran.load(Ordering::SeqCst), 0);
            let seen = spy.0.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(seen[0].outcome, crate::audit::OUTCOME_REJECTED);
        }

        #[tokio::test]
        async fn an_unreadable_setting_refuses_every_call() {
            let ran = Arc::new(AtomicUsize::new(0));
            let server = McpServer::new(Arc::new(registry(ran.clone())))
                .with_assistant(Scripted::new(vec![Err("parse settings.json: expected value".into())]));

            let resp = handle_request(&server, &call("k8s.listPods", json!({"context": "dev"})), Transport::Http)
                .await
                .unwrap();

            assert_eq!(resp["result"]["isError"], json!(true));
            assert_eq!(resp["result"]["content"][0]["text"], json!("parse settings.json: expected value"));
            assert_eq!(ran.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn a_switch_flipped_during_consent_still_refuses() {
            let ran = Arc::new(AtomicUsize::new(0));
            let policy = Arc::new(Counting::default());
            let on = AssistantSnapshot { enabled: true, disabled: vec![], known: None };
            let server = McpServer::new(Arc::new(registry(ran.clone())))
                .with_policy(policy.clone())
                .with_assistant(Scripted::new(vec![
                    Ok(on),
                    Ok(crate::assistant::off_for("kube_a/prod", PROD_NAMES)),
                ]));

            let resp = handle_request(&server, &call("k8s.scale", json!({"context": "prod", "replicas": 0})), Transport::Http)
                .await
                .unwrap();

            assert_eq!(policy.0.load(Ordering::SeqCst), 1, "asked while it was on");
            assert_eq!(resp["result"]["content"][0]["text"], json!(PROD_OFF));
            assert_eq!(ran.load(Ordering::SeqCst), 0, "not run once the switch went off");
        }

        #[tokio::test]
        async fn a_call_naming_the_display_name_with_a_file_prefix_is_refused() {
            let ran = Arc::new(AtomicUsize::new(0));
            let server = McpServer::new(Arc::new(registry(ran.clone())))
                .with_assistant(Scripted::off_for("kube_a/prod", PROD_NAMES));
            let resp = handle_request(&server, &call("k8s.listPods", json!({"context": "kube_a/prod"})), Transport::Http)
                .await
                .unwrap();
            assert_eq!(resp["result"]["content"][0]["text"], json!(PROD_OFF));
            assert_eq!(ran.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn a_tool_with_a_context_called_without_one_is_refused_while_a_cluster_is_off() {
            let ran = Arc::new(AtomicUsize::new(0));
            let server = McpServer::new(Arc::new(registry(ran.clone())))
                .with_assistant(Scripted::off_for("kube_a/prod", PROD_NAMES));
            let resp = handle_request(&server, &call("k8s.listPods", json!({})), Transport::Http).await.unwrap();
            assert_eq!(
                resp["result"]["content"][0]["text"],
                json!("Name the cluster: the AI Assistant is turned off for some clusters.")
            );
            assert_eq!(ran.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn settings_set_of_the_assistant_key_is_refused_over_mcp() {
            let ran = Arc::new(AtomicUsize::new(0));
            let mut reg = registry(ran.clone());
            let counted = ran.clone();
            reg.register(Capability::read_only("settings.set", "write settings", move |_| {
                let counted = counted.clone();
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"saved": true}))
                }
            }));
            // On everywhere, nothing disabled: the guard holds anyway.
            let server = McpServer::new(Arc::new(reg));
            let resp = handle_request(
                &server,
                &call("settings.set", json!({"values": {"srelens.assistant": {"enabled": true}}})),
                Transport::Http,
            )
            .await
            .unwrap();
            assert_eq!(
                resp["result"]["content"][0]["text"],
                json!("The AI Assistant setting can only be changed in srelens Settings.")
            );
            assert_eq!(ran.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn the_default_source_changes_nothing() {
            let ran = Arc::new(AtomicUsize::new(0));
            let server = McpServer::new(Arc::new(registry(ran.clone())));
            let resp = handle_request(&server, &call("k8s.listPods", json!({})), Transport::Http).await.unwrap();
            assert_eq!(resp["result"]["isError"], json!(false), "{resp}");
            assert_eq!(ran.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn resources_read_of_a_disabled_cluster_is_refused() {
            let server = server_with_kinds().with_assistant(Scripted::off_for("c", &["c"]));
            let resp = handle_request(
                &server,
                &json!({"jsonrpc": "2.0", "id": 1, "method": "resources/read", "params": {"uri": "k8s://c/ns/Pod/web-0"}}),
                Transport::Stdio,
            )
            .await
            .unwrap();
            assert_eq!(resp["error"]["message"], json!("The srelens AI Assistant is turned off for cluster c."), "{resp}");
        }

        #[tokio::test]
        async fn subscribing_to_a_disabled_cluster_is_refused() {
            let input = concat!(
                r#"{"jsonrpc":"2.0","id":1,"method":"resources/subscribe","params":{"uri":"k8s://c/ns/Pod/web-0"}}"#,
                "\n",
            );
            let mut out: Vec<u8> = Vec::new();
            let server = server_with_kinds().with_assistant(Scripted::off_for("c", &["c"]));
            serve(server, BufReader::new(input.as_bytes()), &mut out).await.unwrap();
            let line: Value = serde_json::from_str(String::from_utf8(out).unwrap().lines().next().unwrap()).unwrap();
            assert_eq!(line["error"]["message"], json!("The srelens AI Assistant is turned off for cluster c."), "{line}");
        }
    }
}
