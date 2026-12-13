# Standing session rules

## Efficiency
- Minimize test loops: batch related edits first, run one targeted check while iterating, and the full suite once at the end — not after every small change.
- Batch writes, reads, and tooling: chain related shell steps into one command, fire independent tool calls in parallel, and keep `gh`/API endpoint calls to a minimum.
- Answer N questions with one command: chain independent `rg`/`git`/`ls` steps instead of spending N turns.
- Cache and cite long output: tee builds, tests, clippy, and fetches to a file under `$env:TEMP\opencode`, then filter what reaches the transcript; keep the file path and the command so any dropped detail is one call away.
- Fetch collections once: get the whole `gh api` list and filter with `ConvertFrom-Json`; avoid one request per item and `--jq` expressions with `\(`/`|` in PowerShell.
- No sleep-polling: check CI once at a natural boundary or use `gh pr checks --watch`.
- Filter at the source: end long commands with `Select-String`/`Select-Object -Last N` so full logs never enter the transcript.
- Never truncate a native command's output with `Select-Object -First N` while it still needs to write: closing the pipe kills the process mid-write (it silently skipped a Cargo.lock write). Redirect to a file first (`Out-File`), then filter the file.
- Trim redundancy, not evidence: drop repeated reads, success logs, and dead ends; keep exact identifiers, error text, decisions, and their reasons.
- Leave a trail: when context is summarized or dropped, record the command, file path, or `file:line` that restores it; re-read a file before editing it when the exact text is not in context.

## Tracking
- Start every session by reading the open issues (`gh issue list --state open`) and the tracking issue for the work in hand. Create the issue **before** the first code change, so the chronology of a codebase change is explicit and survives the chat.
- One tracking issue per effort. Follow-up work gets its own issue, linked from the tracker.
- Post a comment on the issue for every material finding, twist, extra measurement, or change of direction: the issue is the timeline, the chat is not.
- When a conclusion changes, comment both the old and the new conclusion with the reason. Never silently overwrite a conclusion.

## Versioning
- Patch bump by default. Minor bump only for breaking changes (or on explicit user request).
- Ask the user before cutting a minor release tag — core and satellites alike.

## Release
- Create and push the release tag before publishing (crates.io, npm, or any other registry). Never publish before the tag exists.
- Land the version bump on main via PR BEFORE tagging: `v*` tags are permanently locked once pushed (ruleset forbids delete/force-push — v0.20.0 is pinned to a commit whose Cargo.lock differs from main). The bump commit must include Cargo.lock, or every `--locked` consumer fails.

## Rust
- Do NOT run `cargo fmt` in this repo: it rewrites line endings and reformats whole files, destroying minimal diffs. Keep edits targeted; rely on the surrounding style.
- Run `cargo clippy --all-targets` before push; zero warnings. CI does not gate on clippy, so this is the only check.
- Clear all compiler and clippy warnings before `cargo publish`.

## Tests
- Skip the websocket-sync test `cloud_sync_rooms::clients_choose_which_server_to_sync_to` by default: `cargo test --no-fail-fast -- --skip clients_choose_which_server_to_sync_to`. It starts local websocket servers and hangs in this sandbox (it ran for 55 min on 2026-12-12 and had to be killed). Run it only when the task is about cloud/socket sync, and say so in the report.
- `--no-fail-fast` for the full suite: cargo stops at the first failing test binary, so one failure hides every target after it.

## Reasoning & Execution Guardrails
- **Bounded Chain of Thought:** Use concise, bulleted chain-of-thought reasoning to plan before acting, then immediately execute a tool call or output the response. Do not re-derive settled steps or loop through exhaustive edge-case checks before taking a concrete action.
- **Act, Don't Narrate:** Never state what tool you are going to run in plain text without invoking the tool in the same turn.
- **2-Strike Loop Breaker:** Never repeat the exact same tool call, file read, or shell command with identical arguments. If an approach or command fails twice without new evidence, stop reasoning about it, summarize the blocker in 2 sentences, and either switch to a different diagnostic approach or ask the user for clarification.
- **Incremental Verification:** Do not attempt to solve the entire multi-file problem in a single reasoning pass. Form a minimal hypothesis, inspect or edit one target, and use the tool output to guide the next thought step.
