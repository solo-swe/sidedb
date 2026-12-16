//! A task manager on sidedb: `cargo run --example tasks -- <command>`. Its README is `examples/tasks/README.md`.
//!
//! Each task is a sidedb item (a Loro document), indexed in the SQLite file `--db` names. `sync` merges it with
//! another replica's through a git ref or a shared folder; two people's concurrent edits merge, and a field both
//! changed is reported.

mod model;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use clap::{Args, Parser, Subcommand};
use model::{Date, Due, Edit, NewTask, Project, Task, TaskFilter, TaskUpdate};
use sidedb::{FolderTransport, GitTransport, ItemId, Store, SyncReport};

#[derive(Debug, Parser)]
#[command(name = "tasks", about = "A task manager on sidedb")]
struct Cli {
    /// The database file
    #[arg(
        long,
        value_name = "FILE",
        default_value = "tasks.sqlite",
        global = true
    )]
    db: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Add a task; prints its ID
    Add(AddArgs),
    /// List open tasks, by due date then priority
    List(ListArgs),
    /// Search titles and descriptions: words, "a phrase", prefix*, OR
    Find { words: Vec<String> },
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
    /// A task's history: every commit, from every replica
    History { id: String },
    /// The tasks completed, newest first
    Log,
    /// Merge with another replica through a git ref or a shared folder
    Sync(SyncArgs),
}

#[derive(Debug, Args)]
struct AddArgs {
    title: String,
    #[arg(long, short)]
    project: Option<String>,
    /// 1 (highest) to 4 (the default)
    #[arg(long, short = 'P')]
    priority: Option<i64>,
    /// YYYY-MM-DD, today or tomorrow
    #[arg(long, short)]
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
    /// today, overdue, upcoming, or a date
    #[arg(long, short, value_name = "WHEN")]
    due: Option<String>,
    /// Completed tasks too
    #[arg(long, short)]
    all: bool,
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
    /// A date, or none
    #[arg(long, short)]
    due: Option<String>,
    #[arg(long, value_name = "LABEL")]
    add_label: Vec<String>,
    #[arg(long, value_name = "LABEL")]
    remove_label: Vec<String>,
    #[arg(long)]
    description: Option<String>,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, id = "through")]
struct SyncArgs {
    /// A clone of the git repository to sync through
    #[arg(long, value_name = "CLONE", group = "through")]
    git: Option<PathBuf>,
    /// The remote of the clone, by name or URL
    #[arg(long, default_value = "origin", requires = "git")]
    remote: String,
    /// The ref the tasks are kept in
    #[arg(
        long = "ref",
        value_name = "REF",
        default_value = "refs/tasks/data",
        requires = "git"
    )]
    data_ref: String,
    /// A folder the replicas share
    #[arg(long, value_name = "FOLDER", group = "through")]
    folder: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let mut store = model::open(&cli.db)?;
    for line in run(&mut store, cli.command)? {
        println!("{line}");
    }
    Ok(())
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Runs a command; the lines it prints.
fn run(store: &mut Store, command: Command) -> anyhow::Result<Vec<String>> {
    let names = project_names(&model::projects(store)?);
    let short = |id| model::short_id(id);
    Ok(match command {
        Command::Add(args) => vec![format!("added {}", short(add(store, args)?))],
        Command::List(args) => {
            let filter = list_filter(store, &args)?;
            task_lines(&model::tasks(store, &filter)?, &names, "no tasks")
        }
        Command::Find { words } => task_lines(
            &model::find(store, &words.join(" "))?,
            &names,
            "nothing found",
        ),
        Command::Show { id } => show(store, &id, &names)?,
        Command::Update(args) => {
            let id = model::resolve(store, &args.id)?;
            let update = task_update(store, args)?;
            model::update(store, id, update)?;
            vec![format!("updated {}", short(id))]
        }
        Command::Complete { id } => {
            let id = model::resolve(store, &id)?;
            model::complete(store, id, now_millis())?;
            vec![format!("completed {}", short(id))]
        }
        Command::Reopen { id } => {
            let id = model::resolve(store, &id)?;
            model::reopen(store, id)?;
            vec![format!("reopened {}", short(id))]
        }
        Command::Remove { id } => {
            let id = model::resolve(store, &id)?;
            model::remove(store, id)?;
            vec![format!(
                "removed {0} (restore {0} brings it back)",
                short(id)
            )]
        }
        Command::Restore { id } => {
            let id = model::resolve(store, &id)?;
            model::restore(store, id)?;
            vec![format!("restored {}", short(id))]
        }
        Command::Projects => project_lines(store)?,
        Command::ProjectAdd { name, color } => {
            model::add_project(store, &name, &color)?;
            vec![format!("added the project {}", name.trim())]
        }
        Command::Labels => {
            let labels = model::labels(store)?;
            if labels.is_empty() {
                vec!["no labels".to_owned()]
            } else {
                labels
                    .into_iter()
                    .map(|(label, n)| format!("@{label}  {n}"))
                    .collect()
            }
        }
        Command::History { id } => history_lines(store, &id)?,
        Command::Log => log_lines(store)?,
        Command::Sync(args) => report_lines(&sync(store, args)?),
    })
}

fn add(store: &mut Store, args: AddArgs) -> anyhow::Result<ItemId> {
    let project = args
        .project
        .map(|name| model::require_project(store, &name))
        .transpose()?;
    let parent = args.parent.map(|p| model::resolve(store, &p)).transpose()?;
    model::add(
        store,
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

fn show(store: &Store, id: &str, names: &BTreeMap<ItemId, String>) -> anyhow::Result<Vec<String>> {
    let id = model::resolve(store, id)?;
    let task = model::get(store, id)?;
    let subtasks = model::subtasks(store, id)?;
    let open = model::open_subtasks(store, id)?;
    let commits = store.history(id)?.map_or(0, |h| h.commits.len());
    Ok(details(&task, names, &subtasks, open, commits))
}

fn project_lines(store: &Store) -> anyhow::Result<Vec<String>> {
    let counts = model::open_counts(store)?;
    let mut lines = vec![format!(
        "Inbox  {}",
        counts.get(&None).copied().unwrap_or(0)
    )];
    for project in model::projects(store)? {
        let open = counts.get(&Some(project.id)).copied().unwrap_or(0);
        lines.push(format!("{}  {open}  {}", project.name, project.color));
    }
    Ok(lines)
}

fn history_lines(store: &Store, id: &str) -> anyhow::Result<Vec<String>> {
    let id = model::resolve(store, id)?;
    let history = store
        .history(id)?
        .with_context(|| format!("no task {id}"))?;
    let mut lines: Vec<String> = history
        .commits
        .iter()
        .map(|c| commit_line(c.time, c.peer, c.message.as_deref(), c.operations))
        .collect();
    if history.trimmed {
        lines.insert(0, "(earlier history trimmed)".to_owned());
    }
    Ok(lines)
}

fn log_lines(store: &Store) -> anyhow::Result<Vec<String>> {
    let done = model::completions(store)?;
    if done.is_empty() {
        return Ok(vec!["nothing completed yet".to_owned()]);
    }
    Ok(done
        .into_iter()
        .map(|(id, at, title)| format!("{}  {}  {title}", Date::of_millis(at), model::short_id(id)))
        .collect())
}

fn sync(store: &mut Store, args: SyncArgs) -> anyhow::Result<SyncReport> {
    Ok(match (args.git, args.folder) {
        (Some(clone), _) => {
            let mut transport =
                GitTransport::new(clone, args.remote, args.data_ref)?.with_message("tasks: sync");
            store.sync(&mut transport)?
        }
        (None, Some(folder)) => store.sync(&mut FolderTransport::new(folder))?,
        (None, None) => unreachable!("clap requires one of --git and --folder"),
    })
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

fn list_filter(store: &Store, args: &ListArgs) -> anyhow::Result<TaskFilter> {
    Ok(TaskFilter {
        project: args
            .project
            .as_deref()
            .map(|name| model::require_project(store, name).map(|p| p.id))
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

fn task_update(store: &Store, args: UpdateArgs) -> anyhow::Result<TaskUpdate> {
    let project = match args.project.as_deref() {
        None => Edit::Keep,
        Some("none") => Edit::Clear,
        Some(name) => Edit::Set(model::require_project(store, name)?.id),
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
    commits: usize,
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
        "history   {commits} commit{}",
        if commits == 1 { "" } else { "s" }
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

fn commit_line(time: Option<i64>, peer: u64, message: Option<&str>, operations: u32) -> String {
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
        "{when}  peer {:08x}  {}  ({operations} op{})",
        peer & 0xffff_ffff,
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
    for write in &report.concurrent_writes {
        let show = |v: &Option<sidedb::Scalar>| {
            v.as_ref()
                .map_or_else(|| "(unset)".to_owned(), |s| format!("{s:?}"))
        };
        lines.push(format!(
            "both changed {} of {}: ours {}, theirs {}, kept {}",
            write.field,
            model::short_id(write.item),
            show(&write.ours),
            show(&write.theirs),
            show(&write.kept)
        ));
    }
    for refused in &report.refused {
        lines.push(format!(
            "refused {}: {:?}",
            model::short_id(refused.item),
            refused.reason
        ));
    }
    if !report.deferred.is_empty() {
        lines.push(format!("{} left for the next sync", report.deferred.len()));
    }
    lines
}

#[cfg(test)]
mod tests;
