# aionrs JSON Stream Protocol Spec

> This protocol defines the communication between aionrs (Rust CLI) and a host client (e.g., AionUi Electron app) via stdin/stdout JSON Lines.

## Overview

```
┌──────────────┐   stdin (JSON Lines)     ┌──────────────────┐
│              │ ◄─────────────────────── │                  │
│    aionrs    │                          │   Host Client    │
│  (Rust CLI)  │ ──────────────────────►  │   (AionUi etc.)  │
│              │   stdout (JSON Lines)    │                  │
└──────────────┘                          └──────────────────┘
     stderr → diagnostic logs (not part of protocol)
```

- **Transport**: stdin/stdout, one JSON object per line (JSON Lines / NDJSON)
- **Encoding**: UTF-8
- **Activation**: `aionrs --json-stream [other flags]`
- **Lifecycle**: One process per conversation; process stays alive for multi-turn

## 1. Agent → Client Events (stdout)

Every line is a JSON object with a `type` field.

### 1.1 `ready`

Emitted once after initialization completes. Client MUST wait for this before sending messages.

```json
{
  "type": "ready",
  "version": "0.3.0",
  "session_id": "a1b2c3",
  "capabilities": {
    "tool_approval": true,
    "image_input": "supported",
    "thinking": true,
    "effort": false,
    "effort_levels": [],
    "modes": ["default", "auto_edit", "yolo"],
    "current_mode": "default",
    "mcp": true
  }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `version` | string | Protocol version (semver, currently `0.3.0`; emitted from `aion_protocol::JSON_STREAM_PROTOCOL_VERSION`) |
| `session_id` | string? | Session ID (omitted when sessions are disabled in config) |
| `capabilities.tool_approval` | bool | Whether agent supports pause-and-wait tool approval |
| `capabilities.image_input` | string | Resolved image-input capability: `supported`, `unsupported`, or `unknown` |
| `capabilities.thinking` | bool | Whether current provider supports extended thinking |
| `capabilities.effort` | bool | Whether current provider supports reasoning_effort |
| `capabilities.effort_levels` | string[] | Valid effort values (e.g., `["low", "medium", "high"]`). Empty when effort is false |
| `capabilities.modes` | string[] | Available approval modes for `set_mode` command |
| `capabilities.current_mode` | string | Currently active approval mode |
| `capabilities.mcp` | bool | Whether MCP tools are available |

### 1.2 `stream_start`

A new response turn has started.

```json
{
  "type": "stream_start",
  "msg_id": "abc-123"
}
```

### 1.3 `text_delta`

Incremental text output (streaming).

```json
{
  "type": "text_delta",
  "text": "Hello, ",
  "msg_id": "abc-123"
}
```

### 1.4 `thinking`

Model's internal reasoning (if extended thinking is enabled).

```json
{
  "type": "thinking",
  "text": "Let me analyze the code structure...",
  "msg_id": "abc-123"
}
```

### 1.5 `tool_request`

Agent wants to invoke a tool and needs client approval. Agent PAUSES execution until it receives `tool_approve` or `tool_deny`.

```json
{
  "type": "tool_request",
  "msg_id": "abc-123",
  "call_id": "tool-call-001",
  "tool": {
    "name": "Write",
    "category": "edit",
    "args": {
      "file_path": "/src/main.rs",
      "content": "fn main() { ... }"
    },
    "description": "Write to /src/main.rs"
  }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `call_id` | string | Unique ID for this tool invocation |
| `tool.name` | string | Tool name: `Read`, `Write`, `Edit`, `ExecCommand`, `Glob`, `Grep`, `Spawn`, sub-agent lifecycle tools (`ListAgents`, `SendMessage`, `WaitAgent`, `InterruptAgent`, `ResumeAgent`, `CloseAgent`), or MCP tool name |
| `tool.category` | string | `"info"` (read-only), `"edit"` (file mutation), `"exec"` (shell), `"mcp"` (MCP tool) |
| `tool.args` | object | Tool arguments |
| `tool.description` | string | Human-readable one-line description |

**Category mapping for built-in tools:**

| Tool | Category | Rationale |
|------|----------|-----------|
| `Read` | `info` | Read-only file access |
| `Glob` | `info` | Read-only file search |
| `Grep` | `info` | Read-only content search |
| `Write` | `edit` | Creates or overwrites files |
| `Edit` | `edit` | Modifies file content |
| `ExecCommand` | `exec` | Executes shell commands |
| `Spawn` | `exec` | Spawns sub-agent |
| `ListAgents` | `info` | Lists session sub-agents |
| `SendMessage` / `WaitAgent` / `InterruptAgent` / `ResumeAgent` / `CloseAgent` | `exec` | Sub-agent lifecycle management |
| MCP tools | `mcp` | External MCP server tools |

> **Note**: When `auto_approve = true` (yolo mode) or when a tool is in the `allow_list`, the agent executes immediately and emits `tool_running` directly, skipping `tool_request`. Exception (REQ-052): CUA MCP tools (`cua_get_api_reference`, `cua_run_code`, `cua_reset`, or any tool from the `aionui-cua` server) always require explicit approval and still emit `tool_request`.

### 1.6 `tool_running`

Tool execution has started (after approval or auto-approve).

```json
{
  "type": "tool_running",
  "msg_id": "abc-123",
  "call_id": "tool-call-001",
  "tool_name": "Write"
}
```

### 1.7 `tool_result`

Tool execution completed.

```json
{
  "type": "tool_result",
  "msg_id": "abc-123",
  "call_id": "tool-call-001",
  "tool_name": "Write",
  "status": "success",
  "output": "File written successfully",
  "output_type": "text"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `status` | string | `"success"` or `"error"` |
| `output` | string | Tool output (truncated if exceeds limit) |
| `output_type` | string | `"text"` (default), `"diff"` (for Edit tool), `"image"` (base64) |

**Special output for Edit tool** (`output_type: "diff"`):

```json
{
  "type": "tool_result",
  "msg_id": "abc-123",
  "call_id": "tool-call-002",
  "tool_name": "Edit",
  "status": "success",
  "output": "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,3 @@\n-old line\n+new line",
  "output_type": "diff",
  "metadata": {
    "file_path": "/src/main.rs"
  }
}
```

### 1.8 `tool_cancelled`

Tool was denied by client or cancelled.

```json
{
  "type": "tool_cancelled",
  "msg_id": "abc-123",
  "call_id": "tool-call-001",
  "reason": "User denied"
}
```

### 1.9 `stream_end`

Current response turn finished.

```json
{
  "type": "stream_end",
  "msg_id": "abc-123",
  "usage": {
    "input_tokens": 1500,
    "output_tokens": 320,
    "cache_read_tokens": 800,
    "cache_write_tokens": 200
  }
}
```

### 1.10 `error`

An error occurred. The agent may or may not continue depending on severity.

```json
{
  "type": "error",
  "msg_id": "abc-123",
  "error": {
    "code": "provider_error",
    "message": "Rate limit exceeded",
    "retryable": true
  }
}
```

| Error Code | Description |
|------------|-------------|
| `provider_error` | LLM API error (rate limit, auth, etc.) |
| `tool_error` | Built-in tool execution error |
| `config_error` | Configuration or initialization error |
| `protocol_error` | Invalid command from client |
| `internal_error` | Unexpected internal error |

### 1.11 `info`

Informational message (non-critical, for display only).

```json
{
  "type": "info",
  "msg_id": "abc-123",
  "message": "Stream interrupted, retrying... (1/2)"
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `type` | string | yes | Always `"info"` |
| `msg_id` | string | yes | Message id (may be empty for engine diagnostics) |
| `message` | string | yes | Human-readable message |
| `level` | string | no | Optional severity: `"success"`, `"info"`, or `"warning"`. Omitted by legacy emitters; hosts should treat an absent `level` as `"success"` (historical behaviour). Cache full-miss diagnostics are emitted with `"warning"`; cache hit-rate diagnostics with `"info"`. |

### 1.12 `config_changed`

Emitted after a `set_config` command is processed. Contains the updated capabilities snapshot reflecting the current provider/model configuration.

```json
{
  "type": "config_changed",
  "capabilities": {
    "tool_approval": true,
    "image_input": "unsupported",
    "thinking": false,
    "effort": true,
    "effort_levels": ["low", "medium", "high"],
    "modes": ["default", "auto_edit", "yolo"],
    "current_mode": "default",
    "mcp": true
  }
}
```

Clients should update their UI controls (e.g., enable/disable thinking toggle, populate effort dropdown) based on the new capabilities.

### 1.13 `mcp_ready`

Emitted after a dynamically injected MCP server has connected and its tools are registered.

```json
{
  "type": "mcp_ready",
  "name": "my-tools",
  "tools": ["tool_a", "tool_b"]
}
```

| Field | Type | Description |
|-------|------|-------------|
| `name` | string | Server name (as provided in `add_mcp_server`) |
| `tools` | string[] | List of tool names registered from this server |

### 1.14 `pong`

Response to a `ping` command from the client. Used for heartbeat/liveness detection.

```json
{
  "type": "pong"
}
```

No additional fields. The agent emits `pong` immediately upon receiving a `ping` command, regardless of whether a message turn is active.

### 1.15 `ask_user_question`

The agent wants the user to answer one or more structured questions (`AskUserQuestion` tool). The agent PAUSES the tool round until it receives an `answer_question` command for this `call_id` or the pending question is cancelled.

```json
{
  "type": "ask_user_question",
  "msg_id": "msg-1",
  "call_id": "call_ask_1",
  "questions": [
    {
      "question": "Which database?",
      "header": "DB",
      "options": [{"label": "PostgreSQL", "description": "Relational"}, {"label": "SQLite"}],
      "multiSelect": false
    }
  ]
}
```

| Field | Type | Description |
|-------|------|-------------|
| `msg_id` | string | Message id of the active turn |
| `call_id` | string | Tool-use id; answer with the same id |
| `questions` | array | Normalized questions (`question`, optional `header`, `options`, `multiSelect`) |

No `tool_request` / `tool_running` / `tool_result` events are emitted for this call. To decline, send `answer_question` with `decline: true` (or empty/omitted answers); the tool result is JSON `{"declined":true,...}`.

### 1.16 `plan_submitted`

The agent submitted an implementation plan via `ExitPlanMode` and waits for the user's approval decision. The agent PAUSES the tool round until it receives `decide_plan` for this `call_id` or the pending plan approval is cancelled (`stop`).

```json
{
  "type": "plan_submitted",
  "msg_id": "msg-1",
  "call_id": "call_plan_1",
  "plan": "# Implementation plan\n\n...",
  "plan_path": ".aionrs/plans/plan.md"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `msg_id` | string | Message id of the active turn |
| `call_id` | string | Tool-use id; decide with the same id |
| `plan` | string | Plan Markdown text (≤100,000 characters) |
| `plan_path` | string? | Plan file path when the plan came from a file; omitted otherwise |

Approved exits Plan Mode; rejected keeps Plan Mode and returns optional feedback to the model. The ordinary `tool_request` / `tool_running` / `tool_result` events are suppressed for a submitted plan.

### 1.17 `subagent_update`

Lifecycle status update for a session-scoped background sub-agent. Emitted via
`OutputSink::emit_subagent_update` whenever the manager starts a run or the
entry reaches a new state.

```json
{
  "type": "subagent_update",
  "subagent_id": "sa_1a2b3c4d",
  "name": "explore",
  "agent_type": "explore",
  "status": "running",
  "parent_call_id": "call_spawn_1",
  "description": "Summarize src/a",
  "turns": 0,
  "tokens_in": 0,
  "tokens_out": 0,
  "elapsed_ms": 0
}
```

| Field | Type | Description |
|-------|------|-------------|
| `subagent_id` | string | Stable id (`sa_` + 8 hex chars) used by lifecycle tools |
| `name` | string | Sub-agent name from `Spawn` |
| `agent_type` | string? | Resolved sub-agent type (`general`, `explore`, `verifier`, `fork`, or a configured agent name); always set by current emitters, omitted by older emitters |
| `status` | string | `running` \| `completed` \| `failed` \| `interrupted` \| `closed` |
| `parent_call_id` | string? | Tool-call id of the foreground/background `Spawn` call; omitted when unavailable |
| `description` | string? | Prompt preview (≤ 80 characters) |
| `turns` | integer? | Cumulative model turns across runs |
| `tokens_in` / `tokens_out` | integer? | Cumulative usage reported by the sub-agent engine |
| `elapsed_ms` | integer? | Active elapsed time in milliseconds |
| `steps_total` | integer? | Cumulative background tool steps executed by this sub-agent, including steps beyond the 30-step emitted cap; omitted while 0 |
| `result_excerpt` | string? | Plain-text result excerpt for a `completed` sub-agent (≤ 1000 characters; longer text is truncated to 999 + `…`); omitted for other states and when empty/whitespace-only |
| `error_excerpt` | string? | Plain-text error excerpt for a `failed` sub-agent (≤ 1000 characters; longer text is truncated to 999 + `…`); omitted for other states and when empty/whitespace-only |

Excerpts are plain text: non-whitespace control characters are dropped,
whitespace is collapsed to single spaces, and only the final result/error text
is summarized (tool inputs and tool output bodies are never included). They are
omitted while the sub-agent is `running`, and for `interrupted`/`closed`
entries.

This event is informational only; lifecycle control is model-driven through the
`ListAgents` / `SendMessage` / `WaitAgent` / `InterruptAgent` / `ResumeAgent` /
`CloseAgent` tools. It carries no new client→agent command.

### 1.18 `elicitation_request`

An MCP server sent an `elicitation/create` request (for example the CUA server
asking the user to grant access to an application). The agent PAUSES that MCP
tool call until the host answers with `answer_elicitation` for this
`request_id`, cancels the request, or sends `stop`.

```json
{
  "type": "elicitation_request",
  "request_id": "elicit-1",
  "server": "aionui-cua",
  "message": "Allow CUA to control Notepad?",
  "requested_schema": {
    "type": "object",
    "properties": { "allow": { "type": "boolean" } }
  }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `request_id` | string | Unique id (`elicit-N`); answer with the same id |
| `server` | string | MCP server that issued the request |
| `message` | string | Human-readable prompt from the server |
| `requested_schema` | object | JSON Schema of the form the server expects (MCP `requestedSchema`) |

The client declares MCP `elicitation` capability to a stdio/SSE server only when
the host installed an elicitation handler, so this event is never emitted for
hosts that do not answer it.

### 1.19 `background_task_update`

A background shell task (`ExecCommand` with `run_in_background: true`) reached
a terminal state. Emitted exactly once per task, either when the process exits
on its own (`completed` / `failed`) or when it is stopped by `KillShell` /
`CloseAgent`-style teardown (`killed`). Driven by the background watcher, so
no `BashOutput` / `ListBackgroundTasks` call is needed to discover the exit.

```json
{
  "type": "background_task_update",
  "task_id": "b0000001",
  "status": "completed",
  "exit_code": 0,
  "output_path": "C:/Users/.../aionrs-background-.../b0000001.log",
  "elapsed_ms": 4321
}
```

| Field | Type | Description |
|-------|------|-------------|
| `task_id` | string | Background task id (same as `BashOutput` `bash_id`) |
| `status` | string | `completed` \| `failed` \| `killed` |
| `exit_code` | integer? | Process exit code; omitted for `killed` (synthetic termination) and when unavailable |
| `output_path` | string | Task log file path; read new output with `BashOutput` |
| `elapsed_ms` | integer | Wall time from spawn to terminal transition |

The event never carries the task's output body (that remains on `BashOutput` /
the log file). No `running` event is emitted; tasks are running from the
`ExecCommand` tool result onward. There is no client answer command for this
event.

### 1.20 `hook_event`

Metadata-only observability notice for one hook invocation
(`[[hooks.<event>]]`). Emitted once per hook that ran, before the
corresponding hook outcome is applied; never carries prompts, tool input or
output, hook commands, or hook output text.

```json
{
  "type": "hook_event",
  "event": "post_tool_use",
  "hook": "rustfmt",
  "action": "ran",
  "level": "info",
  "tool": "Edit"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `event` | string | Hook event name (`pre_tool_use`, `post_tool_use`, `post_tool_use_failure`, `permission_request`, `stop`, `session_start`, `user_prompt_submit`, `pre_compact`, `subagent_start`, `subagent_stop`, `turn_end`, `session_end`, `post_compact`, `permission_denied`, `notification`, `task_created`, `task_completed`, `stop_failure`) |
| `hook` | string | Hook `name` from config |
| `action` | string | `ran` \| `blocked` \| `failed` \| `timed_out` |
| `level` | string | `info` (successful run) or `warn` (blocked / failed / timed out) |
| `tool` | string? | Tool name for tool-scoped events (`pre_tool_use`, `post_tool_use`, `post_tool_use_failure`, `permission_request`, `permission_denied`); omitted otherwise |

Hosts also receive the same notice in-process via
`OutputSink::emit_hook_event`. The event is informational only; there is no
client answer command.

### 1.21 `subagent_step`

Lightweight tool-call lifecycle step inside a background sub-agent. Emitted via
`OutputSink::emit_subagent_step`. Each step has a `running` event when the tool
call starts and a `done` or `error` event when it finishes. Updates are
coalesced per step and flushed in batches per sub-agent (250–500 ms throttle),
and flushed again before the sub-agent's terminal `subagent_update`.

The event carries metadata only: tool input, tool output, and model
text/thinking are never included.

```json
{
  "type": "subagent_step",
  "subagent_id": "sa_1a2b3c4d",
  "run_seq": 1,
  "step_index": 1,
  "call_id": "call_read_1",
  "tool_name": "Read",
  "status": "running"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `subagent_id` | string | Stable id (`sa_` + 8 hex chars) of the background sub-agent |
| `run_seq` | integer | Monotonic run version; increments when `SendMessage`/`ResumeAgent` starts a new run |
| `step_index` | integer | 1-based step index within the sub-agent across runs |
| `call_id` | string | Tool-call id from the sub-agent's tool invocation |
| `tool_name` | string | Tool name (`Read`, `Write`, `Edit`, `ExecCommand`, `Grep`, `Glob`, …) |
| `status` | string | `running` \| `done` \| `error` |
| `elapsed_ms` | integer? | Tool duration in milliseconds for `done`/`error`; omitted for `running` |

Rules and bounds:

- Only background sub-agents emit steps; foreground `Spawn` remains silent.
- A `running` update followed by `done`/`error` within the same flush interval
  is coalesced into the final state; the `elapsed_ms` uses the tool-call start.
- At most 30 steps per sub-agent emit `subagent_step` events (`step_index`
  1..=30). Steps past 30 emit no events here; their cumulative count is
  reported as `steps_total` on `subagent_update`.
- Steps are informational only and do not enter the parent model context.
  There is no client answer command for this event.

## 2. Client → Agent Commands (stdin)

Every line is a JSON object with a `type` field.

### 2.1 `message`

Send a user message. Agent responds with a stream of events.

```json
{
  "type": "message",
  "msg_id": "abc-123",
  "content": "Read the file src/main.rs and explain the code",
  "files": ["/path/to/attached/file.png"]
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `msg_id` | string | yes | Client-generated unique message ID |
| `content` | string | yes | User's message text |
| `files` | string[] | no | Attached file paths (images, documents) |

### 2.2 `stop`

Abort the current response stream.

```json
{
  "type": "stop"
}
```

Agent MUST:
1. Cancel any in-flight LLM request
2. Cancel any running tool (if possible)
3. Emit `stream_end` for the current msg_id

### 2.3 `tool_approve`

Approve a pending tool execution.

```json
{
  "type": "tool_approve",
  "call_id": "tool-call-001",
  "scope": "once"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `call_id` | string | Must match a pending `tool_request` |
| `scope` | string | `"once"` = this call only; `"always"` = auto-approve this tool+category for the session |

When `scope = "always"`, the agent adds the tool's category to the session allow-list, so future calls of the same category skip approval.

### 2.4 `tool_deny`

Deny a pending tool execution.

```json
{
  "type": "tool_deny",
  "call_id": "tool-call-001",
  "reason": "Not allowed to write this file"
}
```

Agent MUST:
1. Emit `tool_cancelled` event
2. Feed the denial reason back to the LLM as tool result
3. Continue the conversation (LLM decides next action)

### 2.5 `init_history`

Inject prior conversation context (for conversation resume).

```json
{
  "type": "init_history",
  "text": "Previous conversation summary:\nUser asked about X...\nAssistant replied with Y..."
}
```

Must be sent BEFORE the first `message` command. Agent incorporates this as conversation context.

### 2.6 `set_mode`

Change the agent's approval mode for the session.

```json
{
  "type": "set_mode",
  "mode": "yolo"
}
```

| Mode | Behavior |
|------|----------|
| `"default"` | All tools need approval (except allow-listed) |
| `"auto_edit"` | `info` and `edit` auto-approved; `exec` and `mcp` need approval |
| `"yolo"` | All tools auto-approved |

### 2.7 `set_config`

Update model and its host-resolved capabilities or request configuration at runtime.

```json
{
  "type": "set_config",
  "model": "claude-opus-4",
  "image_input": "supported",
  "thinking": "enabled",
  "thinking_budget": 16000,
  "effort": "high",
  "compaction": "safe"
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `model` | string | no | Switch to a different model |
| `image_input` | string | no | Host-resolved capability for the selected model: `supported`, `unsupported`, or `unknown` |
| `thinking` | string | no | `"enabled"` or `"disabled"` |
| `thinking_budget` | number | no | Token budget for enabled thinking (default: 10000); sent on Anthropic requests and ignored by OpenAI-compatible requests |
| `effort` | string | no | Reasoning effort level (e.g., `"low"`, `"medium"`, `"high"`) |
| `compaction` | string | no | Output compaction level: `"off"`, `"safe"`, `"full"` |

All fields are optional. Only provided fields are updated.

When changing `model`, clients SHOULD send the matching `image_input` value in the same command. If `model` is provided without `image_input`, the agent resets image support to `unknown` rather than retaining the previous model's capability.

> **Validation**: The agent validates `effort` values against the current provider's capabilities. Explicit `thinking` updates are applied as request intent; if the provider rejects the wire field, that provider error is surfaced during the model request. After processing, a `config_changed` event is always emitted with the updated capabilities.

### 2.8 `add_mcp_server`

Dynamically inject an MCP server before the conversation starts. This command is only accepted during the **pre-message phase** — after the `ready` event and before the first `message` command. Any `add_mcp_server` sent after the first `message` is rejected with an error.

```json
{
  "type": "add_mcp_server",
  "name": "my-tools",
  "transport": "stdio",
  "command": "node",
  "args": ["bridge.js", "--port", "9000"],
  "env": {"TOKEN": "abc123"}
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | yes | Unique server name |
| `transport` | string | yes | `"stdio"`, `"sse"`, or `"streamable-http"` |
| `command` | string | stdio only | Executable to launch |
| `args` | string[] | no | Command arguments |
| `env` | object | no | Environment variables for the subprocess |
| `url` | string | sse/http only | Server URL |
| `headers` | object | no | HTTP headers (for sse/http) |

Dynamic MCP servers use the default startup timeout of 30000ms. To customize
startup timeout, define the server in config with `startup_timeout_ms`.

Registration side effects (no new event or field):

- `ListMcpResources` / `ReadMcpResource` (deferred `Info` tools) are registered
  when the first dynamic server declares the MCP resources capability; if they
  were already registered at startup they are refreshed to cover the new
  server. A server added without the resources capability does not register
  them (once registered, it is listed as `[<server>] resources not supported`).
- `ToolSearch`'s deferred-tool catalog is refreshed after each dynamic server
  connects so dynamically registered deferred tools are discoverable.
- `mcp_ready.tools` still lists only the server's own MCP tool names.

**Lifecycle:**

```
Agent  → stdout: {"type":"ready",...}
Client → stdin:  {"type":"add_mcp_server","name":"tools","transport":"stdio","command":"node","args":["bridge.js"]}
Agent  → stdout: {"type":"mcp_ready","name":"tools","tools":["tool_a","tool_b"]}
Client → stdin:  {"type":"message","msg_id":"m1","content":"Hello"}
                  ↑ first message ends the injection window
```

### 2.9 `ping`

Heartbeat probe. The agent responds immediately with a `pong` event.

```json
{
  "type": "ping"
}
```

Can be sent at any time — during idle, during message processing, or during tool execution. The agent always responds with `{"type":"pong"}`.

### 2.10 `answer_question`

Deliver the user's answer (or decline) to a pending `ask_user_question` event.

```json
{
  "type": "answer_question",
  "call_id": "call_ask_1",
  "answers": [
    {"question": "Which database?", "labels": ["PostgreSQL"]}
  ]
}
```

Decline form:

```json
{
  "type": "answer_question",
  "call_id": "call_ask_1",
  "decline": true
}
```

`answers` with a non-empty list resolves the question as answered; `decline: true` or missing/empty answers resolves it as declined. The agent emits an `info` event reporting whether a pending question existed. A `stop` command cancels all pending questions.

### 2.11 `decide_plan`

Deliver the user's approve/reject decision for a pending `plan_submitted` event.

Approve:

```json
{
  "type": "decide_plan",
  "call_id": "call_plan_1",
  "approved": true
}
```

Reject with optional feedback (trimmed, ≤2000 characters; longer feedback is rejected without consuming the pending request):

```json
{
  "type": "decide_plan",
  "call_id": "call_plan_1",
  "approved": false,
  "feedback": "Add a rollback section first."
}
```

The agent emits an `info` event reporting delivery. A `stop` command cancels all pending plan approvals.

### 2.12 `answer_elicitation`

Deliver the host's answer for a pending `elicitation_request` event.

```json
{
  "type": "answer_elicitation",
  "request_id": "elicit-1",
  "action": "accept",
  "content": { "allow": true }
}
```

| Field | Type | Description |
|-------|------|-------------|
| `request_id` | string | Must match a pending `elicitation_request` |
| `action` | string | `accept` \| `decline` \| `cancel` |
| `content` | object? | Submitted form values for `accept`; defaults to `{}` when omitted. Ignored for `decline`/`cancel` |

The response is forwarded to the MCP server as the JSON-RPC result of its
`elicitation/create` request (`{"action": "...", "content": {...}}`). The agent
emits an `info` event reporting whether a pending request existed. A `stop`
command cancels all pending elicitations.

After the first `message`, any further `add_mcp_server` commands are rejected:

```json
{
  "type": "error",
  "error": {
    "code": "protocol_error",
    "message": "AddMcpServer 'name': rejected — only allowed before first Message",
    "retryable": false
  }
}
```

## 3. Lifecycle

### 3.1 Startup

```
Client spawns:
  aionrs --json-stream \
    --provider anthropic \
    --model claude-sonnet-4-20250514 \
    --max-tokens 8192 \
    --max-turns 30

Environment variables set by client:
  ANTHROPIC_API_KEY=sk-...
  # or OPENAI_API_KEY, AWS_REGION, etc.

Agent initializes → stdout: {"type":"ready","session_id":"a1b2c3",...}
```

**Pre-message phase (optional):**

Between receiving `ready` and sending the first `message`, the client may inject MCP servers via `add_mcp_server` commands. The agent connects each server and emits `mcp_ready` when ready. This phase ends when the first `message` is sent.

**Session lifecycle flags** (mutually exclusive):

| Flag | Description |
|------|-------------|
| `--session-id <ID>` | Use a specific session ID instead of auto-generating one. Errors if the ID already exists. |
| `--resume <ID>` | Resume a previous session (loads conversation history). Use `latest` to resume the most recent. |
| `--fork-session` | With `--resume`: fork the session into a NEW session id instead of continuing the original. The `ready` event's `session_id` carries the new id. |

```bash
# New session with a custom ID
aionrs --json-stream --session-id my-conv-123 --provider openai --model gpt-4o

# Resume an existing session
aionrs --json-stream --resume my-conv-123 --provider openai --model gpt-4o

# Fork an existing session into a new id (read it from `ready.session_id`)
aionrs --json-stream --resume my-conv-123 --fork-session --provider openai --model gpt-4o
```

### 3.2 Message Turn

```
Client → stdin:  {"type":"message","msg_id":"m1","content":"Hello"}
Agent  → stdout: {"type":"stream_start","msg_id":"m1"}
Agent  → stdout: {"type":"text_delta","text":"Hi! ","msg_id":"m1"}
Agent  → stdout: {"type":"text_delta","text":"How can I help?","msg_id":"m1"}
Agent  → stdout: {"type":"stream_end","msg_id":"m1","usage":{...}}
```

### 3.3 Tool Approval Flow

```
Client → stdin:  {"type":"message","msg_id":"m2","content":"Create a hello.rs file"}
Agent  → stdout: {"type":"stream_start","msg_id":"m2"}
Agent  → stdout: {"type":"text_delta","text":"I'll create the file.","msg_id":"m2"}
Agent  → stdout: {"type":"tool_request","msg_id":"m2","call_id":"t1","tool":{"name":"Write","category":"edit",...}}
  ← Agent PAUSES here, waiting for approval →
Client → stdin:  {"type":"tool_approve","call_id":"t1","scope":"once"}
Agent  → stdout: {"type":"tool_running","msg_id":"m2","call_id":"t1","tool_name":"Write"}
Agent  → stdout: {"type":"tool_result","msg_id":"m2","call_id":"t1","status":"success",...}
Agent  → stdout: {"type":"text_delta","text":"File created successfully.","msg_id":"m2"}
Agent  → stdout: {"type":"stream_end","msg_id":"m2","usage":{...}}
```

### 3.4 Multi-Tool Parallel Execution

When the LLM requests multiple tools in one turn within the current run, the
agent emits multiple `tool_request` events. Client can
approve/deny them independently.

```
Agent  → stdout: {"type":"tool_request","call_id":"t1","tool":{"name":"Read","category":"info",...}}
Agent  → stdout: {"type":"tool_request","call_id":"t2","tool":{"name":"Read","category":"info",...}}
Client → stdin:  {"type":"tool_approve","call_id":"t1","scope":"once"}
Client → stdin:  {"type":"tool_approve","call_id":"t2","scope":"once"}
Agent  → stdout: {"type":"tool_running","call_id":"t1",...}
Agent  → stdout: {"type":"tool_running","call_id":"t2",...}
Agent  → stdout: {"type":"tool_result","call_id":"t1",...}
Agent  → stdout: {"type":"tool_result","call_id":"t2",...}
```

### 3.5 Shutdown

Client closes stdin (EOF) or sends SIGTERM. Agent cleans up and exits.

## 4. Error Handling

### 4.1 Invalid Command

If client sends malformed JSON or unknown command type:

```json
{
  "type": "error",
  "msg_id": null,
  "error": {
    "code": "protocol_error",
    "message": "Unknown command type: foo",
    "retryable": false
  }
}
```

### 4.2 Provider Errors

Agent should emit error and let the conversation continue if possible:

```json
{
  "type": "error",
  "msg_id": "m3",
  "error": {
    "code": "provider_error",
    "message": "Rate limit exceeded. Retry after 30s.",
    "retryable": true
  }
}
```

### 4.3 Fatal Errors

For unrecoverable errors, agent emits error and exits with non-zero status:

```json
{
  "type": "error",
  "msg_id": null,
  "error": {
    "code": "config_error",
    "message": "ANTHROPIC_API_KEY not set",
    "retryable": false
  }
}
```

## 5. Configuration via CLI Flags

When spawned in `--json-stream` mode, all configuration is passed via CLI flags and environment variables:

```bash
aionrs --json-stream \
  --provider <anthropic|openai|bedrock|vertex> \
  --model <model-id> \
  --max-tokens <N> \
  --max-turns <N> \
  --base-url <URL> \
  --system-prompt <TEXT> \
  --auto-approve          # Start in yolo mode
  --workspace <PATH>      # Working directory for file operations
```

**Environment variables** (set by client before spawn):

| Provider | Variables |
|----------|-----------|
| Anthropic | `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL` |
| OpenAI | `OPENAI_API_KEY`, `OPENAI_BASE_URL` |
| Bedrock | `AWS_REGION`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_PROFILE` |
| Vertex AI | `GOOGLE_APPLICATION_CREDENTIALS`, `VERTEX_PROJECT_ID`, `VERTEX_REGION` |

## 6. Protocol Versioning

The `ready` event includes a `version` field. Clients should check version compatibility.

- **Minor version bump**: New optional event types or fields added (backward compatible)
- **Major version bump**: Breaking changes to existing events/commands

Current version: `0.3.0` (from `0.2.0`: added the optional `subagent_step` event
and the optional `steps_total`, `result_excerpt`, and `error_excerpt` fields on
`subagent_update`; clients that ignore unknown event types and optional fields
remain compatible). The Rust constant is
`aion_protocol::JSON_STREAM_PROTOCOL_VERSION`.
