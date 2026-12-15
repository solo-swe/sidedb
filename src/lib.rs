//! sidedb: a local-first item store, synced with Loro CRDTs over git refs.
//!
//! This release (0.0.0) is a placeholder that holds the name: it has no API yet. The design and the plan are in the
//! repository, <https://github.com/solo-swe/sidedb> (`docs/design.md`).

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_sqlite_has_fts5() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(body);
             INSERT INTO t(body) VALUES ('an item synced over git');",
        )
        .unwrap();
        let hits: i64 = db
            .query_row("SELECT count(*) FROM t WHERE t MATCH 'synced'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(hits, 1);
    }

    #[test]
    fn loro_is_pinned_at_an_exact_version() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.lines().any(|line| line.starts_with("loro = \"=")),
            "loro must stay pinned at an exact version (design §4.3)"
        );
    }
}
