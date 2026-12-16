+++
id = "01a27dd3-392d-777a-bba5-f19991051d1e"
number = 14
title = "Going back in time: log, database_at, past_state, and the CLI"
status = "approved"
tasks = ["SDB-32"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T07:48:44Z
updated = 2026-12-16T07:53:53Z
+++

## What changed
The reading half of §4.5, approved in CR-12. `revert_to` and `revert_item` are SDB-33.

- **`GitRepository::log(&db, limit) -> Vec<DataCommit>`** returns the ref's commits that changed items, newest first, from one `git log -z --raw`.
  - `DataCommit` has `id`, `time` (ms), `author`, `email`, `message` and `items` (sorted, deduplicated).
  - Config that would change what git prints is overridden: `--root`, `--no-renames`, `--no-relative`, `--no-follow`, `--no-show-signature`.
  - The parser cuts every field at its NUL, so a message's bytes can't pass for a field. Output that doesn't read is a `TransportError::Git` naming what's missing.
- **`GitRepository::database_at(&db, rev) -> GitDatabase`** reads the same database at a past point. It exports as any database does.
  - **A rev of 4–64 hex digits is a commit ID.** It is resolved with `rev-parse --verify --quiet --end-of-options <rev>^{commit}`, and must pass `merge-base --is-ancestor` against the database's commit.
  - **Anything else is a tag name.** It is checked with `git check-ref-format refs/tags/<rev>` and refused unchecked when empty or over 200 characters.
    - *Remote source:* `ls-remote --tags` finds the tag (preferring the peeled commit of an annotated one), then it is fetched by name on stdin, writing no ref.
    - *Offline source:* the clone's `refs/tags/<rev>` is used.
  - **The tree must hold `store.json`.**
  - **Refusals** are `TransportError::Revision { rev, reason: RevisionRefusal }`, with reasons `Malformed`, `Unknown`, `OutsideHistory { data_ref }` and `NoStore`.
- **`GitRepository::past_state(&db) -> PastState`** returns every item, checked as a sync checks it, plus the refused ones. It shares export's batched reading (`read_checked`), so the checks can't drift apart. SDB-33 consumes it.
- **CLI:**
  - `sidedb log [--db] [--limit N]` (default 100) prints a line per commit: ID, UTC time, `author <email>`, item count and the message's first line. The remote wrote that text, so control characters are printed escaped.
  - `sidedb export --at <commit or tag>`.
- **Docs:** the CLI README, §4.5 "as built", and §5 (the history as untrusted input, and how `rev` reaches git).

## Findings along the way
- **An option-like `rev` is harmless.** Real git accepts `refs/tags/--upload-pack=x` as a ref name, so `--at=--upload-pack=x` is a valid tag name the remote lacks: "no such commit or tag". It reaches git only as `refs/tags/…`, after `--end-of-options`, or as a pattern after `--`, never as an option. The integration test proves it on real git.
- **A commit the clone doesn't have yet is unknown, not outside the history.** Once its objects arrive (with a tag, say) it is recognized as outside the history. The integration test covers both.

## Test report
- **Unit tests** (scripted git), 18 new in `repository/tests.rs`:
  - **log:** newest first with items per commit (many items, one twice, non-item paths, a merge commit with no files, a multi-line message); an empty log, with the limit (0, 1, 100) passed through; message bytes that look like the log's own (a colon, newlines, an object ID, an escape) and non-UTF-8 text; six malformed outputs, each with its message; git failing.
  - **database_at:**
    - a commit in the history, full and abbreviated, and the result exports;
    - outside the history, unknown, and git answering a non-ID;
    - merge-base failing with a message;
    - remote tags (annotated, in both line orders, and lightweight; look-alike tags and malformed lines ignored; named on stdin);
    - a remote lacking the tag (nothing fetched);
    - offline tags, found and missing;
    - a tree without `store.json`;
    - 5 malformed names refused by git, plus empty and over-long names refused before git (200 accepted, 201 refused);
    - git failing or not starting at each step.
  - **is_commit_id:** a table of cases.
  - **past_state:** checked items, refused items, and accessors; an empty database; a later format refused; a missing blob failing.
- **CLI unit tests:** `--at` parsing, `log` defaults and `--limit`, log lines (including escaped control characters), the UTC dates (epoch, leap day 2000, 2100, end of 2026, before 1970, year 1), and 4 new wrong-argument cases.
- **Integration on real git** (`crates/sidedb-cli/tests/command.rs`), three new tests over a fixture of three real syncs:
  - `log`, with authors, item counts and messages, and `--limit 1`;
  - `export --at` a full and an abbreviated commit, a lightweight and an annotated remote tag (the reader writes no ref), and an offline tag;
  - 7 refusals with their exact messages, including the option-like name and the outside-history commit.
- **`cargo make dev`:** fmt, ast-grep, clippy, unit 948 ms, integration 2291 ms, coverage 99.34% (`repository.rs` 100% of lines), deny ok.
