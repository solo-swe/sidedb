//! A task manager on sidedb: `cargo run --example tasks -- <command>`. Its README is `examples/tasks/README.md`.
//!
//! The tasks belong to a git repository: the one it runs in, or `-C` names. Each task is a sidedb item (a Loro
//! document) that sidedb keeps for the repository, out of its working tree, and syncs with other clones' through a ref
//! of the repository's `origin`, on its own schedule: a command's write is pushed before it exits. `sync` syncs now;
//! two people's concurrent edits merge, and a field both changed is reported.

mod model;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use model::{Date, Due, Edit, NewTask, Project, Task, TaskFilter, TaskUpdate};
use sidedb::{Database, Items as _, LoroSqliteDatabase, SyncOptions};
use sidedb::{HistoryQuery, ItemId, ItemRevisionId, Position, RevertReport, Revision, SyncReport};

#[derive(Debug, Parser)]
#[command(name = "tasks", about = "A task manager on sidedb")]
struct Cli {
    /// The git repository the tasks belong to (any folder in it)
    #[arg(short = 'C', value_name = "REPO", default_value = ".", global = true)]
    repo: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Add a task; prints its ID
    Add(AddArgs),
    /// List open tasks, by due date then priority
    List(ListArgs),
    /// List the tasks changed latest, done ones too, a page at a time
    Recent(PageArgs),
    /// Search titles and descriptions, a page at a time: words, "a phrase", prefix*, OR
    Find {
        words: Vec<String>,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Show a task: every field, its subtasks and its history's size
    Show { id: String },
    /// Change a task
    Update(UpdateArgs),
    /// Mark a task done
    Complete { id: String },
    /// Mark a done task open again
    Reopen { id: String },
    /// Remove a task (restore undoes it)
    Remove { id: String },
    /// Bring a removed task back
    Restore { id: String },
    /// List the projects, with their open tasks
    Projects,
    /// Add a project
    ProjectAdd {
        name: String,
        #[arg(long, default_value = "#808080")]
        color: String,
    },
    /// List the labels on open tasks
    Labels,
    /// A task's history, a page at a time: the revisions of every replica, each with its ID for undo --to
    History {
        id: String,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Put a task back as it was before its last revision, or at the revision --to names
    Undo {
        id: String,
        /// A revision's ID, as history prints it
        #[arg(long, value_name = "REVISION")]
        to: Option<ItemRevisionId>,
    },
    /// Set every task back to what it was at a sync or tag: a new change, which the next sync pushes
    Revert(RevertArgs),
    /// The tasks completed, newest first, a page at a time
    Log(PageArgs),
    /// Merge with the other clones through a ref of the repository's remote now, without waiting for a sync to be due
    Sync,
}

#[derive(Debug, Args)]
struct AddArgs {
    title: String,
    #[arg(long, short)]
    project: Option<String>,
    /// 1 (highest) to 4 (the default)
    #[arg(long, short = 'P')]
    priority: Option<i64>,
    /// YYYY-MM-DD, today, tomorrow, or days from today: +3, -2
    #[arg(long, short, allow_hyphen_values = true)]
    due: Option<Date>,
    #[arg(long = "label", short, value_name = "LABEL")]
    labels: Vec<String>,
    /// The task it's a subtask of
    #[arg(long, value_name = "ID")]
    parent: Option<String>,
    #[arg(long, default_value = "")]
    description: String,
}

#[derive(Debug, Args)]
struct ListArgs {
    #[arg(long, short)]
    project: Option<String>,
    /// Tasks in no project
    #[arg(long, conflicts_with = "project")]
    inbox: bool,
    #[arg(long, short)]
    label: Option<String>,
    #[arg(long, short = 'P')]
    priority: Option<i64>,
    /// today, overdue, upcoming, or a date (as add takes it)
    #[arg(long, short, value_name = "WHEN", allow_hyphen_values = true)]
    due: Option<String>,
    /// Completed tasks too
    #[arg(long, short)]
    all: bool,
}

#[derive(Debug, Args)]
struct PageArgs {
    /// How many entries a page has
    #[arg(long, default_value_t = 10)]
    limit: u32,
    /// Where the page starts: what the page before printed last
    #[arg(long, value_name = "POSITION")]
    after: Option<Position>,
}

#[derive(Debug, Args)]
struct UpdateArgs {
    id: String,
    #[arg(long)]
    title: Option<String>,
    /// A project's name, or none for the inbox
    #[arg(long, short)]
    project: Option<String>,
    #[arg(long, short = 'P')]
    priority: Option<i64>,
    /// A date (as add takes it), or none
    #[arg(long, short, allow_hyphen_values = true)]
    due: Option<String>,
    #[arg(long, value_name = "LABEL")]
    add_label: Vec<String>,
    #[arg(long, value_name = "LABEL")]
    remove_label: Vec<String>,
    #[arg(long)]
    description: Option<String>,
}

#[derive(Debug, Args)]
struct RevertArgs {
    /// A sync of the tasks (`sidedb log` lists them), or a tag
    #[arg(long, value_name = "SYNC_OR_TAG")]
    to: String,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let db = model::open(&cli.repo)?;
    let syncs_itself = matches!(cli.command, Command::Sync);
    for line in run(&db, cli.command)? {
        println!("{line}");
    }
    if !syncs_itself && let Some(failure) = sync_failure(&db)? {
        eprintln!("{failure}");
    }
    // Dropping the database pushes what the command wrote, when the clone has a remote
    Ok(())
}

/// A line about syncing failing, when the database's syncs fail: sidedb syncs it on its own schedule, backing off
/// while the remote fails, and keeps every change here meanwhile. Reading the status syncs nothing.
fn sync_failure(db: &LoroSqliteDatabase) -> anyhow::Result<Option<String>> {
    let status = db.status()?.status;
    Ok(status
        .last_failure
        .filter(|_| status.failures > 0)
        .map(|failure| {
            format!(
                "not synced ({} in a row): {}; changes are kept here",
                status.failures, failure.message
            )
        }))
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Runs a command on the tasks; the lines it prints.
fn run(db: &LoroSqliteDatabase, command: Command) -> anyhow::Result<Vec<String>> {
    let names = project_names(&model::projects(db)?);
    let short = |id| model::short_id(id);
    Ok(match command {
        Command::Add(args) => vec![format!("added {}", short(add(db, args)?))],
        Command::List(args) => {
            let filter = list_filter(db, &args)?;
            task_lines(&model::tasks(db, &filter)?, &names, "no tasks")
        }
        Command::Recent(args) => {
            let (tasks, next) = model::recent(db, args.limit, args.after)?;
            let mut lines = task_lines(&tasks, &names, "no tasks");
            lines.extend(more("recent", next));
            lines
        }
        Command::Find { words, page } => {
            let words = words.join(" ");
            let (tasks, next) = model::find(db, &words, page.limit, page.after)?;
            let mut lines = task_lines(&tasks, &names, "nothing found");
            // The same words again: a position is good for its own search alone
            let quoted = words.replace('\'', r"'\''");
            lines.extend(more(&format!("find '{quoted}'"), next));
            lines
        }
        Command::Show { id } => show(db, &id, &names)?,
        Command::Update(args) => {
            let id = model::resolve(db, &args.id)?;
            let update = task_update(db, args)?;
            model::update(db, id, update)?;
            vec![format!("updated {}", short(id))]
        }
        Command::Complete { id } => {
            let id = model::resolve(db, &id)?;
            model::complete(db, id, now_millis())?;
            vec![format!("completed {}", short(id))]
        }
        Command::Reopen { id } => {
            let id = model::resolve(db, &id)?;
            model::reopen(db, id)?;
            vec![format!("reopened {}", short(id))]
        }
        Command::Remove { id } => {
            let id = model::resolve(db, &id)?;
            model::remove(db, id)?;
            vec![format!(
                "removed {0} (restore {0} brings it back)",
                short(id)
            )]
        }
        Command::Restore { id } => {
            let id = model::resolve(db, &id)?;
            model::restore(db, id)?;
            vec![format!("restored {}", short(id))]
        }
        Command::Projects => project_lines(db)?,
        Command::ProjectAdd { name, color } => {
            model::add_project(db, &name, &color)?;
            vec![format!("added the project {}", name.trim())]
        }
        Command::Labels => {
            let labels = model::labels(db)?;
            if labels.is_empty() {
                vec!["no labels".to_owned()]
            } else {
                labels
                    .into_iter()
                    .map(|(label, n)| format!("@{label}  {n}"))
                    .collect()
            }
        }
        Command::History { id, page } => history_lines(db, &id, page)?,
        Command::Undo { id, to } => {
            let id = model::resolve(db, &id)?;
            let to = match to {
                Some(commit) => commit,
                None => before_last(db, id)?,
            };
            db.items().revert(&[id], &Revision::Item(to))?;
            vec![format!("{} is back as it was after {to}", short(id))]
        }
        Command::Revert(args) => {
            revert_lines(&db.revert(&Revision::Database(args.to.clone()))?, &args.to)
        }
        Command::Log(args) => log_lines(db, args)?,
        Command::Sync => {
            let now = SyncOptions::new().now().message("tasks: sync");
            report_lines(&db.sync_with(&now)?.unwrap_or_default())
        }
    })
}

fn add(db: &LoroSqliteDatabase, args: AddArgs) -> anyhow::Result<ItemId> {
    let project = args
        .project
        .map(|name| model::require_project(db, &name))
        .transpose()?;
    let parent = args.parent.map(|p| model::resolve(db, &p)).transpose()?;
    model::add(
        db,
        NewTask {
            title: args.title,
            description: args.description,
            project: project.map(|p| p.id),
            priority: args.priority,
            due: args.due,
            labels: args.labels,
            parent,
        },
    )
}

fn task_lines(tasks: &[Task], names: &BTreeMap<ItemId, String>, none: &str) -> Vec<String> {
    if tasks.is_empty() {
        vec![none.to_owned()]
    } else {
        tasks.iter().map(|t| line(t, names)).collect()
    }
}

fn show(
    db: &LoroSqliteDatabase,
    id: &str,
    names: &BTreeMap<ItemId, String>,
) -> anyhow::Result<Vec<String>> {
    let id = model::resolve(db, id)?;
    let task = model::get(db, id)?;
    let subtasks = model::subtasks(db, id)?;
    let open = model::open_subtasks(db, id)?;
    // The whole history: it's counted
    let history = db.items().history(id, &HistoryQuery::new())?;
    let revisions = history.revisions.entries.len();
    Ok(details(&task, names, &subtasks, open, revisions))
}

fn project_lines(db: &LoroSqliteDatabase) -> anyhow::Result<Vec<String>> {
    let counts = model::open_counts(db)?;
    let mut lines = vec![format!(
        "Inbox  {}",
        counts.get(&None).copied().unwrap_or(0)
    )];
    for project in model::projects(db)? {
        let open = counts.get(&Some(project.id)).copied().unwrap_or(0);
        lines.push(format!("{}  {open}  {}", project.name, project.color));
    }
    Ok(lines)
}

/// The task's history; `no task <id>` for an ID the database doesn't hold.
fn history(
    db: &LoroSqliteDatabase,
    id: ItemId,
    query: &HistoryQuery,
) -> anyhow::Result<sidedb::History> {
    match db.items().history(id, query) {
        Err(sidedb::Error::ItemNotFound(_)) => anyhow::bail!("no task {id}"),
        history => Ok(history?),
    }
}

fn history_lines(db: &LoroSqliteDatabase, id: &str, page: PageArgs) -> anyhow::Result<Vec<String>> {
    let id = model::resolve(db, id)?;
    let mut query = HistoryQuery::new().limit(page.limit);
    if let Some(position) = page.after {
        query = query.after(position);
    }
    let history = history(db, id, &query)?;
    let mut lines: Vec<String> = history
        .revisions
        .entries
        .iter()
        .map(|r| {
            revision_line(
                r.time,
                r.id,
                r.author.as_ref().map(|a| a.name.as_str()),
                r.message.as_deref(),
                r.operations,
            )
        })
        .collect();
    if history.trimmed {
        lines.insert(0, "(earlier history trimmed)".to_owned());
    }
    let command = format!("history {}", model::short_id(id));
    lines.extend(more(&command, history.revisions.next));
    Ok(lines)
}

/// The task's revision before its last, in history order: what `undo` goes back to.
fn before_last(db: &LoroSqliteDatabase, id: ItemId) -> anyhow::Result<ItemRevisionId> {
    let last_two = history(db, id, &HistoryQuery::new().newest_first().limit(2))?;
    match last_two.revisions.entries.get(1) {
        Some(revision) => Ok(revision.id),
        None => anyhow::bail!("nothing to undo: {} has one revision", model::short_id(id)),
    }
}

fn revert_lines(report: &RevertReport, to: &str) -> Vec<String> {
    let mut lines = vec![format!(
        "back to {to}: {} changed, {} removed (created since), {} as they were, {} brought in",
        report.changed.len(),
        report.deleted.len(),
        report.unchanged.len(),
        report.imported.len()
    )];
    for refused in &report.refused {
        lines.push(format!(
            "refused {}: {}",
            model::short_id(refused.item),
            refused.reason
        ));
    }
    lines.push("sync to share it".to_owned());
    lines
}

fn log_lines(db: &LoroSqliteDatabase, args: PageArgs) -> anyhow::Result<Vec<String>> {
    let (done, next) = model::completions(db, args.limit, args.after)?;
    if done.is_empty() {
        return Ok(vec!["nothing completed yet".to_owned()]);
    }
    Ok(done
        .into_iter()
        .map(|(id, at, title)| format!("{}  {}  {title}", Date::of_millis(at), model::short_id(id)))
        .chain(more("log", next))
        .collect())
}

/// A page's last line, when there's more: the command for the next one.
fn more(command: &str, next: Option<Position>) -> Option<String> {
    next.map(|next| format!("more: {command} --after {next}"))
}

fn project_names(projects: &[Project]) -> BTreeMap<ItemId, String> {
    projects.iter().map(|p| (p.id, p.name.clone())).collect()
}

/// A `--due` value: today, overdue, upcoming, or a date.
fn due_filter(text: &str) -> anyhow::Result<Due> {
    Ok(match text {
        "today" => Due::ByToday,
        "overdue" => Due::Overdue,
        "upcoming" => Due::Upcoming,
        date => Due::On(date.parse()?),
    })
}

fn list_filter(db: &LoroSqliteDatabase, args: &ListArgs) -> anyhow::Result<TaskFilter> {
    Ok(TaskFilter {
        project: args
            .project
            .as_deref()
            .map(|name| model::require_project(db, name).map(|p| p.id))
            .transpose()?,
        inbox: args.inbox,
        label: args
            .label
            .as_deref()
            .map(|l| l.trim_start_matches('@').to_owned()),
        priority: args.priority,
        due: args.due.as_deref().map(due_filter).transpose()?,
        done: args.all,
    })
}

fn task_update(db: &LoroSqliteDatabase, args: UpdateArgs) -> anyhow::Result<TaskUpdate> {
    let project = match args.project.as_deref() {
        None => Edit::Keep,
        Some("none") => Edit::Clear,
        Some(name) => Edit::Set(model::require_project(db, name)?.id),
    };
    let due = match args.due.as_deref() {
        None => Edit::Keep,
        Some("none") => Edit::Clear,
        Some(date) => Edit::Set(date.parse()?),
    };
    Ok(TaskUpdate {
        title: args.title,
        description: args.description,
        project,
        priority: args.priority,
        due,
        add_labels: args.add_label,
        remove_labels: args.remove_label,
    })
}

/// One task on one line: done mark, short ID, priority, due date, title, project, labels.
fn line(task: &Task, projects: &BTreeMap<ItemId, String>) -> String {
    let mut line = format!(
        "[{}] {}  p{}  {:<10}  {}",
        if task.done { "x" } else { " " },
        model::short_id(task.id),
        task.priority,
        task.due.map_or_else(String::new, |d| d.to_string()),
        task.title
    );
    if let Some(name) = task.project.and_then(|p| projects.get(&p)) {
        line.push_str("  #");
        line.push_str(name);
    }
    for label in &task.labels {
        line.push_str("  @");
        line.push_str(label);
    }
    if task.removed {
        line.push_str("  (removed)");
    }
    line
}

fn details(
    task: &Task,
    projects: &BTreeMap<ItemId, String>,
    subtasks: &[Task],
    open: i64,
    revisions: usize,
) -> Vec<String> {
    let mut lines = vec![
        format!("{}  {}", task.title, if task.done { "(done)" } else { "" })
            .trim_end()
            .to_owned(),
        format!("id        {}", task.id),
        format!(
            "project   {}",
            task.project
                .and_then(|p| projects.get(&p).cloned())
                .unwrap_or_else(|| "Inbox".to_owned())
        ),
        format!("priority  p{}", task.priority),
        format!(
            "due       {}",
            task.due.map_or_else(|| "-".to_owned(), |d| d.to_string())
        ),
        format!(
            "labels    {}",
            if task.labels.is_empty() {
                "-".to_owned()
            } else {
                task.labels
                    .iter()
                    .map(|l| format!("@{l}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        ),
    ];
    if let Some(parent) = task.parent {
        lines.push(format!("subtask of {}", model::short_id(parent)));
    }
    if task.removed {
        lines.push("removed   yes (restore brings it back)".to_owned());
    }
    lines.push(format!(
        "history   {revisions} revision{}",
        if revisions == 1 { "" } else { "s" }
    ));
    if !task.description.is_empty() {
        lines.push(String::new());
        lines.extend(task.description.lines().map(str::to_owned));
    }
    if !subtasks.is_empty() {
        lines.push(String::new());
        lines.push(format!("subtasks, {open} open:"));
        lines.extend(subtasks.iter().map(|s| format!("  {}", line(s, projects))));
    }
    lines
}

/// One revision of `history`: when, which writer, who (its author's name, sidedb's record of the clone's git user),
/// why and how much.
fn revision_line(
    time: Option<i64>,
    id: ItemRevisionId,
    who: Option<&str>,
    message: Option<&str>,
    operations: u32,
) -> String {
    let when = time.map_or_else(
        || "-".repeat(19),
        |ms| {
            let seconds = ms.div_euclid(1000).rem_euclid(86_400);
            format!(
                "{} {:02}:{:02}:{:02}",
                Date::of_millis(ms),
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        },
    );
    format!(
        "{when}  {id}  {}  {}  ({operations} op{})",
        who.unwrap_or("-"),
        message.unwrap_or("-"),
        if operations == 1 { "" } else { "s" }
    )
}

fn report_lines(report: &SyncReport) -> Vec<String> {
    let mut lines = vec![format!(
        "pulled {}, pushed {}",
        report.pulled.len(),
        report.pushed.len()
    )];
    for clash in &report.clashes {
        let show =
            |v: &Option<sidedb::Scalar>| v.as_ref().map_or_else(|| "(unset)".to_owned(), shown);
        let sides: Vec<String> = clash.sides.iter().map(|side| show(&side.value)).collect();
        lines.push(format!(
            "both changed {} of {}: {}, kept {}",
            clash.field,
            model::short_id(clash.item),
            sides.join(" and "),
            show(&clash.kept)
        ));
    }
    for refused in &report.refused {
        lines.push(format!(
            "refused {}: {}",
            model::short_id(refused.item),
            refused.reason
        ));
    }
    if !report.deferred.is_empty() {
        lines.push(format!("{} left for the next sync", report.deferred.len()));
    }
    lines
}

/// A field's value as a person reads it: text in quotes, the rest as written.
fn shown(value: &sidedb::Scalar) -> String {
    use sidedb::Scalar;
    let all = |values: &mut dyn Iterator<Item = String>| values.collect::<Vec<_>>().join(", ");
    match value {
        Scalar::Null => "null".to_owned(),
        Scalar::Bool(b) => b.to_string(),
        Scalar::Int(i) => i.to_string(),
        Scalar::Float(f) => f.to_string(),
        Scalar::String(s) => format!("{s:?}"),
        Scalar::List(items) => format!("[{}]", all(&mut items.iter().map(shown))),
        Scalar::Map(entries) => format!(
            "{{{}}}",
            all(&mut entries.iter().map(|(k, v)| format!("{k}: {}", shown(v))))
        ),
    }
}

#[cfg(test)]
mod tests;
