//! What the `sidedb` command prints a method's result as (ADR-006 §1): `Display` for one line (a list's entries), its
//! alternate form `{:#}` for one value in full (`show`), and `Serialize` for `--json`. The impls of the types that
//! derive neither are here.
//!
//! Text another replica wrote (a message, an author, a field's value, a name) comes from a remote (design §5): it is
//! printed with its control characters escaped, so it can't drive the terminal or forge a line.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use serde::ser::{Serialize, SerializeStruct, Serializer};

use crate::{
    AuthorMode, CheckSummary, Clash, DatabaseRevision, DatabaseSummary, Edge, Event, HealthCheck,
    HealthFinding, HealthReport, History, Item, ItemId, ItemRevision, LinkId, RevertReport, Scalar,
    SchemaDescription, SchemaVersion, Severity, SyncMode, SyncReport, SyncSchedule, SyncStatus,
    Value,
};
use crate::{DatabaseInfo, DatabaseStatus, EventCount, Update, ValueCount};

impl Display for DatabaseSummary {
    /// `name`, then its items; for a deleted database, that it is and how many items a restore brings back; for one
    /// the remote shares that the repository hasn't synced, that it hasn't.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let name = escaped(&self.name);
        if self.deleted {
            write!(f, "{name}\tdeleted\t{} to restore", items(self.restorable))
        } else if self.kept {
            write!(f, "{name}\t{}", items(self.items))
        } else {
            write!(f, "{name}\tshared, not synced yet")
        }
    }
}

impl Display for DatabaseStatus {
    /// The name, then its syncing: when it last synced, its failure since, when it syncs next, and whether writes wait.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}\t", escaped(&self.name))?;
        sync_state(f, self.schedule, &self.status)
    }
}

/// When it last synced; its failure since, if any (when, how many in a row, and the first line of what was said: git's
/// stderr is a remote's text too); when it syncs next; and whether it has writes no sync shared. Separated by tabs.
fn sync_state(f: &mut Formatter<'_>, schedule: SyncSchedule, status: &SyncStatus) -> fmt::Result {
    match status.last_success {
        Some(at) => write!(f, "synced {}", utc(at))?,
        None => f.write_str("never synced")?,
    }
    let failure = status.last_failure.as_ref().filter(|failure| {
        status
            .last_success
            .is_none_or(|success| failure.time > success)
    });
    if let Some(failure) = failure {
        write!(
            f,
            "\tfailed {} ({} in a row): {}",
            utc(failure.time),
            status.failures,
            escaped(first_line(&failure.message))
        )?;
    }
    match (schedule, status.next_due) {
        (SyncSchedule::WhenDue, Some(due)) => write!(f, "\tnext sync {}", utc(due))?,
        (SyncSchedule::WhenDue, None) => f.write_str("\tsyncs when due")?,
        (SyncSchedule::WhenAsked, _) => f.write_str("\tsyncs when asked (sidedb sync)")?,
        (SyncSchedule::Never, _) => f.write_str("\tcan't sync (sidedb sync says why)")?,
    }
    if status.pending_writes {
        f.write_str("\twrites not shared yet")?;
    }
    Ok(())
}

impl Display for DatabaseInfo {
    /// Its summary's line; in full (`{:#}`), a line for each of its name, items, replica, schema version, settings and
    /// syncing.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if !f.alternate() {
            return self.summary.fmt(f);
        }
        let summary = &self.summary;
        writeln!(f, "name: {}", escaped(&summary.name))?;
        if summary.deleted {
            writeln!(f, "deleted: {} to restore", items(summary.restorable))?;
        } else {
            writeln!(f, "items: {}", summary.items)?;
        }
        writeln!(f, "replica: {}", self.replica)?;
        match &self.schema_version {
            Some(version) => writeln!(f, "schema version: {version}")?,
            None if self.unreadable_schema_versions > 0 => {
                writeln!(f, "schema version: none this sidedb can read")?;
            }
            None => writeln!(f, "schema version: none yet")?,
        }
        if self.unreadable_schema_versions > 0 {
            writeln!(
                f,
                "writes: refused, {} schema version(s) this sidedb can't read (a later sidedb's, or from before a format change)",
                self.unreadable_schema_versions
            )?;
        }
        match self.sync {
            SyncMode::Scheduled => writeln!(
                f,
                "sync: scheduled, every {}, {} after a write, backing off up to {}",
                duration(self.policy.every),
                duration(self.policy.after_write),
                duration(self.policy.backoff_cap)
            )?,
            SyncMode::Manual => writeln!(f, "sync: manual, only when asked (sidedb sync)")?,
        }
        let recorded = match self.author_mode {
            AuthorMode::Full => "name and email",
            AuthorMode::NameOnly => "name only",
        };
        writeln!(f, "author mode: writes record the author's {recorded}")?;
        f.write_str("status: ")?;
        sync_state(f, self.status.schedule, &self.status.status)
    }
}

impl Display for SyncReport {
    /// What it took in and pushed out, the clashes it found, what it left for the next sync and what it refused.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} in, {} out",
            items(self.pulled.len()),
            items(self.pushed.len())
        )?;
        match self.clashes.len() {
            0 => {}
            1 => f.write_str("; 1 new clash to settle (sidedb clash list)")?,
            clashes => write!(f, "; {clashes} new clashes to settle (sidedb clash list)")?,
        }
        if !self.deferred.is_empty() {
            write!(f, "; {} left for its next sync", items(self.deferred.len()))?;
        }
        if !self.refused.is_empty() {
            write!(f, "; {} refused", items(self.refused.len()))?;
        }
        Ok(())
    }
}

impl Display for RevertReport {
    /// How many items it set back, deleted, brought back, left alone and refused; `nothing to set back` when none.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = [
            (self.changed.len(), "set back"),
            (self.deleted.len(), "deleted, created since"),
            (self.imported.len(), "brought back"),
            (self.unchanged.len(), "already as they were"),
            (
                self.unknown_kind.len(),
                "of a kind the schema doesn't have, left alone",
            ),
            (self.refused.len(), "refused"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{} {what}", items(count)))
        .collect();
        if parts.is_empty() {
            f.write_str("nothing to set back")
        } else {
            f.write_str(&parts.join("; "))
        }
    }
}

impl Display for Item {
    /// Its ID, its kind (and that it is deleted), and its scalar fields as `name=value`, each value in JSON. In full
    /// (`{:#}`), a line for each of what it records: who wrote it when, every field, its links and its derived fields.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            return self.fmt_full(f);
        }
        write!(f, "{}\t{}", self.id(), escaped(self.kind().as_str()))?;
        if self.is_deleted() {
            f.write_str(" (deleted)")?;
        }
        f.write_str("\t")?;
        let scalars = self.fields().filter_map(|(name, value)| match value {
            Value::Scalar(scalar) => Some((name, scalar)),
            _ => None,
        });
        for (n, (name, scalar)) in scalars.enumerate() {
            if n > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{}={}", escaped(name), json(scalar))?;
        }
        Ok(())
    }
}

impl Item {
    fn fmt_full(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "id: {}\nkind: {}",
            self.id(),
            escaped(self.kind().as_str())
        )?;
        if self.is_deleted() {
            f.write_str("\ndeleted: yes")?;
        }
        write!(f, "\nversion: {}", self.version())?;
        match self.schema_version() {
            Some(version) => write!(f, "\nschema version: {version}")?,
            None => f.write_str("\nschema version: none recorded")?,
        }
        for (what, at, by) in [
            ("created", self.created_at(), self.created_by()),
            (
                "last updated",
                self.last_updated_at(),
                self.last_updated_by(),
            ),
        ] {
            write!(f, "\n{what}: {}", at.map_or_else(|| "-".to_owned(), utc))?;
            if let Some(author) = by {
                write!(f, " by {}", escaped(&author.to_string()))?;
            }
        }
        if self.fields().next().is_some() {
            f.write_str("\nfields:")?;
            for (name, value) in self.fields() {
                write!(f, "\n  {}: {}", escaped(name), json(value))?;
            }
        }
        if self.links().next().is_some() {
            f.write_str("\nlinks:")?;
            for (id, link) in self.links() {
                write!(f, "\n  {id}\t{}\t{}", escaped(&link.rel), link.target)?;
                if !link.attrs.is_empty() {
                    write!(f, "\t{}", json(&link.attrs))?;
                }
            }
        }
        if self.derived_fields().next().is_some() {
            f.write_str("\nderived:")?;
            for (name, value) in self.derived_fields() {
                write!(f, "\n  {}: {}", escaped(name), json(value))?;
            }
        }
        Ok(())
    }
}

impl Display for Edge {
    /// The link's ID, its relation, the item holding it and its target.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}\t{}\t{}\t{}",
            self.link,
            escaped(&self.rel),
            self.from,
            self.to
        )
    }
}

impl Display for History {
    /// How many revisions, whether more follow them, and whether a trim dropped older ones; in full (`{:#}`), a line
    /// per revision, in the order they were asked for.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if !f.alternate() {
            let count = self.revisions.entries.len();
            write!(f, "{count} revision{}", plural(count))?;
            if self.revisions.next.is_some() {
                f.write_str(" and more")?;
            }
            return if self.trimmed {
                f.write_str(", trimmed")
            } else {
                Ok(())
            };
        }
        let mut first = true;
        if self.trimmed {
            f.write_str("(trimmed: its earliest changes are merged into its state)")?;
            first = false;
        }
        for revision in &self.revisions.entries {
            if !first {
                f.write_str("\n")?;
            }
            first = false;
            revision.fmt(f)?;
        }
        Ok(())
    }
}

impl Display for ItemRevision {
    /// Its ID (what `item revert --to` takes), its time, who wrote it, the fields it changed and its message's first
    /// line; `-` for what it doesn't record, `?` for fields a trim left unknown.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let changed = match self.changed.as_deref() {
            Some([]) => "-".to_owned(),
            Some(fields) => fields.join(", "),
            None => "?".to_owned(),
        };
        write!(
            f,
            "{}\t{}\t{}\t{}\t{}",
            self.id,
            self.time.map_or_else(|| "-".to_owned(), utc),
            self.author
                .as_ref()
                .map_or_else(|| "-".to_owned(), |author| escaped(&author.to_string())),
            escaped(&changed),
            escaped(self.message.as_deref().map(first_line).unwrap_or_default())
        )
    }
}

impl Display for SchemaVersion {
    /// Its ID, the version it comes from (`first` for the one that declares the kinds), and `head` for one no version
    /// comes from.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}\t", self.id)?;
        match &self.parent {
            Some(parent) => write!(f, "from {parent}")?,
            None => f.write_str("first")?,
        }
        if self.head {
            f.write_str("\thead")?;
        }
        Ok(())
    }
}

impl Display for SchemaDescription {
    /// Its version and its kinds' names; in full (`{:#}`), its kinds as a schema file, the JSON `schema update` and
    /// `db create --schema` read.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            let json =
                serde_json::to_string_pretty(&self.first_schema()).map_err(|_| fmt::Error)?;
            return f.write_str(&json);
        }
        match &self.version {
            Some(version) => write!(f, "{version}\t")?,
            None => f.write_str("none\t")?,
        }
        let kinds: Vec<String> = self.kinds().map(escaped).collect();
        f.write_str(&kinds.join(", "))
    }
}

impl Display for Event {
    /// Its time, kind, actor and group (`-` for none), and subject.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let or_dash =
            |text: &Option<String>| text.as_deref().map_or_else(|| "-".to_owned(), escaped);
        write!(
            f,
            "{}\t{}\t{}\t{}\t{}",
            utc(self.time),
            escaped(&self.kind),
            or_dash(&self.actor),
            or_dash(&self.group),
            escaped(&self.subject)
        )
    }
}

impl Display for EventCount {
    /// The bucket's start, its group when counted by group, and the count.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}\t", utc(self.bucket))?;
        if !self.group.is_empty() {
            write!(f, "{}\t", escaped(&self.group))?;
        }
        write!(f, "{}", self.count)
    }
}

impl Display for ValueCount {
    /// The value as JSON, so a string is told from a number, `none` for nothing; then the count.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let value = self.value.as_ref().map_or_else(|| "none".to_owned(), json);
        write!(f, "{value}\t{}", self.count)
    }
}

impl Display for DatabaseRevision {
    /// Its ID, its time, who synced it (`unknown` for a clone with no git user), how many items it changed and its
    /// message's first line.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}\t{}\t{}\t{}\t{}",
            escaped(&self.id),
            utc(self.time),
            self.author.as_ref().map_or_else(
                || "unknown".to_owned(),
                |author| escaped(&author.to_string())
            ),
            items(self.items.len()),
            escaped(first_line(&self.message))
        )
    }
}

impl Display for Clash {
    /// Its ID (what `clash settle` takes), the item, the field and the value kept; then each side: its value, who wrote it
    /// and when, `-` for what the write doesn't record.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let value =
            |value: &Option<Scalar>| value.as_ref().map_or_else(|| "unset".to_owned(), json);
        write!(
            f,
            "{}\t{}\t{}\tkept {}",
            self.id,
            self.item,
            escaped(&self.field),
            value(&self.kept)
        )?;
        for side in &self.sides {
            let author = side.author.as_ref();
            write!(
                f,
                "\t{} by {} at {}",
                value(&side.value),
                author.map_or_else(|| "-".to_owned(), |author| escaped(&author.to_string())),
                side.time.map_or_else(|| "-".to_owned(), utc)
            )?;
        }
        Ok(())
    }
}

impl Display for Update {
    /// Its cursor, what it is, and what it says: an item's line, how many unsettled clashes it has and of which fields
    /// (`clash list --item` lists them), a refusal's reason, a failure's message.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}\t", self.cursor())?;
        match self {
            Self::Reset { .. } => f.write_str("reset"),
            Self::Item { item, sources, .. } => {
                if sources.is_empty() {
                    f.write_str("item")?;
                } else {
                    let sources: Vec<&str> = sources.iter().map(|s| s.as_str()).collect();
                    f.write_str(&sources.join(","))?;
                }
                write!(f, "\t{item}")
            }
            Self::Removed { id, .. } => write!(f, "removed\t{id}"),
            Self::Clashes { item, clashes, .. } => {
                write!(f, "clashes\t{item}\t{} to settle", clashes.len())?;
                clashes
                    .iter()
                    .try_for_each(|clash| write!(f, "\t{}", escaped(&clash.field)))
            }
            Self::Refused { refused, .. } => {
                write!(f, "refused\t{}\t{}", refused.item, refused.reason)
            }
            Self::SyncFailed { failure, .. } => write!(
                f,
                "sync failed\t{}\t{}",
                utc(failure.time),
                escaped(first_line(&failure.message))
            ),
            Self::SyncRecovered { time, .. } => write!(f, "sync recovered\t{}", utc(*time)),
        }
    }
}

/// The most items a finding's line names.
const NAMED_ITEMS: usize = 5;

impl Display for HealthReport {
    /// The database, and whether it is sound; a line for each finding; one for what was checked; and one for each reason
    /// checks didn't run.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.database {
            Some(name) => write!(f, "{}: ", escaped(name))?,
            None => f.write_str("(a database whose name can't be read): ")?,
        }
        let (errors, warnings) = (
            self.count_of(Severity::Error),
            self.count_of(Severity::Warning),
        );
        if errors == 0 {
            f.write_str("sound")?;
        } else {
            write!(f, "{errors} error{}", plural(errors))?;
        }
        if warnings > 0 {
            write!(f, ", {warnings} warning{}", plural(warnings))?;
        }
        for finding in &self.findings {
            write!(f, "\n  {finding}")?;
        }
        let examined: Vec<String> = self
            .checks
            .iter()
            .filter(|summary| summary.skipped.is_none())
            .map(ToString::to_string)
            .collect();
        write!(f, "\n  checked  {}", examined.join(", "))?;
        let mut skipped: Vec<(&str, Vec<&str>)> = Vec::new();
        for summary in &self.checks {
            let Some(why) = summary.skipped.as_deref() else {
                continue;
            };
            let check = summary.check.as_str();
            match skipped.iter_mut().find(|(reason, _)| *reason == why) {
                Some((_, checks)) => checks.push(check),
                None => skipped.push((why, vec![check])),
            }
        }
        for (why, checks) in skipped {
            write!(f, "\n  skipped  {}: {}", checks.join(", "), escaped(why))?;
        }
        Ok(())
    }
}

impl Display for HealthFinding {
    /// Its severity, its check and its message, then its first items and how many more there are.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(
            f,
            "{severity:<9}{:<11}{}",
            self.check.as_str(),
            escaped(&self.message)
        )?;
        if self.items.is_empty() {
            return Ok(());
        }
        let named: Vec<String> = self
            .items
            .iter()
            .take(NAMED_ITEMS)
            .map(ToString::to_string)
            .collect();
        write!(f, ": {}", named.join(", "))?;
        match self.items.len() - named.len() {
            0 => Ok(()),
            more => write!(f, " and {} more", grouped(more)),
        }
    }
}

impl Display for CheckSummary {
    /// The check, and how much it looked at when that says something.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let count = grouped(self.examined);
        let plural = plural(self.examined);
        match self.check {
            HealthCheck::Documents => write!(f, "{count} document{plural}"),
            HealthCheck::Index if self.examined == 1 => write!(f, "{count} item's index"),
            HealthCheck::Index => write!(f, "{count} items' index"),
            HealthCheck::Links => write!(f, "{count} link{plural}"),
            check => f.write_str(check.as_str()),
        }
    }
}

/// With `sound`, whether there is no error.
impl Serialize for HealthReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut report = serializer.serialize_struct("HealthReport", 4)?;
        report.serialize_field("database", &self.database)?;
        report.serialize_field("sound", &self.is_sound())?;
        report.serialize_field("findings", &self.findings)?;
        report.serialize_field("checks", &self.checks)?;
        report.end()
    }
}

/// JSON's values: a float that isn't finite is `null`, as JSON has no other.
impl Serialize for Scalar {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Int(i) => serializer.serialize_i64(*i),
            Self::Float(x) => number(*x, serializer),
            Self::String(text) => serializer.serialize_str(text),
            Self::List(entries) => serializer.collect_seq(entries),
            Self::Map(entries) => serializer.collect_map(entries),
        }
    }
}

/// As its shape is: a text a string, a list an array, a counter a number.
impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Scalar(scalar) => scalar.serialize(serializer),
            Self::Text(text) => serializer.serialize_str(text),
            Self::List(entries) => serializer.collect_seq(entries),
            Self::Counter(count) => number(*count, serializer),
        }
    }
}

fn number<S: Serializer>(x: f64, serializer: S) -> Result<S::Ok, S::Error> {
    if x.is_finite() {
        serializer.serialize_f64(x)
    } else {
        serializer.serialize_unit()
    }
}

/// The item as the export format has it (design §4.4): `id`, `kind`, `deleted`, `version`, `schema_version`, who created
/// it and last updated it and when, its `fields` by name, its `links`, and its `derived` fields by name.
impl Serialize for Item {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut item = serializer.serialize_struct("Item", 12)?;
        item.serialize_field("id", &self.id())?;
        item.serialize_field("kind", self.kind())?;
        item.serialize_field("deleted", &self.is_deleted())?;
        item.serialize_field("version", self.version())?;
        item.serialize_field("schema_version", &self.schema_version())?;
        item.serialize_field("created_by", &self.created_by())?;
        item.serialize_field("created_at", &self.created_at())?;
        item.serialize_field("last_updated_by", &self.last_updated_by())?;
        item.serialize_field("last_updated_at", &self.last_updated_at())?;
        item.serialize_field("fields", &FieldMap(self))?;
        item.serialize_field("links", &LinkList(self))?;
        item.serialize_field("derived", &DerivedFieldMap(self))?;
        item.end()
    }
}

/// An item's fields, by name.
struct FieldMap<'a>(&'a Item);

impl Serialize for FieldMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.fields())
    }
}

/// An item's derived fields, by name.
struct DerivedFieldMap<'a>(&'a Item);

impl Serialize for DerivedFieldMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.derived_fields())
    }
}

/// An item's links, each with its ID.
struct LinkList<'a>(&'a Item);

impl Serialize for LinkList<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.links().map(|(id, link)| LinkEntry {
            id,
            rel: &link.rel,
            target: link.target,
            attrs: &link.attrs,
        }))
    }
}

#[derive(serde::Serialize)]
struct LinkEntry<'a> {
    id: LinkId,
    rel: &'a str,
    target: ItemId,
    attrs: &'a BTreeMap<String, Scalar>,
}

/// A count of items, as a person reads it.
fn items(count: usize) -> String {
    format!("{count} item{}", plural(count))
}

pub(crate) fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

pub(crate) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// A count with a comma between its thousands.
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (n, digit) in digits.chars().enumerate() {
        if n > 0 && (digits.len() - n).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// A value as JSON, on one line, its control characters escaped: JSON leaves DEL and the C1 controls as they are.
fn json(value: &impl Serialize) -> String {
    escaped(&serde_json::to_string(value).unwrap_or_default())
}

/// Text from a remote, its control characters (a newline, a tab, an escape) written as Rust escapes.
pub(crate) fn escaped(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// A duration as the command reads one (`cli`): in its largest unit that divides it, `d`, `h`, `m`, `s` or `ms`.
pub(crate) fn duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    for (unit, size) in [
        ("d", 86_400_000),
        ("h", 3_600_000),
        ("m", 60_000),
        ("s", 1000),
    ] {
        if millis >= size && millis.is_multiple_of(size) {
            return format!("{}{unit}", millis / size);
        }
    }
    format!("{millis}ms")
}

/// A time in milliseconds since the Unix epoch, as `YYYY-MM-DD HH:MM:SS UTC`: the civil date by Howard Hinnant's
/// algorithm, so no date library is needed.
pub(crate) fn utc(millis: i64) -> String {
    let seconds = millis.div_euclid(1000);
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// The date `days` after 1970-01-01, as year, month and day.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests;
