# Standing Session Rules

> **Scope:** `contributions.md` is the source of truth for PR scope, issue naming, measurement discipline, FFI (`hakodb.h`), and release policy. This file defines agent execution efficiency, PowerShell/sandbox overrides, and loop guardrails. **Before any PR or perf claim, read `contributions.md` §1–6 — §4 (measurement) and §6 (PR checklist) are gates, not background.**

## Execution & Efficiency

* **Investigate incrementally, batch what is known:** During debugging or exploration, form a minimal hypothesis and run one targeted check at a time so tool output guides the next step. Once targets are known, batch related edits, fire independent tool calls in parallel, and chain independent read/query steps (`rg`/`git`/`ls`) into one command to answer N questions without spending N turns.

* **Bounded reasoning (anti thinking-loop):** Long thinking is fine — looping is not, and a loop shows from the outside. Any of these means you are looping: (a) about to read/query the same **semantic region** again (same file + function/topic) through any path — `Read`, a `Get-Content` slice, `Select-String -Context`, `git grep` — or re-run a probe with cosmetic changes; (b) two turns passed with no `src/`/`tests/` edit, no notes line, no issue/PR comment; (c) you can already state the answer in one line and are looking for confirmation. On the first one that fires, exit the loop instead of thinking one more step (see **Exit the loop** below).

* **Act, don't narrate:** Never state what tool you are going to run in plain text without invoking the tool in the same turn.

* **2-strike loop breaker:** If an approach or probe fails twice without new evidence, stop, summarize the blocker in 2 sentences, and either switch diagnostic strategy or ask the user for clarification. Near-identical retries (same command with a trimmed pattern, a different slice, a renamed probe binary) count as a strike too.

* **Context gathering is allowed; open-ended searching is not:** On a complex task, more context is legitimate — but each read/probe must answer a bounded question. Before a read/probe that has no decision attached yet, write one `Q:` line in `notes-<issue>.md`: the open question plus the observation that would answer it. A read/probe is justified only by an unresolved `Q:`. When the observation is there, write the verdict line and act. Do not re-probe an answered `Q:`, and do not read the same semantic region a third time without an edit or notes line in between (any read path counts). A third probe on one `Q:` means the question is wrong — split it, park it on the issue, or ask the user.

* **Exit the loop means an artifact, not more thought:** Break a loop with the first that applies: (1) write the current best decision and its uncertainty to the notes, then make the smallest reversible edit or post the design checkpoint; (2) if the blocker is external, state it in two sentences and ask the user; (3) park the sub-question as a follow-up note on the issue and continue the main edit. To recover a region after context loss, re-establish it from the notes, or from a bounded window (`offset` + `limit` <= 80 lines) of the exact text to be edited. Never re-read a whole file to recover one function.

* **Per-issue notes file:** Keep one running notes file per effort at `C:\Dev\tmp\notes-<issue>.md`: every decision, `file:line` reference, measurement result and rejected option, in one line each, plus the open `Q:` lines and their verdicts. This is the durable memory across context summaries — write to it at each decision and probe, not when context runs low. Re-read a file before editing only for the exact text being replaced; if the notes carry it, use them.

* **Design checkpoint (before deep implementation):** For any change touching more than one execution path (query, index, read, write), post a <=20-line design comment on the issue **after at most 2 exploration batches**: claimed shape, explicit fallback for everything not claimed, files to touch, tests, measurement plan. Do not settle edge cases in the head before that comment exists; anything covered by a fail-closed fallback is not an edge case to solve — it is a fallback test. The cross-path / write-path inventory is filled at PR time, not as design research.

* **Stop signals (break the loop):** Stop and act on the first one that fires, not after the reasoning finishes:
  - a third access to the same semantic region without an edit or notes line in between (any read path counts);
  - two consecutive assistant turns with no `src/`/`tests/` edit, notes line, or issue/PR comment (scratch files under `C:\Dev\tmp` and box probes do **not** reset this counter);
  - a read/probe with no unresolved `Q:` in the notes, or whose outcome could not change the plan;
  - more than 3 probes on one `Q:`;
  - enumerating edge cases that an existing fail-closed fallback already covers;
  - ~10 tool calls since the last `src/`/`tests/` edit or issue comment.
  The action is always one of: append the verdict/decision to the notes file (or issue comment), make the smallest edit, or run the targeted check. If neither an edit nor a check is possible, ask the user.

* **Minimize test loops:** Batch related edits first, run the targeted iteration gate while iterating, and run the full suite once at the end — not after every small change.

* **Trim redundancy, not evidence:** Drop repeated reads, success logs, and dead ends; keep exact identifiers, error text, decisions, and their reasons.

* **Leave a trail:** When context is summarized or dropped, record the command, file path, or `file:line` that restores it. Always re-read a file before editing when the exact text is not in context — but prefer the notes file or a bounded window over a full re-read.

* **No sleep-polling:** Check CI once at a natural boundary or use `gh pr checks --watch`.

## Shell & Logs (PowerShell)

* **Golden path for long commands:** Tee builds, tests, clippy, and fetches to a file under `$env:TEMP\opencode` and filter at the source (`Select-String`/`Select-Object -Last N`) so full logs never enter the transcript:
  `<command> 2>&1 | Tee-Object $env:TEMP\opencode\<name>.log | Select-Object -Last 80`
  *(Keep the log path and command so any dropped detail is one call away.)*

* **Never truncate a writing command with `Select-Object -First N`:** Closing the pipe kills the process mid-write (which can silently skip writes like `Cargo.lock`). Redirect to a file first (`Out-File`), then filter the file.

* **Fetch collections once:** Keep `gh`/API calls to a minimum. Fetch the full `gh api` list once and filter with `ConvertFrom-Json`; avoid one request per item and avoid `--jq` expressions containing `\(` or `|` in PowerShell.

* **No unfiltered directory listings:** Never print a recursive listing of a build/output directory (`target`, `node_modules`, logs) into the transcript — it floods context and triggers summarization. If a count is needed, compute it into one number in the shell.

## Tracking (GitHub Issues)

* Start every session by reading open issues (`gh issue list --state open`) and the tracking issue for the work in hand. Create the tracking issue **before** the first code change (following the title/label convention in `contributions.md` §1) so chronology survives the chat.

* One tracking issue per effort; one PR per issue (`Fixes #NNN`). Follow-up work gets its own issue, linked from the tracker.

* **Batch routine steps, comment on material updates:** Do not post chatty play-by-play comments for routine tool steps. Consolidate and post a comment on the issue whenever there is a material finding, twist, extra measurement, change of direction, or final outcome. When a conclusion changes, record **both** the old and new conclusion with the reason — never silently overwrite.

## Rust, FFI & Tests

* **Do NOT run `cargo fmt`:** It rewrites line endings and reformats whole files, destroying minimal diffs. Keep edits targeted and rely on surrounding style.

* **Iteration gate:** Run only the themed test binaries your change touches:
  `cargo test --locked --test <theme> --test <theme2>`
  *(Add new small tests to the matching `tests/<theme>.rs` suite rather than creating a new top-level test file.)*

* **Cross-path & write-path parity gate:** Before any query, index, read or write change, work through the cross-path inventory and the write-path invariants in `contributions.md` §4, and record in the PR which sibling paths / write entry points apply the rule, are deliberately N/A, or need a fix. Re-check warm **and cold** (including cold `full_scan`) for any write-path or storage-layout change (#706, #718, #729).

* **Full gate (sandbox override for `contributions.md` §5–6):**
  `cargo test --all --locked --no-fail-fast -- --skip clients_choose_which_server_to_sync_to`

  * `--no-fail-fast` prevents a single failing test binary from hiding failures in other targets.
  * Skip `cloud_sync_rooms::clients_choose_which_server_to_sync_to` by default because it starts local websocket servers and hangs in this sandbox (it ran for 55 min on 2026-12-12 and had to be killed). This skip is an agent-sandbox override, not a weaker contributor gate. Run it only when the task touches cloud/socket sync, and note that in the report.

* **Clippy & warnings:** Run `cargo clippy --all-targets --locked` before push with zero warnings (CI does not gate on clippy, so this is the only check). Clear all compiler and clippy warnings before `cargo publish`.

* **FFI header check:** Verify the generated `hakodb.h` remains byte-identical (hash it for the PR body) unless intentionally adding or renaming an FFI symbol.

## Versioning & Release

* **Versioning:** Patch bump by default. Minor bump only for breaking changes or explicit user request. Ask the user before cutting a minor release tag — core and satellites alike.

* **PR before tag:** Land the version bump (including `Cargo.lock`, so `--locked` consumers don't break) on `main` via PR **before** tagging.

* **Tag before publish:** Create and push the `v*` release tag before publishing to crates.io, npm, or any other registry. `v*` tags are permanently locked once pushed; delete/force-push is forbidden (v0.20.0 is pinned to a commit whose `Cargo.lock` differs from `main`).
