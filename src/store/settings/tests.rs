use std::time::Duration;

use super::*;

#[test]
fn settings_read_back_what_was_written_and_a_value_that_doesnt_read_is_its_default() {
    let kept = DatabaseSettings {
        sync: SyncMode::Manual,
        policy: SyncPolicy::default()
            .every(Duration::from_secs(300))
            .after_write(Duration::from_secs(2))
            .backoff_cap(Duration::from_mins(10)),
        author_mode: AuthorMode::NameOnly,
    };
    assert_eq!(DatabaseSettings::read(&kept.text()), kept);
    assert_eq!(
        DatabaseSettings::read(&DatabaseSettings::default().text()),
        DatabaseSettings::default()
    );
    for text in [
        "not json",
        "[]",
        "{}",
        r#"{"sync":"sometimes","author":"initials"}"#,
        r#"{"every_ms":"300"}"#,
        // A policy that doesn't hold: an interval under the least allowed
        r#"{"every_ms":1}"#,
    ] {
        assert_eq!(
            DatabaseSettings::read(text),
            DatabaseSettings::default(),
            "{text}"
        );
    }
}
