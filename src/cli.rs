//! The `sidedb` command's arguments (ADR-006 §1): the subcommand tree ([`Cli`], [`Command`]), one argument type per
//! subcommand, each deriving [`clap::Args`] with its flags as given, and one conversion of each into the domain types
//! its method takes, `TryFrom`, where text becomes typed values and a malformed flag fails with the library's
//! [`Error`]. The command's `main` parses, converts, calls the method and prints its result; an application taking the
//! same input from a person (a web form's `f=v`, a duration) can use the conversions too.
//!
//! The tree is the API's: a group is a handle (`sidedb item` is [`Items`](crate::Items)), a subcommand its method
//! of the same name (`item list` is [`Items::list`](crate::Items::list)), one flag per field of the method's
//! argument (`--created-by` is [`Query::created_by`]).

mod change;
mod parse;

use std::io::Read;
use std::path::PathBuf;

pub use change::{ChangeArgs, Operation};

use crate::{
    AuthorMode, Change, ClashId, ClashQuery, CountQuery, Direction, Error, EventQuery,
    HistoryQuery, ItemId, ItemVersion, Kind, LogQuery, Query, Result, Revision, Scalar,
    SchemaChange, SearchQuery, Settings, SyncMode, VersionId, Width,
};
use crate::{ChangesQuery, Database, Repository, RepositoryOptions, SyncOptions};

/// `sidedb`: a git clone's sidedb databases, by name.
#[derive(Debug, clap::Parser)]
#[command(
    name = "sidedb",
    version,
    about = "A git clone's sidedb databases: their items, schema and events, synced with every replica"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,
    #[command(subcommand)]
    pub command: Command,
}

/// The flags every subcommand takes.
#[derive(Debug, Clone, clap::Args)]
#[allow(
    rustdoc::invalid_html_tags,
    reason = "a field's doc is its --help text, printed as written: `Name <email>` is no tag"
)]
pub struct GlobalArgs {
    /// The clone, or any folder in one
    #[arg(long, value_name = "PATH", default_value = ".", global = true)]
    pub repo: PathBuf,
    /// Who writes: 'Name <email>', or a name alone; the clone's git user without it
    #[arg(long, value_name = "AUTHOR", global = true)]
    pub author: Option<String>,
    /// Print JSON, a value per line, instead of text
    #[arg(long, global = true)]
    pub json: bool,
}

impl TryFrom<&GlobalArgs> for RepositoryOptions {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an author that isn't `Name <email>` or a name.
    fn try_from(args: &GlobalArgs) -> Result<Self> {
        let options = RepositoryOptions::new(&args.repo);
        Ok(match &args.author {
            Some(author) => options.author(parse::author(author)?),
            None => options,
        })
    }
}

/// The groups, and the commands about the whole repository or its syncing.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// The clone's databases
    #[command(subcommand)]
    Db(DbCommand),
    /// A database's items
    #[command(subcommand)]
    Item(ItemCommand),
    /// The unsettled clashes of a database's items: fields written on two or more replicas apart from each other
    #[command(subcommand)]
    Clash(ClashCommand),
    /// A database's schema: its versions and their kinds
    #[command(subcommand)]
    Schema(SchemaCommand),
    /// The events a database's schema derives
    #[command(subcommand)]
    Event(EventCommand),
    /// Sync now: a database with --db, else every one the clone keeps or its remote shares
    Sync(SyncArgs),
    /// How syncing goes: a database with --db, else each one the clone keeps; syncs nothing
    Status(DbArgs),
    /// Check a database's health with --db, else each one the clone keeps: its file, documents, index, links, schema,
    /// syncing and clashes. It changes, repairs and syncs nothing, and fails when it finds an error, not for warnings
    Doctor(DoctorArgs),
    /// A database's syncs, newest first, as far as the last sync brought them in; when --limit leaves some out, a last
    /// line, next, has the position --after takes
    Log(LogArgs),
    /// What changed in a database: every item, or what changed after a cursor; with --follow, as it comes
    Changes(ChangesArgs),
}

/// `sidedb db`: the clone's databases.
#[derive(Debug, clap::Subcommand)]
pub enum DbCommand {
    /// List the databases, the ones the remote shares that the clone hasn't synced yet too
    List(DbListArgs),
    /// Show a database: its items, replica, schema version, settings and syncing
    Show(ReadArgs),
    /// Make a database the one commands use without --db, in this clone only
    SetDefault(DbNameArgs),
    /// Show the database commands use without --db
    ShowDefault,
    /// Take the default database away: commands then need --db
    ClearDefault,
    /// Create a database, with a first schema from a file when given
    Create(DbCreateArgs),
    /// Change a database's settings, in this clone only: how it syncs, and whether writes record the author's email
    Update(DbUpdateArgs),
    /// Delete a database: its items are set aside, kept in its history, and its next sync deletes it everywhere
    Delete(DbArgs),
    /// Undo a database's latest deletion: its items come back, and its next sync restores it everywhere
    Restore(DbArgs),
    /// Set every item back to what it was at a sync (log lists them) or tag, as a change of its own
    Revert(DbRevertArgs),
}

/// `sidedb item`: a database's items.
#[derive(Debug, clap::Subcommand)]
pub enum ItemCommand {
    /// List the items matching the filters, in ID order unless --order says another; when --limit leaves some out, a
    /// last line, next, has the position --after takes
    List(ItemListArgs),
    /// The IDs of the items `item list` lists, without reading the items
    Ids(ItemListArgs),
    /// How many items `item list` lists, without reading them
    Count(ItemCountArgs),
    /// Search the items' searched fields: an FTS5 query, best match first; when the limit leaves some out, a last line,
    /// next, has the position --after takes
    Search(ItemSearchArgs),
    /// Show items in full, by ID
    Show(ItemShowArgs),
    /// List an item's links
    Links(ItemLinksArgs),
    /// Create an item; prints its ID
    Create(ItemCreateArgs),
    /// Change an item
    Update(ItemUpdateArgs),
    /// Delete items: each gets the tombstone, which restore takes away
    Delete(ItemIdsArgs),
    /// Restore deleted items
    Restore(ItemIdsArgs),
    /// Write changes from a file of JSON lines, all in one transaction; prints each change's item
    Import(ItemImportArgs),
    /// Show an item's history, oldest first unless --newest-first: a line per revision; when --limit leaves some out, a
    /// last line, next, has the position --after takes
    History(ItemHistoryArgs),
    /// Set items back to what they were at a sync or tag, or one item to one of its revisions
    Revert(ItemRevertArgs),
    /// Ask the next sync to trim an item's history, as far as every replica holds
    Trim(ItemTrimArgs),
}

/// `sidedb clash`: the unsettled clashes of a database's items.
#[derive(Debug, clap::Subcommand)]
pub enum ClashCommand {
    /// List the unsettled clashes, by item, then field: each with its ID, the value kept and who wrote each side; when
    /// --limit leaves some out, a last line, next, has the position --after takes
    List(ClashListArgs),
    /// Settle a clash: write the field's value, or unset it, for every replica
    Settle(ClashSettleArgs),
}

/// `sidedb schema`: a database's schema.
#[derive(Debug, clap::Subcommand)]
pub enum SchemaCommand {
    /// List the schema's versions, each after its parent
    List(ReadArgs),
    /// Show a version's kinds as a schema file: the one the database reads at, or --version
    Show(SchemaShowArgs),
    /// Add a version from a JSON file: its first kinds, or a lens from its latest version
    Update(SchemaUpdateArgs),
}

/// `sidedb event`: the events a database's schema derives.
#[derive(Debug, clap::Subcommand)]
pub enum EventCommand {
    /// List the events matching the filters, by time; when --limit leaves some out, a last line, next, has the position
    /// --after takes
    List(EventListArgs),
    /// Count the events matching the filters in buckets of a width
    Count(EventCountArgs),
}

/// Which database: `--db`, or the clone's default.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct DbArgs {
    /// The database, by name; the clone's default without it (db set-default)
    #[arg(long, value_name = "NAME")]
    pub db: Option<String>,
}

/// `doctor`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct DoctorArgs {
    /// The database, by name; every one the clone keeps without it
    #[arg(long, value_name = "NAME")]
    pub db: Option<String>,
}

/// A database to read: which, and as it was at a revision or read at a schema version.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ReadArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// Read the database as it was at a sync (log lists them) or tag
    #[arg(long, value_name = "REVISION")]
    pub at: Option<String>,
    /// Read the database at one of its schema versions (schema list lists them)
    #[arg(long, value_name = "VERSION")]
    pub schema_version: Option<String>,
}

/// A database, as [`ReadArgs`] name it: by name or the default, at a revision, at a schema version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DatabaseView {
    pub name: Option<String>,
    pub at: Option<Revision>,
    pub schema_version: Option<VersionId>,
}

impl TryFrom<&ReadArgs> for DatabaseView {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for a revision or a schema version that isn't one.
    fn try_from(args: &ReadArgs) -> Result<Self> {
        Ok(Self {
            name: args.db.db.clone(),
            at: args.at.as_deref().map(str::parse).transpose()?,
            schema_version: args
                .schema_version
                .as_deref()
                .map(|v| {
                    v.parse().map_err(|e: crate::MalformedVersionId| {
                        Error::InvalidArgument(e.to_string())
                    })
                })
                .transpose()?,
        })
    }
}

impl From<&DbArgs> for DatabaseView {
    fn from(args: &DbArgs) -> Self {
        Self {
            name: args.db.clone(),
            ..Self::default()
        }
    }
}

impl DatabaseView {
    /// The database in `repository`: [`Repository::database`], or [`Repository::default_database`] without a name, then
    /// [`Database::at`] and [`Database::at_schema`] as given.
    ///
    /// # Errors
    /// What each of them refuses.
    pub fn open(&self, repository: &impl Repository) -> Result<Database> {
        let mut database = match &self.name {
            Some(name) => repository.database(name)?,
            None => repository.default_database()?,
        };
        if let Some(revision) = &self.at {
            database = database.at(revision)?;
        }
        if let Some(version) = &self.schema_version {
            database = database.at_schema(version)?;
        }
        Ok(database)
    }
}

/// `db list`.
#[derive(Debug, Clone, clap::Args)]
pub struct DbListArgs {
    /// List deleted databases too, with how many items a restore brings back
    #[arg(long)]
    pub include_deleted: bool,
}

/// `db set-default`.
#[derive(Debug, Clone, clap::Args)]
pub struct DbNameArgs {
    /// The database's name, as db list lists it
    pub name: String,
}

/// `db create`.
#[derive(Debug, Clone, clap::Args)]
pub struct DbCreateArgs {
    /// The new database's name
    pub name: String,
    /// Its first schema, a JSON file: {"kinds": {...}}
    #[arg(long, value_name = "FILE")]
    pub schema: Option<PathBuf>,
}

impl TryFrom<&DbCreateArgs> for Option<SchemaChange> {
    type Error = Error;

    /// The schema the file holds, when one is given.
    ///
    /// # Errors
    /// [`Error::Io`] for a file that can't be read; [`Error::MalformedSchema`] for one that isn't a schema change.
    fn try_from(args: &DbCreateArgs) -> Result<Self> {
        args.schema.as_deref().map(schema_file).transpose()
    }
}

/// The schema change the file at `path` holds.
fn schema_file(path: &std::path::Path) -> Result<SchemaChange> {
    SchemaChange::from_json(&std::fs::read_to_string(path)?)
}

/// `db update`.
#[derive(Debug, Clone, clap::Args)]
pub struct DbUpdateArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// manual: sync only when asked (sidedb sync); scheduled: when a sync is due, inside each command
    #[arg(long, value_name = "MODE", value_parser = ["manual", "scheduled"])]
    pub sync: Option<String>,
    /// The interval between scheduled syncs: 30s, 5m, 1h (at least 5s)
    #[arg(long, value_name = "DURATION")]
    pub sync_every: Option<String>,
    /// How long after a write a scheduled sync is due (at most the interval)
    #[arg(long, value_name = "DURATION")]
    pub sync_after_write: Option<String>,
    /// The longest interval backing off after failures reaches (at least the interval)
    #[arg(long, value_name = "DURATION")]
    pub backoff_cap: Option<String>,
    /// full: writes record the author's name and email; name-only: the name alone
    #[arg(long, value_name = "MODE", value_parser = ["full", "name-only"])]
    pub author_mode: Option<String>,
}

impl TryFrom<&DbUpdateArgs> for Settings {
    type Error = Error;

    /// The settings the flags name; the rest stay as they are.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a mode or a duration that isn't one.
    fn try_from(args: &DbUpdateArgs) -> Result<Self> {
        let mut settings = Settings::new();
        if let Some(mode) = &args.sync {
            settings = settings.sync(match mode.as_str() {
                "manual" => SyncMode::Manual,
                "scheduled" => SyncMode::Scheduled,
                _ => return Err(invalid_choice("a sync mode: manual or scheduled", mode)),
            });
        }
        if let Some(every) = &args.sync_every {
            settings = settings.sync_every(parse::duration(every)?);
        }
        if let Some(delay) = &args.sync_after_write {
            settings = settings.sync_after_write(parse::duration(delay)?);
        }
        if let Some(cap) = &args.backoff_cap {
            settings = settings.backoff_cap(parse::duration(cap)?);
        }
        if let Some(mode) = &args.author_mode {
            settings = settings.author_mode(match mode.as_str() {
                "full" => AuthorMode::Full,
                "name-only" => AuthorMode::NameOnly,
                _ => return Err(invalid_choice("an author mode: full or name-only", mode)),
            });
        }
        Ok(settings)
    }
}

fn invalid_choice(what: &str, given: &str) -> Error {
    Error::InvalidArgument(format!("expected {what}, not {given:?}"))
}

/// `db revert`.
#[derive(Debug, Clone, clap::Args)]
pub struct DbRevertArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The sync (log lists them) or tag to set every item back to
    #[arg(long, value_name = "REVISION")]
    pub to: String,
}

impl TryFrom<&DbRevertArgs> for Revision {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for a revision that isn't one.
    fn try_from(args: &DbRevertArgs) -> Result<Self> {
        args.to.parse()
    }
}

/// `item list`, `item ids` and `item count`: one query's filters.
#[derive(Debug, Clone, Default, clap::Args)]
#[allow(
    rustdoc::broken_intra_doc_links,
    reason = "a field's doc is its --help text, printed as written: [THH:MM] is a time's syntax, no link"
)]
pub struct ItemListArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// Only items of this kind
    #[arg(long, value_name = "KIND")]
    pub kind: Option<String>,
    /// Only items whose indexed FIELD equals VALUE (read as JSON when it reads as JSON, else as a string), or is a list
    /// holding it; repeatable
    #[arg(long, value_name = "FIELD=VALUE")]
    pub eq: Vec<String>,
    /// Only items whose indexed FIELD equals one of the values, split at commas or a JSON array, or is a list holding
    /// one; repeatable
    #[arg(long, value_name = "FIELD=A,B")]
    pub is_in: Vec<String>,
    /// Only items with nothing in the indexed FIELD: no value, null, or an empty list; repeatable
    #[arg(long, value_name = "FIELD")]
    pub empty: Vec<String>,
    /// Only items that match at least one of the --any-of given: FIELD=A,B as --is-in has it, or FIELD alone as --empty
    #[arg(long, value_name = "FIELD[=A,B]")]
    pub any_of: Vec<String>,
    /// Only items whose creator's email or name is this
    #[arg(long, value_name = "WHO")]
    pub created_by: Option<String>,
    /// Only items whose latest change's author has this email or name
    #[arg(long, value_name = "WHO")]
    pub last_updated_by: Option<String>,
    /// Only items created from START, before END: milliseconds or YYYY-MM-DD[THH:MM[:SS]][Z], in UTC
    #[arg(long, value_name = "START..END")]
    pub created_between: Option<String>,
    /// Only items whose latest change was written from START, before END
    #[arg(long, value_name = "START..END")]
    pub last_updated_between: Option<String>,
    /// The order: id, created, created:desc, last-updated, last-updated:desc, or indexed and derived fields of the --kind,
    /// as ready:desc,rank,number (a field named as one of those is field:created)
    #[arg(long, value_name = "ORDER")]
    pub order: Option<String>,
    /// The most items to list
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
    /// Only the items after this position, which a list with a --limit prints as next; in the same --order
    #[arg(long, value_name = "POSITION")]
    pub after: Option<String>,
    /// List deleted items too
    #[arg(long)]
    pub include_deleted: bool,
}

impl TryFrom<&ItemListArgs> for Query {
    type Error = Error;

    /// The query with each filter given.
    ///
    /// # Errors
    /// [`Error::InvalidArgument`] for a filter whose text doesn't read as its flag says.
    fn try_from(args: &ItemListArgs) -> Result<Self> {
        let mut query = match &args.kind {
            Some(kind) => Query::kind(kind.as_str()),
            None => Query::all(),
        };
        for eq in &args.eq {
            let (field, value) = parse::field_value(eq)?;
            query = query.eq(field, value);
        }
        for is_in in &args.is_in {
            let (field, values) = parse::field_values(is_in)?;
            query = query.is_in(field, values);
        }
        for field in &args.empty {
            query = query.empty(field);
        }
        if !args.any_of.is_empty() {
            let conditions = args.any_of.iter().map(|text| parse::condition(text));
            query = query.any_of(conditions.collect::<Result<Vec<_>>>()?);
        }
        if let Some(who) = &args.created_by {
            query = query.created_by(who);
        }
        if let Some(who) = &args.last_updated_by {
            query = query.last_updated_by(who);
        }
        if let Some(between) = &args.created_between {
            let (start, end) = parse::between(between)?;
            query = query.created_between(start, end);
        }
        if let Some(between) = &args.last_updated_between {
            let (start, end) = parse::between(between)?;
            query = query.last_updated_between(start, end);
        }
        if let Some(order) = &args.order {
            query = query.order(parse::order(order)?);
        }
        if let Some(limit) = args.limit {
            query = query.limit(limit);
        }
        if let Some(position) = &args.after {
            query = query.after(parse::position(position)?);
        }
        if args.include_deleted {
            query = query.with_deleted();
        }
        Ok(query)
    }
}

/// `item count`: the items `item list` lists, or how many of them have each value of a field.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ItemCountArgs {
    #[command(flatten)]
    pub items: ItemListArgs,
    /// Count the items of the --kind by each value of this indexed or derived field, a line each: a list's by each of its
    /// elements, and the items with nothing in it last, as none. --limit is then the most values, and --after a position
    /// among them
    #[arg(long, value_name = "FIELD")]
    pub by: Option<String>,
}

/// What `item count` counts.
#[derive(Debug, Clone)]
pub enum ItemCount {
    /// The items the query lists: [`Items::count`](crate::Items::count).
    Listed(Query),
    /// With `--by`: [`Items::count_by`](crate::Items::count_by).
    ByValue(CountQuery),
}

impl TryFrom<&ItemCountArgs> for ItemCount {
    type Error = Error;

    /// # Errors
    /// As [`Query::try_from`].
    fn try_from(args: &ItemCountArgs) -> Result<Self> {
        let mut items = Query::try_from(&args.items)?;
        let Some(field) = &args.by else {
            return Ok(Self::Listed(items));
        };
        let (limit, after) = (items.limit.take(), items.after.take());
        let mut query = CountQuery::new(items, field);
        query.limit = limit;
        query.after = after;
        Ok(Self::ByValue(query))
    }
}

/// `item search`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemSearchArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// An FTS5 query: words are all required; OR, NOT, "a phrase" and prefix* work
    pub text: String,
    /// Only items of this kind
    #[arg(long, value_name = "KIND")]
    pub kind: Option<String>,
    /// The most items to list, 1000 when not given
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
    /// Only the matches after this position, which a search that left some out prints as next; with the same text and
    /// kind
    #[arg(long, value_name = "POSITION")]
    pub after: Option<String>,
}

impl TryFrom<&ItemSearchArgs> for SearchQuery {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for text after `--after` that isn't a position.
    fn try_from(args: &ItemSearchArgs) -> Result<Self> {
        let mut query = SearchQuery::new(args.text.as_str());
        if let Some(kind) = &args.kind {
            query = query.kind(kind.as_str());
        }
        if let Some(limit) = args.limit {
            query = query.limit(limit);
        }
        if let Some(position) = &args.after {
            query = query.after(parse::position(position)?);
        }
        Ok(query)
    }
}

/// `item show`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemShowArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// The items, by ID
    #[arg(value_name = "ID", required = true)]
    pub ids: Vec<String>,
}

impl TryFrom<&ItemShowArgs> for Vec<ItemId> {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID that isn't one.
    fn try_from(args: &ItemShowArgs) -> Result<Self> {
        item_ids(&args.ids)
    }
}

fn item_ids(ids: &[String]) -> Result<Vec<ItemId>> {
    ids.iter().map(|id| parse::item_id(id)).collect()
}

/// `item links`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemLinksArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// The item, by ID
    pub id: String,
    /// Only links of this relation
    #[arg(long, value_name = "RELATION")]
    pub rel: Option<String>,
    /// out: the links it holds; in: the links to it; both
    #[arg(long, value_name = "DIRECTION", default_value = "both", value_parser = ["in", "out", "both"])]
    pub direction: String,
}

/// What [`Items::links`](crate::Items::links) takes: the item, the relation and the direction.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LinkQuery {
    pub id: ItemId,
    pub rel: Option<String>,
    pub direction: Direction,
}

impl TryFrom<&ItemLinksArgs> for LinkQuery {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID or a direction that isn't one.
    fn try_from(args: &ItemLinksArgs) -> Result<Self> {
        Ok(Self {
            id: parse::item_id(&args.id)?,
            rel: args.rel.clone(),
            direction: parse::direction(&args.direction)?,
        })
    }
}

/// `item create`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemCreateArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The new item's kind
    pub kind: String,
    #[command(flatten)]
    pub change: ChangeArgs,
}

impl TryFrom<&ItemCreateArgs> for (Kind, Change) {
    type Error = Error;

    /// # Errors
    /// As [`Change::try_from`].
    fn try_from(args: &ItemCreateArgs) -> Result<Self> {
        Ok((
            Kind::new(args.kind.as_str()),
            Change::try_from(&args.change)?,
        ))
    }
}

/// `item update`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemUpdateArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The item, by ID
    pub id: String,
    /// The version of the item the change is made from, as item show prints it. A change made since is merged with; when
    /// the two disagree, nothing is written
    #[arg(long, value_name = "VERSION")]
    pub read_at: String,
    #[command(flatten)]
    pub change: ChangeArgs,
}

impl TryFrom<&ItemUpdateArgs> for (ItemId, ItemVersion, Change) {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID or a version that isn't one; as [`Change::try_from`].
    fn try_from(args: &ItemUpdateArgs) -> Result<Self> {
        Ok((
            parse::item_id(&args.id)?,
            parse::item_version(&args.read_at)?,
            Change::try_from(&args.change)?,
        ))
    }
}

/// `item delete` and `item restore`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemIdsArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The items, by ID
    #[arg(value_name = "ID", required = true)]
    pub ids: Vec<String>,
    /// The message each item's revision records
    #[arg(long, value_name = "TEXT")]
    pub message: Option<String>,
}

impl TryFrom<&ItemIdsArgs> for Vec<ItemId> {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID that isn't one.
    fn try_from(args: &ItemIdsArgs) -> Result<Self> {
        item_ids(&args.ids)
    }
}

/// `item import`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemImportArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// A file of changes, one JSON object a line: `{"create": KIND}` or `{"update": ID, "read_at": VERSION}`, with "ops"
    /// and "message"; - for the standard input
    pub file: PathBuf,
}

impl ItemImportArgs {
    /// What [`Items::import`](crate::Items::import) reads: the file, or the standard input for `-`.
    ///
    /// # Errors
    /// [`Error::Io`] for a file that can't be opened.
    pub fn open(&self) -> Result<Box<dyn Read>> {
        if self.file.as_os_str() == "-" {
            Ok(Box::new(std::io::stdin()))
        } else {
            Ok(Box::new(std::fs::File::open(&self.file)?))
        }
    }
}

/// `item history`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemHistoryArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// The item, by ID
    pub id: String,
    /// The newest first
    #[arg(long)]
    pub newest_first: bool,
    /// At most this many revisions
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
    /// Only the revisions after this position, which a history with a --limit prints as next; of the same item, in the
    /// same order
    #[arg(long, value_name = "POSITION")]
    pub after: Option<String>,
}

/// The item, and what to read of its history.
impl TryFrom<&ItemHistoryArgs> for (ItemId, HistoryQuery) {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID or a position that isn't one.
    fn try_from(args: &ItemHistoryArgs) -> Result<Self> {
        let mut query = HistoryQuery::new();
        if args.newest_first {
            query = query.newest_first();
        }
        if let Some(limit) = args.limit {
            query = query.limit(limit);
        }
        if let Some(position) = &args.after {
            query = query.after(parse::position(position)?);
        }
        Ok((parse::item_id(&args.id)?, query))
    }
}

/// `item revert`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemRevertArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The items, by ID
    #[arg(value_name = "ID", required = true)]
    pub ids: Vec<String>,
    /// A sync (log lists them) or tag; or, for one item, one of its revisions (history lists them), PEER:COUNTER
    #[arg(long, value_name = "REVISION")]
    pub to: String,
}

impl TryFrom<&ItemRevertArgs> for (Vec<ItemId>, Revision) {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID or a revision that isn't one.
    fn try_from(args: &ItemRevertArgs) -> Result<Self> {
        Ok((item_ids(&args.ids)?, args.to.parse()?))
    }
}

/// `item trim`.
#[derive(Debug, Clone, clap::Args)]
pub struct ItemTrimArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The item, by ID
    pub id: String,
}

impl TryFrom<&ItemTrimArgs> for ItemId {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID that isn't one.
    fn try_from(args: &ItemTrimArgs) -> Result<Self> {
        parse::item_id(&args.id)
    }
}

/// `clash list`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ClashListArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// Only the clashes of items of this kind
    #[arg(long, value_name = "KIND")]
    pub kind: Option<String>,
    /// Only the clashes of this item, by ID
    #[arg(long, value_name = "ID")]
    pub item: Option<String>,
    /// At most this many clashes
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
    /// Only the clashes after this position, which a list with a --limit prints as next
    #[arg(long, value_name = "POSITION")]
    pub after: Option<String>,
}

impl TryFrom<&ClashListArgs> for ClashQuery {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID or a position that isn't one.
    fn try_from(args: &ClashListArgs) -> Result<Self> {
        let mut query = ClashQuery::new();
        if let Some(kind) = &args.kind {
            query = query.kind(kind.as_str());
        }
        if let Some(item) = &args.item {
            query = query.item(parse::item_id(item)?);
        }
        if let Some(limit) = args.limit {
            query = query.limit(limit);
        }
        if let Some(position) = &args.after {
            query = query.after(parse::position(position)?);
        }
        Ok(query)
    }
}

/// `clash settle`.
#[derive(Debug, Clone, clap::Args)]
pub struct ClashSettleArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The clash, by ID, as clash list lists it
    pub clash: String,
    #[command(flatten)]
    pub value: SettledValueArgs,
}

/// The value `clash settle` writes: one of the two flags.
#[derive(Debug, Clone, clap::Args)]
#[group(required = true, multiple = false)]
pub struct SettledValueArgs {
    /// The field's value from now on, a side's or another: read as JSON when it reads as JSON, else as a string
    #[arg(long, value_name = "VALUE", allow_hyphen_values = true)]
    pub value: Option<String>,
    /// Leave the field with no value
    #[arg(long)]
    pub unset: bool,
}

/// The clash, and the value to settle it with.
impl TryFrom<&ClashSettleArgs> for (ClashId, Option<Scalar>) {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for a clash's ID that isn't one, or both a value and none.
    fn try_from(args: &ClashSettleArgs) -> Result<Self> {
        let value = match (&args.value.value, args.value.unset) {
            (Some(value), false) => Some(parse::scalar(value)),
            (None, true) => None,
            _ => {
                return Err(Error::InvalidArgument(
                    "a clash is settled with a value or unset: one of the two".into(),
                ));
            }
        };
        Ok((parse::clash_id(&args.clash)?, value))
    }
}

/// `schema show`.
#[derive(Debug, Clone, clap::Args)]
pub struct SchemaShowArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    /// The version to show, as schema list lists it; the one the database reads at without it
    #[arg(long, value_name = "VERSION")]
    pub version: Option<String>,
}

impl TryFrom<&SchemaShowArgs> for Option<VersionId> {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for a version that isn't one.
    fn try_from(args: &SchemaShowArgs) -> Result<Self> {
        args.version
            .as_deref()
            .map(|v| {
                v.parse()
                    .map_err(|e: crate::MalformedVersionId| Error::InvalidArgument(e.to_string()))
            })
            .transpose()
    }
}

/// `schema update`.
#[derive(Debug, Clone, clap::Args)]
pub struct SchemaUpdateArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// The schema change, JSON: {"kinds": {...}}, or {"lens": [...]} with an optional "parent" version
    pub file: PathBuf,
}

impl TryFrom<&SchemaUpdateArgs> for SchemaChange {
    type Error = Error;

    /// # Errors
    /// [`Error::Io`] for a file that can't be read; [`Error::MalformedSchema`] for one that isn't a schema change.
    fn try_from(args: &SchemaUpdateArgs) -> Result<Self> {
        schema_file(&args.file)
    }
}

/// The filters `event list` and `event count` take.
#[derive(Debug, Clone, Default, clap::Args)]
#[allow(
    rustdoc::broken_intra_doc_links,
    reason = "a field's doc is its --help text, printed as written: [THH:MM] is a time's syntax, no link"
)]
pub struct EventFilterArgs {
    /// Only events of this kind; repeatable, for any of them
    #[arg(long, value_name = "KIND")]
    pub kind: Vec<String>,
    /// Only the events of this item, by ID
    #[arg(long, value_name = "ID")]
    pub item: Option<String>,
    /// Only events of this actor
    #[arg(long, value_name = "ACTOR")]
    pub actor: Option<String>,
    /// Only events of this group
    #[arg(long, value_name = "GROUP")]
    pub group: Option<String>,
    /// Only events at this time or later: milliseconds or YYYY-MM-DD[THH:MM[:SS]][Z], in UTC
    #[arg(long, value_name = "TIME")]
    pub from: Option<String>,
    /// Only events before this time
    #[arg(long, value_name = "TIME")]
    pub until: Option<String>,
}

impl TryFrom<&EventFilterArgs> for EventQuery {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for an ID or a time that isn't one.
    fn try_from(args: &EventFilterArgs) -> Result<Self> {
        let mut query = EventQuery::new();
        for kind in &args.kind {
            query = query.kind(kind);
        }
        if let Some(item) = &args.item {
            query = query.item(parse::item_id(item)?);
        }
        if let Some(actor) = &args.actor {
            query = query.actor(actor);
        }
        if let Some(group) = &args.group {
            query = query.group(group);
        }
        if let Some(from) = &args.from {
            query = query.from(parse::time(from)?);
        }
        if let Some(until) = &args.until {
            query = query.until(parse::time(until)?);
        }
        Ok(query)
    }
}

/// `event list`.
#[derive(Debug, Clone, clap::Args)]
pub struct EventListArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    #[command(flatten)]
    pub filters: EventFilterArgs,
    /// The newest first
    #[arg(long)]
    pub newest_first: bool,
    /// At most this many events
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
    /// Only the events after this position, which a list with a --limit prints as next; in the same order
    #[arg(long, value_name = "POSITION")]
    pub after: Option<String>,
}

impl TryFrom<&EventListArgs> for EventQuery {
    type Error = Error;

    /// # Errors
    /// As for [`EventFilterArgs`]; [`Error::InvalidArgument`] for a position that isn't one.
    fn try_from(args: &EventListArgs) -> Result<Self> {
        let mut query = EventQuery::try_from(&args.filters)?;
        if args.newest_first {
            query = query.newest_first();
        }
        if let Some(limit) = args.limit {
            query = query.limit(limit);
        }
        if let Some(position) = &args.after {
            query = query.after(parse::position(position)?);
        }
        Ok(query)
    }
}

/// `event count`.
#[derive(Debug, Clone, clap::Args)]
pub struct EventCountArgs {
    #[command(flatten)]
    pub read: ReadArgs,
    #[command(flatten)]
    pub filters: EventFilterArgs,
    /// The buckets' width: 1d, 1h, 15m; each starts at a multiple of it since the Unix epoch
    #[arg(long, value_name = "DURATION")]
    pub width: String,
    /// Count each group apart; events without a group aren't counted then
    #[arg(long)]
    pub by_group: bool,
}

impl TryFrom<&EventCountArgs> for (EventQuery, Width) {
    type Error = Error;

    /// # Errors
    /// As [`EventQuery::try_from`]; [`Error::InvalidArgument`] for a width that isn't a duration of a millisecond or
    /// more.
    fn try_from(args: &EventCountArgs) -> Result<Self> {
        let mut query = EventQuery::try_from(&args.filters)?;
        if args.by_group {
            query = query.by_group();
        }
        Ok((query, Width::try_from(parse::duration(&args.width)?)?))
    }
}

/// `sync`.
#[derive(Debug, Clone, clap::Args)]
pub struct SyncArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// Only when a sync is due by the database's schedule
    #[arg(long)]
    pub if_due: bool,
    /// The message of what it pushes, in the remote's history; never item text
    #[arg(long, value_name = "TEXT")]
    pub message: Option<String>,
}

impl From<&SyncArgs> for SyncOptions {
    fn from(args: &SyncArgs) -> Self {
        // A person who types `sync` means now
        let options = if args.if_due {
            SyncOptions::new()
        } else {
            SyncOptions::new().now()
        };
        match &args.message {
            Some(message) => options.message(message),
            None => options,
        }
    }
}

/// `log`.
#[derive(Debug, Clone, clap::Args)]
pub struct LogArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// At most this many syncs
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
    /// Only the syncs after this position, which a log with a --limit prints as next
    #[arg(long, value_name = "POSITION")]
    pub after: Option<String>,
}

impl TryFrom<&LogArgs> for LogQuery {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for a position that isn't one.
    fn try_from(args: &LogArgs) -> Result<Self> {
        let mut query = LogQuery::new();
        if let Some(limit) = args.limit {
            query = query.limit(limit);
        }
        if let Some(position) = &args.after {
            query = query.after(parse::position(position)?);
        }
        Ok(query)
    }
}

/// `changes`.
#[derive(Debug, Clone, clap::Args)]
pub struct ChangesArgs {
    #[command(flatten)]
    pub db: DbArgs,
    /// What changed after this cursor, as an earlier update gave it; every item without it
    #[arg(long, value_name = "CURSOR")]
    pub since: Option<String>,
    /// Only items of this kind; repeatable, for any of them
    #[arg(long, value_name = "KIND")]
    pub kind: Vec<String>,
    /// Go on: wait for each next change, syncing whenever a sync is due
    #[arg(long)]
    pub follow: bool,
    /// The longest to wait for something new before ending: 30s, 5m
    #[arg(long, value_name = "DURATION")]
    pub timeout: Option<String>,
}

impl TryFrom<&ChangesArgs> for ChangesQuery {
    type Error = Error;

    /// # Errors
    /// [`Error::InvalidArgument`] for a cursor or a duration that isn't one.
    fn try_from(args: &ChangesArgs) -> Result<Self> {
        let mut query = ChangesQuery::new();
        if let Some(cursor) = &args.since {
            query = query.since(
                cursor
                    .parse()
                    .map_err(|e: crate::MalformedCursor| Error::InvalidArgument(e.to_string()))?,
            );
        }
        for kind in &args.kind {
            query = query.kind(kind.as_str());
        }
        if args.follow {
            query = query.follow();
        }
        if let Some(timeout) = &args.timeout {
            query = query.timeout(parse::duration(timeout)?);
        }
        Ok(query)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod view_tests;
