//! The task manager's data on sidedb, shared by the `tasks` (CLI) and `tasks_web` examples.
//!
//! - Two kinds: `task` and `project`. A task's `project` holds its project's ID; its subtasks link to it with
//!   `subtask_of`.
//! - A hook derives each task's `open_subtasks`, and a `completed` event when it's done: both are kept in the index,
//!   never in the documents, so every replica derives the same.
//! - Dates are days in UTC, written `YYYY-MM-DD`, so that they sort as text.

#![allow(dead_code, reason = "each example uses its own part")]

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use sidedb::{
    Change, DerivedData, Direction, Event, EventQuery, FieldType, Hook, Item, ItemId, KindSchema,
    Neighbor, Query, Scalar, Schema, Store, Value,
};

pub const TASK: &str = "task";
pub const PROJECT: &str = "project";
pub const SUBTASK_OF: &str = "subtask_of";
/// The shape of `task` this model writes. 1 is the shape it always had: the example recorded no version before, so
/// its tasks read as version 0, and the step to 1 only records it. 2 keeps labels in lower case.
pub const TASK_VERSION: u32 = 2;
/// The lowest priority, a task's when none is given; 1 is the highest.
pub const DEFAULT_PRIORITY: i64 = 4;

/// The task manager's kinds and its hook.
pub fn schema() -> Schema {
    schema_at(TASK_VERSION)
}

/// The kinds as the build of the example that writes `task` at `version` has them: 0 for the builds before versions
/// were recorded, whose tasks keep labels as typed.
pub fn schema_at(version: u32) -> Schema {
    Schema::new()
        .kind(
            TASK,
            // Version 2 keeps labels in lower case; `Rules::migrate` brings an older task there. An older build of
            // the example may still write (`writable_from(0)`): a label it writes as typed is lowercased again when a
            // version 2 store next opens the file or merges the item
            KindSchema::new()
                .version(version)
                .writable_from(0)
                .field("title", FieldType::Scalar)
                .search("title")
                .field("description", FieldType::Text)
                .search("description")
                .field("project", FieldType::Scalar)
                .index("project")
                .field("priority", FieldType::Scalar)
                .index("priority")
                .field("due", FieldType::Scalar)
                .index("due")
                .field("done", FieldType::Scalar)
                .index("done")
                .field("completed_at", FieldType::Scalar)
                // One value holding the list, so a label can be taken off: a list field is only appended to
                .field("labels", FieldType::Scalar)
                .link(SUBTASK_OF, [TASK])
                .derived("open_subtasks"),
        )
        .kind(
            PROJECT,
            KindSchema::new()
                .field("name", FieldType::Scalar)
                .index("name")
                .field("color", FieldType::Scalar),
        )
        .hook(Rules)
}

/// The database's name: what sidedb keeps and syncs the tasks by, and what `sidedb listdbs` lists.
pub const NAME: &str = "tasks";

/// Opens (or creates) the tasks of the git repository `repo` (any folder in it): sidedb keeps them for the repository.
pub fn open(repo: &Path) -> anyhow::Result<Store> {
    Store::open_in_repository(repo, NAME, schema())
        .with_context(|| format!("opening the tasks of {}", repo.display()))
}

/// The task manager's derived data: a task's open subtasks, and a `completed` event at the time it was done.
#[derive(Debug)]
struct Rules;

impl Hook for Rules {
    fn version(&self) -> &'static str {
        "tasks-1"
    }

    fn derive(&self, item: &Item, neighbors: &[Neighbor]) -> DerivedData {
        if item.kind().as_str() != TASK {
            return DerivedData::new();
        }
        let open = neighbors
            .iter()
            .filter(|n| n.edge.rel == SUBTASK_OF && n.edge.to == item.id())
            .filter(|n| !n.item.is_deleted() && !flag(&n.item, "done"))
            .count();
        let mut derived =
            DerivedData::new().field("open_subtasks", i64::try_from(open).unwrap_or(i64::MAX));
        if !item.is_deleted()
            && flag(item, "done")
            && let Some(at) = int(item, "completed_at")
        {
            derived = derived.event(Event::new(at, "completed").what(text(item, "title")));
        }
        derived
    }

    /// Brings a task to version `to`. Version 1 is the shape tasks always had, so the step to it changes nothing; the
    /// step to 2 lowercases and merges the labels. It returns `None` for a task already in that shape, so sidedb can
    /// run it again on a task an older application edited since.
    fn migrate(&self, item: &Item, to: u32) -> Option<Change> {
        if item.kind().as_str() != TASK || to != 2 {
            return None;
        }
        let labels = labels_of(item);
        let clean = clean_labels(&labels);
        (clean != labels).then(|| Change::update(item.id()).set("labels", label_list(&clean)))
    }
}

fn scalar<'a>(item: &'a Item, field: &str) -> Option<&'a Scalar> {
    match item.field(field) {
        Some(Value::Scalar(scalar)) => Some(scalar),
        _ => None,
    }
}

fn flag(item: &Item, field: &str) -> bool {
    matches!(scalar(item, field), Some(Scalar::Bool(true)))
}

fn int(item: &Item, field: &str) -> Option<i64> {
    match scalar(item, field) {
        Some(Scalar::Int(n)) => Some(*n),
        _ => None,
    }
}

fn text(item: &Item, field: &str) -> String {
    match item.field(field) {
        Some(Value::Scalar(Scalar::String(s)) | Value::Text(s)) => s.clone(),
        _ => String::new(),
    }
}

/// A day, as days since 1970-01-01, in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date(i64);

impl Date {
    /// Today, in UTC.
    pub fn today() -> Self {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self(i64::try_from(seconds / 86_400).unwrap_or(0))
    }

    /// The day of a time in milliseconds since the epoch.
    pub fn of_millis(millis: i64) -> Self {
        Self(millis.div_euclid(86_400_000))
    }

    #[must_use]
    pub fn plus_days(self, days: i64) -> Self {
        Self(self.0 + days)
    }

    fn from_civil(year: i64, month: i64, day: i64) -> Self {
        // Howard Hinnant's days_from_civil
        let year = if month <= 2 { year - 1 } else { year };
        let era = year.div_euclid(400);
        let year_of_era = year.rem_euclid(400);
        let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        Self(era * 146_097 + day_of_era - 719_468)
    }

    fn civil(self) -> (i64, i64, i64) {
        // Howard Hinnant's civil_from_days
        let z = self.0 + 719_468;
        let era = z.div_euclid(146_097);
        let day_of_era = z.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        (year, month, day)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.civil();
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

impl FromStr for Date {
    type Err = anyhow::Error;

    /// `YYYY-MM-DD`, a day that exists; `today`, `tomorrow`; or days from today, `+3` or `-2`.
    fn from_str(text: &str) -> anyhow::Result<Self> {
        const FORMS: &str = "write YYYY-MM-DD, today, tomorrow, or days from today as +3 or -2";
        match text {
            "today" => return Ok(Self::today()),
            "tomorrow" => return Ok(Self::today().plus_days(1)),
            _ => {}
        }
        if let Some((sign, days)) = text
            .strip_prefix('+')
            .map(|d| (1, d))
            .or_else(|| text.strip_prefix('-').map(|d| (-1, d)))
        {
            let valid = (1..=5).contains(&days.len()) && days.bytes().all(|b| b.is_ascii_digit());
            let Some(days) = valid.then(|| days.parse::<i64>().ok()).flatten() else {
                bail!("{text:?} is no date: {FORMS}");
            };
            return Ok(Self::today().plus_days(sign * days));
        }
        let parts: Vec<&str> = text.split('-').collect();
        let [year, month, day] = parts.as_slice() else {
            bail!("{text:?} is no date: {FORMS}");
        };
        let number = |part: &str, len: usize| -> Option<i64> {
            (part.len() == len && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse().ok())
                .flatten()
        };
        let (Some(y), Some(m), Some(d)) = (number(year, 4), number(month, 2), number(day, 2))
        else {
            bail!("{text:?} is no date: {FORMS}");
        };
        let date = Self::from_civil(y, m, d);
        if !(1..=12).contains(&m) || date.civil() != (y, m, d) {
            bail!("{text} is no day of the calendar");
        }
        Ok(date)
    }
}

/// A task as the apps show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub id: ItemId,
    pub title: String,
    pub description: String,
    pub project: Option<ItemId>,
    pub priority: i64,
    pub due: Option<Date>,
    pub done: bool,
    /// When it was completed, in milliseconds since the epoch.
    pub completed_at: Option<i64>,
    pub labels: Vec<String>,
    pub parent: Option<ItemId>,
    pub removed: bool,
}

impl Task {
    /// The task an item holds; `None` for an item of another kind.
    pub fn from_item(item: &Item) -> Option<Self> {
        if item.kind().as_str() != TASK {
            return None;
        }
        let labels = labels_of(item);
        let project = match scalar(item, "project") {
            Some(Scalar::String(id)) => id.parse().ok(),
            _ => None,
        };
        let due = match scalar(item, "due") {
            Some(Scalar::String(date)) => date.parse().ok(),
            _ => None,
        };
        Some(Self {
            id: item.id(),
            title: text(item, "title"),
            description: text(item, "description"),
            project,
            priority: int(item, "priority").unwrap_or(DEFAULT_PRIORITY),
            due,
            done: flag(item, "done"),
            completed_at: int(item, "completed_at"),
            labels,
            parent: item
                .links()
                .find(|(_, link)| link.rel == SUBTASK_OF)
                .map(|(_, link)| link.target),
            removed: item.is_deleted(),
        })
    }
}

/// A project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub id: ItemId,
    pub name: String,
    pub color: String,
}

/// What a new task holds besides its title.
#[derive(Debug, Clone, Default)]
pub struct NewTask {
    pub title: String,
    pub description: String,
    pub project: Option<ItemId>,
    pub priority: Option<i64>,
    pub due: Option<Date>,
    pub labels: Vec<String>,
    pub parent: Option<ItemId>,
}

/// What an update does to a field that may be empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Edit<T> {
    #[default]
    Keep,
    Set(T),
    Clear,
}

/// What an update changes: each `Some` (or [`Edit::Set`]) is written, the rest left alone.
#[derive(Debug, Clone, Default)]
pub struct TaskUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub project: Edit<ItemId>,
    pub priority: Option<i64>,
    pub due: Edit<Date>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
}

/// Which day a list's tasks are due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Due before today.
    Overdue,
    /// Due today or before: what's to do now.
    ByToday,
    /// Due today exactly.
    On(Date),
    /// Due today or later.
    Upcoming,
}

/// Which tasks a list shows.
#[derive(Debug, Clone, Default)]
pub struct TaskFilter {
    pub project: Option<ItemId>,
    /// Tasks in no project.
    pub inbox: bool,
    pub label: Option<String>,
    pub priority: Option<i64>,
    pub due: Option<Due>,
    /// Completed tasks too.
    pub done: bool,
}

fn check_priority(priority: i64) -> anyhow::Result<i64> {
    if (1..=4).contains(&priority) {
        Ok(priority)
    } else {
        bail!("priority {priority} isn't one of 1 (highest) to 4")
    }
}

fn label_list(labels: &[String]) -> Scalar {
    Scalar::List(labels.iter().map(|l| Scalar::from(l.as_str())).collect())
}

/// A task's labels as its item holds them.
fn labels_of(item: &Item) -> Vec<String> {
    match scalar(item, "labels") {
        Some(Scalar::List(labels)) => labels
            .iter()
            .filter_map(|l| match l {
                Scalar::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Labels as version 2 of `task` keeps them: without the leading `@` one may type, trimmed, in lower case, empty
/// ones dropped, each once. Version 1 kept the case as typed, so `Bills` and `bills` were two labels.
fn clean_labels(labels: &[String]) -> Vec<String> {
    let mut clean: Vec<String> = Vec::new();
    for label in labels {
        let label = label.trim().trim_start_matches('@').to_lowercase();
        if !label.is_empty() && !clean.contains(&label) {
            clean.push(label);
        }
    }
    clean
}

/// Adds a task; its ID.
pub fn add(store: &mut Store, task: NewTask) -> anyhow::Result<ItemId> {
    let title = task.title.trim();
    if title.is_empty() {
        bail!("a task needs a title");
    }
    let mut change = Change::create(TASK)
        .set("title", title)
        .set(
            "priority",
            check_priority(task.priority.unwrap_or(DEFAULT_PRIORITY))?,
        )
        .set("done", false)
        .set("labels", label_list(&clean_labels(&task.labels)))
        .message("add");
    if !task.description.is_empty() {
        change = change.set_text("description", task.description);
    }
    if let Some(project) = task.project {
        change = change.set("project", project.to_string());
    }
    if let Some(due) = task.due {
        change = change.set("due", due.to_string());
    }
    if let Some(parent) = task.parent {
        get(store, parent)?;
        change = change.link(SUBTASK_OF, parent);
    }
    Ok(store.put(change)?)
}

/// The task with this ID, removed ones too; an error for no such task.
pub fn get(store: &Store, id: ItemId) -> anyhow::Result<Task> {
    store
        .get(id)?
        .as_ref()
        .and_then(Task::from_item)
        .with_context(|| format!("no task {id}"))
}

/// The tasks the filter asks for: by due date (none last), then priority, then creation.
pub fn tasks(store: &Store, filter: &TaskFilter) -> anyhow::Result<Vec<Task>> {
    let mut query = Query::kind(TASK);
    if !filter.done {
        query = query.eq("done", false);
    }
    if let Some(project) = filter.project {
        query = query.eq("project", project.to_string());
    }
    if let Some(priority) = filter.priority {
        query = query.eq("priority", priority);
    }
    if let Some(Due::On(date)) = filter.due {
        query = query.eq("due", date.to_string());
    }
    let today = Date::today();
    let mut found = Vec::new();
    for id in store.query(&query)? {
        let Some(task) = store.get(id)?.as_ref().and_then(Task::from_item) else {
            continue;
        };
        if keeps(filter, &task, today) {
            found.push(task);
        }
    }
    sort(&mut found);
    Ok(found)
}

/// Whether the filter keeps the task, past what the index answered.
fn keeps(filter: &TaskFilter, task: &Task, today: Date) -> bool {
    if filter.inbox && task.project.is_some() {
        return false;
    }
    // The label as it's kept: `@Bills` finds `bills`
    if let Some(label) = &filter.label
        && !clean_labels(std::slice::from_ref(label))
            .iter()
            .all(|l| task.labels.contains(l))
    {
        return false;
    }
    match (filter.due, task.due) {
        (None | Some(Due::On(_)), _) => true,
        (Some(_), None) => false,
        (Some(Due::Overdue), Some(due)) => due < today,
        (Some(Due::ByToday), Some(due)) => due <= today,
        (Some(Due::Upcoming), Some(due)) => due >= today,
    }
}

/// By due date, none last; then priority, highest first; then creation.
pub fn sort(tasks: &mut [Task]) {
    tasks.sort_by_key(|t| (t.due.is_none(), t.due, t.priority, t.id));
}

/// The tasks whose title or description match the words (an FTS5 query: `"a phrase"`, `prefix*`, `OR`), best first.
pub fn find(store: &Store, words: &str) -> anyhow::Result<Vec<Task>> {
    let mut found = Vec::new();
    for id in store
        .search(words)
        .with_context(|| format!("searching for {words:?}"))?
    {
        if let Some(task) = store.get(id)?.as_ref().and_then(Task::from_item) {
            found.push(task);
        }
    }
    Ok(found)
}

/// The task's subtasks, removed ones left out, in order.
pub fn subtasks(store: &Store, id: ItemId) -> anyhow::Result<Vec<Task>> {
    let mut found = Vec::new();
    for edge in store.links_of(id, Some(SUBTASK_OF), Direction::Incoming)? {
        let task = get(store, edge.from)?;
        if !task.removed {
            found.push(task);
        }
    }
    sort(&mut found);
    Ok(found)
}

/// How many of the task's subtasks are open, as the hook derived it.
pub fn open_subtasks(store: &Store, id: ItemId) -> anyhow::Result<i64> {
    Ok(match store.derived(id)?.get("open_subtasks") {
        Some(Scalar::Int(n)) => *n,
        _ => 0,
    })
}

/// Writes the update: one commit.
pub fn update(store: &mut Store, id: ItemId, update: TaskUpdate) -> anyhow::Result<()> {
    let task = get(store, id)?;
    let mut change = Change::update(id).message("update");
    if let Some(title) = update.title {
        let title = title.trim();
        if title.is_empty() {
            bail!("a task needs a title");
        }
        change = change.set("title", title);
    }
    if let Some(description) = update.description {
        change = change.set_text("description", description);
    }
    match update.project {
        Edit::Set(project) => change = change.set("project", project.to_string()),
        Edit::Clear => change = change.unset("project"),
        Edit::Keep => {}
    }
    if let Some(priority) = update.priority {
        change = change.set("priority", check_priority(priority)?);
    }
    match update.due {
        Edit::Set(due) => change = change.set("due", due.to_string()),
        Edit::Clear => change = change.unset("due"),
        Edit::Keep => {}
    }
    if !update.add_labels.is_empty() || !update.remove_labels.is_empty() {
        let removed = clean_labels(&update.remove_labels);
        let mut labels: Vec<String> = task
            .labels
            .into_iter()
            .filter(|l| !removed.contains(l))
            .collect();
        labels.extend(update.add_labels);
        change = change.set("labels", label_list(&clean_labels(&labels)));
    }
    store.put(change)?;
    Ok(())
}

/// Marks the task done at `now` (milliseconds since the epoch).
pub fn complete(store: &mut Store, id: ItemId, now: i64) -> anyhow::Result<()> {
    get(store, id)?;
    store.put(
        Change::update(id)
            .set("done", true)
            .set("completed_at", now)
            .message("complete"),
    )?;
    Ok(())
}

pub fn reopen(store: &mut Store, id: ItemId) -> anyhow::Result<()> {
    get(store, id)?;
    store.put(
        Change::update(id)
            .set("done", false)
            .unset("completed_at")
            .message("reopen"),
    )?;
    Ok(())
}

/// Removes the task: a tombstone, so the removal merges like any edit and [`restore`] undoes it.
pub fn remove(store: &mut Store, id: ItemId) -> anyhow::Result<()> {
    get(store, id)?;
    store.put(Change::update(id).delete().message("remove"))?;
    Ok(())
}

pub fn restore(store: &mut Store, id: ItemId) -> anyhow::Result<()> {
    get(store, id)?;
    store.put(Change::update(id).restore().message("restore"))?;
    Ok(())
}

/// Every project, by name.
pub fn projects(store: &Store) -> anyhow::Result<Vec<Project>> {
    let mut found = Vec::new();
    for id in store.query(&Query::kind(PROJECT))? {
        if let Some(item) = store.get(id)? {
            found.push(Project {
                id,
                name: text(&item, "name"),
                color: text(&item, "color"),
            });
        }
    }
    found.sort_by_key(|p| p.name.to_lowercase());
    Ok(found)
}

/// The project of this name, case ignored.
pub fn project_named(store: &Store, name: &str) -> anyhow::Result<Option<Project>> {
    let name = name.trim().trim_start_matches('#');
    Ok(projects(store)?
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(name)))
}

/// The project of this name, or an error saying how to add it.
pub fn require_project(store: &Store, name: &str) -> anyhow::Result<Project> {
    project_named(store, name)?
        .with_context(|| format!("no project {name:?}: add it first (`project-add {name}`)"))
}

/// Adds a project; refused when one has the name already.
pub fn add_project(store: &mut Store, name: &str, color: &str) -> anyhow::Result<ItemId> {
    let name = name.trim().trim_start_matches('#');
    if name.is_empty() {
        bail!("a project needs a name");
    }
    if project_named(store, name)?.is_some() {
        bail!("there is a project {name:?} already");
    }
    Ok(store.put(
        Change::create(PROJECT)
            .set("name", name)
            .set("color", color)
            .message("add a project"),
    )?)
}

/// How many open tasks each project holds; the inbox is `None`.
pub fn open_counts(store: &Store) -> anyhow::Result<BTreeMap<Option<ItemId>, usize>> {
    let mut counts = BTreeMap::new();
    for task in tasks(store, &TaskFilter::default())? {
        *counts.entry(task.project).or_insert(0) += 1;
    }
    Ok(counts)
}

/// Every label on an open task, with how many carry it.
pub fn labels(store: &Store) -> anyhow::Result<BTreeMap<String, usize>> {
    let mut counts = BTreeMap::new();
    for task in tasks(store, &TaskFilter::default())? {
        for label in task.labels {
            *counts.entry(label).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

/// The completed events, newest first: (task, when, its title then).
pub fn completions(store: &Store) -> anyhow::Result<Vec<(ItemId, i64, String)>> {
    let mut found: Vec<(ItemId, i64, String)> = store
        .events(&EventQuery::new().kind("completed"))?
        .into_iter()
        .map(|(id, event)| (id, event.time, event.what))
        .collect();
    found.sort_by_key(|(id, time, _)| (std::cmp::Reverse(*time), *id));
    Ok(found)
}

/// A task's short ID: the last 8 hex digits of its ID, which are random (the first are its creation time).
pub fn short_id(id: ItemId) -> String {
    let text = id.to_string();
    text[text.len() - 8..].to_owned()
}

/// The ID `text` names among `ids`: the whole ID, or its last 8 or more characters (a short ID).
pub fn resolve_among(ids: &[ItemId], text: &str) -> anyhow::Result<ItemId> {
    let text = text.trim().to_lowercase();
    if let Ok(id) = text.parse::<ItemId>() {
        return Ok(id);
    }
    if text.len() < 8 {
        bail!(
            "{text:?} is too short for an ID: give at least its last 8 characters, as `list` prints them"
        );
    }
    let matching: Vec<ItemId> = ids
        .iter()
        .copied()
        .filter(|id| id.to_string().ends_with(&text))
        .collect();
    match matching.as_slice() {
        [id] => Ok(*id),
        [] => bail!("no task {text}"),
        _ => bail!("{text} names {} tasks: give more of its ID", matching.len()),
    }
}

/// The task `text` names: its whole ID or its short ID; removed tasks too, so they can be restored.
pub fn resolve(store: &Store, text: &str) -> anyhow::Result<ItemId> {
    resolve_among(&store.query(&Query::kind(TASK).with_deleted())?, text)
}
