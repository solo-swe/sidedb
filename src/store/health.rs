//! The checks of a database's health (ADR-017), over a storage opened to read only: they write nothing, and a problem is
//! a finding, never an error.

use std::collections::{BTreeMap, BTreeSet};

use super::index_plan::fingerprint::{IndexFingerprint, IndexPart};
use super::loro_document::LoroVersion;
use super::storage::{Storage, StoragePlace, StorageView};
use super::{derive, documents, versions};
use crate::changes::ChangeSource;
use crate::encoding::{LORO_VERSION, is_newer_loro};
use crate::output::{first_line, plural, utc};
use crate::query::ClashQuery;
use crate::schema::Schema;
use crate::{
    CheckSummary, Error, HealthCheck, HealthFinding, HealthReport, Item, ItemId, Kind, Result,
    Severity,
};

const OTHER_COPIES: &str = "the other replicas have its items, and so has the history sync shares";

pub(crate) fn check(database: Option<String>, place: &StoragePlace) -> HealthReport {
    let examined = place.storage_to_read().and_then(|storage| {
        let scratch = place.scratch_storage()?;
        examine(&*storage, &*scratch)
    });
    let Examination {
        mut findings,
        checks,
    } = examined.unwrap_or_else(|error| unopened(&error));
    findings.sort_by_key(|finding| (finding.severity, finding.check));
    HealthReport {
        database,
        findings,
        checks,
    }
}

#[derive(Debug, Default)]
struct Examination {
    findings: Vec<HealthFinding>,
    checks: Vec<CheckSummary>,
}

/// How far a check went.
enum CheckExtent {
    Examined(usize),
    Skipped(&'static str),
}

impl Examination {
    fn find(
        &mut self,
        severity: Severity,
        check: HealthCheck,
        message: String,
        items: Vec<ItemId>,
    ) {
        self.findings.push(HealthFinding {
            severity,
            check,
            message,
            items,
        });
    }

    /// Runs a check and records how far it went. One that can't read what it needs is an error of its own, unless the
    /// file is known to be damaged.
    fn run(&mut self, check: HealthCheck, body: impl FnOnce(&mut Self) -> Result<CheckExtent>) {
        let (examined, skipped) = match body(self) {
            Ok(CheckExtent::Examined(count)) => (count, None),
            Ok(CheckExtent::Skipped(why)) => (0, Some(why.to_owned())),
            Err(error) => {
                if !self.has_a_damaged_file() {
                    let message = format!("can't be checked: {error}");
                    self.find(Severity::Error, check, message, Vec::new());
                }
                (0, Some(error.to_string()))
            }
        };
        self.checks.push(CheckSummary {
            check,
            examined,
            skipped,
        });
    }

    fn has_a_damaged_file(&self) -> bool {
        self.findings
            .iter()
            .any(|f| (f.severity, f.check) == (Severity::Error, HealthCheck::File))
    }
}

/// What there is to say of a database that doesn't open: nothing else in it can be checked.
fn unopened(error: &Error) -> Examination {
    let (severity, check, message) = match error {
        Error::OlderStoreFormat { .. } => (Severity::Warning, HealthCheck::File, error.to_string()),
        Error::NewerStoreFormat { .. } => (
            Severity::Error,
            HealthCheck::Schema,
            format!("{error}. Upgrade sidedb"),
        ),
        _ => (
            Severity::Error,
            HealthCheck::File,
            format!("it can't be read ({error}): {OTHER_COPIES}"),
        ),
    };
    let mut examination = Examination::default();
    examination.find(severity, check, message, Vec::new());
    for each in HealthCheck::ALL {
        examination.run(each, |_| {
            Ok(if each == check {
                CheckExtent::Examined(1)
            } else {
                CheckExtent::Skipped("the file wasn't opened")
            })
        });
    }
    examination
}

fn examine(storage: &dyn Storage, scratch: &dyn Storage) -> Result<Examination> {
    let view = storage.snapshot()?;
    let view = &*view;
    let mut examination = Examination::default();
    examination.run(HealthCheck::File, |found| check_file(view, found));
    let mut schema = None;
    examination.run(HealthCheck::Schema, |found| {
        schema = Some(check_schema(view, found)?);
        Ok(CheckExtent::Examined(1))
    });
    let mut survey = None;
    examination.run(HealthCheck::Documents, |found| {
        let survey = survey.insert(DocumentSurvey::of(view)?);
        Ok(survey.report(found))
    });
    let mut has_an_index = false;
    examination.run(HealthCheck::Index, |found| {
        let Some(schema) = &schema else {
            return Ok(CheckExtent::Skipped("the schema can't be read"));
        };
        has_an_index = view.has_index_for(schema)?;
        if !has_an_index {
            let message = "it isn't there, or is of another schema version: it's rebuilt when the database is next opened";
            found.find(
                Severity::Warning,
                HealthCheck::Index,
                message.to_owned(),
                Vec::new(),
            );
            return Ok(CheckExtent::Skipped("it is to be rebuilt"));
        }
        match survey.as_ref().filter(|survey| survey.is_whole()) {
            Some(survey) => check_index(view, scratch, schema, survey, found),
            None => Ok(CheckExtent::Skipped(
                "it can't be compared with documents that can't be read",
            )),
        }
    });
    examination.run(HealthCheck::Links, |found| {
        Ok(match &survey {
            Some(survey) => check_links(survey, found),
            None => CheckExtent::Skipped("the documents can't be read"),
        })
    });
    examination.run(HealthCheck::Sync, |found| check_sync(view, found));
    examination.run(HealthCheck::Clashes, |found| {
        if has_an_index {
            check_clashes(view, found)
        } else {
            Ok(CheckExtent::Skipped(
                "they are read from the index, and it isn't known to be of the database's schema",
            ))
        }
    });
    Ok(examination)
}

fn check_file(view: &dyn StorageView, found: &mut Examination) -> Result<CheckExtent> {
    let damage = view.damage()?;
    if let Some(first) = damage.first() {
        let more = match damage.len() {
            1 => String::new(),
            count => format!(", and {} more", count - 1),
        };
        let message = format!(
            "it is damaged ({}{more}): {OTHER_COPIES}",
            first_line(first)
        );
        found.find(Severity::Error, HealthCheck::File, message, Vec::new());
    }
    Ok(CheckExtent::Examined(1))
}

fn check_schema(view: &dyn StorageView, found: &mut Examination) -> Result<Schema> {
    let mut never_written = |why: Error| {
        found.find(
            Severity::Error,
            HealthCheck::Schema,
            why.to_string(),
            Vec::new(),
        );
    };
    if let Some(newer) = view.meta("loro")?.filter(|loro| is_newer_loro(loro)) {
        never_written(Error::NewerDocumentFormat {
            found: newer,
            supported: LORO_VERSION.to_owned(),
        });
    }
    let settled = versions::settle(view, Schema::stored())?;
    if settled.unreadable > 0 {
        never_written(Error::UnreadableSchema(settled.unreadable));
    }
    Ok(settled.schema)
}

struct SurveyedItem {
    id: ItemId,
    version: LoroVersion,
    kind: Kind,
    /// None for a deleted item's.
    link_targets: Vec<ItemId>,
}

/// The documents as they were read, one after another.
#[derive(Default)]
struct DocumentSurvey {
    items: Vec<SurveyedItem>,
    /// Every item stored, those whose document doesn't read too.
    held: BTreeSet<ItemId>,
    examined: usize,
    unreadable: Vec<ItemId>,
    of_another_item: Vec<ItemId>,
    without_an_id: usize,
}

impl DocumentSurvey {
    fn of(view: &dyn StorageView) -> Result<Self> {
        let versions = view.versions()?;
        let set_aside = view.set_aside_ids()?;
        let stored = view.item_count()?;
        let mut survey = Self {
            held: versions.iter().map(|(id, _)| *id).collect(),
            examined: stored + set_aside.len(),
            without_an_id: stored.saturating_sub(versions.len()),
            ..Self::default()
        };
        for (id, version) in versions {
            if let Some(item) = survey.read(id, documents::load(view, id)) {
                let link_targets = if item.is_deleted() {
                    Vec::new()
                } else {
                    item.links().map(|(_, link)| link.target).collect()
                };
                survey.items.push(SurveyedItem {
                    id,
                    version,
                    kind: item.kind().clone(),
                    link_targets,
                });
            }
        }
        for id in set_aside {
            survey.read(id, documents::load_set_aside(view, id));
        }
        Ok(survey)
    }

    fn read(&mut self, id: ItemId, document: Result<Option<loro::LoroDoc>>) -> Option<Item> {
        let Ok(Some(document)) = document else {
            self.unreadable.push(id);
            return None;
        };
        let item = Item::read(id, &document).ok();
        if item.is_none() {
            self.of_another_item.push(id);
        }
        item
    }

    fn is_whole(&self) -> bool {
        self.items.len() == self.held.len() && self.without_an_id == 0
    }

    fn report(&self, found: &mut Examination) -> CheckExtent {
        for (items, what) in [
            (&self.unreadable, "can't be read"),
            (
                &self.of_another_item,
                "not of the item it is stored as, or of none",
            ),
        ] {
            if !items.is_empty() {
                let message = format!(
                    "{}, {what}: {OTHER_COPIES}",
                    counted(items.len(), "document")
                );
                found.find(
                    Severity::Error,
                    HealthCheck::Documents,
                    message,
                    items.clone(),
                );
            }
        }
        if self.without_an_id > 0 {
            let documents = counted(self.without_an_id, "document");
            let message = format!("{documents}, stored under an ID that isn't one: {OTHER_COPIES}");
            found.find(Severity::Error, HealthCheck::Documents, message, Vec::new());
        }
        CheckExtent::Examined(self.examined)
    }
}

fn check_index(
    view: &dyn StorageView,
    scratch: &dyn Storage,
    schema: &Schema,
    survey: &DocumentSurvey,
    found: &mut Examination,
) -> Result<CheckExtent> {
    let kept = view.fingerprints(schema)?;
    let rebuilt = rebuilt_index(view, scratch, schema, survey)?;
    let nothing = IndexFingerprint::default();
    let mut unlike = BTreeSet::new();
    let mut items = Vec::new();
    for id in kept.keys().chain(rebuilt.keys()).collect::<BTreeSet<_>>() {
        let of = |index: &BTreeMap<ItemId, IndexFingerprint>| {
            index.get(id).cloned().unwrap_or_else(|| nothing.clone())
        };
        let parts = of(&kept).parts_unlike(&of(&rebuilt));
        if !parts.is_empty() {
            items.push(*id);
            unlike.extend(parts);
        }
    }
    if !items.is_empty() {
        let parts: Vec<String> = unlike.iter().map(IndexPart::to_string).collect();
        let (count, parts) = (items.len(), parts.join(", "));
        let message = if count == 1 {
            format!("1 item differs from its document ({parts}), a defect in sidedb to report")
        } else {
            format!(
                "{count} items differ from their documents ({parts}), a defect in sidedb to report"
            )
        };
        found.find(Severity::Error, HealthCheck::Index, message, items);
    }
    Ok(CheckExtent::Examined(survey.items.len()))
}

fn rebuilt_index(
    view: &dyn StorageView,
    scratch: &dyn Storage,
    schema: &Schema,
    survey: &DocumentSurvey,
) -> Result<BTreeMap<ItemId, IndexFingerprint>> {
    let tx = scratch.begin()?;
    for SurveyedItem {
        id, version, kind, ..
    } in &survey.items
    {
        let document = view.document(*id)?.ok_or(Error::ItemNotFound(*id))?;
        tx.write_snapshot(*id, kind, version, &document.snapshot)?;
        for update in &document.updates_since {
            tx.append_update(*id, version, update)?;
        }
    }
    derive::ensure_index(&*tx, schema)?;
    tx.fingerprints(schema)
}

fn check_links(survey: &DocumentSurvey, found: &mut Examination) -> CheckExtent {
    let mut examined = 0;
    let mut dangling = 0;
    let mut holders = Vec::new();
    for item in &survey.items {
        examined += item.link_targets.len();
        let missing = item.link_targets.iter();
        let missing = missing
            .filter(|target| !survey.held.contains(target))
            .count();
        if missing > 0 {
            dangling += missing;
            holders.push(item.id);
        }
    }
    if dangling > 0 {
        let links = counted(dangling, "link");
        let holding = counted(holders.len(), "item");
        let message =
            format!("{links} to items that aren't here, which a sync may bring, held by {holding}");
        found.find(Severity::Warning, HealthCheck::Links, message, holders);
    }
    CheckExtent::Examined(examined)
}

fn check_sync(view: &dyn StorageView, found: &mut Examination) -> Result<CheckExtent> {
    let record = view.sync_record()?;
    if let Some(failure) = record.last_failure.filter(|_| record.failures_in_a_row > 0) {
        let failures = record.failures_in_a_row as usize;
        let message = format!(
            "failed {} in a row, last at {} ({}): {}",
            counted(failures, "time"),
            utc(failure.time),
            failure.kind.as_str(),
            first_line(&failure.message)
        );
        found.find(Severity::Warning, HealthCheck::Sync, message, Vec::new());
    }
    let mut refusals = BTreeMap::new();
    for row in view.log_after(0)? {
        match row.source {
            Err(refusal) => {
                refusals.insert(row.item, refusal.to_string());
            }
            Ok(ChangeSource::Pull) => {
                refusals.remove(&row.item);
            }
            Ok(_) => {}
        }
    }
    let mut items_by_reason: BTreeMap<String, Vec<ItemId>> = BTreeMap::new();
    for (item, reason) in refusals {
        items_by_reason.entry(reason).or_default().push(item);
    }
    for (reason, items) in items_by_reason {
        let documents = counted(items.len(), "document");
        let message = format!("{documents} of the remote's refused: {reason}");
        found.find(Severity::Warning, HealthCheck::Sync, message, items);
    }
    Ok(CheckExtent::Examined(1))
}

fn check_clashes(view: &dyn StorageView, found: &mut Examination) -> Result<CheckExtent> {
    let clashes = view.clashes(&ClashQuery::new(), None, None)?;
    let items: BTreeSet<ItemId> = clashes.iter().map(|clash| clash.item).collect();
    if !items.is_empty() {
        let message = format!(
            "{} with clashes to settle (sidedb clash list)",
            counted(items.len(), "item")
        );
        let items = items.into_iter().collect();
        found.find(Severity::Warning, HealthCheck::Clashes, message, items);
    }
    Ok(CheckExtent::Examined(view.item_count()?))
}

fn counted(count: usize, what: &str) -> String {
    format!("{count} {what}{}", plural(count))
}

#[cfg(test)]
pub(super) mod database_tests;
#[cfg(test)]
mod tests;
