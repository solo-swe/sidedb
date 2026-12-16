//! The task manager's JSON API, as a function from a request to its response, so it's tested without a socket.
//!
//! IDs in paths and bodies are whole item IDs, as the API returns them. A request body is a JSON object; a member
//! the endpoint doesn't know is refused, so a misspelt field isn't silently ignored.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use sidedb::{ItemId, Store};

use crate::json::Json;
use crate::model::{self, Date, Due, Edit, NewTask, Task, TaskFilter, TaskUpdate};
use crate::quick;
use crate::watch::WatchState;

/// The largest request body read; a longer one is refused with 413.
pub const MAX_BODY: usize = 64 * 1024;
/// Every response's: the page's own inline script and styles, requests to this server only, no frames, no forms
/// elsewhere. Task text reaches the page as JSON and is shown as text, never as HTML.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'unsafe-inline'; \
     style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; \
     frame-ancestors 'none'";
/// A new project's color when the request gives none.
const DEFAULT_COLOR: &str = "#808080";

/// What the server sends back.
#[derive(Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

impl Response {
    fn json(status: u16, body: &Json) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.to_string(),
        }
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::json(status, &Json::object([("error", message.into())]))
    }
}

/// `GET /api/live`: what the watch has seen, which the page asks for every few seconds.
pub fn live(state: &WatchState) -> Response {
    Response::json(200, &state.to_json())
}

/// A refusal: its status, and the message for `{"error": …}`.
#[derive(Debug)]
struct Refusal {
    status: u16,
    message: String,
}

fn bad(message: impl Into<String>) -> Refusal {
    Refusal {
        status: 400,
        message: message.into(),
    }
}

fn not_found(message: impl Into<String>) -> Refusal {
    Refusal {
        status: 404,
        message: message.into(),
    }
}

/// The model refuses what a request asked for (an empty title, a priority out of range): the client's error.
impl From<anyhow::Error> for Refusal {
    fn from(e: anyhow::Error) -> Self {
        bad(format!("{e:#}"))
    }
}

type Answer = Result<Response, Refusal>;

/// Refuses a request another website could have made the browser send:
/// - a `Host` other than this server's own address (a DNS-rebinding page names its own host);
/// - a body that isn't `application/json`: a cross-site page can send a form or plain text with no preflight, but
///   JSON needs a CORS preflight, which this server never grants.
pub fn check_origin(
    method: &str,
    host: Option<&str>,
    content_type: Option<&str>,
    port: u16,
) -> Result<(), Response> {
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !host.is_some_and(|h| ours.iter().any(|o| h.eq_ignore_ascii_case(o))) {
        return Err(Response::error(
            403,
            &format!("this server answers only to http://127.0.0.1:{port}"),
        ));
    }
    let json = content_type.is_some_and(|ct| {
        ct.split(';')
            .next()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
    });
    if !matches!(method, "GET" | "HEAD") && !json {
        return Err(Response::error(
            415,
            "a request that changes data must send Content-Type: application/json",
        ));
    }
    Ok(())
}

/// Reads a request body of at most [`MAX_BODY`] bytes; `None` when it's longer.
pub fn read_body(reader: impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    reader.take(MAX_BODY as u64 + 1).read_to_end(&mut body)?;
    Ok((body.len() <= MAX_BODY).then_some(body))
}

/// Answers one request. `url` is the path and query as the request line gives them; `now` is the time in
/// milliseconds since the epoch, for a completion.
pub fn handle(store: &mut Store, method: &str, url: &str, body: &[u8], now: i64) -> Response {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let answer = match (method, segments.as_slice()) {
        ("GET", [""]) => Ok(page()),
        ("GET", ["api", "tasks"]) => list(store, &query_pairs(query)),
        ("POST", ["api", "tasks"]) => add(store, body),
        ("POST", ["api", "quick-add"]) => quick_add(store, body),
        ("GET", ["api", "tasks", id]) => task_id(store, id).and_then(|id| show(store, id)),
        ("PATCH", ["api", "tasks", id]) => {
            task_id(store, id).and_then(|id| update(store, id, body))
        }
        ("DELETE", ["api", "tasks", id]) => {
            task_id(store, id).and_then(|id| act(store, id, model::remove))
        }
        ("POST", ["api", "tasks", id, "complete"]) => task_id(store, id)
            .and_then(|id| act(store, id, |store, id| model::complete(store, id, now))),
        ("POST", ["api", "tasks", id, "reopen"]) => {
            task_id(store, id).and_then(|id| act(store, id, model::reopen))
        }
        ("POST", ["api", "tasks", id, "restore"]) => {
            task_id(store, id).and_then(|id| act(store, id, model::restore))
        }
        ("GET", ["api", "projects"]) => projects(store),
        ("POST", ["api", "projects"]) => add_project(store, body),
        ("GET", ["api", "labels"]) => labels_list(store),
        (
            _,
            [""]
            | ["api", "tasks" | "projects" | "labels" | "quick-add"]
            | ["api", "tasks", _]
            | ["api", "tasks", _, "complete" | "reopen" | "restore"],
        ) => Err(Refusal {
            status: 405,
            message: format!("{method} isn't allowed on {path}"),
        }),
        _ => Err(not_found(format!("no such path: {path}"))),
    };
    answer.unwrap_or_else(|refusal| Response::error(refusal.status, &refusal.message))
}

/// The page: one file, its styles and script in it, loading nothing else.
fn page() -> Response {
    Response {
        status: 200,
        content_type: "text/html; charset=utf-8",
        body: include_str!("page.html").to_owned(),
    }
}

/// A query string's pairs, `+` and `%XX` decoded; a pair that isn't UTF-8 once decoded is left out.
fn query_pairs(query: &str) -> BTreeMap<String, String> {
    let decode = |text: &str| {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            match bytes[at] {
                b'+' => out.push(b' '),
                b'%' if at + 2 < bytes.len() => {
                    match std::str::from_utf8(&bytes[at + 1..at + 3])
                        .ok()
                        .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                    {
                        Some(b) => {
                            out.push(b);
                            at += 2;
                        }
                        None => out.push(b'%'),
                    }
                }
                b => out.push(b),
            }
            at += 1;
        }
        String::from_utf8(out).ok()
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((decode(key)?, decode(value)?))
        })
        .collect()
}

/// The task a path names: 400 for text that isn't an ID, 404 for no such task.
fn task_id(store: &Store, text: &str) -> Result<ItemId, Refusal> {
    let id: ItemId = text
        .parse()
        .map_err(|_| bad(format!("{text:?} is no task ID")))?;
    model::get(store, id).map_err(|_| not_found(format!("no task {id}")))?;
    Ok(id)
}

fn task_json(store: &Store, task: &Task) -> Result<Json, Refusal> {
    Ok(Json::object([
        ("id", task.id.to_string().into()),
        ("short", model::short_id(task.id).into()),
        ("title", task.title.as_str().into()),
        ("description", task.description.as_str().into()),
        ("project", task.project.map(|p| p.to_string()).into()),
        ("priority", task.priority.into()),
        ("due", task.due.map(|d| d.to_string()).into()),
        ("done", task.done.into()),
        ("completed_at", task.completed_at.into()),
        ("labels", task.labels.clone().into()),
        ("parent", task.parent.map(|p| p.to_string()).into()),
        (
            "open_subtasks",
            model::open_subtasks(store, task.id)?.into(),
        ),
        ("removed", task.removed.into()),
    ]))
}

fn tasks_json(store: &Store, tasks: &[Task]) -> Result<Json, Refusal> {
    let tasks = tasks
        .iter()
        .map(|task| task_json(store, task))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json::object([("tasks", Json::Array(tasks))]))
}

/// `GET /api/tasks?view=inbox|today|upcoming|all&project=&label=&q=&done=true`
fn list(store: &Store, query: &BTreeMap<String, String>) -> Answer {
    for key in query.keys() {
        if !["view", "project", "label", "q", "done"].contains(&key.as_str()) {
            return Err(bad(format!("unknown parameter {key:?}")));
        }
    }
    let mut filter = TaskFilter {
        done: query.get("done").is_some_and(|d| d == "true"),
        label: query.get("label").filter(|l| !l.is_empty()).cloned(),
        ..TaskFilter::default()
    };
    match query.get("view").map_or("all", String::as_str) {
        "all" => {}
        "inbox" => filter.inbox = true,
        "today" => filter.due = Some(Due::ByToday),
        "upcoming" => filter.due = Some(Due::Upcoming),
        other => {
            return Err(bad(format!(
                "no view {other:?}: inbox, today, upcoming or all"
            )));
        }
    }
    if let Some(project) = query.get("project").filter(|p| !p.is_empty()) {
        filter.project = Some(project_id(store, project)?);
    }
    let mut tasks = model::tasks(store, &filter)?;
    if let Some(words) = query.get("q").filter(|q| !q.trim().is_empty()) {
        // Best match first, among the tasks the filter keeps
        let kept: BTreeSet<ItemId> = tasks.iter().map(|t| t.id).collect();
        tasks = model::find(store, words)?
            .into_iter()
            .filter(|t| kept.contains(&t.id))
            .collect();
    }
    Ok(Response::json(200, &tasks_json(store, &tasks)?))
}

/// `GET /api/tasks/<id>`: the task, with its subtasks.
fn show(store: &Store, id: ItemId) -> Answer {
    let task = model::get(store, id)?;
    let Json::Object(mut members) = task_json(store, &task)? else {
        unreachable!("a task is an object")
    };
    let subtasks = model::subtasks(store, id)?
        .iter()
        .map(|t| task_json(store, t))
        .collect::<Result<Vec<_>, _>>()?;
    members.push(("subtasks".to_owned(), Json::Array(subtasks)));
    Ok(Response::json(200, &Json::Object(members)))
}

/// Runs an action on the task, then answers with the task as it is after.
fn act(
    store: &mut Store,
    id: ItemId,
    action: impl FnOnce(&mut Store, ItemId) -> anyhow::Result<()>,
) -> Answer {
    action(store, id)?;
    Ok(Response::json(
        200,
        &task_json(store, &model::get(store, id)?)?,
    ))
}

/// The body's object, with only the members `allowed`.
fn object(body: &[u8], allowed: &[&str]) -> Result<Json, Refusal> {
    let text = std::str::from_utf8(body).map_err(|_| bad("the body isn't UTF-8"))?;
    let value = Json::parse(text).map_err(bad)?;
    let Json::Object(members) = &value else {
        return Err(bad("the body must be a JSON object"));
    };
    for (key, _) in members {
        if !allowed.contains(&key.as_str()) {
            return Err(bad(format!(
                "unknown field {key:?}: expected {}",
                allowed.join(", ")
            )));
        }
    }
    Ok(value)
}

/// A member that's a string or missing; `null` reads as missing.
fn string(body: &Json, key: &str) -> Result<Option<String>, Refusal> {
    match body.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad(format!("{key} must be a string"))),
    }
}

fn priority(body: &Json) -> Result<Option<i64>, Refusal> {
    match body.get("priority") {
        None | Some(Json::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| bad("priority must be a whole number, 1 to 4")),
    }
}

fn labels(body: &Json) -> Result<Option<Vec<String>>, Refusal> {
    match body.get("labels") {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Array(values)) => values
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(Some)
            .ok_or_else(|| bad("labels must be a list of strings")),
        Some(_) => Err(bad("labels must be a list of strings")),
    }
}

fn date(text: &str) -> Result<Date, Refusal> {
    text.parse::<Date>().map_err(Refusal::from)
}

/// A project's ID, which must name a project: 400 otherwise.
fn project_id(store: &Store, text: &str) -> Result<ItemId, Refusal> {
    let id: ItemId = text
        .parse()
        .map_err(|_| bad(format!("{text:?} is no project ID")))?;
    if !model::projects(store)?.iter().any(|p| p.id == id) {
        return Err(bad(format!("no project {id}")));
    }
    Ok(id)
}

/// A member that may be set, cleared with `null`, or left out.
fn edit<T>(
    body: &Json,
    key: &str,
    read: impl FnOnce(&str) -> Result<T, Refusal>,
) -> Result<Edit<T>, Refusal> {
    match body.get(key) {
        None => Ok(Edit::Keep),
        Some(Json::Null) => Ok(Edit::Clear),
        Some(Json::String(s)) => read(s).map(Edit::Set),
        Some(_) => Err(bad(format!("{key} must be a string or null"))),
    }
}

/// `POST /api/tasks`
fn add(store: &mut Store, body: &[u8]) -> Answer {
    let body = object(
        body,
        &[
            "title",
            "description",
            "project",
            "priority",
            "due",
            "labels",
            "parent",
        ],
    )?;
    let project = string(&body, "project")?
        .map(|p| project_id(store, &p))
        .transpose()?;
    let parent = string(&body, "parent")?
        .map(|p| task_id(store, &p).map_err(|r| bad(r.message)))
        .transpose()?;
    let task = NewTask {
        title: string(&body, "title")?.unwrap_or_default(),
        description: string(&body, "description")?.unwrap_or_default(),
        project,
        priority: priority(&body)?,
        due: string(&body, "due")?.map(|d| date(&d)).transpose()?,
        labels: labels(&body)?.unwrap_or_default(),
        parent,
    };
    let id = model::add(store, task)?;
    Ok(Response::json(
        201,
        &task_json(store, &model::get(store, id)?)?,
    ))
}

/// `POST /api/quick-add`: `text` as the quick-add bar reads it ([`quick::parse`]). `project`, `due` and `parent` are
/// the view's defaults (the project shown, today in Today, the task being edited); what the text names wins.
fn quick_add(store: &mut Store, body: &[u8]) -> Answer {
    let body = object(body, &["text", "project", "due", "parent"])?;
    let written = quick::parse(&string(&body, "text")?.unwrap_or_default())?;
    let project = match &written.project {
        Some(name) => Some(
            model::projects(store)?
                .into_iter()
                .find(|p| quick::same_project(name, &p.name))
                .map(|p| p.id)
                .ok_or_else(|| bad(format!("no project named {name:?}")))?,
        ),
        None => string(&body, "project")?
            .map(|p| project_id(store, &p))
            .transpose()?,
    };
    let due = match written.due {
        Some(due) => Some(due),
        None => string(&body, "due")?.map(|d| date(&d)).transpose()?,
    };
    let parent = string(&body, "parent")?
        .map(|p| task_id(store, &p).map_err(|r| bad(r.message)))
        .transpose()?;
    let id = model::add(
        store,
        NewTask {
            title: written.title,
            description: String::new(),
            project,
            priority: written.priority,
            due,
            labels: written.labels,
            parent,
        },
    )?;
    Ok(Response::json(
        201,
        &task_json(store, &model::get(store, id)?)?,
    ))
}

/// `PATCH /api/tasks/<id>`: `labels` is the whole new list.
fn update(store: &mut Store, id: ItemId, body: &[u8]) -> Answer {
    let body = object(
        body,
        &[
            "title",
            "description",
            "project",
            "priority",
            "due",
            "labels",
        ],
    )?;
    let current = model::get(store, id)?;
    let mut update = TaskUpdate {
        title: string(&body, "title")?,
        description: string(&body, "description")?,
        project: edit(&body, "project", |p| project_id(store, p))?,
        priority: priority(&body)?,
        due: edit(&body, "due", date)?,
        ..TaskUpdate::default()
    };
    if let Some(labels) = labels(&body)? {
        update.remove_labels.clone_from(&current.labels);
        update.add_labels = labels;
    }
    model::update(store, id, update)?;
    Ok(Response::json(
        200,
        &task_json(store, &model::get(store, id)?)?,
    ))
}

/// `GET /api/projects`: each with its open tasks, and the inbox's.
fn projects(store: &Store) -> Answer {
    let counts = model::open_counts(store)?;
    let projects = model::projects(store)?
        .into_iter()
        .map(|p| {
            Json::object([
                ("id", p.id.to_string().into()),
                ("name", p.name.into()),
                ("color", p.color.into()),
                ("open", counts.get(&Some(p.id)).copied().unwrap_or(0).into()),
            ])
        })
        .collect();
    Ok(Response::json(
        200,
        &Json::object([
            ("inbox", counts.get(&None).copied().unwrap_or(0).into()),
            ("projects", Json::Array(projects)),
        ]),
    ))
}

/// Whether a color is `#rrggbb`: it goes into the page's styles, so nothing else is accepted.
fn is_color(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// `POST /api/projects`
fn add_project(store: &mut Store, body: &[u8]) -> Answer {
    let body = object(body, &["name", "color"])?;
    let name = string(&body, "name")?.unwrap_or_default();
    let color = string(&body, "color")?.unwrap_or_else(|| DEFAULT_COLOR.to_owned());
    if !is_color(&color) {
        return Err(bad(format!("{color:?} is no color: write #rrggbb")));
    }
    let id = model::add_project(store, &name, &color)?;
    let project = model::projects(store)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| not_found(format!("no project {id}")))?;
    Ok(Response::json(
        201,
        &Json::object([
            ("id", project.id.to_string().into()),
            ("name", project.name.into()),
            ("color", project.color.into()),
            ("open", 0_usize.into()),
        ]),
    ))
}

/// `GET /api/labels`: each label on an open task, with how many carry it.
fn labels_list(store: &Store) -> Answer {
    let labels = model::labels(store)?
        .into_iter()
        .map(|(name, open)| Json::object([("name", name.into()), ("open", open.into())]))
        .collect();
    Ok(Response::json(
        200,
        &Json::object([("labels", Json::Array(labels))]),
    ))
}
