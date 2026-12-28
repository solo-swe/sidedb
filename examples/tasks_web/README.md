# tasks_web: the task manager as a web app

The [task manager](../tasks/README.md)'s tasks in a browser:
- a sidebar of views;
- a bar that adds a task from one line;
- a panel to edit a task and its subtasks.

It shares its model (`../tasks/model.rs`) with the `tasks` CLI, so both work on the same tasks: one the CLI adds
appears on the page without a reload.

What it shows of sidedb:
- **One application on a database, while others write to the same tasks.** The CLI, another process, and a sync can
  all write while the page is open.
- **The changes feed** (`Database::changes`, with `follow`) keeps the page current.
- **Syncing on its own:** sidedb syncs on its schedule, and the page shows the sync's status as a person reads it.

## Run it

From sidedb's root, in a git repository (sidedb's own clone will do):

```sh
examples/tasks/seed.sh                 # 3 projects and 25 tasks to try, due dates relative to today
cargo run --example tasks_web          # then open http://127.0.0.1:8080
```

| Option | What it does |
|---|---|
| `-C <repo>` | the git repository the tasks belong to (any folder in it); the current one by default, as the CLI's `-C` |
| `--port <port>` | the port, 8080 by default; 0 picks a free one, and the address is printed |

It listens on `127.0.0.1` only. There are no accounts: whoever can reach the port can change the tasks. sidedb syncs
the tasks through the repository's remote (`origin`) when it has one.

## Using it

- **The sidebar:**
  - search;
  - Inbox: tasks in no project;
  - Today: overdue tasks included;
  - Upcoming: by day;
  - the projects, and the labels.
- **The bar at the top** adds a task in the view you're in. Anywhere in its text:
  - `p1` to `p4` sets the priority;
  - `#project` sets the project (`#side_project` for a name with a space);
  - `@label` adds a label;
  - `today`, `tomorrow` or `2026-12-31` sets the due date.

  In a project's view, the task goes in that project. In Today, it is due today. With a task open, it becomes a
  subtask. What the text names wins.
- **Clicking a task** opens it to edit, with its subtasks. Completing or deleting one offers an undo.
- **Keys:** `q` focuses the bar, `/` the search, and Esc closes the panel.

## Staying current, and syncing

The server holds two handles on the same tasks, both opened at the app's schema version:
- one answers the page's requests, one at a time;
- the other follows the changes feed on a thread of its own (`watch.rs`).

The page asks the second one every 2 seconds what it has seen, at `GET /api/live`:
- how many changes, so the page reloads its list only when there are some;
- the sync status;
- the latest notice: a value both sides changed, an item refused, a sync that failed.

While the feed waits, sidedb syncs whenever a sync is due, when the repository has a remote:
- every minute;
- 5 seconds after a write;
- less often while the remote can't be reached, up to every 15 minutes.

The line at the foot of the sidebar says how it goes:
- "Synced just now";
- "Changes waiting to sync";
- "Can't sync: … Changes are kept here."

What another clone pushes appears once a sync pulls it. The status line can be up to 5 seconds late: the watch reads
it each time the feed has been quiet that long.

To see it, run the page on one clone and the CLI on another, both syncing through the same bare repository, as the
task manager's [Two replicas](../tasks/README.md#two-replicas) sets up. Then add a task from the CLI: it is pushed
before the command exits.

## Its JSON API

Everything the page does goes through this API (`api.rs`). Requests and answers are JSON, and a refusal is
`{"error": "..."}` with a 4xx status.

| Request | What it does |
|---|---|
| `GET /api/tasks?view=inbox\|today\|upcoming\|all&project=&label=&q=&done=true` | lists tasks: a view, a project, a label, a search, done ones too |
| `POST /api/tasks` | adds a task from its fields |
| `POST /api/quick-add` | adds a task from the bar's text (`{"text": "Call the plumber p1 #Home tomorrow"}`), with the view's project, due date or parent as defaults |
| `GET /api/tasks/<id>` | one task, with its subtasks |
| `PATCH /api/tasks/<id>` | changes its fields; `null` clears one. `read_at` is the `version` of the task the page showed; 409 when someone else changed the same field since |
| `DELETE /api/tasks/<id>` | deletes it; `POST /api/tasks/<id>/restore` undoes that |
| `POST /api/tasks/<id>/complete`, `/reopen` | completes it, or opens it again |
| `GET /api/projects`, `POST /api/projects` | lists the projects, or adds one |
| `GET /api/labels` | lists the labels in use |
| `GET /api/live` | what the watch has seen: a change count, the sync status, the latest notice |

A task is named by its short ID (its ID's last 8 characters), more of its ID's end, or its whole ID, as in the CLI.

## The code

| File | What it holds |
|---|---|
| `main.rs` | the server (tiny_http): the options, the two database handles, one request at a time |
| `api.rs` | the JSON API above, on `model.rs`'s reads and writes |
| `quick.rs` | the bar's parser: `p1`, `#project`, `@label`, dates |
| `watch.rs` | the thread following the changes feed, and what `/api/live` answers |
| `json.rs` | a small JSON writer and reader, so the example needs no JSON library |
| `page.html` | the page: one file, its styles and script inline, loading nothing from elsewhere |
| `tests.rs` | the API and the parser, on a database in memory (`InMemoryRepository`) |
| `tests/example_tasks_web.rs` | the built server, run as a user runs it, over HTTP |
