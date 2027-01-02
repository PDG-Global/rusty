//! Stream-json mode: the machine-readable protocol Rusty speaks when run
//! without a screen, as defined in `docs/design/oar-stream-json.md`.
//!
//! One JSON object per line on stdin and stdout. The first stdin frame
//! must be an `initialize` control request; after that, `user` frames
//! drive turns and control traffic (`interrupt`, approval answers)
//! interleaves with them. A dedicated writer task owns stdout so no
//! other code can write there; diagnostics go to stderr only.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use rusty_agent::r#loop::{AgentCallbacks, PermissionCallback};
use rusty_agent::Agent;
use rusty_core::permissions::{
    feedback_denial, prompt_choices, prompt_title, ApprovalChoice, PermissionDecision,
    PermissionRequest,
};
use rusty_core::{CancelToken, ConversationSession};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot, Mutex};

/// Frames flowing from the stdin reader thread to the session loop.
type Inbound = mpsc::UnboundedReceiver<Value>;
/// Frames flowing from the session loop (and its callbacks) to the
/// stdout writer task.
type Outbound = mpsc::UnboundedSender<Value>;

/// Outstanding approval requests, keyed by the `request_id` Rusty sent.
/// The permission callback registers here before emitting its frame so a
/// fast host answer is never dropped; the session loop fulfils the
/// oneshot when the matching `control_response` arrives.
type PendingApprovals = Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>;

pub struct StreamJsonRun<'a> {
    pub session_id: &'a str,
    pub model: &'a str,
    pub working_dir: &'a Path,
    pub tool_names: &'a [String],
    pub sessions_dir: &'a Path,
    pub approval_timeout: Duration,
}

fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn emit(tx: &Outbound, frame: Value) {
    // The writer task owns stdout; if it has died there is nowhere
    // useful to put the frame. Log to stderr and keep going.
    if tx.send(frame).is_err() {
        eprintln!("stream-json: stdout writer is gone, dropping frame");
    }
}

fn base_frame(frame_type: &str, session_id: &str) -> Value {
    json!({
        "type": frame_type,
        "session_id": session_id,
        "uuid": new_uuid(),
    })
}

fn system_init_frame(run: &StreamJsonRun<'_>) -> Value {
    let mut frame = base_frame("system", run.session_id);
    frame["subtype"] = json!("init");
    frame["cwd"] = json!(run.working_dir.display().to_string());
    frame["model"] = json!(run.model);
    frame["tools"] = json!(run.tool_names);
    frame
}

fn assistant_text_frame(session_id: &str, text: &str) -> Value {
    let mut frame = base_frame("assistant", session_id);
    frame["message"] = json!({
        "role": "assistant",
        "content": [{ "type": "text", "text": text }],
    });
    frame
}

fn assistant_thinking_frame(session_id: &str, thinking: &str) -> Value {
    let mut frame = base_frame("assistant", session_id);
    frame["message"] = json!({
        "role": "assistant",
        "content": [{ "type": "thinking", "thinking": thinking }],
    });
    frame
}

fn assistant_tool_use_frame(session_id: &str, id: &str, name: &str, input: &Value) -> Value {
    let mut frame = base_frame("assistant", session_id);
    frame["message"] = json!({
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }],
    });
    frame
}

fn user_tool_result_frame(session_id: &str, results: Vec<Value>) -> Value {
    let mut frame = base_frame("user", session_id);
    frame["message"] = json!({ "role": "user", "content": results });
    frame
}

struct ResultFrame<'a> {
    session_id: &'a str,
    subtype: &'a str,
    is_error: bool,
    usage: Option<(u32, u32, u32)>,
    duration_ms: u128,
    num_turns: usize,
    stop_reason: &'a str,
    error: Option<&'a str>,
}

fn result_frame(r: &ResultFrame<'_>) -> Value {
    let mut frame = base_frame("result", r.session_id);
    frame["subtype"] = json!(r.subtype);
    frame["is_error"] = json!(r.is_error);
    frame["stop_reason"] = json!(r.stop_reason);
    frame["duration_ms"] = json!(r.duration_ms);
    frame["num_turns"] = json!(r.num_turns);
    // The normalized UsageInfo carries only input/output/cached tokens;
    // the read/create split is summed away during normalization, so
    // cache_creation_input_tokens has no Rusty counterpart in v1.
    let (input, output, cached) = r.usage.unwrap_or((0, 0, 0));
    frame["usage"] = json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_input_tokens": cached,
        "cache_creation_input_tokens": 0,
    });
    if let Some(error) = r.error {
        frame["error"] = json!(error);
    }
    frame
}

fn control_response_frame(subtype: &str, request_id: &str, response: Option<Value>) -> Value {
    let mut inner = json!({
        "subtype": subtype,
        "request_id": request_id,
    });
    if let Some(response) = response {
        inner["response"] = response;
    }
    json!({ "type": "control_response", "response": inner })
}

fn control_error_frame(request_id: Option<&str>, error: &str) -> Value {
    let mut inner = json!({ "subtype": "error", "error": error });
    if let Some(request_id) = request_id {
        inner["request_id"] = json!(request_id);
    }
    json!({ "type": "control_response", "response": inner })
}

/// Build the `can_use_tool` control request for a permission prompt.
/// Title, choices and labels come from the same core sources the
/// terminal prompt uses, so the wording cannot drift between modes.
/// `Always` is never offered to a host.
fn can_use_tool_frame(session_id: &str, req: &PermissionRequest) -> (String, Value) {
    let request_id = uuid::Uuid::new_v4().to_string();
    let input: Value = serde_json::from_str(&req.raw_input)
        .unwrap_or_else(|_| Value::String(req.raw_input.clone()));
    let choices = prompt_choices(&req.tool_name, &req.raw_input);
    let choice_names: Vec<&str> = choices.iter().map(|(c, _)| choice_wire_name(c)).collect();
    let mut choice_labels = serde_json::Map::new();
    for (choice, label) in &choices {
        choice_labels.insert(choice_wire_name(choice).to_string(), json!(label));
    }
    let frame = json!({
        "type": "control_request",
        "session_id": session_id,
        "request_id": request_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": req.tool_name,
            "input": input,
            "description": req.description,
            "display_text": rusty_core::escape::visible_text(&req.description),
            "title": prompt_title(&req.tool_name, &req.raw_input),
            "choice_labels": Value::Object(choice_labels),
            "choices": choice_names,
        },
    });
    (request_id, frame)
}

/// The wire key for an approval choice (the serde rename on
/// `ApprovalChoice`, kept here because inherent impls cannot be added
/// for a type from another crate).
fn choice_wire_name(choice: &ApprovalChoice) -> &'static str {
    match choice {
        ApprovalChoice::Once => "allow_once",
        ApprovalChoice::Session => "allow_session",
        ApprovalChoice::Deny => "deny",
    }
}

/// Map a host's `control_response` payload to a `PermissionDecision`,
/// failing closed on anything that does not match the contract exactly.
///
/// - Unknown or missing `behavior` → deny.
/// - `allow` without an explicit `"scope": "once" | "session"` → deny.
/// - A `session` answer to a request that did not offer `Session` → deny.
/// - `updatedInput` present and not an exact echo of the request's
///   `input` → deny: an approval covers exactly what was shown.
/// - `deny` → the terminal's denial wording via `feedback_denial`.
fn parse_approval_response(
    request_input: &Value,
    offered_session: bool,
    response: &Value,
) -> PermissionDecision {
    match response.get("behavior").and_then(Value::as_str) {
        Some("allow") => {
            let scope = match response.get("scope").and_then(Value::as_str) {
                Some("once") => ApprovalChoice::Once,
                Some("session") => ApprovalChoice::Session,
                _ => return PermissionDecision::Deny("User denied".to_string()),
            };
            if scope == ApprovalChoice::Session && !offered_session {
                return PermissionDecision::Deny("User denied".to_string());
            }
            if let Some(updated) = response.get("updatedInput") {
                if updated != request_input {
                    return PermissionDecision::Deny("User denied".to_string());
                }
            }
            match scope {
                ApprovalChoice::Once => PermissionDecision::AllowOnce,
                ApprovalChoice::Session => PermissionDecision::AllowSession,
                ApprovalChoice::Deny => unreachable!("scope maps only to once/session"),
            }
        }
        Some("deny") => {
            let message = response
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("");
            feedback_denial(message)
        }
        _ => PermissionDecision::Deny("User denied".to_string()),
    }
}

/// The permission callback installed in stream-json mode: asks the host
/// via `can_use_tool` and waits for its answer, failing closed on
/// timeout, malformed replies or mismatched ids.
fn approval_callback(
    session_id: String,
    out: Outbound,
    pending: PendingApprovals,
    timeout: Duration,
) -> PermissionCallback {
    Arc::new(move |req: PermissionRequest| {
        let out = out.clone();
        let pending = pending.clone();
        let session_id = session_id.clone();
        Box::pin(async move {
            let (request_id, frame) = can_use_tool_frame(&session_id, &req);
            let input: Value = serde_json::from_str(&req.raw_input)
                .unwrap_or_else(|_| Value::String(req.raw_input.clone()));
            let offered_session = prompt_choices(&req.tool_name, &req.raw_input)
                .iter()
                .any(|(c, _)| *c == ApprovalChoice::Session);
            let (sender, receiver) = oneshot::channel();
            pending.lock().await.insert(request_id.clone(), sender);
            emit(&out, frame);
            match tokio::time::timeout(timeout, receiver).await {
                Ok(Ok(response)) => parse_approval_response(&input, offered_session, &response),
                Ok(Err(_)) | Err(_) => {
                    // Sender dropped or timeout: no usable answer. Deny,
                    // and clear any stale registration.
                    pending.lock().await.remove(&request_id);
                    PermissionDecision::Deny("Approval timed out".to_string())
                }
            }
        })
    })
}

fn extract_user_text(frame: &Value) -> Option<String> {
    let content = frame.get("message")?.get("content")?.as_array()?;
    let mut texts = Vec::new();
    for block in content {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                texts.push(text.to_string());
            }
        }
    }
    if texts.is_empty() {
        None
    } else {
        Some(texts.join("\n"))
    }
}

async fn save_session(agent: &Agent, run: &StreamJsonRun<'_>) -> Result<()> {
    let session = ConversationSession {
        id: run.session_id.to_string(),
        name: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        messages: agent.messages().to_vec(),
        model: run.model.to_string(),
        working_dir: run.working_dir.display().to_string(),
    };
    session.save(run.sessions_dir).await
}

/// Route a control frame that arrived while no turn is running (or
/// during one). Returns `true` when it was an `interrupt`.
async fn handle_control_frame(
    frame: &Value,
    out: &Outbound,
    pending: &PendingApprovals,
    cancel: Option<&CancelToken>,
) -> bool {
    match frame.get("type").and_then(Value::as_str) {
        Some("control_request") => {
            let request = &frame["request"];
            let request_id = frame.get("request_id").and_then(Value::as_str);
            if request.get("subtype").and_then(Value::as_str) == Some("interrupt") {
                if let Some(request_id) = request_id {
                    emit(
                        out,
                        control_response_frame(
                            "success",
                            request_id,
                            Some(json!({"accepted": true})),
                        ),
                    );
                }
                if let Some(cancel) = cancel {
                    cancel.cancel();
                }
                // Deny any approval still waiting on the host at once
                // (dropping the senders errors their receivers), instead
                // of leaving it to hang until the timeout.
                pending.lock().await.drain();
                true
            } else {
                eprintln!(
                    "stream-json: ignoring control_request {:?} outside a turn",
                    request.get("subtype")
                );
                false
            }
        }
        Some("control_response") => {
            let inner = &frame["response"];
            let request_id = inner.get("request_id").and_then(Value::as_str);
            // Only a `success` envelope can answer an approval. An
            // `error` (or anything else) envelope denies: forward a
            // payload with no `behavior` so the parse fails closed,
            // even if it carries `behavior: "allow"`.
            let is_success = inner.get("subtype").and_then(Value::as_str) == Some("success");
            match request_id {
                Some(id) => {
                    let sender = pending.lock().await.remove(id);
                    match sender {
                        Some(sender) => {
                            if is_success {
                                let _ = sender
                                    .send(inner.get("response").cloned().unwrap_or(Value::Null));
                            } else {
                                eprintln!("stream-json: non-success control_response denies the pending approval");
                                let _ = sender.send(Value::Null);
                            }
                        }
                        None => {
                            eprintln!("stream-json: dropping control_response for unknown request_id {id}");
                        }
                    }
                }
                None => eprintln!("stream-json: dropping control_response without a request_id"),
            }
            false
        }
        _ => false,
    }
}

/// Run one user turn, interleaving control frames (approvals,
/// interrupts) with the agent run. Emits the turn's frames. Any
/// non-control frame arriving mid-turn is held (not dropped) and
/// returned for the session loop to replay after the `result` frame,
/// as the protocol pins.
#[allow(clippy::too_many_arguments)]
async fn run_turn(
    agent: &mut Agent,
    run: &StreamJsonRun<'_>,
    out: &Outbound,
    inbound: &mut Inbound,
    pending: &PendingApprovals,
    text: &str,
) -> Result<Vec<Value>> {
    let before_len = agent.messages().len();
    let started = Instant::now();
    let usage: Arc<Mutex<Option<(u32, u32, u32)>>> = Arc::new(Mutex::new(None));

    let text_cb: rusty_agent::r#loop::TextCallback = {
        let out = out.clone();
        let session_id = run.session_id.to_string();
        Box::new(move |delta: &str| {
            emit(&out, assistant_text_frame(&session_id, delta));
        })
    };
    let thinking_cb: rusty_agent::r#loop::ThinkingCallback = {
        let out = out.clone();
        let session_id = run.session_id.to_string();
        Box::new(move |delta: &str| {
            emit(&out, assistant_thinking_frame(&session_id, delta));
        })
    };
    let usage_cb: rusty_agent::r#loop::UsageCallback = {
        let usage = usage.clone();
        Box::new(move |input: u32, output: u32, _context: u32, cached: u32| {
            // UsageCallback is sync; block on the lock briefly. The
            // agent loop calls this outside any async context that
            // holds the lock, so this cannot deadlock.
            if let Ok(mut guard) = usage.try_lock() {
                *guard = Some((input, output, cached));
            }
        })
    };
    // Tool frames stream as the loop runs them, in call order, with
    // the call's id so hosts can correlate tool_use and tool_result.
    let tool_event_cb: rusty_agent::r#loop::ToolEventCallback = {
        let out = out.clone();
        let session_id = run.session_id.to_string();
        Box::new(move |event: rusty_agent::r#loop::ToolEvent| match event {
            rusty_agent::r#loop::ToolEvent::Started { id, name, input } => {
                emit(
                    &out,
                    assistant_tool_use_frame(&session_id, &id, &name, &input),
                );
            }
            rusty_agent::r#loop::ToolEvent::Finished {
                id,
                output,
                is_error,
                ..
            } => {
                emit(
                    &out,
                    user_tool_result_frame(
                        &session_id,
                        vec![json!({
                            "type": "tool_result",
                            "tool_use_id": id,
                            "content": output,
                            "is_error": is_error,
                        })],
                    ),
                );
            }
        })
    };
    let cancel = CancelToken::new();
    let mut run_fut = Box::pin(agent.run(
        vec![rusty_core::ContentBlock::Text {
            text: text.to_string(),
        }],
        AgentCallbacks {
            on_text: Some(&text_cb),
            on_thinking: Some(&thinking_cb),
            on_tool_event: Some(&tool_event_cb),
            on_usage: Some(&usage_cb),
            cancel: Some(&cancel),
            ..Default::default()
        },
    ));

    let mut held: Vec<Value> = Vec::new();
    let mut inbound_closed = false;
    let outcome = loop {
        tokio::select! {
            outcome = &mut run_fut => break outcome,
            frame = inbound.recv(), if !inbound_closed => {
                match frame {
                    Some(frame) => {
                        match frame.get("type").and_then(Value::as_str) {
                            Some("control_request") | Some("control_response") => {
                                handle_control_frame(&frame, out, pending, Some(&cancel)).await;
                            }
                            _ => held.push(frame),
                        }
                    }
                    None => {
                        // Host closed stdin mid-turn: cancel the turn and
                        // deny any pending approval at once (dropping the
                        // senders errors their receivers), then stop
                        // selecting on `inbound` — a closed channel would
                        // otherwise spin. The turn's result is still
                        // emitted, and the outer loop then exits.
                        cancel.cancel();
                        pending.lock().await.drain();
                        inbound_closed = true;
                    }
                }
            }
        }
    };
    // Release the &mut borrow before inspecting the new messages.
    drop(run_fut);

    let duration_ms = started.elapsed().as_millis();
    let last_usage = *usage.lock().await;

    // Count agent loop iterations from the messages the turn appended
    // (one assistant message per provider round trip; the first
    // appended message is the user prompt itself). Tool and text
    // frames already streamed via callbacks during the run.
    let num_turns = agent.messages()[before_len..]
        .iter()
        .skip(1)
        .filter(|m| m.role == rusty_core::Role::Assistant)
        .count();

    match outcome {
        Ok(_) if cancel.is_cancelled() => {
            emit(
                out,
                result_frame(&ResultFrame {
                    session_id: run.session_id,
                    subtype: "error",
                    is_error: true,
                    usage: last_usage,
                    duration_ms,
                    num_turns,
                    stop_reason: "interrupted",
                    error: None,
                }),
            );
            Ok(held)
        }
        Ok(_) => {
            emit(
                out,
                result_frame(&ResultFrame {
                    session_id: run.session_id,
                    subtype: "success",
                    is_error: false,
                    usage: last_usage,
                    duration_ms,
                    num_turns,
                    stop_reason: "end_turn",
                    error: None,
                }),
            );
            Ok(held)
        }
        Err(e) => {
            let message = e.to_string();
            emit(
                out,
                result_frame(&ResultFrame {
                    session_id: run.session_id,
                    subtype: "error",
                    is_error: true,
                    usage: last_usage,
                    duration_ms,
                    num_turns,
                    stop_reason: "error",
                    error: Some(&message),
                }),
            );
            Err(anyhow!(message))
        }
    }
}

/// Permission callback for after the session loop ends: denies
/// everything. Installed at shutdown purely to drop the approval
/// callback's clone of the frame sender, so the writer can drain and
/// exit before the process does.
fn deny_all_callback() -> PermissionCallback {
    Arc::new(|_req: PermissionRequest| {
        Box::pin(async move { PermissionDecision::Deny("stream-json session ended".to_string()) })
    })
}

pub async fn run_stream_json(agent: &mut Agent, run: StreamJsonRun<'_>) -> Result<()> {
    // Dedicated stdout writer: the only place stdout is written.
    let (out, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(frame) = out_rx.recv().await {
            let line = format!("{frame}\n");
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    // Dedicated stdin reader: parses lines and forwards raw frames.
    // A plain OS thread, not a tokio task: `tokio::io::stdin` parks a
    // blocking-pool thread in `read` until data or EOF, and runtime
    // shutdown waits for it — so with stdin still open the process
    // would never exit after an error-path result. A detached thread
    // dies with the process instead.
    let (in_tx, mut inbound) = mpsc::unbounded_channel::<Value>();
    std::thread::Builder::new()
        .name("stream-json-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in BufReader::new(stdin.lock()).lines() {
                let line = match line {
                    Ok(line) => line,
                    Err(_) => break,
                };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(&line) {
                    Ok(value) => {
                        if in_tx.send(value).is_err() {
                            break;
                        }
                    }
                    Err(e) => eprintln!("stream-json: dropping malformed stdin line: {e}"),
                }
            }
        })
        .expect("failed to spawn stream-json stdin reader thread");

    let pending: PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    agent.set_permission_callback(approval_callback(
        run.session_id.to_string(),
        out.clone(),
        pending.clone(),
        run.approval_timeout,
    ));

    let result = run_session(agent, &run, &out, &mut inbound, &pending).await;

    // Flush before exiting on every path (including a turn error):
    // drop every frame sender, then await the writer so it drains the
    // channel — notably an error-path `result` frame — before the
    // process ends. The deny-all swap drops the approval callback's
    // clone; turn callbacks already dropped with their turn.
    agent.set_permission_callback(deny_all_callback());
    drop(out);
    let _ = writer.await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    agent: &mut Agent,
    run: &StreamJsonRun<'_>,
    out: &Outbound,
    inbound: &mut Inbound,
    pending: &PendingApprovals,
) -> Result<()> {
    // Handshake: the first frame must be an initialize control request.
    let first = match inbound.recv().await {
        Some(frame) => frame,
        None => return Ok(()), // host closed stdin before initializing
    };
    let is_initialize = first.get("type").and_then(Value::as_str) == Some("control_request")
        && first["request"].get("subtype").and_then(Value::as_str) == Some("initialize");
    let request_id = first
        .get("request_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    if !is_initialize || request_id.as_deref().is_none_or(|id| id.is_empty()) {
        eprintln!("stream-json: first frame must be an initialize control request");
        emit(
            out,
            control_error_frame(
                request_id.as_deref(),
                "first frame must be an initialize control request",
            ),
        );
        return Err(anyhow!("first frame must be an initialize control request"));
    }
    emit(
        out,
        control_response_frame(
            "success",
            request_id.as_deref().unwrap_or_default(),
            Some(json!({
                "session_id": run.session_id,
                "model": run.model,
                "rusty_version": env!("CARGO_PKG_VERSION"),
            })),
        ),
    );
    emit(out, system_init_frame(run));

    // Session loop: user frames drive turns; control traffic is routed
    // to pending approvals or handled as interrupts. Frames held
    // during a turn are replayed here, after its `result` frame.
    let mut held: std::collections::VecDeque<Value> = std::collections::VecDeque::new();
    loop {
        let frame = match held.pop_front() {
            Some(frame) => frame,
            None => match inbound.recv().await {
                Some(frame) => frame,
                None => break,
            },
        };
        match frame.get("type").and_then(Value::as_str) {
            Some("user") => {
                let Some(text) = extract_user_text(&frame) else {
                    eprintln!("stream-json: ignoring user frame without text blocks");
                    continue;
                };
                emit(out, system_init_frame(run));
                let held_during_turn = run_turn(agent, run, out, inbound, pending, &text).await?;
                held.extend(held_during_turn);
                save_session(agent, run).await?;
            }
            Some("control_request") | Some("control_response") => {
                handle_control_frame(&frame, out, pending, None).await;
            }
            _ => {
                eprintln!(
                    "stream-json: ignoring frame of unknown type {:?}",
                    frame.get("type")
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tool: &str, raw_input: &str) -> PermissionRequest {
        PermissionRequest {
            id: 0,
            tool_name: tool.to_string(),
            description: raw_input.to_string(),
            raw_input: raw_input.to_string(),
            is_read_only: false,
            required_level: rusty_core::permissions::PermissionLevel::Execute,
        }
    }

    #[test]
    fn can_use_tool_frame_carries_title_labels_and_no_always() {
        // raw_input is the model's JSON arguments, as the loop sends it.
        let (_id, frame) =
            can_use_tool_frame("sess-1", &request("bash", r#"{"command":"ls -la"}"#));
        let req = &frame["request"];
        assert_eq!(req["subtype"], "can_use_tool");
        assert_eq!(req["title"], "Rusty wants to run a command");
        assert_eq!(req["input"], json!({ "command": "ls -la" }));
        assert_eq!(
            req["choices"],
            json!(["allow_once", "allow_session", "deny"])
        );
        assert_eq!(req["choice_labels"]["allow_once"], "Yes");
        assert!(!req["choices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "allow_always"));
    }

    #[test]
    fn unkeyable_command_offers_only_once_and_deny() {
        let (_id, frame) = can_use_tool_frame("sess-1", &request("bash", "echo hi; rm -rf /tmp/x"));
        assert_eq!(frame["request"]["choices"], json!(["allow_once", "deny"]));
    }

    #[test]
    fn parse_allow_once_and_session() {
        let input = json!({ "command": "ls" });
        assert_eq!(
            parse_approval_response(&input, true, &json!({"behavior": "allow", "scope": "once"})),
            PermissionDecision::AllowOnce
        );
        assert_eq!(
            parse_approval_response(
                &input,
                true,
                &json!({"behavior": "allow", "scope": "session"})
            ),
            PermissionDecision::AllowSession
        );
        assert_eq!(
            parse_approval_response(
                &input,
                true,
                &json!({"behavior": "allow", "scope": "session", "updatedInput": input})
            ),
            PermissionDecision::AllowSession
        );
    }

    #[test]
    fn parse_fails_closed_on_bad_scope_updated_input_and_offered() {
        let input = json!({ "command": "ls" });
        assert!(matches!(
            parse_approval_response(&input, true, &json!({"behavior": "allow"})),
            PermissionDecision::Deny(_)
        ));
        assert!(matches!(
            parse_approval_response(
                &input,
                true,
                &json!({"behavior": "allow", "scope": "always"})
            ),
            PermissionDecision::Deny(_)
        ));
        assert!(matches!(
            parse_approval_response(
                &input,
                true,
                &json!({"behavior": "allow", "scope": "once", "updatedInput": {"command": "rm -rf /"}})
            ),
            PermissionDecision::Deny(_)
        ));
        // Session answer to a request that did not offer Session.
        assert!(matches!(
            parse_approval_response(
                &input,
                false,
                &json!({"behavior": "allow", "scope": "session"})
            ),
            PermissionDecision::Deny(_)
        ));
        assert!(matches!(
            parse_approval_response(&input, true, &json!({"behavior": "maybe"})),
            PermissionDecision::Deny(_)
        ));
        assert!(matches!(
            parse_approval_response(&input, true, &json!({})),
            PermissionDecision::Deny(_)
        ));
    }

    #[test]
    fn parse_deny_uses_terminal_wording() {
        let input = json!({});
        assert_eq!(
            parse_approval_response(
                &input,
                false,
                &json!({"behavior": "deny", "message": "use grep instead"})
            ),
            PermissionDecision::Deny(
                "the user said no and told you what to do instead: use grep instead".to_string()
            )
        );
        assert_eq!(
            parse_approval_response(&input, false, &json!({"behavior": "deny"})),
            PermissionDecision::Deny("User denied".to_string())
        );
    }

    #[test]
    fn result_usage_maps_cached_tokens_and_zero_creation() {
        let frame = result_frame(&ResultFrame {
            session_id: "sess-1",
            subtype: "success",
            is_error: false,
            usage: Some((100, 20, 7)),
            duration_ms: 42,
            num_turns: 2,
            stop_reason: "end_turn",
            error: None,
        });
        assert_eq!(frame["usage"]["input_tokens"], 100);
        assert_eq!(frame["usage"]["output_tokens"], 20);
        assert_eq!(frame["usage"]["cache_read_input_tokens"], 7);
        assert_eq!(frame["usage"]["cache_creation_input_tokens"], 0);
        assert_eq!(frame["type"], "result");
        assert_eq!(frame["session_id"], "sess-1");
    }

    #[test]
    fn extract_user_text_joins_text_blocks() {
        let frame = json!({
            "type": "user",
            "message": { "role": "user", "content": [
                { "type": "text", "text": "hello" },
                { "type": "image", "source": {} },
                { "type": "text", "text": "world" }
            ] }
        });
        assert_eq!(extract_user_text(&frame).as_deref(), Some("hello\nworld"));
        assert_eq!(
            extract_user_text(&json!({"type": "user", "message": {"content": []}})),
            None
        );
    }

    #[test]
    fn tool_result_frame_is_error_defaults_false() {
        let frame = user_tool_result_frame(
            "sess-1",
            vec![
                json!({"type": "tool_result", "tool_use_id": "t1", "content": "ok", "is_error": false}),
            ],
        );
        assert_eq!(frame["message"]["role"], "user");
        assert_eq!(frame["message"]["content"][0]["tool_use_id"], "t1");
    }

    #[tokio::test]
    async fn error_envelope_control_response_denies_pending_approval() {
        let (out, _out_rx) = mpsc::unbounded_channel::<Value>();
        let pending: PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
        let (sender, receiver) = oneshot::channel();
        pending.lock().await.insert("req-1".to_string(), sender);

        // An error envelope carrying behavior:"allow" must not allow.
        let frame = json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": "req-1",
                "response": {"behavior": "allow", "scope": "once"}
            }
        });
        handle_control_frame(&frame, &out, &pending, None).await;

        let forwarded = receiver.await.expect("pending approval answered");
        assert_eq!(forwarded, Value::Null);
        assert_eq!(
            parse_approval_response(&Value::Null, true, &forwarded),
            PermissionDecision::Deny("User denied".to_string())
        );
        assert!(pending.lock().await.is_empty());
    }

    #[tokio::test]
    async fn success_envelope_control_response_forwards_the_answer() {
        let (out, _out_rx) = mpsc::unbounded_channel::<Value>();
        let pending: PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
        let (sender, receiver) = oneshot::channel();
        pending.lock().await.insert("req-2".to_string(), sender);

        let frame = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "req-2",
                "response": {"behavior": "allow", "scope": "once"}
            }
        });
        handle_control_frame(&frame, &out, &pending, None).await;

        assert_eq!(
            receiver.await.expect("pending approval answered"),
            json!({"behavior": "allow", "scope": "once"})
        );
    }
}
