use crate::{
    Change, Database, EventRule, FieldType, Item, Kind, KindSchema, LogQuery, Page, Result, Scalar,
    SchemaChange, Value,
};

pub(super) fn schema() -> SchemaChange {
    SchemaChange::first().kind(
        "task",
        KindSchema::new()
            .field("title", FieldType::Scalar)
            .field("status", FieldType::Scalar)
            .field("sprint", FieldType::Scalar)
            .index("status")
            .search("title")
            .link("depends_on", ["task"])
            .event(
                "finished",
                EventRule::new(
                    "has(item.fields.status) && item.fields.status == 'done'",
                    "1000",
                )
                .group("has(item.fields.sprint) ? item.fields.sprint : null"),
            ),
    )
}

pub(super) fn task() -> Kind {
    Kind::new("task")
}

pub(super) fn titled(title: &str) -> Change {
    Change::new().set("title", title)
}

pub(super) fn title(item: &Item) -> Option<String> {
    match item.field("title") {
        Some(Value::Scalar(Scalar::String(title))) => Some(title.clone()),
        _ => None,
    }
}

pub(super) fn titles(items: impl Iterator<Item = Result<Item>>) -> Vec<String> {
    items.map(|item| title(&item.unwrap()).unwrap()).collect()
}

pub(super) fn listed_titles(page: &Page<Item>) -> Vec<String> {
    page.entries
        .iter()
        .map(|item| title(item).unwrap())
        .collect()
}

pub(super) fn last_sync(db: &Database) -> String {
    let log = db.log(&LogQuery::new().limit(1)).unwrap();
    log.entries[0].id.clone()
}
