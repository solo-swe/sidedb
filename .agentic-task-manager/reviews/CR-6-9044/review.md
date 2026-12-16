+++
id = "01a27cb8-f856-75ef-8654-b53fdea09044"
number = 6
title = "SDB-20: unit and integration suites, each timed against its budget"
status = "approved"
tasks = ["SDB-20"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T02:40:26Z
updated = 2026-12-16T04:04:53Z
+++

## What changed
- `cargo make test` is now two timed suites: `unit` (`cargo test --workspace --lib --bins`) and `integration`
  (`--test *` and the doctests). Each runs after an untimed `build-tests`, so the time leaves the build out, and fails
  past its budget: `UNIT_BUDGET_MS` 1,500 (cargo's own start, about 0.3 s, counts) and `INTEGRATION_BUDGET_MS`
  10,000. `check` and `dev` run both. cargo-make's built-in `test` and `check` tasks are cleared: they had run every
  test a second time and added a `cargo check`.
- Windows has its own budgets, `[tasks.unit.windows]` and `[tasks.integration.windows]`: 3,000 and 40,000.
- AGENTS.md (Testing conventions) and the Rust guide state the rules: unit tests mock what they work with and alone
  count for coverage; the budgets; a slow case gets smaller data or a mock, never a longer budget.

The integration time had already come down in SDB-14 (37 s to about 2 s on Linux: the crash test kills by count,
index_speed became a bench, git_costs uses 300 items).

## Test report
| Run | Unit | Integration | Result |
|---|---|---|---|
| Linux, `cargo make check` (4 runs) | 815 to 902 ms of 1,500 | 2.1 to 2.3 s of 10 | pass |
| Windows VM, first try | 2,197 ms of 1,500 | - | fail: cargo starts in about 1.1 s there |
| Windows VM, unit budget 3,000 | 1,283 ms | 32.2 s of 30 | fail |
| Windows VM, integration budget 40,000 | 1,368 ms | 26.8 s of 40 | pass |

On Windows the git tests take most of it: git_costs 8.2 s, git_trim 8.0 s, git_transport 7.0 s (about 0.4 s
each on Linux). Each one starts many git processes, and Windows starts processes slowly.

Unit tests in `src/` run no git, no process and no sleep. The clock still appears in two places: commit times, which
the tests compare and never wait on, and the folder lock's stale check, whose decision is now a pure function. Mocking
those is SDB-15's work.

## For you to decide
- **The Windows budget.** 40 s is far from the 10 s rule. The other choices: keep 40 s, run fewer git integration
  cases on Windows, or batch the git calls (one `git` process per sync step rather than one per object), which would
  speed up Linux too.
