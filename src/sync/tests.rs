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
        // A code migration's refusal, which a store before format 6 logged: no longer one
        "migration",
        "migration:1",
        "migration:3:no field",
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
    ] {
        assert_eq!(refusal.to_string(), says);
    }
}
