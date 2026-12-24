# Advanced Features

## Sub-Agent Spawning

The LLM can use the Spawn tool to create independent sub-agents that run tasks in parallel. Each sub-agent has its own conversation context, inherits the parent agent's runtime tool policy, and shares the parent agent's LLM provider (connection pool reuse). Fork-mode overrides can further restrict inherited tools but cannot restore tools denied to the parent.

Sub-agents are session-scoped and in-process. They are distinct from team members (managed by the AionCore `team_*` MCP tools, which run as separate sessions/processes) and from fork-mode skill sub-agents (which stay blocking and do not enter the sub-agent manager).

### Use Cases

- "Search these 3 files simultaneously and summarize each"
- "Run tests and lint in parallel"
- "Search for X in the codebase while reading Y"

### Foreground vs. background

- **Foreground** (`Spawn` without `run_in_background`): blocks until every task
  finishes and returns the combined results exactly as before.
- **Background** (`Spawn` with `run_in_background: true`): starts one driver
  task per sub-agent, returns `Started subagent <id> (<name>)` per task
  immediately, and is managed with:
  - `ListAgents { include_closed? }` — list status, turns, tokens, elapsed
    time, prompt preview (category `info`, visible in Plan Mode)
  - `WaitAgent { ids?, all?, timeout_ms? }` — wait for terminal states and
    read results (single result capped at 16,000 chars)
  - `SendMessage { id, message }` — queue a message for the next turn while
    running, or start a new turn from completed/failed/interrupted history
    (queued messages are discarded if the sub-agent is interrupted, fails, or
    is closed before they run)
  - `InterruptAgent { id }` — interrupt a running sub-agent; the current turn
    and in-flight tool call are cancelled immediately (tool child processes are
    terminated) and pre-interrupt queued messages are discarded
  - `ResumeAgent { id, message? }` — resume a stopped sub-agent (default
    prompt: `Continue from where you stopped and complete the original task.`)
  - `CloseAgent { id }` — interrupt, release engine/buffers, and free the
    concurrency and retention slots (idempotent)

Background completion notifies the parent automatically: when a background
sub-agent reaches `completed` or `failed`, a compact notice (name, id, status,
turns, token usage, elapsed time, and a truncated result/error excerpt) is
queued immediately at the terminal transition. The parent model sees pending
notices before its next model turn while the current run is still active, or
at the start of its next run (for example the next user message) if the run had
already finished. Injection appends a synthetic `user` message that clearly
states it is an automatic notice, not a user request; it never interrupts the
current stream or tool round and never starts a new turn by itself.

Notification rules:

- Only `completed` and `failed` runs notify; `interrupted` and `closed` do not.
- `WaitAgent` and `ListAgents` acknowledge terminal entries they return, and
  `InterruptAgent`, `CloseAgent`, and starting a new run with
  `SendMessage`/`ResumeAgent` acknowledge the observed run. Acknowledged
  results are not repeated as notifications.
- `SendMessage`/`ResumeAgent` start a new run version of the sub-agent; its
  terminal state notifies again.
- The queue holds at most 16 undelivered notices (the oldest is dropped with a
  warning). Each excerpt is capped at `notify_excerpt_chars` characters and
  each rendered notice message at 4 KiB.
- `notify_parent = false` disables sub-agent notice generation and leaves the
  parent prompt unchanged.
- Background commands started with `ExecCommand` `run_in_background=true` also
  notify when they reach `completed`, `failed`, or `killed`, using the same
  queue and injection boundaries. The notice carries the task id, status, exit
  code, output path, and elapsed time — never the output body; read it with
  `BashOutput` or `Monitor`. `BashOutput`, `Monitor`, `TaskOutput`, `KillShell`,
  and `ListBackgroundTasks` acknowledge terminal tasks they return so the same
  state is not delivered twice. `notify_background_tasks = false` disables
  background command notices while keeping host `background_task_update`
  events intact.
- Background commands started without `run_in_background` are moved to the
  background automatically when they run longer than
  `[tools] exec_auto_background_ms` (default `30000`, `0` disables) and no
  explicit `timeout` was given; an explicit `timeout` is enforced strictly and
  never promoted. Sleep-class commands are never promoted. Foreground sleep
  waits at or above `[tools] exec_sleep_guard_ms` (default `10000`, `0`
  disables) — including sleeps inside loops or unparseable sleep durations —
  are rejected with guidance. `Monitor` waits for background command output
  until a substring appears on a complete line, a number of new lines arrive,
  the task finishes, the timeout elapses, or the turn is cancelled, sharing the
  read cursor with `BashOutput`/`TaskOutput`.
- Background sub-agents emit lightweight `subagent_step` events
  (`running` / `done` / `error`) for tool-call lifecycles through
  `OutputSink::emit_subagent_step` (`ProtocolEvent::SubagentStep`). They carry
  only tool name, status, ids, and optional elapsed time — never tool input,
  tool output, or model text/thinking. Steps are coalesced and flushed in
  batches (about 250 ms), capped at 30 emitted steps per sub-agent, and the
  cumulative count beyond the cap is reported as `steps_total` on
  `subagent_update`. After 30 steps no further `subagent_step` events are
  emitted. Foreground `Spawn` stays silent, and sub-agent internal text is
  never nested into the parent stream.

Known limitations: sub-agent state, results, queued notices, and step events
live only in memory — rebuilding the engine/session drops undelivered notices
and in-flight step updates. An idle parent turn is not woken automatically;
notices wait for the next user message or run start (IM channel sessions
therefore deliver them with the next message or final answer). Step events do
not enter the parent model context, are background-only, and stop after 30
emitted steps per sub-agent (`steps_total` still tracks the total).

### Lifecycle states

`running → completed | failed | interrupted → (resume) running`, and `closed`
as the terminal state. `InterruptAgent` preserves history so the sub-agent can
be resumed; `CloseAgent` is permanent.

### Limits

| Setting | Default | Range | Description |
|---------|---------|-------|-------------|
| `max_parallel` | 5 | 1–16 | Running background entries plus the tasks of a foreground `Spawn` call |
| `max_turns` | 200 | 1–1000 | Default per-sub-agent run turn limit (override per task, ≤ config) |
| `max_output_tokens` | 4096 | 256–32768 | Default per-response output token limit (override per task, ≤ config) |
| `max_total` | 32 | 1–128 | Non-closed entries retained per session (running/completed/failed/interrupted; closed excluded) |
| `notify_parent` | `true` | `true` / `false` | Queue a completion notice for the parent when a background sub-agent finishes (`completed` or `failed`) |
| `notify_excerpt_chars` | 1000 | 0–4000 | Maximum result/error excerpt characters per notice (0 omits the excerpt) |
| `notify_background_tasks` | `true` | `true` / `false` | Queue a notice for the conversation when a background `ExecCommand` task reaches a terminal state |
| `approval_channel` | `inherit` | `inherit` / `auto_approve` | `inherit` bubbles sub-agent approval requests to the parent approval channel when one exists; `auto_approve` keeps silent auto-approval |
| `approval_fallback` | `auto_approve` | `auto_approve` / `deny` | Behavior when approval is needed but no parent channel exists (`deny` fails closed) |

### Configuration

Only the **user-level** config (`<config dir>/aionrs/config.toml`) may set
`[subagent]`; a project `.aionrs.toml` section is ignored with a warning (same
trust model as `[tools]`). Out-of-range values are clamped to the bounds above
with a warning.

```toml
[subagent]
max_parallel = 5
max_turns = 200
max_output_tokens = 4096
max_total = 32
notify_parent = true
notify_excerpt_chars = 1000
notify_background_tasks = true
approval_channel = "inherit"
approval_fallback = "auto_approve"
```

Exceeding `max_parallel` or `max_total` returns an explicit error and starts
nothing (no queueing, no automatic eviction).

### Behavior

- Sub-agent approvals follow `approval_channel`: with `inherit` and a parent
  approval channel (host approval manager + protocol writer), a tool that needs
  confirmation raises the request on the parent channel with a
  `[subagent <name>]` description label; `permission_request` hooks run first.
  Without a parent channel the `approval_fallback` setting decides between
  legacy auto-approval (`auto_approve`) and fail-closed denial (`deny`).
  `auto_approve` mode keeps the legacy silent behavior. Denied tools are still
  excluded (`exec_command_requires_explicit_approval` keeps `ExecCommand`
  unavailable to sub-agents).
- Sub-agents cannot exceed the parent agent's runtime tool policy
- Sub-agents run with the existing 6-tool registry (Read, Write, Edit,
  ExecCommand, Grep, Glob); they cannot call `Spawn` or the lifecycle tools
- Sub-agents do not save sessions and run silently (no stdout output)
- Background lifecycle updates are emitted through
  `OutputSink::emit_subagent_update` (`ProtocolEvent::SubagentUpdate` with
  `subagent_id`, `name`, `status`, optional `parent_call_id`, `description`,
  `turns`, `tokens_in`, `tokens_out`, `elapsed_ms`, `steps_total`, and — on
  terminal states — `result_excerpt` for `completed` / `error_excerpt` for
  `failed`: plain text, whitespace-collapsed, capped at 1000 characters
  (999 + `…`), omitted when empty or for `running`/`interrupted`/`closed`;
  tool inputs and tool output bodies are never included)
- Session shutdown (`close_all` / `close_all_and_wait`) cancels and closes all
  remaining background sub-agents

---

## Hook System

Event-driven hooks execute shell commands at lifecycle points (tool calls,
session and turn boundaries, user prompt submission, compaction, sub-agents,
permission checks, session stop), enabling auto-formatting, linting, auditing,
guards, and context injection. Every hook invocation also emits a
metadata-only `hook_event` observability notice (event, hook name, action,
level, tool name — never payloads, commands or output text); see
[JSON Stream Protocol](json-stream-protocol.md#120-hook_event).

### Hook Types

| Event (`[[hooks.<event>]]`) | Trigger | Blocking? | `matcher` subject |
|------|---------|-----------|-------------------|
| `pre_tool_use` | Before a tool runs (after approval) | Non-zero exit, timeout or execution failure blocks the tool | tool name |
| `post_tool_use` | After a tool call **succeeds** | No; errors are logged | tool name |
| `post_tool_use_failure` | After a tool call returns an error (does **not** also run `post_tool_use`) | No | tool name |
| `permission_request` | Before the user is asked to approve a tool (only when approval is actually needed: never under `auto_approve`, `allow_list`, or session-level auto-approval) | **Deny-only (fail-closed)**: non-zero exit, timeout or execution failure denies the call with `Blocked by hook` / hook error; it can never approve | tool name |
| `stop` | When the agent session ends (CLI exit, `/exit`) | No | none (ignored) |
| `session_start` | CLI session start or resume, and after `/clear` / `/compact` | No | source: `startup`, `resume`, `clear`, `compact` |
| `user_prompt_submit` | Before the user prompt enters history | Yes: non-zero exit, timeout or execution failure aborts the turn before any model call | none (ignored) |
| `pre_compact` | Before microcompact or autocompact runs, and before `/compact` | No (advisory; cannot block compaction) | trigger: `auto`, `manual` |
| `subagent_start` | Before a sub-agent (foreground or background) starts a run | No | mode: `foreground`, `background` |
| `subagent_stop` | After a sub-agent run ends | No | mode: `foreground`, `background` |
| `turn_end` | When a model run finishes naturally (returns `completed`, `interrupted`, or `failed`) | No (advisory) | turn status: `completed`, `interrupted`, `failed` |
| `session_end` | When the host session exits (aionrs CLI natural exit; hosts call `AgentEngine::run_session_end_hooks`) | No (advisory; bounded by a 3 s grace window) | reason: `exit` |
| `post_compact` | After a compaction pass succeeds: microcompact, autocompact, or `/compact` | No (advisory) | trigger: `auto`, `manual` |
| `permission_denied` | After a tool call is denied (approval denial, terminal user denial, `permission_request` hook denial, or `pre_tool_use` block) | No (advisory) | tool name |
| `notification` | When a pending background/sub-agent notice is injected into the parent run | No (advisory) | notification type: `background_notice` |
| `task_created` | After a solo task-board `TaskCreate` succeeds | No (advisory) | task id |
| `task_completed` | After a solo task-board `TaskUpdate` sets `status = completed` | No (advisory) | task id |
| `stop_failure` | When a model run ends as `failed` or `interrupted` | No (advisory) | stop status: `failed`, `interrupted` |

Notes:
- `pre_tool_use` runs after tool approval; `permission_request` runs before the
  approval prompt. `permission_request` never fires for `AskUserQuestion` or
  `ExitPlanMode` (which have their own host flows).
- A successful `user_prompt_submit` hook may inject its **stdout** into that
  turn's context as an extra text block (`[hook:<name>] <stdout>`). Multiple
  hooks are joined with blank lines and capped at 64 KiB. stderr is never
  injected.
- A successful `post_tool_use` hook may likewise inject its **stdout** as a
  follow-up context block for the next model request (`[hook:<name>] <stdout>`,
  joined with blank lines, capped at 64 KiB on a UTF-8 boundary with
  `...[truncated]`). Empty stdout injects nothing; the tool result itself is
  unchanged. This applies uniformly to built-in tools and MCP tools.
  `post_tool_use_failure` stdout is only logged and is **not** injected.
- `turn_end` fires once per engine run that actually started a model turn:
  `completed` (normal `EndTurn`, turn-budget/max-token endings), `interrupted`
  (cancelled run), or `failed` (provider/engine error). A prompt blocked by
  `user_prompt_submit` or a slash command never starts a turn and does not fire
  it. `stop` remains the host-driven cancel/kill/delete hook. Sub-agent runs
  also fire `turn_end` (they inherit the parent hook config and additionally
  emit `subagent_stop`).
- `session_end` is advisory and non-blocking: the host waits at most **3
  seconds** for it on exit; hooks still running afterwards are abandoned and
  their process tree is terminated.
- `subagent_stop` status values: `completed`, `failed`, `interrupted`,
  `closed`. Foreground sub-agents leave `SUBAGENT_ID` unset; background
  sub-agents receive their `sa_…` id.
- The six lifecycle events `post_compact`, `permission_denied`,
  `notification`, `task_created`, `task_completed`, and `stop_failure` are all
  advisory and non-blocking: they never block or change tool execution,
  compaction, notification injection, task-board updates, or the turn result.
  Their stdout is only logged and is **never injected** into the model
  context. Their default timeout is 30 seconds; consider a shorter
  `timeout_ms` (for example 5000) for these observers.
- `post_compact` fires after a successful compaction. A pass that runs
  microcompact and then autocompact fires once per strategy; `/compact` fires
  after `session_start(compact)` with `trigger=manual`. A no-op or failed
  compaction does not fire it. Microcompact reports `COMPACT_FREED_TOKENS`
  (estimated); autocompact/manual report `CONTEXT_TOKENS_BEFORE`,
  `CONTEXT_TOKENS_AFTER`, and `COMPACT_MESSAGES_SUMMARIZED`. No message or
  summary text is exposed.
- `permission_denied` fires for denials at the orchestration layer:
  approval denial (`PERMISSION_DENIED_SOURCE=approval`, including deny
  fallbacks), terminal user denial (`user`), `permission_request` hook denial
  (`permission_request_hook`), and `pre_tool_use` block
  (`pre_tool_use_hook`). Approved or auto-approved calls and user aborts
  (`Quit`) do not fire it. It is the only new event that supports
  `tool_match` / `file_match`. Hook output cannot turn a denial into an
  approval. Engine-level `tool_policy`/fork/plan-mode rejections are not
  included.
- `notification` fires only when a pending background/sub-agent completion
  notice is actually injected into a parent run (run start or turn boundary),
  with `NOTIFICATION_TYPE=background_notice` and `NOTIFICATION_TEXT` carrying
  the injected notice text (capped at 64 KiB). No pending notice means no
  event.
- `task_created` and `task_completed` fire after successful solo task-board
  tool calls (`TaskCreate` / `TaskUpdate` with `status = completed`), after
  `post_tool_use`. Fields are parsed best-effort from the task tool summary
  line. Other statuses, failed tool calls, other tools, and the team task
  board do not trigger them. Repeated `completed` updates fire
  `task_completed` again. Standard sub-agents use a fixed tool pool with no
  task-board tools and do not trigger them; fork sub-agents inherit the
  parent tool pool (including `TaskCreate` / `TaskUpdate`) and share the task
  board, so their successful task-board calls do trigger these events.
- `stop_failure` fires alongside `turn_end` when the run ends as `failed` or
  `interrupted`, with `STOP_ERROR_KIND` (`interrupted`, `api_error`,
  `provider_error`, `context_too_long`, `tool_call_malformed`,
  `tool_call_failures`, `user_aborted`, `other`) and `STOP_ERROR_MESSAGE`
  (capped at 64 KiB). Completed runs (including `MaxTurns`, `MaxTokens`, and
  finalization fallback) and `user_prompt_submit`-blocked prompts do not fire
  it. It runs even when `turn_end` is not configured.
- Skill frontmatter hooks still expose only the ten skill-supported events;
  the six new lifecycle events are config-only (`config.toml`), and unknown
  names in skill frontmatter are ignored with a warning. `teammate_idle` is a
  team-layer concern in the host and is not an aionrs hook event.
- Sub-agents inherit the parent's hook configuration (same trust model).
- Events without a subject (`stop`, `user_prompt_submit`) ignore `matcher`.
- Strict ExecCommand approval: with
  `[tools] exec_command_requires_explicit_approval = true` (default `false`,
  user-level config only), `ExecCommand` always needs explicit approval and
  "always" answers do not persist the `exec` category. Under that switch,
  `permission_request` fires for `ExecCommand` even when `auto_approve`,
  `allow_list`, or YOLO/AutoEdit would normally skip the approval prompt, and
  `pre_tool_use` still runs before execution; sub-agents deny `ExecCommand`
  fail-closed because they have no approval channel.
- Hook invocations emit metadata-only `hook_event` notices (`event`, `hook`,
  `action` = `ran|blocked|failed|timed_out`, `level` = `info|warn`, optional
  `tool`) through `OutputSink::emit_hook_event`; they never include prompts,
  tool input/output, hook commands or hook output text.
- Compatibility: `pre_tool_use`, `post_tool_use` (for successful tools) and
  `stop` keep their previous behavior. `post_tool_use` no longer runs for
  failed tool calls — configure `post_tool_use_failure` for those.

### Configuration

```toml
# Auto-format Rust files after modification
[[hooks.post_tool_use]]
name = "rustfmt"
tool_match = ["Write", "Edit"]
file_match = ["*.rs"]
command = "rustfmt \"$TOOL_INPUT_FILE_PATH\""

# Auto-format TypeScript files after modification
[[hooks.post_tool_use]]
name = "prettier"
tool_match = ["Write", "Edit"]
file_match = ["*.ts", "*.tsx"]
command = "npx prettier --write \"$TOOL_INPUT_FILE_PATH\""

# Audit ExecCommand commands
[[hooks.post_tool_use]]
name = "audit-log"
tool_match = ["ExecCommand"]
command = "echo \"$(date): $TOOL_INPUT_COMMAND\" >> .aionrs/audit.log"

# Report tool failures
[[hooks.post_tool_use_failure]]
name = "log-failure"
tool_match = ["ExecCommand"]
command = "echo \"failed: $TOOL_INPUT_COMMAND\" >> .aionrs/failures.log"

# Run lint on session end
[[hooks.stop]]
name = "final-lint"
command = "cargo clippy --quiet 2>&1 | tail -5"

# Print environment info on startup or resume
[[hooks.session_start]]
name = "env-info"
matcher = "startup|resume"
command = "git rev-parse --abbrev-ref HEAD"

# Guard prompts (non-zero exit blocks the turn) and inject context via stdout
[[hooks.user_prompt_submit]]
name = "secret-guard"
command = "printf '%s' \"$USER_PROMPT\" | grep -qi 'top-secret' && exit 1 || exit 0"

[[hooks.user_prompt_submit]]
name = "branch-context"
command = "echo \"current branch: $(git rev-parse --abbrev-ref HEAD)\""

# Advisory notice before compaction
[[hooks.pre_compact]]
name = "compact-log"
command = "echo \"compacting ($COMPACT_TRIGGER), context=$CONTEXT_TOKENS\" >> .aionrs/compact.log"

# Sub-agent lifecycle tracing
[[hooks.subagent_start]]
name = "sub-start"
command = "echo \"start $SUBAGENT_NAME ($SUBAGENT_MODE)\" >> .aionrs/subagents.log"

[[hooks.subagent_stop]]
name = "sub-stop"
command = "echo \"stop $SUBAGENT_NAME: $SUBAGENT_STATUS turns=$SUBAGENT_TURNS\" >> .aionrs/subagents.log"

# Deny dangerous commands before the approval prompt appears
[[hooks.permission_request]]
name = "deny-rm-rf"
tool_match = ["ExecCommand"]
command = "printf '%s' \"$TOOL_INPUT_COMMAND\" | grep -q 'rm -rf /' && exit 1 || exit 0"

# Record how each turn ended (advisory)
[[hooks.turn_end]]
name = "turn-log"
matcher = "completed|failed|interrupted"
command = "echo \"turn $TURN_STATUS turns=$TURN_TURNS\" >> .aionrs/turns.log"

# Clean up when the session exits (advisory, 3 s grace window)
[[hooks.session_end]]
name = "cleanup"
matcher = "exit"
command = "rm -f .aionrs/tmp-*"
```

### Environment Variables

Hook variables are passed as **environment variables**. They are never
substituted into the command text, so a value containing `;`, `|`, `&&` or
`$()` is plain data and cannot inject commands. Reference them with your
shell's own syntax and always quote the value:

- POSIX shells (`sh`/`bash`/`zsh`): `"$TOOL_INPUT_FILE_PATH"`
- cmd: `"%TOOL_INPUT_FILE_PATH%"`
- PowerShell: `"$env:TOOL_INPUT_FILE_PATH"`

Every hook payload value is capped at **64 KiB**; larger values are truncated
on a UTF-8 boundary and end with `...[truncated]`.

| Variable | Description |
|----------|-------------|
| `HOOK_EVENT` | Event name (`pre_tool_use`, `session_start`, …) |
| `HOOK_HOOK_NAME` | The `name` of the hook being executed |
| `SESSION_ID` | Current session id (when available) |
| `TOOL_NAME` | Tool name (tool events, `permission_request`, `permission_denied`) |
| `TOOL_INPUT` | Full tool input JSON (tool events, `permission_request`, `permission_denied`) |
| `TOOL_INPUT_FILE_PATH` | File path (if the tool has a `file_path` parameter: `Read`, `Write`, `Edit`, `ViewImage`) |
| `TOOL_INPUT_COMMAND` | Shell command: reads `command` when present, otherwise `cmd` (`ExecCommand` uses `cmd`). `ApplyPatch` and other tools without these keys expose their input via `TOOL_INPUT` |
| `TOOL_INPUT_PATTERN` | Search pattern (if the tool has a `pattern` parameter: `Grep`, `Glob`) |
| `TOOL_OUTPUT` | Tool output or error content (`post_tool_use`, `post_tool_use_failure`) |
| `PERMISSION_CATEGORY` | Tool category (`info`, `edit`, `exec`, …) for `permission_request` / `permission_denied` |
| `PERMISSION_DENIED_SOURCE` | Who denied the call: `approval`, `user`, `permission_request_hook`, or `pre_tool_use_hook` (`permission_denied`) |
| `PERMISSION_DENIED_REASON` | Denial reason text (`permission_denied`, capped at 64 KiB) |
| `SESSION_SOURCE` | `startup`, `resume`, `clear`, or `compact` for `session_start` |
| `USER_PROMPT` | User prompt text for `user_prompt_submit` |
| `COMPACT_TRIGGER` | `auto` or `manual` for `pre_compact` and `post_compact` |
| `CONTEXT_TOKENS` | Current estimated context tokens for `pre_compact` |
| `COMPACT_STRATEGY` | `microcompact` or `autocompact` (`post_compact`) |
| `CONTEXT_TOKENS_BEFORE` | Estimated context tokens before compaction (`post_compact`) |
| `CONTEXT_TOKENS_AFTER` | Estimated context tokens after compaction (`post_compact`) |
| `COMPACT_FREED_TOKENS` | Tokens freed by microcompact (`post_compact`, estimated) |
| `COMPACT_MESSAGES_SUMMARIZED` | Messages summarized for autocompact/manual compaction (`post_compact`) |
| `NOTIFICATION_TYPE` | Notification kind for `notification` (`background_notice`) |
| `NOTIFICATION_TEXT` | Injected notification text for `notification` (capped at 64 KiB) |
| `TASK_ID` | Task id, e.g. `t1` (`task_created`, `task_completed`) |
| `TASK_STATUS` | Task status from the tool result (`task_created`, `task_completed`) |
| `TASK_SUBJECT` | Task subject parsed from the summary line (`task_created`, `task_completed`) |
| `TASK_OWNER` | Task owner label, `-` when unset (`task_created`, `task_completed`) |
| `TASK_BLOCKED` | `true` or `false` (`task_created`) |
| `TASK_BLOCKED_BY` | Comma-separated dependency ids (`task_created`) |
| `STOP_STATUS` | `failed` or `interrupted` (`stop_failure`) |
| `STOP_ERROR_KIND` | Error kind for `stop_failure` |
| `STOP_ERROR_MESSAGE` | Error message text for `stop_failure` (capped at 64 KiB) |
| `SUBAGENT_ID` | Sub-agent id (background sub-agents) for `subagent_start`/`subagent_stop` |
| `SUBAGENT_NAME` | Sub-agent name |
| `SUBAGENT_MODE` | `foreground` or `background` |
| `SUBAGENT_STATUS` | `completed`, `failed`, `interrupted`, or `closed` (`subagent_stop`) |
| `SUBAGENT_TURNS` | Model turns used (`subagent_stop`, when available) |
| `TURN_STATUS` | `completed`, `interrupted`, or `failed` (`turn_end`) |
| `TURN_TURNS` | Model turns counted in the run (`turn_end`, when completed) |
| `SESSION_END_REASON` | Why the session ended, e.g. `exit` (`session_end`) |

### Project hooks are opt-in

Hooks defined in a project's `.aionrs.toml` travel with the repository, so they
are **ignored by default**. Hooks in the user-level config
(`<config dir>/aionrs/config.toml`) always run. To trust a repository's hooks,
set this in the **user-level** config only:

```toml
trust_project_hooks = true
```

The opt-in applies to all 18 hook events. A project file cannot enable this
for itself. The same switch gates hooks declared in the frontmatter of project
skills under `.aionrs/skills/`; hooks from user-level skills are unaffected.

### Matching Rules

- `tool_match`: glob patterns matching tool names; empty = match all. Only
  meaningful for tool events; ignored (with a warning at config load) on
  lifecycle events.
- `file_match`: glob patterns matching file paths; empty = match all. Only
  meaningful for tool events.
- `matcher`: optional glob filter for non-tool subjects (see the table above).
  Alternatives may be separated with `|` or `,` (for example
  `"startup|resume"`); empty/absent = match all.
- Default timeout: 30 seconds, configurable via `timeout_ms`.

---

## Prompt Caching (Anthropic)

Prompt caching stores system prompts and tool definitions on Anthropic's servers, so subsequent requests only process the changed parts.

- **First request**: full input token cost + 25% write premium
- **Subsequent requests**: cached portion costs only 10%
- **Cache TTL**: 5 minutes (auto-renewed on each hit)

### Configuration

```toml
[providers.anthropic]
api_key = "sk-ant-xxx"
prompt_caching = true   # default true (Anthropic only)
```

### Token Stats

With caching enabled, stats show cache data:

```
[turns: 3 | tokens: 100 in (5000 cached) / 200 out | cache: 5000 created, 5000 read]
```

---

## VCR Recording & Replay

Record real API interactions and replay them in tests — no API key or network needed.

### Usage

```bash
# Record mode
VCR_MODE=record VCR_CASSETTE=tests/cassettes/my_test.json \
  aionrs -k sk-ant-xxx "Read Cargo.toml"

# Replay mode (in tests)
VCR_MODE=replay VCR_CASSETTE=tests/cassettes/my_test.json \
  aionrs "Read Cargo.toml"
```

### Features

- Auto-sanitization: sensitive headers (api-key, auth, token) are replaced with `[REDACTED]` during recording
- JSON-formatted cassette files, editable by hand
- Supports recording/replay of SSE streaming responses

---

## Ephemeral Prompt (Host Consultations)

`AgentEngine::run_ephemeral_prompt` runs a single tool-less provider turn over a
copy of the current context plus a temporary user prompt, for host-internal
"invisible" consultations (for example asking the model whether to compact
context) that must not surface to the user or disturb the session.

```rust
let reply: EphemeralReply = engine.run_ephemeral_prompt("Should we compact?").await?;
```

Behavior and guarantees:

- **Request**: current system prompt + clone of the current history with the
  prompt appended as a temporary user message; `tools` is always empty (no
  tools are advertised and no tool calls are executed). The prompt is not
  parsed as a slash command.
- **Zero output**: no `OutputSink` method is called (no `stream_start`,
  `text_delta`, `thinking`, `tool_call`, `info`, `error`, `stream_end`, hook
  or observer events). Hosts receive zero frames.
- **No state changes**: history (`messages`), session state and session files,
  `total_usage`, `context_state`/`context_status`, turn ids, `msg_id` and cache
  diagnostics are left untouched. The session file is not rewritten.
- **No pipeline side effects**: `run_compaction` (microcompact/autocompact/
  emergency), `user_prompt_submit` / `pre_compact` / `turn_end` hooks,
  sub-agent notices, retries and finalization prompts are skipped.
- **Result**: `EphemeralReply { text, is_error }`. `text` is the complete
  visible assistant text. `is_error` is `true` when the model returned tool
  calls (ignored) or the stream ended with a non-`EndTurn` stop reason (for
  example `MaxTokens`); an empty clean `EndTurn` reply has `is_error == false`.
  Provider and stream errors are returned as `Err(AgentError)`.
- **Cancellation**: independent of the engine-wide cancel flag used by
  sub-agents. `run_ephemeral_prompt` is cancelled by dropping the future;
  `run_ephemeral_prompt_with_cancel(&mut self, prompt, &CancelFlag)` accepts a
  caller-owned flag and returns `AgentError::Interrupted` when it is set
  before or during the stream, without affecting normal runs.

Existing `run` / `run_with_blocks` behavior and the JSON stream protocol are
unchanged.

## Logging

Structured JSON file logging with daily rotation, powered by the `tracing` crate. All internal events (LLM requests/responses, tool execution, MCP connections, compaction) are captured with structured fields.

### Enabling

Three ways to enable logging, from highest to lowest priority:

1. **CLI parameter**: `--log-dir /path/to/logs` (automatically enables logging)
2. **Config file**: add a `[logging]` section (global or project-level)
3. **Default**: logging is disabled unless explicitly configured

```bash
# CLI — logs to /tmp/aionrs-logs at debug level
aionrs --log-dir /tmp/aionrs-logs --log-level debug "Read Cargo.toml"
```

### Configuration

```toml
[logging]
enabled = true       # enable file logging (default: false; auto-enabled when dir is set)
level = "info"       # tracing filter directives (default: "info")
dir = "/path/to/logs"  # log directory (default: platform-specific, see below)
```

The `level` field accepts standard tracing filter directives:

| Value | Effect |
|-------|--------|
| `"info"` | Info and above for all targets |
| `"debug"` | Debug and above for all targets |
| `"aion_providers=debug,info"` | Debug for providers, info for everything else |

### Default Log Directory

When `dir` is not set, logs go to the platform-specific location:

| Platform | Path |
|----------|------|
| macOS | `~/Library/Logs/aionrs/` |
| Linux | `$XDG_STATE_HOME/aionrs/logs/` or `~/.local/state/aionrs/logs/` |
| Windows | `{data_local_dir}/aionrs/logs/` |

### Log Format

Each line is a JSON object with structured fields:

```json
{"timestamp":"2026-05-13T12:12:52.431Z","level":"INFO","fields":{"message":"mcp server connected","server":"sentry","tools":20},"target":"aion_mcp","spans":[{"name":"agent_run","session_id":"abc-123","msg_id":"msg-456"}]}
```

Key fields:

| Field | Description |
|-------|-------------|
| `target` | Source crate (`aion_agent`, `aion_providers`, `aion_mcp`, etc.) |
| `spans[].session_id` | Session ID for correlating events within a conversation |
| `spans[].msg_id` | Message ID for correlating events within a single turn |

### Session Correlation

All events during `engine.run()` — LLM streaming, tool execution, compaction — are wrapped in an `agent_run` span carrying `session_id` and `msg_id`. This allows filtering all logs for a specific conversation:

```bash
# Find all events for a specific session
grep '"session_id":"abc-123"' 2026-05-13.aionrs.log | jq .
```

### Library Integration

When aionrs is used as a library (e.g. embedded in a backend server), the `create_file_layer()` API provides a composable tracing layer:

```rust
use aion_config::logging::{ResolvedLogging, create_file_layer};

let resolved = ResolvedLogging {
    enabled: true,
    level: "aion_agent=debug,aion_providers=debug".to_string(),
    dir: log_dir.to_path_buf(),
};
let (layer, guard) = create_file_layer(&resolved)?;

// Compose with your existing subscriber
tracing_subscriber::registry()
    .with(your_app_layer)
    .with(layer)  // aionrs logs → separate aionrs.log file
    .init();
```

The host application owns the global subscriber; aionrs library crates only emit tracing events and never initialize a subscriber themselves.

---

## AGENTS.md Hierarchical Loading

AGENTS.md files provide project-specific instructions that are automatically injected into the system prompt. Files are discovered hierarchically and merged from remote to near:

1. **Global**: `<config_dir>/aionrs/AGENTS.md` — user-level instructions for all projects
2. **Project hierarchy**: Walk up from cwd to the git root (or home directory), collecting every `AGENTS.md` found along the way

Files closer to the working directory appear later in the prompt and take precedence (via LLM recency bias). Each file is annotated with its absolute path for traceability.

### @include Directive

AGENTS.md files can include other files using `@` syntax:

- `@FILENAME` or `@./relative/path` — relative to the AGENTS.md file's directory
- `@~/path` — relative to home directory
- `@/absolute/path` — absolute path

Paths inside fenced code blocks are ignored. Includes are recursive (up to depth 5) with circular reference detection. Non-existent files and non-text files are silently skipped.

### Example

Given this structure:

```
my-workspace/
├── .git/
├── AGENTS.md          ← workspace rules
└── packages/
    └── server/
        └── AGENTS.md  ← server-specific rules
```

Running aion in `packages/server/` produces a system prompt containing both files, workspace first, then server.

---

## Memory System

Persistent, file-based memory that allows the agent to retain project-specific knowledge across sessions. Memory is automatically loaded into the system prompt at conversation start.

### Memory Types

| Type | Purpose |
|------|---------|
| `user` | User's role, goals, preferences, knowledge |
| `feedback` | Corrections and confirmations on work approach |
| `project` | Ongoing work context not derivable from code/git |
| `reference` | Pointers to external systems and resources |

### Storage

Memory files live in a per-project directory under the global config:

```
<config_dir>/aionrs/projects/<sanitized-project-path>/memory/
├── MEMORY.md              # Index (auto-loaded into prompt, max 200 lines)
├── user_role.md
├── feedback_testing.md
└── project_auth_rewrite.md
```

Each memory file uses YAML frontmatter:

```markdown
---
name: auth rewrite
description: Auth middleware rewrite driven by compliance
type: project
---

Auth middleware rewrite is driven by legal/compliance requirements.
```

### Configuration

Memory is enabled by default with no configuration required. The memory directory is resolved at agent bootstrap in this order:

1. `AgentBootstrap::memory_dir(Some(path))` (host-provided directory)
2. `Config.memory_dir` (when set programmatically by a host)
3. `auto_memory_dir(workspace)` — `<base>/projects/<sanitized-project-path>/memory/`, where `<base>` honors the `AIONRS_MEMORY_DIR` environment variable and otherwise falls back to the global config directory

The resolved directory is created at bootstrap (`ensure_memory_dir`); if it cannot be created, memory is disabled for that session (no prompt section, no `Memory` tool).

Override the base directory via environment variable (single-process/standalone use):

```bash
export AIONRS_MEMORY_DIR=/custom/path
```

### How It Works

1. Agent starts → memory directory resolved and created
2. `MEMORY.md` index loaded into system prompt (truncated at 200 lines / 25 KB)
3. Agent reads/writes memory files with the `Memory` tool (`list`, `read`, `write`, `delete`), which only touches files inside the memory directory
4. The `Memory` tool maintains the `MEMORY.md` index as memories are added, updated, or removed; `Write`/`Edit` keep their workspace boundary and are not used for memory

### Query-Based Recall (opt-in)

Off by default (`[memory.recall] enabled = false`, user-level config only). When enabled, at the start of each user turn (before the main model call) a lightweight side-query receives the candidate memory list (filenames + types + descriptions, no bodies) and the user's request text, with no conversation history and no tools. The model may select up to `max_selected` filenames; the engine validates them against the candidate whitelist, reads the files, and prepends a `<recalled_memories>` block to the user's message.

- Memories already shown in this conversation — previously injected in `<recalled_memories>` or read successfully with `Memory read` — are excluded from later candidate lists. The shown set is rebuilt from history on resume and after compaction.
- Any failure (timeout, provider error, unparseable reply, whitelist miss, read error) skips injection without affecting the main turn. After an empty or invalid selection, the next 3 user turns skip the side-query.
- The side-query is not counted in usage totals and emits no output events; only tracing logs (`memory recall completed` / `memory recall failed` / `memory recall skipped`) record counts, never memory bodies or the user request text.
- Queries shorter than 8 characters are skipped.
- Turns marked as non-user origin by the host (for example team auto-continue or mailbox wake-up turns delivered by AionCore) skip recall entirely: no side-query, no call-budget, shown-set or cooldown consumption. Standalone CLI and JSON-stream turns keep the default user origin.

```toml
[memory.recall]
enabled = false             # opt-in; false restores the previous behavior
max_selected = 5            # 1-10
max_candidates = 50         # 4-200
max_body_chars = 2000       # 200-8000 per memory body
max_total_chars = 8000      # 500-20000 for the whole block
timeout_ms = 5000           # 500-30000
max_calls_per_session = 12  # 0-50 (0 = unlimited)
```

---

## Plan Mode

A read-only exploration mode where the agent focuses on understanding the codebase and producing an implementation plan before making any changes.

### How It Works

1. Agent calls `EnterPlanMode` → tool access restricted to read-only (Read, Grep, Glob)
2. Agent explores code, designs approach, writes a structured plan in its response
3. Agent calls `ExitPlanMode` → full tool access restored, plan optionally saved to disk

### Configuration

```toml
[plan]
enabled = true                    # Register Plan Mode tools (default: true)
plan_directory = ".aionrs/plans"  # Where plan files are saved
```

### Workflow Phases

When in plan mode, the agent follows a structured 4-phase process:

1. **Understand** — Explore the codebase with read-only tools
2. **Design** — Identify files to modify, code to reuse
3. **Write the plan** — Compose a clear, actionable implementation plan
4. **Submit** — Call `ExitPlanMode` to restore full tool access

---

## Context Compression

A three-tier automatic compaction strategy that prevents context window overflow during long conversations.

### Tiers

| Tier | Trigger | Method | LLM Call |
|------|---------|--------|----------|
| **Microcompact** | Tool result count exceeds threshold or time gap (opt-in, off by default) | Clears old tool result content, keeping the N most recent | No |
| **Autocompact** | Input tokens approach context limit | LLM summarizes the conversation | Yes |
| **Emergency** | Input tokens near absolute limit | Blocks further API calls, asks user to start fresh | No |

### How It Works

- **Microcompact** is **off by default** (`micro_enabled = false`): clearing early tool results made models lose earlier output and repeat work (aionrs #271). When `micro_enabled = true`, it replaces old Read/ExecCommand/Grep/Glob/Write/Edit results with `[Tool result cleared]`, keeping the 5 most recent results intact, triggered by count (>10 compactable results) or time (>1 hour since last assistant message). For isolated evaluation of the time trigger only, also set `micro_time_only = true` (default `false`): with `micro_enabled = true` the count trigger is then ignored and microcompact fires only when the gap exceeds `micro_gap_seconds`. Any other combination (including the default) keeps the behavior above unchanged; results already cleared are persisted in the session and are not restored when the switch is turned off.

- **Autocompact** triggers when input tokens reach a threshold. By default this is `context_window - output_reserve - autocompact_buffer` (200,000 - 20,000 - 13,000 = 167,000 tokens). Alternatively, set `autocompact_threshold_pct` to trigger at a percentage of the context window (e.g. `50` = 50% of 200k = 100k tokens). The agent calls the LLM to produce a conversation summary, then replaces history with a compact boundary marker. A circuit breaker stops retrying after 3 consecutive failures.

- **Emergency** is the last safety net at `context_window - emergency_buffer` (default: 197,000 tokens). Always active regardless of config. Blocks API calls and prompts the user to compact or start a new conversation.

### Configuration

```toml
[compact]
enabled = true              # Enable compaction system (default: true)
context_window = 200000     # Context window in tokens
output_reserve = 20000      # Reserved for output generation
autocompact_buffer = 13000  # Buffer before autocompact triggers
emergency_buffer = 3000     # Buffer before emergency block
max_failures = 3            # Circuit breaker threshold
micro_enabled = false       # Opt in to microcompact (default: false)
micro_keep_recent = 5       # Keep N most recent tool results
# autocompact_threshold_pct = 50  # Override: trigger at N% of context_window
```

### Session Notes (SessionMemory, opt-in)

Off by default (`[session_memory] enabled = false`, user-level config only). When enabled, every `update_every_tool_calls` tool calls (default 8; also requires at least `min_new_messages` new messages, no extraction already in flight, and fewer than `max_updates_per_session` calls) a lightweight background side-query condenses the new transcript into rolling session notes and writes them to `<session_dir>/session_memory.json` next to the session `state.json`. Notes are never injected into the main conversation or counted in usage totals. The tool-call counter restarts from zero after a resume, and `tool_calls_at_update` stores the cumulative count for the engine instance (it is not reset by compaction).

When compaction runs (autocompact or `/compact`) and the notes are fresh (the cursor is at most `max_uncovered_messages` behind the history), the summary request is built from the notes plus a recent conversation tail (selected by `compact_keep_recent_tokens` / `compact_keep_recent_max_tokens` / `min_keep_text_messages`) instead of the full history. Any problem — notes missing/stale, too-short tail, or a notes-based summary failure — falls back to the normal full-history compaction; notes-path failures do not trip the autocompact circuit breaker. After a successful compaction the notes are cleared and reset. `CompactMetadata.notes_used` records which path was used, and the Info line ends with `(session notes)` when the notes path succeeded. Sub-agents and forks do not extract notes.

```toml
[session_memory]
enabled = false                        # opt-in (default: false)
use_for_compaction = true              # use fresh notes for autocompact and /compact
update_every_tool_calls = 8            # 1-50
min_new_messages = 4                   # 1-50
max_transcript_chars = 24000           # 2000-80000
max_tool_result_chars = 1500           # 200-4000
target_note_chars = 4000               # 500-8000
max_note_chars = 6000                  # 1000-12000
extract_timeout_ms = 60000             # 5000-180000
max_updates_per_session = 20           # 0-100 (0 = unlimited)
compact_keep_recent_tokens = 12000     # 1000-60000
compact_keep_recent_max_tokens = 20000 # 2000-120000
min_keep_text_messages = 2             # 0-20
max_uncovered_messages = 40            # 0-200
```

---

## File State Cache

An LRU cache that tracks files the agent has recently accessed, enabling read deduplication and automatic cache updates on writes.

- **Read dedup**: When the agent reads a file it has already seen (and the file hasn't changed), the cache provides the content without re-reading from disk.
- **Write/Edit auto-update**: After Write or Edit operations, the cache is updated immediately with the new content.
- **Dual eviction**: Entries are evicted when either the entry count limit or the total byte size limit is reached.

### Configuration

```toml
[file_cache]
enabled = true                # Enable file state caching (default: true)
max_entries = 100             # Maximum cached files
max_size_bytes = 26214400     # Max total cache size (25 MB)
```

---

## Output Compaction

Post-processes tool output to reduce token usage. Three levels from lightest to heaviest:

| Level | Transformations |
|-------|----------------|
| `off` | No transformation |
| `safe` (default) | Strip ANSI escape codes, merge consecutive blank lines, collapse carriage-return progress bars |
| `full` | Everything in `safe`, plus: fold repeated lines, compact JSON indentation |

### TOON Encoding

When enabled alongside `full` compaction, TOON (Token-Oriented Object Notation) encodes uniform JSON arrays as compact tables:

```
[2]{id,name,role}:
  1,Alice,admin
  2,Bob,user
```

This is equivalent to:

```json
[{"id":1,"name":"Alice","role":"admin"},{"id":2,"name":"Bob","role":"user"}]
```

TOON instructions are injected into the system prompt so the LLM understands the format.

### Configuration

```toml
[compact]
compaction = "safe"   # off | safe | full (default: safe)
toon = false          # Enable TOON encoding (default: false)
```

### Runtime Control

In `--json-stream` mode, the compaction level can be changed at runtime via `set_config`:

```json
{"type": "set_config", "compaction": "full"}
```
