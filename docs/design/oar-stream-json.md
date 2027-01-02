# Rusty as an OAR runtime: stream-json protocol

Status: design. Companion to the OAR (Open Agent Runtime) adapter work that
makes Rusty usable as a host-driven coding agent. This document defines the
machine-readable protocol Rusty speaks when run without a screen. The OAR
adapter itself lives upstream in `packages/oar/src/community/rusty/`; this
document only pins what Rusty emits and accepts, so the adapter can be
written against it without guessing.

## Launch

```text
rusty --input-format stream-json --output-format stream-json \
      --approval-mode <yolo|default> \
      [--session-id <id> | --resume <id>] \
      [--model <name>] [--system-prompt <text>] [--append-system-prompt <text>]
      [--approval-timeout <secs>]
```

- `--input-format` / `--output-format` take `stream-json` only. Any other
  value is an error. The two flags must appear together; the mode replaces
  both `--prompt` and `--headless`.
- `--session-id <id>` starts a new session under a host-chosen id.
  `--resume <id>` restores a saved session. The two are mutually exclusive.
  With neither, Rusty generates a fresh id (today's behaviour at
  `crates/cli/src/main.rs`, the `args.resume` / UUID branch).
  Ids are validated before use: `[A-Za-z0-9_-]{1,128}` only, and anything
  else is refused. The id becomes part of a filesystem path
  (`RUSTY_HOME/sessions/<project_hash>/<id>…`), so `../`, separators and
  absolute ids must never reach it.
- `--approval-mode default` sends permission requests to the host
  (`can_use_tool`, below). `--approval-mode yolo` skips interactive
  prompts only: plan mode, protected-path rules, rule denies and the
  OS sandbox still apply. Yolo is not a synonym for Bypass mode and is
  not shipped until the sandbox work it relies on lands.
- The settings and credentials directory is `RUSTY_HOME` when set, else
  `~/.rusty` (today's `Config::config_dir()`). Rusty refuses to start if
  `RUSTY_HOME` is inside the working directory or a sandbox read/write
  root: it holds the API key and the permanent allowlist. The check
  compares canonicalised paths, so a symlink cannot put it inside the
  workspace.

## Transport

One JSON object per line on stdin and stdout. No other stdout output in
this mode: no banners, no log lines, no setup wizard. Diagnostics,
tracing output and panic messages go to stderr only — stdout is frames
and nothing else. Stdout purity holds structurally: a dedicated writer
task is the only code that writes to stdout, and a panic unwinds
through the agent run future, never through stdout. Frames are emitted with a single `serde_json::to_string` and a
trailing newline; because every string is JSON-escaped, tool output can
never forge a frame or inject a newline that splits one (see Security).

## Control handshake

The first stdin frame must be a control request:

```json
{"type":"control_request","request_id":"<host-chosen>","request":{"subtype":"initialize","cwd":"<working dir>","model":"<optional>"}}
```

Rusty replies on stdout:

```json
{"type":"control_response","response":{"subtype":"success","request_id":"<echoed>","response":{"session_id":"<id>","model":"<resolved model>","rusty_version":"<CARGO_PKG_VERSION>"}}}
```

A user frame before `initialize` is an error: Rusty exits non-zero with a
diagnostic on stderr rather than dropping into direct mode. A malformed
`initialize` (missing or non-string `request_id`, unknown `subtype`) gets
`{"subtype":"error", ...}` and the process exits.

After the handshake, stdin frames are user turns:

```json
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"<prompt>"}]}}
```

One turn ends when Rusty emits a `result` frame. A second user frame
while a turn is active is held until the active `result` (the host
withdrawing it is not supported in v1; see Open questions).

## Output frames

All frames carry `session_id` (the id from `--session-id`/`--resume`, or
the generated one) and a fresh `uuid` per frame.

| Frame | Meaning |
|---|---|
| `system` / `subtype: "init"` | First frame of every turn: `session_id`, `cwd`, resolved `model`, `tools` (names of tools in effect). Also emitted once at startup after `initialize` succeeds. |
| `assistant` | A message in progress. `content` blocks: `{"type":"text","text":"…"}` for deltas, `{"type":"thinking","thinking":"…"}` when thinking is shown, `{"type":"tool_use","id":…,"name":…,"input":{…}}` when a tool call completes. Partial tool-call input is accumulated from `ToolCallDelta` and emitted only as the completed block. |
| `user` | Tool results: `content` blocks `{"type":"tool_result","tool_use_id":…,"content":"…","is_error":bool}`. Rusty's `ToolStatus` (Running/Success/Error in the TUI; Running/Done/Error in the agent loop) maps `Success`/`Done`→`is_error:false`, `Error`→`is_error:true`. Cancellation is `RustyError::Cancelled` (`crates/core/src/error.rs`), which surfaces as an error result — there is no `Cancelled` variant. |
| `result` | End of a turn. `subtype` is `"success"` when the agent finished normally, `"error"` when the turn failed or was aborted; `is_error` mirrors that. Carries `usage` (`input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`) — provenance: the normalized `UsageInfo` (`crates/core/src/types.rs`) carries only `input_tokens`, `output_tokens` and `cached_tokens`, so `cache_read_input_tokens := cached_tokens` and `cache_creation_input_tokens` has no Rusty counterpart in v1 (always 0); the read/create split exists only in the Anthropic provider's raw struct and is summed into `cached_tokens` during normalization. Also `duration_ms` and `num_turns` (agent loop iterations). A `max_tokens` truncation is a normal result (auto-continuation is already applied by the loop) and is not an error; in v1 `stop_reason` is `"end_turn"` for every successful turn, since the loop exposes no final stop reason — distinguishing a truncation would need one. |
| `control_response` | Answer to a host control request (`initialize`, `interrupt`). `interrupt` aborts the active turn; the turn then ends with a `result` (`subtype:"error"`, `is_error:true`, `stop_reason:"interrupted"`). |
| `control_request` | Rusty asking the host a question (`can_use_tool`, below). |

Usage is emitted inside `result` only, from the last `Usage` stream
event of the turn. Rusty does not emit partial-usage frames in v1.

### Event mapping

Rusty's stream events (`crates/provider/src/lib.rs`, `StreamEvent`) and
agent callbacks (`crates/agent/src/loop.rs`, `AgentCallbacks`) map as:

- `TextDelta` → `assistant` text block delta (accumulated per block;
  one `assistant` frame per delta keeps the host's fold simple).
- `ThinkingDelta` → `assistant` thinking block (only when thinking is
  enabled and the provider emits it).
- `ToolCallDelta` → accumulated until the call completes, then one
  `assistant` `tool_use` block with the parsed JSON `input`.
- Tool execution result → `user` `tool_result` block.
- `Done` → `result` frame (loop already applied continuation/nudge
  policy before `Done`).
- `Error` → `result` frame with `is_error: true` and `stop_reason`
  `"error"`, `error` string set; the process exits after the frame.
- `Usage` → folded into the `result` frame.

Rusty's sub-agents run in-process (`spawn_subagent`); child activity is
not emitted as separate frames in v1. The session's attribution tier is
therefore `none`/`opaque` in OAR terms: the host sees the parent turn
only. Nested attribution is a follow-up, not a v1 requirement.

## Approvals (`can_use_tool`)

In `--approval-mode default`, when the permission tier reaches the
interactive callback, Rusty sends a control request instead of drawing a
terminal prompt:

```json
{"type":"control_request","request_id":"<rusty-generated>","request":{"subtype":"can_use_tool","tool_name":"bash","input":{…},"description":"<raw command as it will run>","display_text":"<escaped preview>","title":"Rusty wants to run a command","choice_labels":{"allow_once":"Yes","allow_session":"Yes, and don't ask again for this exact command until Rusty quits","deny":"No, tell Rusty what to do instead"},"choices":["allow_once","allow_session","deny"]}}
```

`input` is the tool's parsed input object (the same object echoed back
on allow). `description` carries the raw command string exactly as it
will run, with no truncation. `display_text` is the same content with
control and invisible characters escaped visibly. Hosts show
`display_text`, never `description`. `choice_labels` come from
`permission_options()`, the same source the terminal prompt uses,
so the wording stays in sync between modes. The `title` is hardcoded
in the terminal render today, not returned by `permission_options()`;
when the helpers move to core (see below), source the title from a
shared constant as well. `choices` varies per
request, as the terminal does: commands Rusty cannot key exactly
(`;`, `|`, `&&`, `$( )`, redirects) offer only
`["allow_once","deny"]`; a `scope: "session"` answer to a request that
did not offer it counts as a deny. A remote host never receives
`allow_always`, because an always grant writes a standing rule into
`RUSTY_HOME` that applies to every project.

The host answers with a `control_response`:

```json
{"type":"control_response","response":{"subtype":"success","request_id":"<echoed>","response":{"behavior":"allow","scope":"once"}}}
{"type":"control_response","response":{"subtype":"success","request_id":"<echoed>","response":{"behavior":"allow","scope":"session","updatedInput":{…}}}}
{"type":"control_response","response":{"subtype":"success","request_id":"<echoed>","response":{"behavior":"deny","message":"<optional reason>"}}}
```

Mapping: `behavior:"allow"` → `AllowOnce` or `AllowSession` according
to an explicit `"scope": "once" | "session"` field in the response.
Any other scope value (including a missing one) is a deny. Scope is a
separate field, never a marker inside the tool input.

`updatedInput` must be absent or an exact echo of the request's
`input`. Anything different is a deny: an approval covers exactly what
was shown, and a changed input must go back through the full
permission tier (rule, plan and protected-path checks) before it can
run. Input editing by the host is out of v1.

`behavior:"deny"` → `Deny(message or default)`. The reason is fed
back as the tool's result (`is_error: true`), exactly as the terminal
prompt does — a denial does not change the turn structure or inject a
new user turn. The result text uses the terminal's wording and
cleaning: `Permission denied: the user said no and told you what to
do instead: <text>` when a reason is present, `User denied` when it
is empty; control characters become spaces and the text is capped at
2000 characters (the shared `feedback_denial()` helper).

Fail closed, always: a malformed reply, a reply with the wrong
`request_id`, a late reply (no reply within the approval timeout),
or a missing reply is a deny. An unknown `behavior` value is a deny.
Nothing on stdin is parsed as an allow except a well-formed
`control_response` matching the outstanding `request_id`. A
`control_response` that matches no outstanding request (late,
duplicate or unknown id) is dropped and logged to stderr; it is never
held and never applied to a later request. The approval timeout
defaults to 120 seconds, settable with `--approval-timeout <secs>`.
This replaces the interactive `PermissionCallback` implementation only
in stream-json mode; TUI and headless modes keep their existing
prompts.

The escaping helpers (`visible_text`, `is_hidden_char`,
`feedback_denial`) live in the TUI crate today; stream-json mode
shares them with the terminal prompt, so they move to core first
(no behaviour change).

## Sessions

Sessions persist exactly as today: `ConversationSession` JSON under
`RUSTY_HOME/sessions/<project_hash>/`, keyed by session id. `--resume`
loads by id; `--session-id` with an existing id for the current project
loads it as well (host-chosen ids are idempotent), otherwise starts
fresh. A session saved by one `RUSTY_HOME` is invisible to another.

## Security

- **Framing.** Every frame is one `serde_json` serialization plus a
  newline. Tool output, file contents and model text only ever appear
  inside JSON string values, so they cannot forge a `result` or
  `can_use_tool` frame or split a frame with an embedded newline.
- **Approvals fail closed** (above). Timeout is a deny.
- **Yolo is not Bypass.** Yolo removes only the interactive prompt
  tier. Plan mode, protected-path denies, rule denies and the OS
  sandbox are unaffected, and yolo does not ship until the sandbox
  lands.
- **`RUSTY_HOME` isolation.** The directory holding the API key and
  allowlist is never a sandbox read/write root and never inside the
  workspace; Rusty refuses to start otherwise.
- **Environment.** When launched by a host, the daemon's environment
  (agent tokens, host variables) must not reach sandboxed commands.
  This is an env allowlist on the bash tool's child environment, not a
  denylist, and is tested with a host token present in Rusty's own
  environment.

## Open questions

- Queue/withdraw of a second user frame during an active turn: v1 holds
  it until `result`; withdraw support depends on whether the agent loop
  can safely drop a queued turn.
- `interrupt` semantics when the loop is blocked inside a tool call:
  cancellation is cooperative (`CancelToken`); the `result` may lag the
  interrupt until the tool returns.
- Effort/thinking levels over the protocol: v1 takes `--thinking-level`
  and `--thinking-budget` on the command line only; `initialize` may
  carry them later.
- Nested sub-agent attribution: out of v1.

## Sequencing

1. `RUSTY_HOME` (core config choke point) and `--session-id` /
   `--approval-mode` plumbing.
2. This protocol mode in the CLI (flags, handshake, frame emission).
3. Host approvals via `PermissionCallback`, reviewed against the
   security requirements above.
4. The OAR adapter (`packages/oar/src/community/rusty/`) and its
   behaviour suite (`OAR_TEST=rusty pnpm sea-trial`), submitted
   upstream once green here.
