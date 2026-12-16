use super::Refusal;

#[test]
fn a_refusal_reads_back_its_text_and_other_text_reads_as_none() {
    let refusals = [
        Refusal::TooLarge {
            bytes: 9_000_000,
            limit: 8_388_608,
        },
        Refusal::Corrupt,
        Refusal::WrongItem,
        Refusal::TooFarBehind,
        Refusal::Migration {
            step: 3,
            error: "no field: owner: the kind task has none".to_owned(),
        },
        Refusal::Migration {
            step: 1,
            error: String::new(),
        },
    ];
    for refusal in refusals {
        assert_eq!(
            Refusal::decode(&refusal.encode()),
            Some(refusal.clone()),
            "{refusal:?}"
        );
    }
    for wrong in [
        "",
        "unknown",
        "corrupt:1",
        "too_large",
        "too_large:1",
        "too_large:x:1",
        "too_large:1:-1",
        "migration",
        "migration:1",
        "migration:x:error",
    ] {
        assert_eq!(Refusal::decode(wrong), None, "{wrong:?}");
    }
}

#[test]
fn a_refusal_says_why_in_words() {
    for (refusal, says) in [
        (
            Refusal::TooLarge {
                bytes: 10,
                limit: 8,
            },
            "its document is 10 bytes, over the limit of 8",
        ),
        (Refusal::Corrupt, "its document is corrupt"),
        (Refusal::WrongItem, "its document holds another item"),
        (
            Refusal::TooFarBehind,
            "one side's history was trimmed past the other's changes",
        ),
        (
            Refusal::Migration {
                step: 2,
                error: "boom".to_owned(),
            },
            "the migration to version 2 failed: boom",
        ),
    ] {
        assert_eq!(refusal.to_string(), says);
    }
}
