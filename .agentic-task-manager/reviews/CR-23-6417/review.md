+++
id = "01a27e49-be3c-75ed-b83b-857b6fd46417"
number = 23
title = "Sidelist: the web example page, quick add and its security headers"
status = "approved"
tasks = ["SDB-25"]
author = "claude:dfa9ff76"
reviewers = []
created = 2026-12-16T09:58:11Z
updated = 2026-12-16T17:02:05Z
+++

## What changed

SDB-25: the web example's page, **Sidelist**: `examples/tasks_web/page.html`, one file with its styles and script, embedded with `include_str!`, loading nothing from the network.

- **Layout:** a sidebar (search, Inbox, Today with overdue first, Upcoming by day, projects with their colors and counts, labels) and the main pane (the view's title, a quick-add bar, the tasks with a round checkbox colored by priority, due date, project and labels, subtasks indented under their parent).
- **The edit panel:** title, description, project, priority, due, labels, subtasks (added in place), delete with undo, a link to the parent task.
- **Completing** strikes the task out, then removes it, with an undo. Errors from the API are shown as the server's sentence.
- **Keyboard:** `q` quick add, `/` search, Esc closes the panel. The view is in the URL's hash (`#upcoming`, `#project/<id>`), so a reload keeps it and Back works. At phone width the sidebar slides in from a menu button.
- **The look:** its own name, palette (pine accent, warm off-white), and icons drawn as inline SVG; no other product's name or assets. `seed.sh` and two tests used a known to-do app's exact project colors; they now use this page's swatches.
- **Quick add in Rust:** `examples/tasks_web/quick.rs` reads `p1`-`p4`, `#project` (`_` or `-` for a space), `@label`, `today`/`tomorrow`/`YYYY-MM-DD`; `POST /api/quick-add` takes the text and the view's defaults (the project shown, today in Today, the parent being edited); what the text names wins.
- **Security:** every piece of task text goes into the page with `textContent` (synced item text is untrusted); `innerHTML` takes only the page's constant icons; a project color is used only when it is `#rrggbb`. Every response carries a Content-Security-Policy (`default-src 'none'`, the inline script and styles, `connect-src 'self'`, `frame-ancestors 'none'`) and `Referrer-Policy: no-referrer`.
- **Server:** every body is sent whole with `Content-Length` (tiny_http chunked bodies over 8 KiB, which the page is).
- `examples/tasks/README.md` gets a section on the web app.

## Test report

| Check | Result |
|---|---|
| `cargo make dev` | green: unit 321 + 13 + 12 + 11 in 1,417 ms; integration 3,181 ms; coverage 99.16%; deny ok |
| The web example's unit tests | 12 pass (2 new: quick add through the API, and the page's own checks), plus 3 for the parser in `quick.rs` |
| `tests/example_tasks_web.rs` | the page's security headers over HTTP, and a quick add |
| In headless Chrome, by hand | 26 checks pass on a seeded database (below) |

**The parser's cases:** each word in any order; repeated ones (the last counts, labels deduplicated); words that only look like one (`p5`, `#`, `@`, `todays`, `2030-1-31`, `+3`, `C#`) stay in the title; a `YYYY-MM-DD` that is no day is refused; project names matched case, `_` and `-` aside.

**The API's cases:** the text's words, the view's defaults, the text winning over them, a subtask; refusals for an unknown project name, an empty title, a date that is no day, a non-string text, an unknown field, a malformed default date, an unknown project or parent ID; 405 for GET; nothing refused written.

**In the browser** (Chrome headless over the DevTools protocol, a script in my scratchpad, not in the repository; screenshots at 1280 and 390 px):
quick add with the view's default and its words (p1 ring, the new label in the sidebar); a title holding `<img src=x onerror=…>` shows as text and makes no element; the panel opens, saves a description and adds a subtask, which the list then shows under its parent; Esc closes it; completing strikes out, removes, and undo brings it back; delete and its undo; a refusal shows the server's reason; `/` and search; a new project opens as the view; `q`; Back; the phone menu; and no script error, CSP violation or failed load.

**Findings, fixed here**
- The page's first version sent no `Content-Type` on complete, reopen, restore and delete (no body), and the server's cross-site check refused them with 415. The browser check found it; every change now sends `application/json`.
- A key event whose target isn't an element threw in the keyboard handler; it's guarded.

**For you to check by hand:** the look and feel; the task says the user checks the page.
