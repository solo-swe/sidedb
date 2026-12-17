use super::*;

fn ada() -> Author {
    Author::new("Ada Lovelace").email("ada@example.com")
}

#[test]
fn an_author_reads_as_git_writes_one() {
    assert_eq!(ada().to_string(), "Ada Lovelace <ada@example.com>");
    assert_eq!(Author::new("Ada").to_string(), "Ada");
    // An empty email is none
    assert_eq!(Author::new("Ada").email(""), Author::new("Ada"));
}

#[test]
fn a_name_and_an_email_are_cut_at_their_limit() {
    let long = "é".repeat(MAX_CHARS + 10);
    let author = Author::new(long.clone()).email(long);
    assert_eq!(author.name.chars().count(), MAX_CHARS);
    assert_eq!(author.email.unwrap().chars().count(), MAX_CHARS);
    let at = "x".repeat(MAX_CHARS);
    assert_eq!(Author::new(at.clone()).name, at);
}

#[test]
fn a_stamp_reads_back_from_its_message_line_with_the_applications_message_after() {
    let stamps = [
        Stamp {
            author: Some(ada()),
            at: 1_765_843_200_123,
        },
        Stamp {
            author: Some(Author::new("Ada \"the\" first\nline")),
            at: -5,
        },
        Stamp {
            author: None,
            at: 0,
        },
    ];
    for stamp in stamps {
        for own in [None, Some(""), Some("add the task"), Some("two\nlines")] {
            let message = stamp.message(own);
            assert_eq!(
                Stamp::of_message(&message),
                (Some(stamp.clone()), own),
                "{message:?}"
            );
        }
    }
    assert_eq!(
        ada_at(7).message(Some("x")),
        "sidedb:by {\"at\":7,\"email\":\"ada@example.com\",\"name\":\"Ada Lovelace\"}\nx"
    );
}

fn ada_at(at: i64) -> Stamp {
    Stamp {
        author: Some(ada()),
        at,
    }
}

#[test]
fn a_message_sidedb_didnt_start_is_the_applications_whole() {
    let cases = [
        "plain",
        "",
        "sidedb:by",
        "sidedb:by ",
        "sidedb:by not json\nx",
        "sidedb:by [1]",
        "sidedb:by {}",
        "sidedb:by {\"at\":\"7\"}",
        "sidedb:by {\"at\":1.5}",
        "sidedb:by {\"at\":18446744073709551615}",
        "sidedb:by{\"at\":7}",
        " sidedb:by {\"at\":7}",
    ];
    for message in cases {
        assert_eq!(
            Stamp::of_message(message),
            (None, Some(message)),
            "{message:?}"
        );
    }
}

#[test]
fn a_stamp_line_takes_what_reads_and_leaves_the_rest() {
    let cases: [(&str, Option<Author>); 6] = [
        ("{\"at\":7}", None),
        ("{\"at\":7,\"email\":\"a@b\"}", None),
        ("{\"at\":7,\"name\":3}", None),
        (
            "{\"at\":7,\"name\":\"Ada\",\"email\":4}",
            Some(Author::new("Ada")),
        ),
        (
            "{\"at\":7,\"name\":\"Ada\",\"email\":\"a@b\",\"later\":true}",
            Some(Author::new("Ada").email("a@b")),
        ),
        (
            "{\"at\":7,\"name\":\"Ada\",\"email\":\"\"}",
            Some(Author::new("Ada")),
        ),
    ];
    for (json, author) in cases {
        let message = format!("sidedb:by {json}");
        assert_eq!(
            Stamp::of_message(&message),
            (Some(Stamp { author, at: 7 }), None),
            "{json}"
        );
    }
    // Over the limit, cut
    let long = format!("{{\"at\":7,\"name\":\"{}\"}}", "n".repeat(MAX_CHARS * 2));
    let (stamp, _) = Stamp::of_message(&format!("sidedb:by {long}"));
    assert_eq!(stamp.unwrap().author.unwrap().name.len(), MAX_CHARS);
}

#[test]
fn a_stamp_reads_back_from_the_documents_value() {
    for stamp in [
        ada_at(9),
        Stamp {
            author: Some(Author::new("Ada")),
            at: 9,
        },
        Stamp {
            author: None,
            at: i64::MIN,
        },
    ] {
        assert_eq!(Stamp::of_value(&stamp.value()), Some(stamp));
    }
}

#[test]
fn a_documents_value_that_doesnt_read_is_no_stamp_and_a_part_that_doesnt_is_left_out() {
    let map = |entries: Vec<(&str, LoroValue)>| -> LoroValue {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<std::collections::HashMap<_, _>>()
            .into()
    };
    for value in [
        LoroValue::I64(7),
        LoroValue::from("at"),
        map(vec![]),
        map(vec![("at", LoroValue::Double(7.0))]),
        map(vec![
            ("at", LoroValue::from("7")),
            ("name", LoroValue::from("Ada")),
        ]),
    ] {
        assert_eq!(Stamp::of_value(&value), None, "{value:?}");
    }
    assert_eq!(
        Stamp::of_value(&map(vec![
            ("at", LoroValue::I64(7)),
            ("name", LoroValue::I64(1)),
            ("email", LoroValue::from("a@b")),
        ])),
        Some(Stamp {
            author: None,
            at: 7
        })
    );
    assert_eq!(
        Stamp::of_value(&map(vec![
            ("at", LoroValue::I64(7)),
            ("name", LoroValue::from("Ada")),
            ("email", LoroValue::Bool(true)),
        ])),
        Some(Stamp {
            author: Some(Author::new("Ada")),
            at: 7
        })
    );
}
