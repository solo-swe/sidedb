//! The `sidedb` command (ADR-006): a git clone's sidedb databases. It does three things and nothing else: it parses
//! its arguments into the library's argument types (`sidedb::cli`) and converts them into the domain types, calls the
//! one method each subcommand names, and prints what the method returns: its `Display` line, its full form (`{:#}`)
//! for one value shown, or its JSON with `--json`. A failure is the library's error, its message as is.
//!
//! Sync is the library's: each database syncs when a sync is due, inside its methods, and pushes what a command wrote
//! before the command exits.

use std::fmt::Display;
use std::io::Write;
use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use serde::Serialize;
use sidedb::cli::{
    ClashCommand, Cli, Command, DatabaseView, DbCommand, EventCommand, ItemCommand, ItemCount,
    LinkQuery, SchemaCommand,
};
use sidedb::{
    Change, ClashId, ClashQuery, Error, Event, EventQuery, HealthReport, HistoryQuery, ItemId,
    ItemVersion, Kind, LogQuery, Position, Query, Revision, Scalar, SchemaChange, SearchQuery,
    Settings, SyncReport,
};
use sidedb::{ChangesQuery, GitRepository, Repository, RepositoryOptions, SyncOptions};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let result = run(
        &cli,
        &mut Printer {
            out: &mut out,
            json: cli.global.json,
        },
    );
    let flushed = out.flush().context("writing to stdout");
    match result.and_then(|code| flushed.map(|()| code)) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Prints each value as text or as JSON, one a line.
struct Printer<'a> {
    out: &'a mut dyn Write,
    json: bool,
}

impl Printer<'_> {
    /// One entry of a list: its line, or its JSON.
    fn line(&mut self, value: &(impl Display + Serialize)) -> anyhow::Result<()> {
        if self.json {
            self.json(value)
        } else {
            writeln!(self.out, "{value}").context("writing to stdout")
        }
    }

    /// One value shown in full: its alternate form, or its JSON.
    fn full(&mut self, value: &(impl Display + Serialize)) -> anyhow::Result<()> {
        if self.json {
            self.json(value)
        } else {
            writeln!(self.out, "{value:#}").context("writing to stdout")
        }
    }

    /// Each entry as it comes; the first error ends the list.
    fn lines<T: Display + Serialize>(
        &mut self,
        entries: impl Iterator<Item = sidedb::Result<T>>,
    ) -> anyhow::Result<()> {
        for entry in entries {
            self.line(&entry?)?;
        }
        Ok(())
    }

    /// A page: a line for each entry and, when the list goes on, a last one with where: `next`, a tab and the position,
    /// or `{"next": "…"}`.
    fn page<T: Display + Serialize>(
        &mut self,
        entries: impl IntoIterator<Item = T>,
        next: Option<&Position>,
    ) -> anyhow::Result<()> {
        self.lines(entries.into_iter().map(Ok))?;
        self.next(next)
    }

    /// A page's last line, when the list goes on.
    fn next(&mut self, next: Option<&Position>) -> anyhow::Result<()> {
        match next {
            Some(next) => self.either(
                format_args!("next\t{next}"),
                &serde_json::json!({ "next": next }),
            ),
            None => Ok(()),
        }
    }

    /// Text for a person, or the JSON value for a program.
    fn either(&mut self, text: impl Display, json: &impl Serialize) -> anyhow::Result<()> {
        if self.json {
            self.json(json)
        } else {
            writeln!(self.out, "{text}").context("writing to stdout")
        }
    }

    fn json(&mut self, value: &impl Serialize) -> anyhow::Result<()> {
        serde_json::to_writer(&mut *self.out, value).context("writing to stdout")?;
        writeln!(self.out).context("writing to stdout")
    }
}

fn run(cli: &Cli, print: &mut Printer<'_>) -> anyhow::Result<ExitCode> {
    let repo = GitRepository::open(&RepositoryOptions::try_from(&cli.global)?)?;
    match &cli.command {
        Command::Db(command) => db(&repo, command, print),
        Command::Item(command) => item(&repo, command, print),
        Command::Clash(command) => clash(&repo, command, print),
        Command::Schema(command) => schema(&repo, command, print),
        Command::Event(command) => event(&repo, command, print),
        Command::Sync(args) => {
            let options = SyncOptions::from(args);
            if args.db.db.is_some() {
                let db = DatabaseView::from(&args.db).open(&repo)?;
                let report = synced(db.name(), db.sync_with(&options), args.if_due)?;
                print.either(format_args!("synced: {report}"), &report)?;
                return Ok(refused(&report.refused));
            }
            let mut code = ExitCode::SUCCESS;
            for (name, report) in repo.sync_with(&options)? {
                match synced(&name, report, args.if_due) {
                    Ok(report) => {
                        print.either(
                            format_args!("synced {name}: {report}"),
                            &serde_json::json!({ "name": name, "report": report }),
                        )?;
                        if refused(&report.refused) == ExitCode::FAILURE {
                            code = ExitCode::FAILURE;
                        }
                    }
                    Err(error) => {
                        eprintln!("Error: syncing {name}: {error}");
                        code = ExitCode::FAILURE;
                    }
                }
            }
            Ok(code)
        }
        Command::Status(args) => {
            if args.db.is_some() {
                print.line(&DatabaseView::from(args).open(&repo)?.status()?)?;
            } else {
                print.lines(repo.status()?)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Doctor(args) => match &args.db {
            Some(name) => doctor([repo.check(name)?], print),
            None => doctor(repo.check_all()?, print),
        },
        Command::Log(args) => {
            let db = DatabaseView::from(&args.db).open(&repo)?;
            let page = db.log(&LogQuery::try_from(args)?)?;
            print.page(page.entries, page.next.as_ref())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Changes(args) => {
            let query = ChangesQuery::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(&repo)?;
            for update in db.changes(&query)? {
                print.line(&update?)?;
                // A followed feed goes on: each update is seen as it comes
                print.out.flush().context("writing to stdout")?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Prints each report as it comes; the command fails when one has an error.
fn doctor(
    reports: impl IntoIterator<Item = HealthReport>,
    print: &mut Printer<'_>,
) -> anyhow::Result<ExitCode> {
    let mut code = ExitCode::SUCCESS;
    for report in reports {
        print.line(&report)?;
        if !report.is_sound() {
            code = ExitCode::FAILURE;
        }
    }
    Ok(code)
}

/// What a sync of the database `name` did, an empty report when none was due. With `--if-due`, for a script's every run,
/// a sync the remote fails or the database refuses is said on stderr and doesn't fail the command: the next run tries
/// again.
fn synced(
    name: &str,
    report: sidedb::Result<Option<SyncReport>>,
    if_due: bool,
) -> sidedb::Result<SyncReport> {
    match report {
        Err(
            error @ (Error::Transport(_)
            | Error::NewerDocumentFormat { .. }
            | Error::UnreadableSchema(_)),
        ) if if_due => {
            eprintln!("not synced: {name}: {error}");
            Ok(SyncReport::default())
        }
        report => Ok(report?.unwrap_or_default()),
    }
}

/// Says on stderr why each item a sync refused was: the command then fails.
fn refused(refused: &[sidedb::RefusedItem]) -> ExitCode {
    for item in refused {
        eprintln!("refused {}: {}", item.item, item.reason);
    }
    if refused.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn db(
    repo: &GitRepository,
    command: &DbCommand,
    print: &mut Printer<'_>,
) -> anyhow::Result<ExitCode> {
    match command {
        DbCommand::List(args) => print.lines(repo.databases(args.include_deleted)?)?,
        DbCommand::Show(args) => print.full(&DatabaseView::try_from(args)?.open(repo)?.show()?)?,
        DbCommand::SetDefault(args) => repo.set_default(&args.name)?,
        DbCommand::ShowDefault => {
            let name = repo.show_default()?;
            print.either(name.as_deref().unwrap_or("no default database"), &name)?;
        }
        DbCommand::ClearDefault => repo.clear_default()?,
        DbCommand::Create(args) => {
            let schema = Option::<SchemaChange>::try_from(args)?;
            let mut database = repo.create_with(&args.name);
            if let Some(schema) = &schema {
                database = database.schema(schema);
            }
            database.build()?;
        }
        DbCommand::Update(args) => {
            let settings = Settings::try_from(args)?;
            print.full(&DatabaseView::from(&args.db).open(repo)?.update(&settings)?)?;
        }
        DbCommand::Delete(args) => {
            let count = DatabaseView::from(args).open(repo)?.delete()?;
            print.either(
                format_args!("deleted: {count} item(s) set aside; db restore brings them back"),
                &count,
            )?;
        }
        DbCommand::Restore(args) => {
            let count = DatabaseView::from(args).open(repo)?.restore()?;
            print.either(format_args!("restored: {count} item(s) back"), &count)?;
        }
        DbCommand::Revert(args) => {
            let to = Revision::try_from(args)?;
            print.line(&DatabaseView::from(&args.db).open(repo)?.revert(&to)?)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn item(
    repo: &GitRepository,
    command: &ItemCommand,
    print: &mut Printer<'_>,
) -> anyhow::Result<ExitCode> {
    match command {
        ItemCommand::List(args) => {
            let query = Query::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let page = db.items().list(&query)?;
            print.page(page.entries, page.next.as_ref())?;
        }
        ItemCommand::Ids(args) => {
            let query = Query::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let page = db.items().ids(&query)?;
            print.page(page.entries, page.next.as_ref())?;
        }
        ItemCommand::Count(args) => {
            let count = ItemCount::try_from(args)?;
            let db = DatabaseView::try_from(&args.items.read)?.open(repo)?;
            match count {
                ItemCount::Listed(query) => print.line(&db.items().count(&query)?)?,
                ItemCount::ByValue(query) => {
                    let page = db.items().count_by(&query)?;
                    print.page(page.entries, page.next.as_ref())?;
                }
            }
        }
        ItemCommand::Search(args) => {
            let query = SearchQuery::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let page = db.items().search(&query)?;
            print.page(page.entries, page.next.as_ref())?;
        }
        ItemCommand::Show(args) => {
            let ids = Vec::<ItemId>::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            for item in db.items().show(&ids)? {
                print.full(&item?)?;
            }
        }
        ItemCommand::Links(args) => {
            let links = LinkQuery::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let edges = db
                .items()
                .links(links.id, links.rel.as_deref(), links.direction)?;
            print.lines(edges.into_iter().map(Ok))?;
        }
        ItemCommand::Create(args) => {
            let (kind, change) = <(Kind, Change)>::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            print.line(&db.items().create(&kind, &change)?)?;
        }
        ItemCommand::Update(args) => {
            let (id, read_at, change) = <(ItemId, ItemVersion, Change)>::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            print.line(&db.items().update(id, &read_at, &change)?)?;
        }
        ItemCommand::Delete(args) => {
            let ids = Vec::<ItemId>::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            db.items().delete(&ids, args.message.as_deref())?;
        }
        ItemCommand::Restore(args) => {
            let ids = Vec::<ItemId>::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            db.items().restore(&ids, args.message.as_deref())?;
        }
        ItemCommand::Import(args) => {
            let mut changes = args.open()?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            print.lines(db.items().import(&mut changes)?.into_iter().map(Ok))?;
        }
        ItemCommand::History(args) => {
            let (id, query) = <(ItemId, HistoryQuery)>::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let history = db.items().history(id, &query)?;
            // One JSON object for the revisions, as `trimmed` is about them all, then `next` as every list prints it
            print.either(
                format_args!("{history:#}"),
                &serde_json::json!({
                    "revisions": history.revisions.entries,
                    "trimmed": history.trimmed,
                }),
            )?;
            print.next(history.revisions.next.as_ref())?;
        }
        ItemCommand::Revert(args) => {
            let (ids, to) = <(Vec<ItemId>, Revision)>::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            print.line(&db.items().revert(&ids, &to)?)?;
        }
        ItemCommand::Trim(args) => {
            let id = ItemId::try_from(args)?;
            DatabaseView::from(&args.db).open(repo)?.items().trim(id)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn clash(
    repo: &GitRepository,
    command: &ClashCommand,
    print: &mut Printer<'_>,
) -> anyhow::Result<ExitCode> {
    match command {
        ClashCommand::List(args) => {
            let query = ClashQuery::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let page = db.clashes().list(&query)?;
            print.page(page.entries, page.next.as_ref())?;
        }
        ClashCommand::Settle(args) => {
            let (id, value) = <(ClashId, Option<Scalar>)>::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            db.clashes().settle(&id, value)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn schema(
    repo: &GitRepository,
    command: &SchemaCommand,
    print: &mut Printer<'_>,
) -> anyhow::Result<ExitCode> {
    match command {
        SchemaCommand::List(args) => {
            let db = DatabaseView::try_from(args)?.open(repo)?;
            print.lines(db.schema().list()?)?;
        }
        SchemaCommand::Show(args) => {
            let version = Option::<sidedb::VersionId>::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            print.full(&db.schema().show(version.as_ref())?)?;
        }
        SchemaCommand::Update(args) => {
            let change = SchemaChange::try_from(args)?;
            let db = DatabaseView::from(&args.db).open(repo)?;
            print.line(&db.schema().update(&change)?)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// An event and its item, as `event list` prints them.
#[derive(Serialize)]
struct ItemEvent {
    event: Event,
    item: ItemId,
}

impl From<(ItemId, Event)> for ItemEvent {
    fn from((item, event): (ItemId, Event)) -> Self {
        Self { event, item }
    }
}

impl Display for ItemEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}\t{}", self.item, self.event)
    }
}

fn event(
    repo: &GitRepository,
    command: &EventCommand,
    print: &mut Printer<'_>,
) -> anyhow::Result<ExitCode> {
    match command {
        EventCommand::List(args) => {
            let query = EventQuery::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            let page = db.events().list(&query)?;
            let entries = page.entries.into_iter().map(ItemEvent::from);
            print.page(entries, page.next.as_ref())?;
        }
        EventCommand::Count(args) => {
            let (query, width) = <(EventQuery, sidedb::Width)>::try_from(args)?;
            let db = DatabaseView::try_from(&args.read)?.open(repo)?;
            print.lines(db.events().count(&query, width)?.into_iter().map(Ok))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
