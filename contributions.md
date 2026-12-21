# Contributing to HakoDB

HakoDB is an embedded document database with a native vector index and multi-plane
sync, written in Rust, with a C ABI for the other SDKs. This file is the working
agreement for a contribution: **what a PR must contain, how it is measured, and
which tools you can use to measure it.**

The short version: one issue, one effort, one PR, one measurement — and the
measurement has rules.

---

## 1. The issue is the timeline

* **One issue per effort.** Create it **before** the first code change, so the
  chronology of the change survives the chat. A follow-up finding gets its **own**
  issue, linked from the tracker.
* **Title and label convention** (the tracker is scanned by humans, not by a bot):

  | kind | title prefix | label |
  |---|---|---|
  | a wrong-result bug | `bug(query): …` | `bug` |
  | a performance effort | `perf(query): …` | — |
  | a feature | `feat(query): …` | — |

  Use the subsystem prefix that fits (`query`, `index`, `ffi`, `sync`, …).
* **Comment every material finding on the issue**: the finding, the twist, the
  extra measurement, the change of direction. When a conclusion changes, comment
  **both** the old and the new conclusion with the reason — never silently
  overwrite a conclusion.
* **One PR per issue**, squash-merged, with `Fixes #NNN` in the body so the
  issue closes with the merge.

## 2. What may go into a PR

* **One effort per PR.** A wrong-result bug fix ships on **its own** PR with
  **its own** measurement. Two wrong-result fixes are never bundled (they change
  different row sets); a performance change is never bundled with a bug fix.
* **Every change is a generic engine improvement.** It must be usable through
  the **C ABI (FFI)** and through **hakojs**. No harness-targeted design: there
  is no "if the benchmark asks for X" branch in the engine.
* **Reuse before you add.** An existing helper, component or service beats a new
  one; the standard library beats a dependency; a dependency beats a new
  dependency. Never add a dependency for a few lines.
* **The smallest complete change.** No abstraction, wrapper, option or config
  that nobody asked for. The change must be complete though: the callers, the
  tests and the fixtures it breaks.

## 3. The code rules

* **Do not run `cargo fmt` in this repo.** It rewrites the line endings and
  reformats whole files, which destroys the minimal diff. Keep the edits
  targeted and match the surrounding style.
* **`cargo clippy --all-targets --locked` → zero warnings** before you push. CI
  does not gate on clippy, so this check is yours.
* **No compiler warnings** either (they block a publish).
* **The generated `hakodb.h` must stay byte-identical**, unless the round
  intentionally adds or renames an FFI symbol. Hash the generated header and
  put the hash in the PR body. A changed header without a new symbol is a bug.
* **Tests.** A new branch, loop, parser or money/security path needs one small
  test. A wrong-result fix needs a **regression test that fails on the old code
  and passes on the new one** — show both outputs in the PR body.
* **Never weaken a test to make a change pass.** If an existing test's
  expectation changes, that is a behaviour change: say so explicitly, in the PR
  body and on the issue.

## 4. The measurement discipline

A change that moves a result set or a result **order** is a behaviour change, and
it needs a measurement. The rules (they exist because a number without them is
a claim, not a measurement):

| rule | why |
|---|---|
| **≥ 5 phases** per side (20 for a wrong-result fix) | a single run is noise |
| **both orders interleaved** (base→new *and* new→base) | a drift in the machine must not favour one side |
| **median *and* CV** | the median is the robust number, the CV says whether it is trustworthy |
| **warm and cold separate** | the cold path pays what the warm path hides |
| **checksum parity on every lane** | a changed checksum is a **bug**, not a perf number |
| **the null control for any flagged lane** (the same build against itself) | the control's spread is the upper bound of what you may claim for that lane |
| **no lane regresses** | a flag that appears in one round only, inside the null band's spread, is noise |
| **parity first** | report medians and CV for both sides; a "faster" claim needs a clean lane, a low CV and a null band that does not cover the gap |
| **document every unbalanced lane** | a lane that does not measure the same work on both sides is not a comparison |

If the harness has **no lane** for the shape you changed, measure that shape
**directly** with an isolation probe and say so in the PR body — do not borrow a
lane that measures something else.

For a wrong-result fix, the row set is the measurement: **the indexed answer
must equal the no-index scan answer** (the scan path is the reference), for
every shape the fix touches.

## 5. The tools you can use

| tool | what it is for |
|---|---|
| `cargo test --all --locked --no-fail-fast` | the suite (~73 test binaries) - the gate for any change |
| `cargo clippy --all-targets --locked` | the zero-warning gate |
| the generated `hakodb.h` hash | the FFI-surface gate |
| **`../hakobench`** (the C++ `benchmark.cpp`) | the **public** benchmark: the cross-version/cross-engine reference and the `--gate` regression gate |
| the **A/B harness** (see below) | the per-PR measurement: two builds of *this* engine, one lane set, the discipline of §4 |

The C++ benchmark is the public reference and it stays that way: it answers
"does the whole matrix still move?", not "did *my* change make this lane
slower?" — its `Off`/`Cur` lanes also measure the **write-window overlap**, so
they must never be read as a plain per-change A/B (see `docs/benchmarking.md`
in `hakobench`).

### The A/B harness — what we recommend

**Recommendation: build a small, self-contained A/B harness inside
`../hakobench` (the public perf home).**

Why:

1. the C++ benchmark answers "does the whole matrix still move?", not "did
   *my* change make this lane slower?" — its `Off`/`Cur` lanes also measure the
   **write-window overlap**, so they cannot be read as a plain per-change A/B
   (see `docs/benchmarking.md` in `hakobench`);
2. a per-PR A/B needs **one engine, two builds, one lane set** and the
   discipline of §4. A self-contained tool in the public perf home gives
   exactly that with no extra dependency surface: a small Rust crate next to
   the C++ harnesses, linking the engine through the same C ABI, so the lane
   names, the checksum shape and the statistics live in one place;
3. it must **not** live in the published `hakodb` crate — the engine's public
   API surface and the release artifacts stay unchanged.

What the A/B harness must do (the tool requirement of §4):

* take **two builds of this engine** (two `libhakodb` builds / two build dirs)
  and run **one** lane set against both;
* interleave **both orders**, ≥5 phases per side (20 for a wrong-result fix),
  warm and cold **separately**;
* print the **median and the CV** per lane per side, and the ratio;
* check the **checksum parity** per lane (a mismatch is a bug, and it must stop
  the run);
* run the **null control** (the same build against itself) on demand;
* use the **same lane names and the same checksum shape** as the C++ benchmark,
  so the two tools' numbers are comparable (one tool documents the other).

Until it lands, a contributor's performance PR measures with the public C++
benchmark (same build, `--docs=10000 --profile=Manual`, both orders, ≥5 runs)
and states the noise band it measured on the machine.

### The two test gates (#695)

* **the iteration gate**: the binaries your change touches -
  `cargo test --locked --test <theme> --test <theme>` - seconds, not minutes.
  Small test files live in themed suites: `tests/<theme>.rs` includes each
  moved file from `tests/suites/<theme>/<name>.rs` via `#[path]`; add a new
  small file to the matching theme module list instead of a new top-level
  file (the FFI files that bind the cdylib stay in `ffi_dylib` / `sync_dylib`).
* **the full gate**: the whole suite once before the PR - the repo's rule.

## 6. The checklist before you open the PR

- [ ] the issue exists, the title/label follow §1, and the finding is on it;
- [ ] the PR is **one effort**, and says `Fixes #NNN`;
- [ ] `cargo test --all --locked --no-fail-fast` is green;
- [ ] `cargo clippy --all-targets --locked` is **zero warnings**;
- [ ] the generated `hakodb.h` is byte-identical (or the header change is the
      point of the round, and it is called out);
- [ ] the regression test **fails on the old code** (both outputs in the body);
- [ ] the measurement follows §4, or the PR explains why no measurement applies;
- [ ] every unbalanced lane is documented;
- [ ] the change is usable through the FFI and through hakojs;
- [ ] no unrelated cleanup rode along.

## 7. Versioning and releases

* **Patch bump by default.** A minor bump only for a breaking change, and only
  after asking.
* The **version bump lands on `main` via a PR before the tag** — and the bump
  commit **includes `Cargo.lock`**, or every `--locked` consumer breaks.
* The **tag is created and pushed before the publish** (crates.io, npm, any
  registry). Never publish before the tag exists.
* `v*` tags are **permanent**: no delete, no force-push.

## 8. What is not public

The maintainers' 2-physical-core measurement box is private. A contributor's PR
is validated with the public tools (§5); the maintainers run the private
measurement before the merge. If your PR needs a number the public tools cannot
produce, say so on the issue — that is a legitimate request, and the answer may
be "measure it with an isolation probe and post the probe".

---

MIT — see [LICENSE-MIT](LICENSE-MIT). The agent-facing rules live in
[AGENTS.md](AGENTS.md); this file is the human-facing counterpart.
