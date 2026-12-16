+++
id = "01a27e2d-06df-7349-ad8c-5495efacc04c"
number = 21
title = "The web task manager server and JSON API"
status = "approved"
tasks = ["SDB-24"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T09:26:49Z
updated = 2026-12-16T09:30:59Z
+++

# SDB-24: the web task manager's server and JSON API

`cargo run --example tasks_web -- [--db tasks.sqlite] [--port 8080]` serves on 127.0.0.1 only, one store, one request at a time. It shares `examples/tasks/model.rs`, so the CLI and the web app use the same database.

## What changed
- **`tiny_http` 0.12** is a dev-dependency (approved earlier), with no default features, so no TLS. It brings 3 small crates (ascii, chunked_transfer, httpdate), and `cargo deny check` passes.
- **No JSON crate:** `examples/tasks_web/json.rs` (about 330 lines) has a value type, a parser and a writer.
  - The parser caps nesting at 32 levels, refuses lone surrogates and control characters, and needs one value with nothing after it.
  - The writer escapes `<`, `>`, `&` and U+2028/9, so its output is safe inside a `<script>` (for SDB-25).
- **`examples/tasks_web/api.rs`:** a pure `handle(store, method, url, body, now) -> Response`, so it's unit-tested without a socket.

  | Endpoint | What it does |
  |---|---|
  | `GET /api/tasks?view=inbox\|today\|upcoming\|all&project=&label=&q=&done=true` | `{"tasks": [...]}`; `q` searches among what the filters keep, best match first |
  | `GET /api/tasks/<id>` | the task, with its `subtasks` |
  | `POST /api/tasks` | 201 and the task |
  | `PATCH /api/tasks/<id>` | `null` clears `due` or `project`; `labels` is the whole new list |
  | `POST /api/tasks/<id>/complete`, `/reopen`, `/restore`; `DELETE /api/tasks/<id>` | the task after |
  | `GET /api/projects` | `{"inbox": n, "projects": [{id, name, color, open}]}` |
  | `POST /api/projects` | color `#rrggbb` only, default `#808080` |
  | `GET /api/labels` | `{"labels": [{name, open}]}` |
  | `GET /` | a placeholder page until SDB-25 |

  - A task is `{id, short, title, description, project, priority, due, done, completed_at, labels, parent, open_subtasks, removed}`.
  - Errors are `{"error": "..."}`: 400 for a bad request, 404 for no such task or path, 405 for a wrong method, 413 for a body over 64 KiB.
  - An unknown body field or query parameter is a 400, so a misspelt one isn't silently ignored.
- **Added beyond the task:** `GET /api/tasks/<id>`, `/restore` (for the page's undo) and `done=true`.

## Security (my addition; please confirm)
Listening on 127.0.0.1 alone doesn't stop a website the user visits from sending requests to the server, so `check_origin` refuses:
- **403** for a `Host` other than `127.0.0.1:<port>` or `localhost:<port>`. A DNS-rebinding page names its own host.
- **415** for a write whose `Content-Type` isn't `application/json`. A cross-site form or `text/plain` POST needs no preflight; JSON does, and the server never grants one.

Every answer also carries `nosniff` and `no-store`. A project's color is checked to be `#rrggbb` because the page will put it in its styles; the page itself must still escape text (SDB-25).

## Test report

| What | Where | Result |
|---|---|---|
| JSON: 13 values round-trip; escapes (surrogate pairs, script-safe output); `as_i64` limits; nesting at the limit (32) passes, past it (33) refused; 29 malformed inputs refused | unit | pass |
| `check_origin`: 13 cases (both host names, case, wrong host or port, no host; JSON with charset; no type, text/plain, a form, `application/jsonx`) | unit | pass |
| `read_body` at 0, 10, 64 KiB, 64 KiB + 1 | unit | pass |
| Adding, each view, project, label, `q` (word, phrase, `+` and `%XX`), `q` with a view, a task with its subtasks, projects and labels with counts, the default color | unit | pass |
| Update (each field, what's left out stays, `null` clears), complete with `completed_at`, `done=true`, reopen, remove, restore | unit | pass |
| 40 refusals, each with its status and message, and nothing refused written; a non-UTF-8 body; a query that doesn't decode | unit | pass |
| The built server on a free port over HTTP: every endpoint; the CLI writing the same file while the server runs, which the server then lists; 404, 405, 400, 413, 403, 415 | `tests/example_tasks_web.rs` | pass, 0.12 s once built |
| Everything | `cargo make dev` | green: unit 1.31 s, integration 3.3 s, coverage 99.27% (sidedb's own; examples aren't measured, as before), clippy, deny |

## Also in this range (your mod.rs comment)
- 6a5a94f: `tests/common/mod.rs` became `tests/common/git.rs` and `tests/common/example.rs`, included with `#[path]`.
- d48482a: `cargo make check` now refuses any tracked `mod.rs` (`module-files`, a duckscript task, so it runs on Windows too). I checked that it fails on one.

## Findings
1. **The JSON module** costs about 330 lines, against adding `serde_json` (and serde) as dev-dependencies. It stayed small enough, as the task asked. Say if you'd rather have serde.
2. **One request at a time** fits a local app. A slow request (a search over many tasks) holds up the others; for SDB-36's long poll this will need a thread for waiting.
