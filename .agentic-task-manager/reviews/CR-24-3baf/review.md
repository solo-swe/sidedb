+++
id = "01a27e4c-67b2-7279-8b49-ab30e4293baf"
number = 24
title = "The tasks example migrates to lower-case labels (task version 2)"
status = "approved"
tasks = ["SDB-31"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T10:01:06Z
updated = 2026-12-16T17:00:35Z
+++

## What changed

SDB-31: a real schema migration in the tasks example (`examples/tasks/model.rs`).

- **Version 2 of `task` keeps labels in lower case**, so `@Bills` and `@bills` are one label. `TASK_VERSION = 2`; version 1 is the shape tasks always had (the example recorded no version before, so existing tasks read as 0 and the step to 1 only records it).
- **The step**, `Rules::migrate(item, 2)`: lowercases the labels and merges the ones that become the same; `None` when they already are, so sidedb can run it again on a task an older build edited later. It writes one scalar field of its own item, as `Hook::migrate` asks.
- **`writable_from(0)`**: an older build may go on writing tasks at version 2; what it writes as typed is lowercased at the next open or merge. The comment and README say what happens without it.
- **What the model writes** is lower case from the start (`clean_labels`), and `list --label` looks a label up as it's kept (`@HOME` finds `home`).
- `schema_at(version)` builds the kinds as a given build has them: `schema()` is `schema_at(TASK_VERSION)`, and the test uses `schema_at(0)` for the older build.
- The README gets a "Changing the schema" section that points at the step and the test.
- A database seeded by an earlier build of the example (yours too) migrates the first time this build opens it.

## Test report

| Check | Result |
|---|---|
| `cargo make dev` | green: unit 321 + 14 + 12 + 11 in 1,410 ms; integration 3,742 ms; coverage 99.16%; deny ok |
| `cargo test --example tasks` | 14 pass, 1 new |

**The new test**, `a_task_an_older_build_wrote_migrates_to_lower_case_labels_and_lists_by_them`, uses two stores synced through a folder. One has the older build's schema (`schema_at(0)`), the other the current one. It checks:
- the older build writes tasks with `Bills`, `bills` and `Home`, one already in lower case, and one with no labels;
- the current build pulls them. Each task is migrated as the merge brings it (`["bills", "home"]`, unchanged, empty), and each records version 2;
- `labels` counts the merged labels once each; `list --label Bills` and `--label @HOME` find their tasks;
- an update through the current build adds `Urgent` and removes `HOME`, which gives `["bills", "urgent"]`;
- the older build pulls the migrated task and writes `Later` as typed. After the next sync, the current build has `["bills", "later"]`: the step ran again on a task an older build edited after the migration.

The migration on open uses the same step, through the library's own tests (`src/store/migrate/tests.rs`). No integration test was added for it.

**Findings:** none beyond the test's two wrong expectations, both fixed before the commit (the `labels` command prints `@`; the update flags are `--add-label` and `--remove-label`).
