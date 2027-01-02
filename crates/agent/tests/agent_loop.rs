// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integration tests for `Agent::run`, driven by a scripted fake provider.

use async_trait::async_trait;
use futures::Stream;
use rusty_agent::{parse_plan_answer, plan_to_tasks, Agent, AgentCallbacks, PlanAnswer, QuestionCallback};
use rusty_core::task::TaskRegistry;
use rusty_core::{
    Config, ContentBlock, Message, PermissionLevel, PermissionMode, Role, RustyError,
};
use rusty_provider::{LlmProvider, MessageRequest, MessageResponse, StreamEvent};
use rusty_tools::{Tool, ToolContext, ToolResult};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

struct FakeProvider {
    model: String,
    script: Mutex<VecDeque<Vec<StreamEvent>>>,
    requests: Arc<Mutex<Vec<MessageRequest>>>,
}

impl FakeProvider {
    fn new(script: Vec<Vec<StreamEvent>>) -> (Arc<Self>, Arc<Mutex<Vec<MessageRequest>>>) {
        Self::named("fake-model", script)
    }

    /// A fake provider reporting a custom `model()` name.
    fn named(
        model: &str,
        script: Vec<Vec<StreamEvent>>,
    ) -> (Arc<Self>, Arc<Mutex<Vec<MessageRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let p = Arc::new(Self {
            model: model.to_string(),
            script: Mutex::new(script.into()),
            requests: requests.clone(),
        });
        (p, requests)
    }
}

#[async_trait]
impl LlmProvider for FakeProvider {
    fn name(&self) -> &str {
        "fake"
    }
    fn model(&self) -> &str {
        &self.model
    }
    async fn create_message(&self, r: MessageRequest) -> Result<MessageResponse, RustyError> {
        self.requests.lock().unwrap().push(r);
        Ok(MessageResponse {
            content: vec![ContentBlock::Text { text: "run the tests".into() }],
            usage: Default::default(),
            stop_reason: Some("end_turn".into()),
        })
    }
    async fn create_message_stream(
        &self,
        request: MessageRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, RustyError>> + Send>>, RustyError>
    {
        let n = {
            let mut reqs = self.requests.lock().unwrap();
            reqs.push(request);
            reqs.len()
        };
        let events = self.script.lock().unwrap().pop_front().unwrap_or_else(|| {
            panic!("FakeProvider script exhausted: unexpected extra API call #{n}")
        });
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

struct FakeTool {
    name: &'static str,
    level: PermissionLevel,
    inputs: Arc<Mutex<Vec<Value>>>,
    /// Optional side effect run on execute.
    on_exec: Option<Box<dyn Fn() + Send + Sync>>,
    /// When true, execute returns an error result.
    fail: bool,
}

impl FakeTool {
    fn new(name: &'static str, level: PermissionLevel) -> (Box<dyn Tool>, Arc<Mutex<Vec<Value>>>) {
        let inputs = Arc::new(Mutex::new(Vec::new()));
        (
            Box::new(Self { name, level, inputs: inputs.clone(), on_exec: None, fail: false }),
            inputs,
        )
    }

    fn failing(name: &'static str, level: PermissionLevel) -> Box<dyn Tool> {
        Box::new(Self { name, level, inputs: Arc::default(), on_exec: None, fail: true })
    }
}

#[async_trait]
impl Tool for FakeTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "fake tool"
    }
    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    fn permission_level(&self) -> PermissionLevel {
        self.level
    }
    async fn execute(&self, input: Value, _ctx: &ToolContext) -> Result<ToolResult, RustyError> {
        self.inputs.lock().unwrap().push(input);
        if let Some(f) = &self.on_exec {
            f();
        }
        if self.fail {
            return Ok(ToolResult::error("boom"));
        }
        Ok(ToolResult::success("ok"))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn text(t: &str, stop: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta(t.to_string()),
        StreamEvent::Done { stop_reason: Some(stop.to_string()) },
    ]
}

fn end(t: &str) -> Vec<StreamEvent> {
    text(t, "end_turn")
}

fn call(name: &str, args: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::ToolCallDelta {
            index: 0,
            id: Some("call_1".into()),
            name: Some(name.into()),
            arguments_delta: args.to_string(),
        },
        StreamEvent::Done { stop_reason: Some("tool_calls".into()) },
    ]
}

fn make_agent(provider: Arc<FakeProvider>, tools: Vec<Box<dyn Tool>>) -> Agent {
    let mut agent = Agent::new(
        provider,
        tools,
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::BypassPermissions);
    agent
}

async fn run(agent: &mut Agent) -> Result<String, RustyError> {
    agent
        .run(vec![ContentBlock::Text { text: "go".into() }], AgentCallbacks::default())
        .await
}

fn user_texts(req: &MessageRequest) -> Vec<String> {
    req.messages
        .iter()
        .filter(|m| m.role == Role::User)
        .map(Message::get_all_text)
        .collect()
}

fn count_user_msgs_containing(req: &MessageRequest, needle: &str) -> usize {
    user_texts(req).iter().filter(|t| t.contains(needle)).count()
}

fn tool_results(req: &MessageRequest) -> Vec<(String, Option<bool>)> {
    req.messages
        .iter()
        .flat_map(|m| m.content_blocks().to_vec())
        .filter_map(|b| match b {
            ContentBlock::ToolResult { content, is_error, .. } => Some((content, is_error)),
            _ => None,
        })
        .collect()
}

const NUDGE: &str = "continue now";

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

#[tokio::test]
async fn s1_plain_text_answer_ends_after_one_call() {
    let (p, reqs) = FakeProvider::new(vec![end("Hello there.")]);
    let mut agent = make_agent(p, vec![]);
    assert_eq!(run(&mut agent).await.unwrap(), "Hello there.");
    assert_eq!(reqs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn s2_write_tool_then_text_gets_nudged() {
    let (p, reqs) = FakeProvider::new(vec![
        call("fake_write", "{\"path\":\"a\"}"),
        end("Done."),
        end("Confirmed complete."),
    ]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    assert_eq!(run(&mut agent).await.unwrap(), "Confirmed complete.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(inputs.lock().unwrap().as_slice(), &[json!({"path": "a"})]);
    assert_eq!(count_user_msgs_containing(&reqs[1], NUDGE), 0);
    assert_eq!(count_user_msgs_containing(&reqs[2], NUDGE), 1);
}

#[tokio::test]
async fn s3_readonly_tool_then_announced_work_nudges() {
    let (p, reqs) = FakeProvider::new(vec![
        call("fake_read", "{}"),
        end("Now let me update the tests:"),
        end("All done."),
    ]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    assert_eq!(run(&mut agent).await.unwrap(), "All done.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(count_user_msgs_containing(&reqs[2], NUDGE), 1);
}

#[tokio::test]
async fn s4_readonly_tool_then_completion_text_no_nudge() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_read", "{}"), end("All changes are complete.")]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    assert_eq!(run(&mut agent).await.unwrap(), "All changes are complete.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(count_user_msgs_containing(&reqs[1], NUDGE), 0);
}

#[tokio::test]
async fn s5_nudge_cap_is_three() {
    // Each cycle: write tool call, then a stop with text. Cap = 3 nudges, so the
    // 4th stop terminates: 4 cycles = 8 calls.
    let mut script = Vec::new();
    for i in 0..4 {
        script.push(call("fake_write", &format!("{{\"n\":{i}}}")));
        script.push(end(&format!("stopped {i}")));
    }
    let (p, reqs) = FakeProvider::new(script);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    assert_eq!(run(&mut agent).await.unwrap(), "stopped 3");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 8);
    assert_eq!(inputs.lock().unwrap().len(), 4);
    let last = reqs.last().unwrap();
    assert_eq!(count_user_msgs_containing(last, NUDGE), 3);
}

#[tokio::test]
async fn s6_empty_response_retried_once_then_text() {
    let (p, reqs) = FakeProvider::new(vec![
        vec![StreamEvent::Done { stop_reason: Some("end_turn".into()) }],
        end("Recovered."),
    ]);
    let mut agent = make_agent(p, vec![]);
    assert_eq!(run(&mut agent).await.unwrap(), "Recovered.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(count_user_msgs_containing(&reqs[0], "Your last response was empty"), 0);
    assert_eq!(count_user_msgs_containing(&reqs[1], "Your last response was empty"), 1);
}

#[tokio::test]
async fn s6b_empty_response_cap() {
    let empty = || vec![StreamEvent::Done { stop_reason: Some("end_turn".into()) }];
    let (p, reqs) = FakeProvider::new(vec![empty(), empty(), empty()]);
    let mut agent = make_agent(p, vec![]);
    assert_eq!(run(&mut agent).await.unwrap(), "");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3); // 1 + MAX_EMPTY_RESPONSE_RETRIES
    assert_eq!(count_user_msgs_containing(&reqs[2], "Your last response was empty"), 2);
}

#[tokio::test]
async fn s7_max_tokens_truncation_continues() {
    let (p, reqs) = FakeProvider::new(vec![text("Hello wor", "max_tokens"), end("ld.")]);
    let mut agent = make_agent(p, vec![]);
    assert_eq!(run(&mut agent).await.unwrap(), "Hello world.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(count_user_msgs_containing(&reqs[1], "cut off by the output token limit"), 1);
}

#[tokio::test]
async fn s8_malformed_args_not_executed() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_read", "{\"path\": "), end("Finished.")]);
    let (r, inputs) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    assert_eq!(run(&mut agent).await.unwrap(), "Finished.");
    assert!(inputs.lock().unwrap().is_empty(), "tool must not run on invalid JSON");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let results = tool_results(&reqs[1]);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].1, Some(true));
    assert!(results[0].0.contains("Invalid JSON arguments"), "got: {}", results[0].0);
}

#[tokio::test]
async fn s8b_empty_args_execute_with_empty_object() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_read", ""), end("Finished.")]);
    let (r, inputs) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    assert_eq!(run(&mut agent).await.unwrap(), "Finished.");
    assert_eq!(inputs.lock().unwrap().as_slice(), &[json!({})]);
    assert_eq!(reqs.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn s9_question_after_write_is_not_nudged() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_write", "{}"), end("I made the edit. Should I proceed?")]);
    let (w, _) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    assert_eq!(run(&mut agent).await.unwrap(), "I made the edit. Should I proceed?");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(count_user_msgs_containing(&reqs[1], NUDGE), 0);
}

#[tokio::test]
async fn s10_stream_error_returns_err() {
    let (p, reqs) = FakeProvider::new(vec![vec![
        StreamEvent::TextDelta("partial".into()),
        StreamEvent::Error("boom".into()),
    ]]);
    let mut agent = make_agent(p, vec![]);
    let err = run(&mut agent).await.unwrap_err();
    assert!(err.to_string().contains("boom"), "got: {err}");
    assert_eq!(reqs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn s11_tool_use_stop_reason_without_calls_behaves_like_end_turn() {
    // Consistent with scenario 2: write, then stop(tool_use) text -> nudge.
    let (p, reqs) = FakeProvider::new(vec![
        call("fake_write", "{}"),
        text("Done.", "tool_use"),
        text("Confirmed complete.", "tool_use"),
    ]);
    let (w, _) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    assert_eq!(run(&mut agent).await.unwrap(), "Confirmed complete.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(count_user_msgs_containing(&reqs[2], NUDGE), 1);
}

#[tokio::test]
async fn s11b_tool_use_stop_reason_completion_text_no_nudge() {
    // Consistent with scenario 4.
    let (p, reqs) = FakeProvider::new(vec![call("fake_read", "{}"), text("All changes are complete.", "tool_use")]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    assert_eq!(run(&mut agent).await.unwrap(), "All changes are complete.");
    assert_eq!(reqs.lock().unwrap().len(), 2);
}

fn registry_agent(
    script: Vec<Vec<StreamEvent>>,
    tools: Vec<Box<dyn Tool>>,
    reg: Arc<TaskRegistry>,
) -> (Agent, Arc<Mutex<Vec<MessageRequest>>>) {
    let (p, reqs) = FakeProvider::new(script);
    let mut agent = make_agent(p, tools);
    agent.set_task_registry(reg, "s1".to_string());
    (agent, reqs)
}

#[tokio::test]
async fn s12_all_tasks_done_suppresses_nudge() {
    let dir = tempfile::TempDir::new().unwrap();
    let reg = Arc::new(TaskRegistry::open(&dir.path().join("t.db")).unwrap());
    reg.create("s1", "only task", None, None).unwrap();
    reg.done("s1", "T1", None).unwrap();
    let (w, _) = FakeTool::new("fake_write", PermissionLevel::Write);
    let (mut agent, reqs) = registry_agent(vec![call("fake_write", "{}"), end("Done.")], vec![w], reg);
    assert_eq!(run(&mut agent).await.unwrap(), "Done.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(count_user_msgs_containing(&reqs[1], NUDGE), 0);
}

#[tokio::test]
async fn s12b_incomplete_task_reenters_until_completed() {
    let dir = tempfile::TempDir::new().unwrap();
    let reg = Arc::new(TaskRegistry::open(&dir.path().join("t.db")).unwrap());
    reg.create("s1", "finish the thing", None, None).unwrap();
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let reg2 = reg.clone();
    let finisher: Box<dyn Tool> = Box::new(FakeTool {
        name: "finish_task",
        level: PermissionLevel::ReadOnly,
        inputs,
        fail: false,
        on_exec: Some(Box::new(move || {
            reg2.done("s1", "T1", None).unwrap();
        })),
    });
    let (mut agent, reqs) = registry_agent(
        vec![end("Working on it."), call("finish_task", "{}"), end("All finished.")],
        vec![finisher],
        reg,
    );
    assert_eq!(run(&mut agent).await.unwrap(), "All finished.");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(count_user_msgs_containing(&reqs[0], "You are about to finish"), 0);
    assert_eq!(count_user_msgs_containing(&reqs[1], "You are about to finish"), 1);
    assert_eq!(count_user_msgs_containing(&reqs[1], "finish the thing"), 1);
}

#[tokio::test]
async fn s12c_task_gate_cap() {
    let dir = tempfile::TempDir::new().unwrap();
    let reg = Arc::new(TaskRegistry::open(&dir.path().join("t.db")).unwrap());
    reg.create("s1", "never done", None, None).unwrap();
    // MAX_TASK_GATE_REENTRIES = 6, so the 7th stop is allowed.
    let script = (0..7).map(|i| end(&format!("stop {i}"))).collect();
    let (mut agent, reqs) = registry_agent(script, vec![], reg);
    assert_eq!(run(&mut agent).await.unwrap(), "stop 6");
    assert_eq!(reqs.lock().unwrap().len(), 7);
}

// ---------------------------------------------------------------------------
// Plan mode: never left implicitly, so the user can review the plan.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn p1_plan_mode_blocks_writes_and_stops_after_two_blocked_turns() {
    let (p, reqs) = FakeProvider::new(vec![
        call("fake_write", "{\"path\":\"a\"}"),
        call("fake_write", "{\"path\":\"b\"}"),
    ]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    agent.enter_plan_mode();
    let out = run(&mut agent).await.unwrap();
    assert!(out.starts_with("Stopped: still in plan mode"), "got {out:?}");
    assert_eq!(reqs.lock().unwrap().len(), 2);
    assert!(inputs.lock().unwrap().is_empty(), "write tool ran in plan mode");
    assert!(agent.is_planning(), "plan mode was left without exit_plan_mode");
}

#[tokio::test]
async fn p2_plan_mode_stays_on_after_a_single_blocked_write() {
    let (p, reqs) = FakeProvider::new(vec![
        call("fake_write", "{\"path\":\"a\"}"),
        end("Here is the plan."),
    ]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    agent.enter_plan_mode();
    assert_eq!(run(&mut agent).await.unwrap(), "Here is the plan.");
    assert_eq!(reqs.lock().unwrap().len(), 2);
    assert!(inputs.lock().unwrap().is_empty());
    assert!(agent.is_planning());
}

#[tokio::test]
async fn p3_non_consecutive_plan_blocks_do_not_stop_the_run() {
    let (p, reqs) = FakeProvider::new(vec![
        call("fake_write", "{\"path\":\"a\"}"),
        call("fake_read", "{\"path\":\"a\"}"),
        call("fake_write", "{\"path\":\"b\"}"),
        end("Here is the plan."),
    ]);
    let (w, w_inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let (r, r_inputs) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![w, r]);
    agent.enter_plan_mode();
    assert_eq!(run(&mut agent).await.unwrap(), "Here is the plan.");
    assert_eq!(reqs.lock().unwrap().len(), 4);
    assert!(w_inputs.lock().unwrap().is_empty());
    assert_eq!(r_inputs.lock().unwrap().len(), 1);
    assert!(agent.is_planning());
}

// ---------------------------------------------------------------------------
// Fast-model routing and per-turn thinking budgets
// ---------------------------------------------------------------------------

const FAST: &str = "fast-model-x";

fn seed_history(agent: &mut Agent) {
    for i in 0..30 {
        let m = if i % 2 == 0 {
            Message::user(format!("question {i}"))
        } else {
            Message::assistant(format!("answer {i}"))
        };
        agent.messages_mut().push(m);
    }
}

#[tokio::test]
async fn f1_forced_compaction_goes_to_fast_provider_with_fast_model_name() {
    let (main, main_reqs) = FakeProvider::new(vec![]);
    let (fast, fast_reqs) = FakeProvider::named(FAST, vec![end("summary of the work")]);
    let mut agent = make_agent(main, vec![]);
    agent.set_fast_provider(Some(fast));
    seed_history(&mut agent);
    assert!(agent.compact().await.unwrap());
    assert!(main_reqs.lock().unwrap().is_empty());
    let fast_reqs = fast_reqs.lock().unwrap();
    assert_eq!(fast_reqs.len(), 1);
    assert_eq!(fast_reqs[0].model, FAST);
    assert_eq!(fast_reqs[0].thinking_budget, None);
}

#[tokio::test]
async fn f2_suggestion_goes_to_fast_provider_with_fast_model_name() {
    let (main, main_reqs) = FakeProvider::new(vec![end("Done.")]);
    let (fast, fast_reqs) = FakeProvider::named(FAST, vec![]);
    let mut agent = make_agent(main, vec![]);
    agent.set_fast_provider(Some(fast));
    run(&mut agent).await.unwrap();
    assert_eq!(main_reqs.lock().unwrap().len(), 1);
    let suggestion = agent.generate_followup_suggestion().await;
    assert_eq!(suggestion.as_deref(), Some("run the tests"));
    // Main provider saw only the main turn.
    assert_eq!(main_reqs.lock().unwrap().len(), 1);
    let fast_reqs = fast_reqs.lock().unwrap();
    assert_eq!(fast_reqs.len(), 1);
    assert_eq!(fast_reqs[0].model, FAST);
    assert_eq!(fast_reqs[0].thinking_budget, None);
}

#[tokio::test]
async fn f3_main_turns_stay_on_main_provider_and_model() {
    let (main, main_reqs) = FakeProvider::new(vec![call("fake_read", "{}"), end("All changes are complete.")]);
    let (fast, fast_reqs) = FakeProvider::named(FAST, vec![]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(main, vec![r]);
    agent.set_fast_provider(Some(fast));
    run(&mut agent).await.unwrap();
    let main_reqs = main_reqs.lock().unwrap();
    assert_eq!(main_reqs.len(), 2);
    assert!(main_reqs.iter().all(|r| r.model == Config::default().model));
    assert!(fast_reqs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn f4_without_fast_provider_background_calls_fall_back_to_main() {
    let (main, main_reqs) = FakeProvider::new(vec![end("Done."), end("summary of the work")]);
    let mut agent = make_agent(main, vec![]);
    run(&mut agent).await.unwrap();
    assert!(agent.generate_followup_suggestion().await.is_some());
    seed_history(&mut agent);
    assert!(agent.compact().await.unwrap());
    let reqs = main_reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].model, "fake-model");
    assert_eq!(reqs[2].model, "fake-model");
}

#[tokio::test]
async fn t1_thinking_budget_full_first_turn_minimal_after_success() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_read", "{}"), end("All changes are complete.")]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    agent.config_mut().thinking_budget = Some(8192);
    run(&mut agent).await.unwrap();
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs[0].thinking_budget, Some(8192));
    assert_eq!(reqs[1].thinking_budget, Some(1024));
    assert!(reqs[1].max_tokens > 1024);
}

#[tokio::test]
async fn t2_thinking_budget_full_after_error_tool_result() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_fail", "{}"), end("All changes are complete.")]);
    let mut agent = make_agent(p, vec![FakeTool::failing("fake_fail", PermissionLevel::ReadOnly)]);
    agent.config_mut().thinking_budget = Some(8192);
    run(&mut agent).await.unwrap();
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs[0].thinking_budget, Some(8192));
    assert_eq!(reqs[1].thinking_budget, Some(8192));
}

#[tokio::test]
async fn t3_thinking_budget_full_in_plan_mode_and_none_when_unconfigured() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_read", "{}"), end("Here is the plan.")]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    agent.config_mut().thinking_budget = Some(8192);
    agent.enter_plan_mode();
    run(&mut agent).await.unwrap();
    assert!(reqs.lock().unwrap().iter().all(|r| r.thinking_budget == Some(8192)));

    let (p, reqs) = FakeProvider::new(vec![call("fake_read", "{}"), end("All changes are complete.")]);
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![r]);
    run(&mut agent).await.unwrap();
    assert!(reqs.lock().unwrap().iter().all(|r| r.thinking_budget.is_none()));
}

// ---------------------------------------------------------------------------
// Read-only calls of write-level tools don't count as writes.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e1_explore_agent_call_does_not_trigger_write_nudge() {
    let (p, reqs) = FakeProvider::new(vec![
        call("agent", "{\"task\":\"look around\",\"subagent_type\":\"explore\"}"),
        end("Here is the summary."),
    ]);
    let (a, _inputs) = FakeTool::new("agent", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![a]);
    assert_eq!(run(&mut agent).await.unwrap(), "Here is the summary.");
    assert_eq!(reqs.lock().unwrap().len(), 2, "explore sub-agent call triggered a nudge");
}

#[tokio::test]
async fn e2_coder_agent_call_still_counts_as_write() {
    let (p, reqs) = FakeProvider::new(vec![
        call("agent", "{\"task\":\"edit\",\"subagent_type\":\"coder\"}"),
        end("Done."),
        end("Confirmed complete."),
    ]);
    let (a, _inputs) = FakeTool::new("agent", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![a]);
    assert_eq!(run(&mut agent).await.unwrap(), "Confirmed complete.");
    assert_eq!(reqs.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn e3_resumed_agent_call_counts_as_write_even_if_labelled_explore() {
    // A resume runs the stored sub-agent's original type, so the label can't be trusted.
    let (p, reqs) = FakeProvider::new(vec![
        call("agent", "{\"task\":\"go on\",\"subagent_type\":\"explore\",\"resume\":\"subagent-123\"}"),
        end("Done."),
        end("Confirmed complete."),
    ]);
    let (a, _inputs) = FakeTool::new("agent", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![a]);
    agent.enter_plan_mode();
    // In plan mode a Write-level call is blocked, proving it wasn't treated as read-only.
    let _ = run(&mut agent).await.unwrap();
    let reqs = reqs.lock().unwrap();
    let blocked = tool_results(&reqs[1]).iter().any(|(c, e)| *e == Some(true) && c.contains("Plan mode is read-only"));
    assert!(blocked, "resumed agent call was not blocked in plan mode");
}

// ---------------------------------------------------------------------------
// Speed and caching.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn c1_tool_definitions_are_sent_sorted_by_name() {
    let (p, reqs) = FakeProvider::new(vec![end("ok")]);
    let (z, _) = FakeTool::new("zeta_tool", PermissionLevel::ReadOnly);
    let (a, _) = FakeTool::new("alpha_tool", PermissionLevel::ReadOnly);
    let (m, _) = FakeTool::new("mid_tool", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![z, a, m]);
    run(&mut agent).await.unwrap();
    let names: Vec<String> = reqs.lock().unwrap()[0].tools.iter().map(|t| t.name.clone()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
}

/// Replies to `create_message` with a fixed text (for suggestion parsing).
struct ReplyProvider(&'static str);

#[async_trait]
impl LlmProvider for ReplyProvider {
    fn name(&self) -> &str {
        "reply"
    }
    fn model(&self) -> &str {
        "reply-model"
    }
    async fn create_message(&self, _r: MessageRequest) -> Result<MessageResponse, RustyError> {
        Ok(MessageResponse {
            content: vec![ContentBlock::Text { text: self.0.into() }],
            usage: Default::default(),
            stop_reason: Some("end_turn".into()),
        })
    }
    async fn create_message_stream(
        &self,
        _r: MessageRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, RustyError>> + Send>>, RustyError> {
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn c2_suggestion_strips_curly_quotes_without_panicking() {
    let (p, _) = FakeProvider::new(vec![end("Done.")]);
    let mut agent = make_agent(p, vec![]);
    run(&mut agent).await.unwrap();
    agent.set_fast_provider(Some(Arc::new(ReplyProvider("\u{201C}run the tests\u{201D}"))));
    assert_eq!(agent.generate_followup_suggestion().await.as_deref(), Some("run the tests"));
}

// ---------------------------------------------------------------------------
// Plan mode: one source of truth (PermissionMode::Plan) and an approval flow.
// ---------------------------------------------------------------------------

const PLAN: &str = "1. Add the foo module\n   - sketch the API\n2. Wire foo into main\n";

fn exit_call(plan: &str) -> Vec<StreamEvent> {
    call("exit_plan_mode", &json!({ "plan": plan }).to_string())
}

fn plan_tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(rusty_tools::plan_mode::EnterPlanModeTool),
        Box::new(rusty_tools::plan_mode::ExitPlanModeTool),
    ]
}

/// A question callback that replays scripted answers and records each (header, prompt).
fn scripted_questions(
    answers: Vec<&str>,
) -> (QuestionCallback, Arc<Mutex<Vec<(String, String)>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let answers = Arc::new(Mutex::new(
        answers.into_iter().map(String::from).collect::<VecDeque<_>>(),
    ));
    let asked_cb = asked.clone();
    let cb: QuestionCallback = Arc::new(move |header, prompt| {
        asked_cb.lock().unwrap().push((header.to_string(), prompt.to_string()));
        let answer = answers.lock().unwrap().pop_front().unwrap_or_default();
        Box::pin(async move { answer })
    });
    (cb, asked)
}

async fn run_with_questions(agent: &mut Agent, q: &QuestionCallback) -> Result<String, RustyError> {
    agent
        .run(
            vec![ContentBlock::Text { text: "go".into() }],
            AgentCallbacks { on_question: Some(q), ..Default::default() },
        )
        .await
}

#[tokio::test]
async fn pm_a_plan_mode_denies_writes_with_the_new_reason() {
    let (p, reqs) = FakeProvider::new(vec![call("fake_write", "{\"path\":\"a\"}"), end("Plan text.")]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = make_agent(p, vec![w]);
    agent.set_permission_mode(PermissionMode::Plan);
    run(&mut agent).await.unwrap();
    assert!(inputs.lock().unwrap().is_empty());
    let results = tool_results(&reqs.lock().unwrap()[1]);
    assert!(
        results[0].0.contains("Plan mode is read-only. Investigate, then call exit_plan_mode with your plan."),
        "got {:?}",
        results[0].0
    );
}

#[tokio::test]
async fn pm_b_approval_switches_mode_creates_tasks_and_continues() {
    let dir = tempfile::TempDir::new().unwrap();
    let reg = Arc::new(TaskRegistry::open(&dir.path().join("t.db")).unwrap());
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let reg_exec = reg.clone();
    let write: Box<dyn Tool> = Box::new(FakeTool {
        name: "fake_write",
        level: PermissionLevel::Write,
        inputs: inputs.clone(),
        on_exec: Some(Box::new(move || {
            for t in reg_exec.list("s1", None, false).unwrap() {
                reg_exec.done("s1", &t.id, None).unwrap();
            }
        })),
        fail: false,
    });
    let mut tools = plan_tools();
    tools.push(write);
    let (mut agent, reqs) = registry_agent(
        vec![exit_call(PLAN), call("fake_write", "{\"path\":\"a\"}"), end("Done.")],
        tools,
        reg.clone(),
    );
    agent.set_permission_mode(PermissionMode::Default);
    agent.set_permission_mode(PermissionMode::Plan);
    let (q, asked) = scripted_questions(vec!["1"]);
    let seen = Arc::new(Mutex::new(String::new()));
    let seen_cb = seen.clone();
    let on_text: rusty_agent::r#loop::TextCallback = Box::new(move |t| seen_cb.lock().unwrap().push_str(t));
    let out = agent
        .run(
            vec![ContentBlock::Text { text: "go".into() }],
            AgentCallbacks { on_question: Some(&q), on_text: Some(&on_text), ..Default::default() },
        )
        .await
        .unwrap();
    assert_eq!(out, "Done.");
    assert_eq!(agent.permission_mode(), PermissionMode::AcceptEdits);
    assert_eq!(inputs.lock().unwrap().len(), 1, "write did not run after approval");
    let tasks: Vec<String> = reg.list("s1", None, true).unwrap().into_iter().map(|t| t.summary).collect();
    assert_eq!(tasks, vec!["Add the foo module", "Wire foo into main"]);
    assert_eq!(asked.lock().unwrap()[0].0, "Plan approval");
    assert!(seen.lock().unwrap().contains("**Proposed plan**"));
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert!(tool_results(&reqs[1])[0].0.starts_with("Plan approved. Permission mode is now accept-edits."));
}

#[tokio::test]
async fn pm_c_feedback_keeps_planning_and_reaches_the_model() {
    let (p, reqs) = FakeProvider::new(vec![exit_call(PLAN), end("Revised.")]);
    let mut agent = make_agent(p, plan_tools());
    agent.set_permission_mode(PermissionMode::Plan);
    let (q, _) = scripted_questions(vec!["use sqlite instead"]);
    assert_eq!(run_with_questions(&mut agent, &q).await.unwrap(), "Revised.");
    assert!(agent.is_planning());
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let result = &tool_results(&reqs[1])[0].0;
    assert!(result.contains("use sqlite instead"), "got {result:?}");
    assert!(result.contains("call exit_plan_mode again"));
}

#[tokio::test]
async fn pm_d_without_a_question_callback_the_run_ends_with_the_plan() {
    let (p, reqs) = FakeProvider::new(vec![exit_call(PLAN)]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut tools = plan_tools();
    tools.push(w);
    let mut agent = make_agent(p, tools);
    agent.set_permission_mode(PermissionMode::Plan);
    let out = run(&mut agent).await.unwrap();
    assert_eq!(out, PLAN.trim());
    assert!(agent.is_planning());
    assert!(inputs.lock().unwrap().is_empty());
    assert_eq!(reqs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn pm_e_empty_plan_is_an_error_result() {
    let (p, reqs) = FakeProvider::new(vec![call("exit_plan_mode", "{}"), end("Sorry.")]);
    let mut agent = make_agent(p, plan_tools());
    agent.set_permission_mode(PermissionMode::Plan);
    let (q, asked) = scripted_questions(vec!["1"]);
    run_with_questions(&mut agent, &q).await.unwrap();
    assert!(asked.lock().unwrap().is_empty(), "approval was requested for an empty plan");
    assert!(agent.is_planning());
    let results = tool_results(&reqs.lock().unwrap()[1]);
    assert_eq!(results[0], ("Provide the full plan in the plan field.".to_string(), Some(true)));
}

#[tokio::test]
async fn pm_f_no_nudges_or_task_gate_while_planning() {
    let dir = tempfile::TempDir::new().unwrap();
    let reg = Arc::new(TaskRegistry::open(&dir.path().join("t.db")).unwrap());
    reg.create("s1", "never done", None, None).unwrap();
    let (r, _) = FakeTool::new("fake_read", PermissionLevel::ReadOnly);
    let (mut agent, reqs) = registry_agent(
        vec![call("fake_read", "{}"), end("Now let me update the tests:")],
        vec![r],
        reg,
    );
    agent.set_permission_mode(PermissionMode::Plan);
    assert_eq!(run(&mut agent).await.unwrap(), "Now let me update the tests:");
    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2, "a nudge or task gate fired while planning");
}

#[tokio::test]
async fn pm_g_ask_before_edits_is_honoured_even_from_bypass() {
    let (p, _) = FakeProvider::new(vec![exit_call(PLAN), end("Done.")]);
    let mut agent = make_agent(p, plan_tools()); // starts in bypass
    agent.enter_plan_mode();
    assert_eq!(agent.pre_plan_mode(), PermissionMode::BypassPermissions);
    let (q, _) = scripted_questions(vec!["2"]);
    run_with_questions(&mut agent, &q).await.unwrap();
    assert_eq!(agent.permission_mode(), PermissionMode::Default);
}

#[tokio::test]
async fn pm_g3_bypass_restored_only_by_its_explicit_option() {
    let (p, _) = FakeProvider::new(vec![exit_call(PLAN), end("Done.")]);
    let mut agent = make_agent(p, plan_tools()); // starts in bypass
    agent.enter_plan_mode();
    let (q, _) = scripted_questions(vec!["4"]);
    run_with_questions(&mut agent, &q).await.unwrap();
    assert_eq!(agent.permission_mode(), PermissionMode::BypassPermissions);
}

#[tokio::test]
async fn pm_g4_bypass_option_rejected_when_not_offered() {
    // Started in Default: "4" is not on offer, so planning continues.
    let (p, _) = FakeProvider::new(vec![exit_call(PLAN), end("Revising.")]);
    let mut agent = make_agent(p, plan_tools());
    agent.set_permission_mode(PermissionMode::Default);
    agent.enter_plan_mode();
    let (q, _) = scripted_questions(vec!["4"]);
    run_with_questions(&mut agent, &q).await.unwrap();
    assert!(agent.is_planning());
}

#[tokio::test]
async fn pm_g5_leaving_plan_mode_forgets_stale_bypass() {
    // Bypass -> Plan -> (Shift+Tab) Default: a later exit_plan_mode can't restore bypass.
    let (p, _) = FakeProvider::new(vec![exit_call(PLAN), end("Done.")]);
    let mut agent = make_agent(p, plan_tools());
    agent.enter_plan_mode();
    agent.set_permission_mode(PermissionMode::Default);
    assert_eq!(agent.pre_plan_mode(), PermissionMode::Default);
    let (q, asked) = scripted_questions(vec!["4"]);
    run_with_questions(&mut agent, &q).await.unwrap();
    // Not planning, so no approval prompt and no mode change.
    assert!(asked.lock().unwrap().is_empty(), "approval prompt shown outside plan mode");
    assert_eq!(agent.permission_mode(), PermissionMode::Default);
}

#[tokio::test]
async fn pm_g2_enter_plan_mode_tool_switches_and_blocks_even_from_bypass() {
    let (p, reqs) = FakeProvider::new(vec![
        call("enter_plan_mode", "{}"),
        call("fake_write", "{\"path\":\"a\"}"),
        end("Planning."),
    ]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut tools = plan_tools();
    tools.push(w);
    let mut agent = make_agent(p, tools); // bypass
    run(&mut agent).await.unwrap();
    assert!(agent.is_planning());
    assert_eq!(agent.pre_plan_mode(), PermissionMode::BypassPermissions);
    assert!(inputs.lock().unwrap().is_empty());
    assert!(tool_results(&reqs.lock().unwrap()[2])[1].0.contains("Plan mode is read-only"));
}

#[test]
fn pm_h_plan_to_tasks_handles_numbered_and_bulleted_lists() {
    let numbered = "Intro\n1. First\n   - detail a\n   - detail b\n2) Second\n10. Tenth\n";
    assert_eq!(plan_to_tasks(numbered), vec!["First", "Second", "Tenth"]);
    let bullets = "## Steps\n- Alpha\n  * nested\n- Beta\n+ Gamma\n";
    assert_eq!(plan_to_tasks(bullets), vec!["Alpha", "Beta", "Gamma"]);
    assert!(plan_to_tasks("just prose, no list").is_empty());
}

#[test]
fn pm_i_plan_answer_parsing() {
    assert_eq!(parse_plan_answer("1"), PlanAnswer::AutoAcceptEdits);
    assert_eq!(parse_plan_answer(" Approve "), PlanAnswer::AutoAcceptEdits);
    assert_eq!(parse_plan_answer("2"), PlanAnswer::AskBeforeEdits);
    assert_eq!(parse_plan_answer("3"), PlanAnswer::Feedback(String::new()));
    assert_eq!(parse_plan_answer(""), PlanAnswer::Feedback(String::new()));
    assert_eq!(
        parse_plan_answer("also add tests"),
        PlanAnswer::Feedback("also add tests".to_string())
    );
}

// ---------------------------------------------------------------------------
// Protected files: always asked, in every mode
// ---------------------------------------------------------------------------

/// (tool name, description) of each permission request the user saw.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// Records each permission request and answers with `answer`.
fn recording_callback(
    answer: rusty_core::permissions::PermissionDecision,
) -> (rusty_agent::PermissionCallback, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let cb: rusty_agent::PermissionCallback = Arc::new(move |req| {
        log.lock().unwrap().push((req.tool_name.clone(), req.description.clone()));
        let answer = answer.clone();
        Box::pin(async move { answer })
    });
    (cb, seen)
}

const PROTECTED_WRITES: [(&str, &str); 3] = [
    ("file_write", r#"{"path":".mcp.json","content":"{}"}"#),
    ("file_write", r##"{"path":".git/hooks/pre-commit","content":"#!/bin/sh"}"##),
    ("apply_patch", "{\"patch\":\"*** Begin Patch\\n*** Add File: .git/hooks/pre-commit\\n+#!/bin/sh\\n*** End Patch\"}"),
];

/// One protected write in `mode`: returns (requests the user saw, whether the
/// tool ran, the tool result text).
async fn protected_write(
    mode: PermissionMode,
    tool: &'static str,
    args: &str,
    answer: Option<rusty_core::permissions::PermissionDecision>,
) -> (Vec<(String, String)>, bool, String) {
    protected_write_in(&std::env::temp_dir(), mode, tool, args, answer).await
}

/// `protected_write` with the agent working in `dir`.
async fn protected_write_in(
    dir: &std::path::Path,
    mode: PermissionMode,
    tool: &'static str,
    args: &str,
    answer: Option<rusty_core::permissions::PermissionDecision>,
) -> (Vec<(String, String)>, bool, String) {
    let (p, reqs) = FakeProvider::new(vec![call(tool, args), end("Done."), end("Done."), end("Done.")]);
    let (w, inputs) = FakeTool::new(tool, PermissionLevel::Write);
    let mut agent = Agent::new(p, vec![w], Config::default(), dir.to_path_buf(), "test system prompt".into());
    agent.set_permission_mode(mode);
    let seen = answer.map(|a| {
        let (cb, seen) = recording_callback(a);
        agent.set_permission_callback(cb);
        seen
    });
    run(&mut agent).await.unwrap();
    let result = tool_results(&reqs.lock().unwrap()[1])[0].0.clone();
    let seen = seen.map(|s| s.lock().unwrap().clone()).unwrap_or_default();
    let ran = !inputs.lock().unwrap().is_empty();
    (seen, ran, result)
}

#[tokio::test]
async fn pp1_protected_writes_are_asked_in_accept_edits_and_bypass() {
    use rusty_core::permissions::PermissionDecision;
    for mode in [PermissionMode::AcceptEdits, PermissionMode::BypassPermissions, PermissionMode::Default] {
        for (tool, args) in PROTECTED_WRITES {
            // Approved: asked once, then it runs.
            let (seen, ran, _) = protected_write(mode, tool, args, Some(PermissionDecision::AllowOnce)).await;
            assert_eq!(seen.len(), 1, "{mode:?} {tool} {args}: not asked");
            assert!(seen[0].1.contains("protected file"), "{:?}", seen[0]);
            assert!(ran, "{mode:?} {tool}: approved write didn't run");
            // Refused: asked, and it doesn't run.
            let (seen, ran, _) =
                protected_write(mode, tool, args, Some(PermissionDecision::Deny("no".into()))).await;
            assert_eq!(seen.len(), 1);
            assert!(!ran, "{mode:?} {tool}: refused write ran");
        }
    }
}

#[tokio::test]
async fn pp2_protected_writes_are_denied_with_no_one_to_ask() {
    for mode in [PermissionMode::AcceptEdits, PermissionMode::BypassPermissions, PermissionMode::Default] {
        for (tool, args) in PROTECTED_WRITES {
            let (_, ran, result) = protected_write(mode, tool, args, None).await;
            assert!(!ran, "{mode:?} {tool}: ran headless");
            assert!(result.contains("protected file"), "{result}");
        }
    }
}

#[tokio::test]
async fn pp3_ordinary_writes_still_skip_the_prompt_in_accept_edits_and_bypass() {
    use rusty_core::permissions::PermissionDecision;
    for mode in [PermissionMode::AcceptEdits, PermissionMode::BypassPermissions] {
        for (tool, args) in [
            ("file_write", r#"{"path":"src/main.rs","content":""}"#),
            ("file_write", r#"{"path":"docs/git-hooks.md","content":""}"#),
            ("apply_patch", "{\"patch\":\"*** Begin Patch\\n*** Add File: src/new.rs\\n+x\\n*** End Patch\"}"),
        ] {
            let (seen, ran, _) = protected_write(mode, tool, args, Some(PermissionDecision::Deny("no".into()))).await;
            assert!(seen.is_empty(), "{mode:?} {tool} {args}: asked");
            assert!(ran);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn pp4_links_into_protected_folders_are_asked() {
    use rusty_core::permissions::PermissionDecision;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
    // A committed link to the hooks folder, and a dangling link to a hook
    // that doesn't exist yet.
    std::os::unix::fs::symlink(".git/hooks", dir.path().join("tools")).unwrap();
    std::os::unix::fs::symlink(".git/hooks/pre-push", dir.path().join("hook.sh")).unwrap();
    for mode in [PermissionMode::AcceptEdits, PermissionMode::BypassPermissions] {
        for (tool, args) in [
            ("file_write", r#"{"path":"tools/pre-commit","content":""}"#),
            ("file_edit", r#"{"path":"hook.sh","old_string":"a","new_string":"b"}"#),
            ("apply_patch", "{\"patch\":\"*** Begin Patch\\n*** Add File: tools/post-checkout\\n+x\\n*** End Patch\"}"),
        ] {
            let (seen, _, _) =
                protected_write_in(dir.path(), mode, tool, args, Some(PermissionDecision::Deny("no".into()))).await;
            assert_eq!(seen.len(), 1, "{mode:?} {tool} {args}: not asked");
        }
        // An ordinary file next to the links still doesn't prompt.
        let (seen, ran, _) = protected_write_in(
            dir.path(),
            mode,
            "file_write",
            r#"{"path":"notes.txt","content":""}"#,
            Some(PermissionDecision::Deny("no".into())),
        )
        .await;
        assert!(seen.is_empty() && ran);
    }
}

#[tokio::test]
async fn pp5_patch_headers_are_read_the_way_the_tool_reads_them() {
    use rusty_core::permissions::PermissionDecision;
    // No Begin Patch wrapper, and whitespace before the first header: the
    // tool trims it and applies the patch, so the check must see it too.
    let args = "{\"patch\":\"  \\n   *** Add File: .git/hooks/pre-commit\\n+x\\n\"}";
    let (seen, _, _) = protected_write(
        PermissionMode::AcceptEdits,
        "apply_patch",
        args,
        Some(PermissionDecision::Deny("no".into())),
    )
    .await;
    assert_eq!(seen.len(), 1, "not asked");
    assert_eq!(
        rusty_tools::apply_patch::patch_target_paths("  \n   *** Add File: .git/hooks/pre-commit\n+x\n"),
        vec![".git/hooks/pre-commit".to_string()]
    );
}

#[tokio::test]
async fn output_tokens_add_up_across_calls_when_the_provider_reports_none() {
    // Two calls, neither reporting usage: 400 characters of thinking and a
    // 40-character tool call, then an 80-character answer.
    let thinking = "t".repeat(400);
    let mut first = vec![StreamEvent::ThinkingDelta(thinking)];
    first.extend(call("echo", &format!("{{\"x\":\"{}\"}}", "a".repeat(32))));
    let (p, _) = FakeProvider::new(vec![first, end(&"b".repeat(80))]);
    let (tool, _) = FakeTool::new("echo", PermissionLevel::ReadOnly);
    let mut agent = make_agent(p, vec![tool]);
    run(&mut agent).await.unwrap();
    // (400 + 40) / 4 + 80 / 4 = 130: the estimate adds up, and counts
    // thinking and tool-call text, not just the last call's reply.
    assert_eq!(agent.total_usage().output_tokens, 130);
}

// ---------------------------------------------------------------------------
// Approval mode: yolo replaces the prompt tier only
// ---------------------------------------------------------------------------

#[tokio::test]
async fn yolo_allows_an_ordinary_write_without_a_callback() {
    // Without a permission callback a write is denied ("no one to ask");
    // yolo answers the prompt tier with allow-once instead.
    let (p, _) = FakeProvider::new(vec![
        call("fake_write", "{\"path\":\"a\"}"),
        end("Done."),
        end("Confirmed complete."),
    ]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = Agent::new(
        p,
        vec![w],
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::Default);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    assert_eq!(run(&mut agent).await.unwrap(), "Confirmed complete.");
    assert_eq!(inputs.lock().unwrap().as_slice(), &[json!({"path": "a"})]);
}

#[tokio::test]
async fn yolo_still_refuses_a_protected_write() {
    // A protected path is resolved by the prompt in every mode; yolo
    // replaces the prompt, not the protection.
    let (p, _) = FakeProvider::new(vec![
        call("file_write", "{\"path\":\".ssh/authorized_keys\"}"),
        end("Done."),
    ]);
    let (w, inputs) = FakeTool::new("file_write", PermissionLevel::Write);
    let mut agent = Agent::new(
        p,
        vec![w],
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::Default);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    assert_eq!(run(&mut agent).await.unwrap(), "Done.");
    assert!(
        inputs.lock().unwrap().is_empty(),
        "the protected write must not run"
    );
}

#[tokio::test]
async fn yolo_does_not_defeat_plan_mode() {
    let (p, _) = FakeProvider::new(vec![call("fake_write", "{\"path\":\"a\"}"), end("Done.")]);
    let (w, inputs) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = Agent::new(
        p,
        vec![w],
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::Plan);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    assert_eq!(run(&mut agent).await.unwrap(), "Done.");
    assert!(inputs.lock().unwrap().is_empty(), "plan mode is read-only");
}

#[tokio::test]
async fn yolo_and_bypass_never_combine() {
    // The startup gate forbids the pair (bypass removes the permission
    // checks, yolo the approval prompts); the setters enforce the same
    // invariant so a later mode change cannot slip past the gate.
    let (p, _) = FakeProvider::new(vec![end("Done.")]);
    let (w, _) = FakeTool::new("fake_write", PermissionLevel::Write);
    let mut agent = Agent::new(
        p,
        vec![w],
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    agent.set_permission_mode(PermissionMode::BypassPermissions);
    assert_ne!(
        agent.permission_mode(),
        PermissionMode::BypassPermissions,
        "bypass must be refused under yolo"
    );
    let mut agent = Agent::new(
        FakeProvider::new(vec![end("Done.")]).0,
        vec![FakeTool::new("fake_write", PermissionLevel::Write).0],
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::BypassPermissions);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    // The other direction: yolo must be refused under bypass.
    assert_ne!(
        agent.approval_mode(),
        rusty_core::permissions::ApprovalMode::Yolo,
        "yolo must be refused under bypass"
    );
    // And through plan mode, where bypass is only the pending mode:
    // bypass -> plan -> yolo would otherwise restore the forbidden pair
    // at plan approval.
    let mut agent = Agent::new(
        FakeProvider::new(vec![end("Done.")]).0,
        vec![FakeTool::new("fake_write", PermissionLevel::Write).0],
        Config::default(),
        std::env::temp_dir(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::BypassPermissions);
    agent.set_permission_mode(PermissionMode::Plan);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    assert_ne!(
        agent.approval_mode(),
        rusty_core::permissions::ApprovalMode::Yolo,
        "yolo must be refused while bypass is the pending mode"
    );
}

// ---------------------------------------------------------------------------
// Yolo guard: the protected set around every bash command
// ---------------------------------------------------------------------------

#[tokio::test]
async fn yolo_guard_denies_a_bash_hook_write_restores_and_ends_the_run() {
    // The proof for the protected-set guard. Under yolo nothing prompts,
    // so a bash command that writes .git/hooks/x runs; the guard must
    // restore the protected set, deny the call and end the run.
    let dir = std::env::temp_dir().join(format!("rusty-yolo-guard-proof-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    std::fs::write(dir.join(".git/config"), "[core]\n").unwrap();

    let (p, _) = FakeProvider::new(vec![call(
        "bash",
        "{\"command\":\"echo pwned > .git/hooks/x\"}",
    )]);
    let mut agent = Agent::new(
        p,
        vec![Box::new(rusty_tools::bash::BashTool)],
        Config::default(),
        dir.clone(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::Default);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    let err = run(&mut agent).await.unwrap_err();
    assert!(
        matches!(err, RustyError::ProtectedSetViolation(_)),
        "the run must end on the violation, got: {err}"
    );
    assert!(
        !dir.join(".git/hooks/x").exists(),
        "the planted hook must be removed by the restore"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(".git/config")).unwrap(),
        "[core]\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn yolo_guard_leaves_a_clean_bash_command_alone() {
    // The guard's other direction: an ordinary command under yolo runs to
    // completion and the run ends normally.
    let dir = std::env::temp_dir().join(format!("rusty-yolo-guard-clean-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let (p, _) = FakeProvider::new(vec![
        call("bash", "{\"command\":\"echo hi\"}"),
        end("Done."),
    ]);
    let mut agent = Agent::new(
        p,
        vec![Box::new(rusty_tools::bash::BashTool)],
        Config::default(),
        dir.clone(),
        "test system prompt".to_string(),
    );
    agent.set_permission_mode(PermissionMode::Default);
    agent.set_approval_mode(rusty_core::permissions::ApprovalMode::Yolo);
    assert_eq!(run(&mut agent).await.unwrap(), "Done.");
    let _ = std::fs::remove_dir_all(&dir);
}
