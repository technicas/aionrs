# Skills

Skills are named prompt snippets that the agent can invoke on demand.  They
let you package reusable instructions, workflows, or tool sequences into a
single callable name.

## Overview

A skill is a Markdown file with a YAML front matter header.  When the agent
invokes a skill, it:

1. Resolves the skill by name from the loaded skill list
2. Substitutes variables (`$ARGUMENTS`, `$0`, `${AIONRS_SKILL_DIR}`)
3. Expands any shell commands (`` !`cmd` `` syntax)
4. Returns the processed text as the skill's output

## Directory Structure

Skills are loaded from the following locations, in priority order (first match
wins for duplicate names):

| Priority | Path | Description |
|----------|------|-------------|
| 1 | `.aionrs/skills/` | Project-local skills (checked-in with the repo) |
| 2 | `<CONFIG_DIR>/aionrs/skills/` | User-global skills (see below) |
| 3 | `.aionrs/commands/` | Legacy flat `.md` files (backward compatibility) |

> **`<CONFIG_DIR>` by platform:**
> - **macOS:** `~/Library/Application Support/`
> - **Linux:** `~/.config/` (or `$XDG_CONFIG_HOME`)
> - **Windows:** `C:\Users\<USER>\AppData\Roaming\`
>
> Run `aionrs skills path` to see the actual paths on your machine.

Each skill is either a single `SKILL.md` file inside a named subdirectory, or
a flat `.md` file in a `commands/` directory:

```
.aionrs/skills/
├── deploy/
│   └── SKILL.md          # invoked as "deploy"
├── review-pr/
│   └── SKILL.md          # invoked as "review-pr"
```

## Writing a Skill

### Minimal skill

```markdown
---
name: greet
description: Print a greeting
---

Hello! How can I help you today?
```

### Full front matter reference

```yaml
---
# Required
name: skill-name          # Unique identifier; used to invoke the skill
description: One-line description shown in the skill list

# Optional — conditional activation
paths:
  - "src/**/*.rs"         # Skill is only active when the working path matches

# Optional — context overrides applied when the skill runs
model: claude-sonnet-4-20250514  # Override the active model
effort: high              # reasoning effort: low | medium | high
allowedTools:             # Restrict which tools the skill may use
  - Read
  - Grep

# Optional — permission rules
permissions:
  allow:
    - "ExecCommand(git *)"
  deny:
    - "ExecCommand(rm *)"

# Optional — hooks registered when the skill is active
hooks:
  PreToolUse:
    - "echo 'about to run a tool'"
  PostToolUse:
    - "echo 'tool finished'"
  Stop:
    - "echo 'session ended'"
---

Skill body goes here.
```

### Front matter fields

| Field | Type | Description |
|-------|------|-------------|
| `name` | string | **Required.** Unique skill name. |
| `description` | string | **Required.** Shown in system prompt skill list. |
| `paths` | string[] | Glob patterns; skill is dormant unless the current path matches at least one. |
| `model` | string | Override active model for the duration of the skill. |
| `effort` | string | Override reasoning effort: `low`, `medium`, or `high`. |
| `allowedTools` | string[] | Restrict tools to this list when the skill is running. |
| `permissions.allow` | string[] | Tool patterns that are always allowed. |
| `permissions.deny` | string[] | Tool patterns that are always denied (highest priority). |
| `hooks.PreToolUse` | object[] | Hooks run before each tool call (matcher = tool name). |
| `hooks.PostToolUse` | object[] | Hooks run after each successful tool call (matcher = tool name). |
| `hooks.PostToolUseFailure` | object[] | Hooks run after a failed tool call (matcher = tool name). |
| `hooks.PermissionRequest` | object[] | Deny-only hooks run before a tool approval prompt (matcher = tool name). |
| `hooks.Stop` | object[] | Hooks run when the session ends. |
| `hooks.SessionStart` | object[] | Hooks run on session start/resume/clear/compact (matcher = source). |
| `hooks.UserPromptSubmit` | object[] | Blocking hooks run before the prompt enters history. |
| `hooks.PreCompact` | object[] | Advisory hooks run before compaction (matcher = `auto`/`manual`). |
| `hooks.SubagentStart` | object[] | Hooks run before a sub-agent starts (matcher = mode). |
| `hooks.SubagentStop` | object[] | Hooks run after a sub-agent ends (matcher = mode). |

## Variable Substitution

Inside the skill body, the following variables are replaced at runtime:

| Variable | Replaced with |
|----------|---------------|
| `$ARGUMENTS` | The full argument string passed to the skill invocation |
| `$0` | The skill name itself |
| `${AIONRS_SKILL_DIR}` | Absolute path to the directory containing this skill's `SKILL.md` |

Example:

```markdown
---
name: run-tests
description: Run tests for a specific module
---

Run the test suite for module: $ARGUMENTS

Working directory: ${AIONRS_SKILL_DIR}
```

## Shell Command Expansion

Lines containing `` !`cmd` `` execute `cmd` in a shell and substitute the
output inline:

```markdown
---
name: git-status
description: Show current git status
---

Current branch: !`git rev-parse --abbrev-ref HEAD`

Recent commits:
!`git log --oneline -5`
```

## Conditional Activation

Skills with a `paths:` field are **dormant** by default and become **active**
only when the current working path matches one of the glob patterns:

```yaml
---
name: rust-review
description: Rust-specific code review checklist
paths:
  - "**/*.rs"
  - "Cargo.toml"
---

When reviewing Rust code, check:
- No unwrap() in library code
- Error types implement std::error::Error
- Public APIs have doc comments
```

The skill appears in the system prompt only when a `.rs` file or `Cargo.toml`
is in scope.

## MCP Skills

Skills can also be loaded from MCP servers.  MCP-sourced skills behave
identically to local skills with one restriction: **shell command expansion
(`` !`cmd` ``) is disabled** for MCP skills to prevent arbitrary code
execution from untrusted sources.

Configure MCP skill sources in the config file — see [mcp.md](mcp.md) for
server configuration.

## Bundled Skills

A small set of skills is compiled into the binary.  Bundled skills:

- Are always available regardless of the filesystem skill directories
- Are **never truncated** by the prompt budget (they survive even when the
  skill list is shortened to stay within token limits)
- Cannot be overridden by a user skill with the same name

## Host-Provided Skill Roots (Embedded Integrations)

Embedded hosts (for example AionUI) can supply a per-session skills tree
directly through `AgentBootstrap::skill_roots(dirs)` instead of placing links
inside the workspace:

```rust
AgentBootstrap::new(config, &workspace, sink)
    .skill_roots(vec![view_skills_dir]) // {view}/skills/{name}/SKILL.md
    .skills_prompt(false)
```

Semantics of `skill_roots`:

- Each root is itself a **skills root** — it directly contains
  `{name}/SKILL.md` (nested directories are namespaced with `:`, such as
  `db:migrate`). It is not a project root wrapping `.aionrs/skills`.
- Discovery is isolated: user-level, project-level, legacy `commands/`, MCP,
  and bundled skills are all excluded. Only the supplied roots are scanned.
- Roots are scanned in order; the first root wins on a duplicate name, and
  identical canonical paths (for example a symlink and its target) are
  deduplicated.
- Loaded skills use the `Project` source, so hooks declared by a skill are
  gated by `trust_project_hooks` (disabled by default).
- When the supplied roots yield zero skills, the `Skill` tool is not
  registered — the agent never advertises an empty skill registry.
- `skill_roots`, `isolated_skill_dirs`, and `extra_skill_dirs` share one root
  list; the last builder call wins, and `skill_roots` implies isolation.

`skills_prompt(false)` keeps the native `Skill` tool registered and callable
but omits aionrs's own `<system-reminder>` skill listing from the system
prompt. Use it when the host already injects its own skill index (for example
into `system_prompt`), so the model sees one index rather than two.

Known limitation: the `Skill` tool holds a snapshot of the roots loaded during
bootstrap. Skills added to or removed from a root while an engine is running
are not refreshed until the engine is rebuilt.

## Prompt Budget

When the total size of all skill descriptions exceeds the prompt budget, the
agent truncates the non-bundled skill list.  Bundled skills are always
preserved.  To stay within budget, keep skill descriptions concise.

## Troubleshooting

Use `aionrs skills path` to see which directories are being scanned and whether
they exist on disk:

```
$ aionrs skills path
User:    ~/Library/Application Support/aionrs/skills  (exists)
Project: /path/to/repo/.aionrs/skills                 (exists)
Legacy:  /path/to/repo/.aionrs/commands                (not found)
```
