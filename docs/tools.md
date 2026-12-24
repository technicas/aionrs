# Bundled Tools

The agent includes a core local tool suite and agent-level helpers. The LLM automatically selects and invokes them based on the task. MCP servers can add more tools at runtime.

| Tool | Function | Concurrent |
|------|----------|------------|
| **Read** | Read text files (line numbers), images (attached to next turn), or PDF text (by page) | Yes |
| **Write** | Write files (auto-creates directories) | No |
| **Edit** | Precise string replacement | No |
| **ApplyPatch** | Multi-file structured patch: add / update / delete / move | No |
| **ExecCommand** | Execute shell commands (foreground or background) | No |
| **BashOutput** | Read/wait for output of a background ExecCommand task | No |
| **KillShell** | Terminate a background ExecCommand task | No |
| **ListBackgroundTasks** | List background tasks and their status | Yes |
| **Monitor** | Wait for incremental output of a background ExecCommand task until a pattern, line batch, exit, or timeout | No |
| **Grep** | Regex search file contents (via ripgrep): output modes, context, multiline, type, head_limit | Yes |
| **Glob** | Find files by pattern matching (hidden/ignore/limit, mtime-sorted) | Yes |
| **ViewImage** | Load a local JPEG, PNG, GIF, or WebP image for model inspection | Yes |
| **TodoWrite** | Record the task list as a full-snapshot todo update | Yes |
| **Memory** | Read, list, write, or delete persistent memory files (maintains `MEMORY.md`) | No (read/list yes) |
| **AskUserQuestion** | Ask the user structured multiple-choice / free-text questions (host-injected only) | No |
| **ListMcpResources** | List resources and resource templates exposed by connected MCP servers (deferred, registered with MCP) | Yes |
| **ReadMcpResource** | Read one MCP resource by server + URI (deferred, registered with MCP) | Yes |
| **Spawn** | Spawn sub-agents for parallel tasks (foreground or background) | No |
| **ListAgents** | List session sub-agents, status, turns, token usage, prompt preview | Yes |
| **SendMessage** | Send a message to a sub-agent (queue for running, resume for stopped) | No |
| **WaitAgent** | Wait for sub-agents to finish (or time out) and read results | No |
| **InterruptAgent** | Interrupt a running sub-agent | No |
| **ResumeAgent** | Resume a stopped sub-agent with an optional continuation message | No |
| **CloseAgent** | Close a sub-agent and free its concurrency/retention slot | No |
| **LSP** | Query configured language servers: diagnostics, definition, references (deferred; registered only when `[lsp.*]` is configured) | No |
| **ToolSearch** | Load schemas for deferred tools | Yes |

---

## Read

Read local files. Text files return line-numbered content; images and PDFs
use dedicated paths.

- Text: supports `offset` and `limit` for partial reads; binary files return
  `(binary file, N bytes)`; output uses `   1\t<line>` numbering
- Images (`jpg`/`jpeg`/`png`/`gif`/`webp`): validated and attached to the next
  model turn as an image block (same loader as `ViewImage`; 20 MB limit). Needs
  a vision-capable model: on non-vision models the call is rejected with
  `Image input is not supported by the selected model` while text reads keep
  working (`requires_image_input_for`). Image reads skip the dedup cache.
- PDF (`.pdf`): pure-Rust text extraction via `pdf-extract`; optional `pages`
  (1-based, e.g. `"1-3"` or `"1,4,7-9"`; default first 5 pages; max 50
  pages per call; 50 MB file limit; 100,000-char output cap). Pages with no
  text layer report `(page has no extractable text)`; encrypted/corrupt files
  return an explicit error. PDF reads skip the dedup cache.

## Write

Write content to a file atomically.

- Atomic write: writes to a temp file first, then renames
- Auto-creates parent directories
- **Confined to the workspace**: `..`, absolute paths outside it, and symlinks
  pointing out are rejected. Add a root to `[tools] write_allow_paths` in the
  user-level config to permit an outside location.

## Edit

Find and replace exact strings in a file.

- Matches `old_string` exactly and replaces with `new_string`
- Requires a unique match by default; errors on multiple matches
- Use `replace_all` to replace all occurrences
- **Confined to the workspace** (same rule as Write)

## ApplyPatch

Apply a structured multi-file patch in one call with `operations` (1–20
items), each `{ op, path, ... }`:

- `add`: `content` required; fails if the target already exists
- `update`: `edits` (`[{old_string, new_string, replace_all?}]`) applied in
  order using the same exact-match + EOL-normalization rules as `Edit`; the
  file must have been Read first
- `delete`: removes a regular file; the file must have been Read first
- `move`: `new_path` required; destination must not exist; the source must
  have been Read first
- Paths may be absolute or workspace-relative and are confined to the
  workspace + `write_allow_paths` (every target, including `move` destinations);
  duplicate target paths in one patch are rejected; total payload limit 200 KB
- Two-phase: validation failures reject the whole patch with zero disk changes;
  commit writes temp files then applies operations in order, rolling back
  already-applied operations where possible on failure and reporting per-op
  status (cross-file atomicity is best effort)
- `category = Edit` (approval card in Default mode, auto-approved in AutoEdit,
  hidden in Plan Mode); prefer `Edit` for single-file changes

## ExecCommand

Execute a shell command and return the result.

- Default timeout: 120 seconds, max 600 seconds
- Set `run_in_background: true` to start a long-running command (dev server,
  watcher, large build): it returns `Command running in background with ID:
  <task-id>` immediately and is not subject to the timeout
- Background output (stdout + stderr) is appended to a per-task log file under
  the OS temp directory; the task and its process tree are cleaned up when the
  session ends
- Returns exit code, stdout, and stderr (foreground)
- **Auto-background**: a foreground call without an explicit `timeout` is moved
  to the background automatically after `[tools] exec_auto_background_ms`
  (default 30000 ms; `0` disables). The result keeps the existing
  `Command running in background with ID: <task-id>` line after an explanatory
  first line, and the task then notifies on completion like a normal
  background task. An explicit `timeout` is enforced strictly and never
  promoted. Sleep-class commands are never promoted.
- **Sleep guard**: foreground `sleep` / `Start-Sleep` / cmd `timeout /t` waits
  whose total reaches `[tools] exec_sleep_guard_ms` (default 10000 ms; `0`
  disables), loops containing a sleep, or unparseable sleep durations are
  rejected with guidance to use `run_in_background=true`, `TaskOutput`, or
  `Monitor`. `run_in_background=true` is never blocked. Known bypasses:
  `ping -n` pseudo-sleeps, sleeps inside scripts or `python -c`/`node -e`,
  and encoded shell commands are not detected.
- Sub-agents and fork sub-agents have no background-task manager, so they
  never auto-promote; the sleep guard still applies to their foreground
  `ExecCommand`.

## BashOutput

Read new output from a background task started by `ExecCommand`.

- Parameters: `bash_id` (required), `filter` (optional substring — only lines
  containing it are returned), `wait` (optional milliseconds, 0–600000 — wait
  for new output or for the task to exit; ends early on output, exit, or
  turn cancellation)
- Each call returns output produced since the previous read for that task
- The result includes task status and exit code once finished; output is
  truncated at 50 KB per call and reports when more remains

## KillShell

Terminate a background task and its whole process tree.

- Parameter: `shell_id` (required)
- Waits briefly for exit and returns the final status; call `BashOutput`
  afterwards to read any output written before termination

## ListBackgroundTasks

List background tasks started by `ExecCommand` with their status, exit code,
elapsed time, command summary and output file path.

## Monitor

Wait for incremental output from a background command started by `ExecCommand`
(`run_in_background: true` or auto-backgrounded).

- Parameters: `task_id` (required, background command id starting with `b`),
  `until` (optional case-sensitive substring; return when a complete line
  contains it), `lines` (optional 1–500; return after that many new complete
  lines; default 1 when `until` is omitted), `timeout_ms` (optional 0–600000,
  default 60000; `0` returns the current snapshot immediately)
- Shares the task's single read cursor with `BashOutput` / `TaskOutput`:
  output read by any of them is not returned again. When `until` matches (or
  the line batch fills), bytes after the stop point stay unread for the next
  call; a trailing partial line is buffered until its newline arrives.
- Returns the usual `Task ID:` / `Status:` / `Output file:` / `Output:` block
  plus a `[Monitor: ...]` reason line: pattern matched, line batch reached,
  task finished, timeout, cancelled, or
  `[Output truncated; more output remains — call Monitor again to continue]`
  when the 50 KB per-call cap is hit. When the task is finished or the wait is
  cancelled while unread output remains (`has_more`), the same
  `[Output truncated; more output remains — call Monitor again to continue]`
  hint is appended after the reason line; calling Monitor again continues from
  the shared read cursor.
- Returning the task's terminal state acknowledges it and suppresses the
  automatic completion notice (same as `TaskOutput`/`BashOutput`); returning on
  `until`/`lines`/timeout leaves the completion notice intact. Do not poll in
  a loop — the task still notifies you when it finishes.
- Category `Info` (visible in Plan Mode for reading existing tasks); not
  concurrency-safe; not deferred. Sub-agents have no task-board tools and the
  six-tool registry does not include Monitor; fork sub-agents inherit the
  parent tool pool but `Monitor` is rejected by the fork restriction set.
- Errors: `sa_...` ids return a sub-agent hint (`TaskOutput`/`WaitAgent`),
  `t...` ids point at the task board, other unknown ids are rejected, and a
  missing task returns a not-found error with a `ListBackgroundTasks` hint.

## Grep

Search file contents with regular expressions.

- Uses `rg` (ripgrep) when available; falls back to `grep -rn` / `findstr`
- Existing parameters: `pattern` (required), `path` (default cwd), `glob`,
  `case_insensitive`
- New parameters:
  - `output_mode`: `content` (default, `path:line:text`), `files_with_matches`
    (`rg -l`), or `count` (`rg -c`, `path:count` per file)
  - `context`: lines before/after each match, clamped to 0–20 (`rg -C`; content mode only)
  - `multiline`: enable `rg -U` cross-line matching (`.` needs `(?s)` to cross newlines)
  - `head_limit`: maximum result lines (default 250, clamped to 1–1000; `0` =
    unlimited, still bounded by the 20,000-character output cap)
  - `type`: ripgrep file type filter (e.g. `rust`), `rg --type`; requires ripgrep
- Output is bounded to 20,000 characters; truncation appends a note such as
  `[truncated: showing 250 of 1234 lines; raise head_limit or narrow the pattern]`
  or `[truncated: output exceeded 20000 characters; ...]`
- `context` / `head_limit` values outside range are clamped with a `[note: ...]` line
- Fallback without `rg` (approximate): `content` keeps the existing behavior
  (glob/context are ignored with notes); `files_with_matches` and `count` are
  derived from `path:line:text` results; `multiline: true` and `type` return an
  explicit error saying ripgrep is required

## Glob

Find files matching a glob pattern.

- Standard glob patterns (e.g., `**/*.rs`)
- `hidden`: dot-prefixed path segments are excluded by default; set `true` to
  include them
- `ignore`: array of glob patterns relative to the root (exclude-only, e.g.
  `["target/**", "node_modules/**"]`, no `!` negation; slash-free patterns also
  match file names)
- `limit`: maximum files returned (default 100, range 1–1000)
- Results are collected (up to a 20,000-file scan cap), sorted globally by
  modification time (newest first), then truncated to `limit`; truncation adds
  `[truncated: showing N of M files; ...]` / scan-cap notes
- Only returns files, not directories

## ViewImage

Load a supported local image and attach it to the next model turn.

- Accepts an absolute file path
- Supports JPEG, PNG, GIF, and WebP files up to 20 MB
- Validates that the file content matches its extension

## TodoWrite

Record and update the current task list.

- Full-snapshot semantics: every call replaces the whole list, so always send
  all items including completed ones
- Each item has `content`, `status` (`pending`, `in_progress`, `completed`,
  `failed`, `cancelled`, `skipped`), and optional `active_text` / `priority`
  (`low`, `medium`, `high`)
- Up to 64 items; each `content` at most 2000 characters
- Returns a short count summary; hosts render the list from the tool call input

## Memory

Read, list, write, and delete persistent memory files inside the agent's
memory directory, keeping the `MEMORY.md` index in sync.

- Parameters: `action` (`list`, `read`, `write`, `delete`); `filename` for
  `read` / `delete`; `name`, `description`, `type` (`user`, `feedback`,
  `project`, `reference`), `content` for `write`
- `write` saves `<type>_<name>.md` and replaces the matching `MEMORY.md` line
  (writing again with the same `type` and `name` updates the memory)
- `delete` removes a memory file and its index line; `MEMORY.md` itself cannot
  be deleted
- `list` returns the `MEMORY.md` index and a manifest of memory files; `read`
  returns one file's frontmatter and body
- **Confined to the memory directory**: `..`, absolute paths, path separators,
  and symlinks escaping the directory are rejected. `Write` / `Edit` keep their
  own workspace + `write_allow_paths` boundary.
- **Query-based recall (opt-in)**: when `[memory.recall] enabled = true`, a
  lightweight side-query may prepend up to `max_selected` memories as a
  `<recalled_memories>` block on the user message. Treat those as already read
  (no need to call `Memory read` again); files read here are not recalled again
  in the same conversation. Disabled by default. Host-marked non-user turns
  (e.g. team auto-continue / mailbox wake-ups) are skipped.

## AskUserQuestion

Ask the user structured questions when a decision needs their input. Only
registered when the host injects a `QuestionManager` (`AgentBootstrap::ask_manager`);
interactive terminals and hosts without a question channel never see it.

- Parameters: `questions` (1–4 items), each with `question` (required, ≤500
  chars), optional `header` (≤24 chars), optional `multiSelect` (default false)
  and `options` (empty for free-text, otherwise 2–6 choices `{label, description?}`;
  labels unique, ≤80 chars; an `Other` label is reserved for the host UI)
- The tool call is intercepted by the engine: it emits
  `ProtocolEvent::AskUserQuestion` with the normalized questions and blocks
  until the host answers, declines, or cancels through `QuestionManager`
- Answered → JSON `{"answers":[{"question","labels":[...]}]}`; declined →
  `{"declined":true,"reason":"user_declined"}`; cancelled →
  `{"declined":true,"reason":"cancelled"}` (declined/cancelled are not error
  results, so the tool-failure circuit breaker is not tripped)
- No automatic timeout in this version: the user declines, or the host stops /
  cancels the outstanding question (`QuestionManager::cancel_all`)
- Does not emit ordinary tool_call / tool_result events; answers are written to
  session history as a normal `tool_result`
- `ToolPolicy::deny(["AskUserQuestion"])` hides and blocks it per session (e.g.
  IM channel sessions have no question card)

## ListMcpResources

List resources (`resources/list`) and resource templates
(`resources/templates/list`) exposed by connected MCP servers. Registered at
startup when at least one MCP server is configured, and at runtime when a
JSON-stream `AddMcpServer` server declares the resources capability (idempotent
— existing tools are refreshed to cover dynamically added servers); deferred
and read-only.

- Optional `server` parameter filters to one server (unknown server is an error)
- One line per resource: `server | uri | name | mime type | description`
  (missing fields shown as `-`; descriptions truncated to 120 chars)
- One line per template: `server | template | uriTemplate | name | mime type | description`
  (at most 50 templates per server; extra entries noted as
  `[<server>] templates truncated: N more not shown`)
- Per-server diagnostics: `[<server>] resources not supported`,
  `[<server>] error: <McpError>`, `[<server>] templates error: <McpError>`
  (`-32601` method-not-found for templates means "no templates", not an error)
- Internal `skill://` resources and templates are never listed; output is
  capped at 20,000 chars
- Returns `No MCP resources found` when nothing is available

## ReadMcpResource

Read one resource from an MCP server (`resources/read`). A concrete instance of
a template URI listed by `ListMcpResources` is read the same way. Deferred and
read-only.

- Parameters: `server` and `uri` (required), `max_chars` (optional, default
  20,000, clamped to 1,000–50,000)
- Text resources are returned truncated with a note
  `[truncated: N of M chars; ...]`
- Binary (`blob`) resources return only `[binary resource: <mime>, <N> bytes]`
  (base64 is never injected into the model context)
- `skill://` URIs are rejected (`skill:// resources are internal ...`)
- Unknown server / unsupported resources / protocol errors return explicit
  diagnostic errors naming server and URI

## Spawn

Spawn one or more sub-agents. See
[Sub-Agent Spawning](advanced.md#sub-agent-spawning) for limits, lifecycle
states, `[subagent]` configuration, and behavior.

- Parameters: `tasks` (required, `[{name, prompt, max_turns?, max_output_tokens?}]`),
  `run_in_background` (optional boolean, default `false`)
- `max_turns` range 1..=configured `max_turns` (default 200);
  `max_output_tokens` range 256..=configured `max_output_tokens` (default 4096)
- Foreground (`run_in_background` false/omitted): blocks until all tasks finish
  and returns the existing
  `## {name} [OK|ERROR]\n{text}\n[turns: N | tokens: X in / Y out]` output
- Background (`run_in_background: true`): starts each task in its own driver
  task and returns one line per task: `Started subagent <id> (<name>)`
- Limits are checked before any task starts: parallel overflow returns
  `Too many sub-agents: N (max M)`; background retention overflow returns
  `Too many retained sub-agents: N (max_total M); close unused sub-agents with CloseAgent`
- Deferred, category `exec`; sub-agents cannot invoke `Spawn` or the lifecycle
  tools (their tool registry contains only Read, Write, Edit, ExecCommand, Grep,
  and Glob)

## ListAgents

List session-scoped sub-agents (deferred, category `info`, concurrency-safe).

- Parameters: `include_closed` (optional boolean, default `false`)
- Output: `No subagents` or one line per entry
  `id | name | status | turns | in/out tokens | elapsed_ms | prompt_preview`
  (prompt preview ≤ 80 characters)

## SendMessage

Send a follow-up message to a sub-agent (deferred, category `exec`).

- Parameters: `id` (required), `message` (required, non-empty, ≤ 32 KiB)
- Running sub-agent → `accepted: queued for the next turn` (does not interrupt
  the current turn; runs after it finishes)
- Queued messages are discarded if the sub-agent is interrupted, fails, or is
  closed before they run; a later `ResumeAgent` / `SendMessage` runs only its
  own message
- Completed / failed / interrupted sub-agent → `resumed: new turn started`
  (reuses the same engine history)
- Closed or unknown id → error

## WaitAgent

Wait for sub-agents to reach a terminal state (deferred, category `exec`).

- Parameters: `ids` (optional string array), `all` (optional boolean),
  `timeout_ms` (optional integer 0..=30000, default 30000)
- `ids` and `all: true` are mutually exclusive; when neither is given, waits
  for all running sub-agents; unknown id is an error
- Output per target: `id | name | status | turns=N | tokens=in/out` plus the
  result text for `completed`, or `error: ...` for `failed` (each capped at
  16,000 chars with `[truncated]`); `interrupted` and `closed` return status
  without content
- Times out with the current snapshot (for example `running`)

## InterruptAgent

Interrupt a running sub-agent (deferred, category `exec`).

- Parameters: `id` (required)
- The current turn is cancelled immediately: the driver races the engine run
  against the cancel flag and drops the in-flight run, including the current
  tool call (its child process tree is terminated through containment)
- Messages queued via `SendMessage` while the sub-agent was running are
  discarded on interrupt (likewise on failure or close); a later `ResumeAgent`
  / `SendMessage` runs only its own message. Messages queued while a run is
  still running keep draining after the current turn succeeds
- `InterruptAgent` waits up to 5 seconds for the interrupted state to settle
- Output: `interrupted`, `was <status>` (not running / finished before
  cancellation landed), or `interrupt requested; the subagent will stop after
  its current step` when the state did not settle within the wait window
- History stays reusable: `ResumeAgent` / `SendMessage` continue from it

## ResumeAgent

Resume a completed, failed, or interrupted sub-agent (deferred, category `exec`).

- Parameters: `id` (required), `message` (optional; defaults to
  `Continue from where you stopped and complete the original task.`)
- Output: `resumed: new turn started`
- Queued messages left from before an interrupt/failure are not replayed; the
  new turn runs only `message` (or the default prompt)
- Running sub-agents are rejected (use `SendMessage`); closed sub-agents
  cannot be resumed

## CloseAgent

Close a sub-agent permanently (deferred, category `exec`).

- Parameters: `id` (required)
- Interrupts a running sub-agent, waits for its driver task to exit, drops its
  engine/buffers, and frees its concurrency and retention slots
- Output: `closed` or `was closed` (idempotent); closing an unknown id is an
  error

## ToolSearch

Load full schemas for deferred tools so the LLM can invoke them. Deferred bundled or MCP tools are registered without their full parameter schemas until the LLM calls ToolSearch.

- Search by tool name or a keyword from its description
- Returns the full schemas of all matching deferred tools

Skills are exposed through the **Skill** tool. When plan mode is enabled, **EnterPlanMode** and **ExitPlanMode** are also registered. See [Skills](skills.md) and [Plan Mode](advanced.md#plan-mode) for details.

### Plan Mode approval (`ExitPlanMode`)

- `ExitPlanMode` accepts an optional `plan` (complete Markdown plan, preferred) and
  optional `plan_path` (a file inside the configured plan directory, e.g.
  `.aionrs/plans/plan.md`; workspace-relative or plan-directory-relative). When
  both are absent, the session plan file `{plan_directory}/{session_id}.md` is
  used if present. Plan text limit: 100,000 characters.
- When the host injects a `PlanApprovalManager` (`AgentBootstrap::plan_approval_manager`),
  the engine intercepts a valid `ExitPlanMode` call: it emits
  `ProtocolEvent::PlanSubmitted { msg_id, call_id, plan, plan_path? }` and waits
  for the host decision (`PlanApprovalManager::decide` / json-stream `decide_plan`).
  Plan approval is never auto-approved by approval mode or allow-list.
- Approved → JSON `{"approved":true,...}` and a `PlanModeTransition::Exit`
  context modifier carrying `plan_content`; the engine exits Plan Mode and
  restores full tool access.
- Rejected → JSON `{"approved":false,"feedback":"...","message":...}`
  (`is_error=false`, optional feedback ≤ 2000 chars) with no exit modifier —
  the agent stays in Plan Mode and can revise the plan and submit again.
- Cancelled → JSON `{"approved":false,"reason":"cancelled",...}` with no exit
  modifier; dropped host channel → `ExecutionControl::Quit`.
- Invalid/missing plan → error ToolResult without emitting an event.
- Submitted `ExitPlanMode` calls are suppressed from the ordinary tool
  call/result output (`plan_submitted` carries the plan); invalid calls still
  surface as a normal tool row.
- Without an injected manager (terminal CLI / older hosts) `ExitPlanMode` keeps
  its legacy immediate-exit behaviour.

## LSP

Query language servers configured under `[lsp.<language>]` in the **user-level**
config (deferred, category `info`, registered only when at least one enabled
entry exists; with no `[lsp.*]` config the tool is absent and edits pay no LSP
cost).

- Parameters: `action` (`diagnostics` | `definition` | `references`), `file`
  (workspace-relative or absolute path), `line` and `character` (required for
  `definition` / `references`)
- Positions are **1-based**; `character` counts UTF-16 code units on the line
  (the LSP convention). Output positions are also 1-based
- `diagnostics`: syncs the file from disk (`didOpen` first time, then full-text
  `didChange`), waits for the server's `textDocument/publishDiagnostics`, and
  prints `line:col severity: message [source code]` (max 50 entries, then
  `... and N more diagnostics`); clean files print `no diagnostics`
- `definition` / `references`: print location ranges (`path:line:col-line:col`,
  max result size 20,000 chars); `references` includes the declaration
- Files whose language has no enabled `[lsp.<language>]` entry return an error
  naming the configured languages
- **After edits**: a successful `Write`, `Edit`, or `ApplyPatch` on a file whose
  language has a configured server appends an `LSP diagnostics for <file> (N):`
  block (max 10 entries) to the tool result; when the file is clean or no
  server is configured for its language nothing is appended. An LSP failure
  never fails the edit itself
- Language matching: built-in table (`typescript` → `.ts/.tsx/.mts/.cts`,
  `javascript`, `rust` → `.rs`, `python`, `go`, `java`, `c`, `cpp`, `csharp`,
  `json`, `yaml`, `css`, `scss`, `html`, `ruby`, `php`, `lua`, `kotlin`,
  `swift`, `shellscript`/`bash`/`sh`, `toml`, `markdown`), or the configured
  language key itself as the extension (for example `[lsp.zig]` matches `.zig`)
- Lifecycle: one server per language per session, started lazily on first use
  with the configured `command`/`args` directly (no shell), working directory
  and `rootUri` from `root` (relative to the workspace) or the workspace; a
  server that times out (initialize 15s, requests 10s, diagnostics wait 3s) or
  crashes is terminated with its process tree and restarted on the next call;
  all servers are terminated with the session
- The server executable is **not** bundled: the user must install it and put it
  on `PATH` (or configure an absolute `command`). Logs never include file
  contents; task output bodies and diagnostics stay in tool results

See [Getting Started](getting-started.md#language-servers-lsp) for a
`[lsp.typescript]` / `[lsp.rust]` configuration sample.

---

## How It Works

```
User input → Build request (system prompt + history + tool definitions)
           → Stream LLM API response
           → Output text to stdout in real-time
           → If LLM returns tool_use → confirm → execute → send result back
           → Loop until LLM stops calling tools
           → Output final reply → save session
```

- Concurrent-safe tools (Read, Grep, Glob, ViewImage, TodoWrite, ListBackgroundTasks; `Memory` read/list) execute in parallel
- Non-concurrent tools (Write, Edit, ApplyPatch, ExecCommand, BashOutput, KillShell; `Memory` write/delete) execute sequentially
- Tool output is auto-truncated to prevent context window overflow
- Tool output can be compacted (see [Output Compaction](advanced.md#output-compaction))

## Tool Descriptions

Each built-in tool includes a detailed description and usage guidance that is injected into the system prompt. These descriptions help the LLM select the right tool and use it effectively — for example, preferring Grep over ExecCommand for content search, or using Edit instead of Write for modifications.
