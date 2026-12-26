use super::*;
use crate::SearchQuery;

const ID: &str = "01a29fad-95a6-762b-9f6d-9bec3ecf1b9b";

#[test]
fn a_position_is_written_and_read_back_as_text_in_every_order() {
    let id: ItemId = ID.parse().unwrap();
    for (order, name) in [
        (Order::Creation, "created"),
        (Order::CreationNewestFirst, "created:desc"),
        (Order::LastUpdate, "last-updated"),
        (Order::LastUpdateNewestFirst, "last-updated:desc"),
    ] {
        for (time, written) in [
            (Some(1_765_843_200_000), "1765843200000"),
            (Some(0), "0"),
            (Some(-5), "-5"),
            (Some(i64::MIN), "-9223372036854775808"),
            (Some(i64::MAX), "9223372036854775807"),
            (None, "none"),
        ] {
            let position = Position::new(order.clone(), time, id);
            let text = position.to_string();
            assert_eq!(text, format!("{name}.{written}.{ID}"));
            assert_eq!(text.parse(), Ok(position));
        }
    }
    let by_id = Position::new(Order::Id, None, id);
    assert_eq!(by_id.to_string(), format!("id.{ID}"));
    assert_eq!(by_id.to_string().parse(), Ok(by_id));
}

#[test]
fn a_position_by_fields_is_written_and_read_back_with_its_values() {
    let id: ItemId = ID.parse().unwrap();
    let keys = vec![
        SortKey::descending("ready"),
        "a.b,c:desc".into(),
        "n".into(),
        "x".into(),
        "y".into(),
    ];
    let order = Order::By(keys);
    let values = vec![
        IndexValue::Integer(-1),
        IndexValue::Text("S.3, é".into()),
        IndexValue::Nothing,
        IndexValue::Real(2.5_f64.to_bits()),
        IndexValue::Compound,
    ];
    let place = SortPlace::Fields(values.clone());
    let position = Position::of_item(&order, &place, id);
    let text = position.to_string();
    assert_eq!(
        text,
        format!(
            "by.ready:desc,a%2Eb%2Cc%3Adesc,n,x,y.i-1,sS%2E3%2C%20%C3%A9,-,r4004000000000000,c.{ID}"
        )
    );
    assert_eq!(text.parse(), Ok(position.clone()));
    assert_eq!(position.in_fields(&order).unwrap(), (&values[..], id));

    // Another direction is another order, and so is a time's
    for other in [
        Order::by(["ready", "a.b,c:desc", "n", "x", "y"]),
        Order::Creation,
    ] {
        let refused = position.in_fields(&other).unwrap_err();
        assert!(
            matches!(&refused, Error::InvalidArgument(why)
                if why.starts_with("a position in a list of items in the order ready:desc,a.b,c:desc:asc,n,x,y can't")),
            "{refused}"
        );
    }
    let by_id = Position::new(Order::Id, None, id);
    assert!(by_id.in_fields(&order).is_err());
    assert_eq!(by_id.in_fields(&Order::Id).unwrap(), (&[][..], id));

    for text in [
        "by".to_owned(),
        format!("by.{ID}"),
        format!("by.n.{ID}"),
        format!("by.n..{ID}"),
        format!("by.n,m.i1.{ID}"),
        format!("by.n.i1,i2.{ID}"),
        format!("by.n.i+1.{ID}"),
        format!("by.n.i.{ID}"),
        format!("by.n.x1.{ID}"),
        format!("by.n.-1.{ID}"),
        format!("by.n.r1.{ID}"),
        format!("by.n.s%zz.{ID}"),
        format!("by.a b.i1.{ID}"),
        format!("by.%zz.i1.{ID}"),
        "by.n.i1.x".to_owned(),
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn a_position_among_a_fields_values_is_written_and_read_back() {
    for (value, written) in [
        (IndexValue::Text("ui.kit".into()), "sui%2Ekit"),
        (IndexValue::Integer(3), "i3"),
        (IndexValue::Nothing, "-"),
    ] {
        let position = Position::of_value("a.label", value.clone());
        let text = position.to_string();
        assert_eq!(text, format!("value.a%2Elabel.{written}"));
        assert_eq!(text.parse(), Ok(position.clone()));
        assert_eq!(position.in_values("a.label").unwrap(), &value);
        let refused = position.in_values("label").unwrap_err();
        assert!(matches!(&refused, Error::InvalidArgument(why)
            if why == "a position in a list of the values of a.label can't continue a list of the values of label"));
    }
    let by_id = Position::new(Order::Id, None, ID.parse().unwrap());
    assert!(by_id.in_values("label").is_err());
    for text in [
        "value",
        "value.label",
        "value.label.",
        "value.label.x",
        "value.a b.i1",
        "value.%zz.i1",
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn text_that_isnt_a_position_is_refused() {
    for text in [
        String::new(),
        ID.to_owned(),
        "id".to_owned(),
        "id.".to_owned(),
        "id.x".to_owned(),
        format!("title.{ID}"),
        format!("ID.{ID}"),
        // An order by time has a time, and one by ID none
        format!("created.{ID}"),
        format!("id.5.{ID}"),
        format!("created..{ID}"),
        format!("created.x.{ID}"),
        "created.5.".to_owned(),
        format!("created.9223372036854775808.{ID}"),
        // One text for each position
        format!("created.+5.{ID}"),
        format!("created.05.{ID}"),
        format!("created.-0.{ID}"),
        format!("id.{}", ID.to_uppercase()),
        format!("id.{}", ID.replace('-', "")),
        format!(" id.{ID}"),
        format!("id.{ID}\n"),
        format!("id.{ID}.5"),
        // A cursor's shape
        format!("{ID}.5"),
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
    assert_eq!(
        MalformedPosition.to_string(),
        "not a position: one is the text a page's `next` gave"
    );
}

#[test]
fn a_position_marks_a_place_in_its_own_order_alone() {
    let id: ItemId = ID.parse().unwrap();
    let position = Position::new(Order::Creation, Some(5), id);
    assert_eq!(position.in_order(&Order::Creation).unwrap(), (Some(5), id));
    let refused = position.in_order(&Order::CreationNewestFirst).unwrap_err();
    assert!(matches!(&refused, Error::InvalidArgument(why)
        if why == "a position in a list of items in the order created can't continue a list of items in the order created:desc"));
}

fn event(time: i64, nth: u32) -> EventPlace {
    EventPlace {
        time,
        item: ID.parse().unwrap(),
        nth: NonZeroU32::new(nth).unwrap(),
    }
}

#[test]
fn an_events_position_is_written_and_read_back_as_text_both_ways() {
    for (newest_first, name) in [(false, "event"), (true, "event:desc")] {
        for (time, nth) in [(0, 1), (-5, 2), (i64::MIN, u32::MAX), (i64::MAX, 1)] {
            let position = Position::of_event(newest_first, event(time, nth));
            let text = position.to_string();
            assert_eq!(text, format!("{name}.{time}.{ID}.{nth}"));
            assert_eq!(text.parse(), Ok(position));
        }
    }
    for text in [
        "event".to_owned(),
        "event.5".to_owned(),
        format!("event.{ID}"),
        format!("event.5.{ID}"),
        format!("event.5.{ID}."),
        // Counted from 1
        format!("event.5.{ID}.0"),
        format!("event.5.{ID}.-1"),
        format!("event.5.{ID}.01"),
        format!("event.5.{ID}.4294967296"),
        format!("event.5.{ID}.1.1"),
        format!("event.none.{ID}.1"),
        format!("event.+5.{ID}.1"),
        "event.5.x.1".to_owned(),
        format!("event:asc.5.{ID}.1"),
        format!("events.5.{ID}.1"),
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn an_events_position_and_an_items_are_refused_in_each_others_lists() {
    let item = Position::new(Order::Creation, Some(5), ID.parse().unwrap());
    let oldest_first = Position::of_event(false, event(5, 1));
    assert_eq!(oldest_first.in_events(false).unwrap(), event(5, 1));
    let events = "a position in a list of events, oldest first can't continue a list of";
    for (refused, want) in [
        (
            item.in_events(false).unwrap_err(),
            "a position in a list of items in the order created can't continue a list of events, oldest first"
                .to_owned(),
        ),
        (
            oldest_first.in_order(&Order::Creation).unwrap_err(),
            format!("{events} items in the order created"),
        ),
        (
            oldest_first.in_events(true).unwrap_err(),
            format!("{events} events, newest first"),
        ),
    ] {
        assert!(matches!(&refused, Error::InvalidArgument(why) if *why == want), "{refused:?}");
    }
}

#[test]
fn a_searchs_position_is_a_count_good_for_its_own_text_and_kind_alone() {
    let read = |n| NonZeroU32::new(n).unwrap();
    let loro = SearchQuery::new("loro");
    let tasks = loro.clone().kind("task");
    // The hash is written as it is on every machine: a position is good in any copy
    for (query, hashed) in [(&loro, &b"loro"[..]), (&tasks, b"task\0loro")] {
        for n in [1, 20, u32::MAX] {
            let position = Position::of_match(query, read(n));
            let text = position.to_string();
            assert_eq!(text, format!("search.{:016x}.{n}", fnv1a(hashed)));
            assert_eq!(text.parse(), Ok(position.clone()));
            // Whatever the next page's limit
            let next = query.clone().limit(7);
            assert_eq!(position.in_search(&next).unwrap(), read(n));
        }
    }
    let position = Position::of_match(&loro, read(20));
    let item = Position::new(Order::Creation, Some(5), ID.parse().unwrap());
    let another = "a position in a list of a search's matches can't continue a list of another search's matches";
    let of_tasks = Position::of_match(&tasks, read(20));
    for (refused, want) in [
        (
            position.in_search(&SearchQuery::new("loro ")).map(drop),
            another,
        ),
        (position.in_search(&tasks).map(drop), another),
        (of_tasks.in_search(&loro).map(drop), another),
        (
            of_tasks.in_search(&loro.clone().kind("note")).map(drop),
            another,
        ),
        (
            item.in_search(&loro).map(drop),
            "a position in a list of items in the order created can't continue a list of a search's matches",
        ),
        (
            position.in_order(&Order::Creation).map(drop),
            "a position in a list of a search's matches can't continue a list of items in the order created",
        ),
        (
            position.in_events(false).map(drop),
            "a position in a list of a search's matches can't continue a list of events, oldest first",
        ),
    ] {
        assert!(
            matches!(&refused, Err(Error::InvalidArgument(why)) if why == want),
            "{refused:?}"
        );
    }
    for text in [
        "search",
        "search.5",
        "search.00000000000000ff",
        "search.00000000000000ff.",
        "search.00000000000000ff.0",
        "search.00000000000000ff.-1",
        "search.00000000000000ff.05",
        "search.00000000000000ff.4294967296",
        "search.00000000000000ff.5.5",
        "search.00000000000000FF.5",
        "search.ff.5",
        "search.+0000000000000ff.5",
        "search.100000000000000ff.5",
        "search.loro.5",
        "search:desc.00000000000000ff.5",
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn a_revisions_position_is_good_for_its_own_item_and_order_alone() {
    let item: ItemId = ID.parse().unwrap();
    for (newest_first, name) in [(false, "history"), (true, "history:desc")] {
        for (lamport, peer) in [(0, 0), (7, 12), (u32::MAX, u64::MAX)] {
            let revision = RevisionPlace { lamport, peer };
            let position = Position::of_revision(newest_first, item, revision);
            let text = position.to_string();
            assert_eq!(text, format!("{name}.{lamport}.{peer}.{ID}"));
            assert_eq!(text.parse(), Ok(position.clone()));
            assert_eq!(position.in_history(item, newest_first).unwrap(), revision);
        }
    }
    let revision = RevisionPlace {
        lamport: 7,
        peer: 12,
    };
    let oldest_first = Position::of_revision(false, item, revision);
    let own = "a position in a list of an item's revisions, oldest first can't continue a list of";
    for (refused, want) in [
        (
            oldest_first.in_history(ItemId::generate(), false).map(drop),
            format!("{own} another item's revisions"),
        ),
        (
            oldest_first.in_history(item, true).map(drop),
            format!("{own} an item's revisions, newest first"),
        ),
        (
            oldest_first.in_log().map(drop),
            format!("{own} a database's syncs"),
        ),
        (
            oldest_first.in_order(&Order::Id).map(drop),
            format!("{own} items in the order id"),
        ),
    ] {
        assert!(
            matches!(&refused, Err(Error::InvalidArgument(why)) if *why == want),
            "{refused:?}"
        );
    }
    for text in [
        "history".to_owned(),
        format!("history.{ID}"),
        format!("history.7.{ID}"),
        "history.7.12".to_owned(),
        "history.7.12.x".to_owned(),
        format!("history.4294967296.12.{ID}"),
        format!("history.7.18446744073709551616.{ID}"),
        format!("history.-7.12.{ID}"),
        format!("history.07.12.{ID}"),
        format!("history.7.+12.{ID}"),
        format!("history.7.12.{ID}.1"),
        format!("history:asc.7.12.{ID}"),
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn a_syncs_position_is_its_whole_id_and_nothing_git_could_read_otherwise() {
    for id in ["c1".repeat(20), "0f".repeat(32)] {
        let position = Position::of_sync(&id);
        assert_eq!(position.to_string(), format!("log.{id}"));
        assert_eq!(position.to_string().parse(), Ok(position.clone()));
        assert_eq!(position.in_log().unwrap(), id);
    }
    let item = Position::new(Order::Id, None, ID.parse().unwrap());
    let refused = Position::of_sync(&"c1".repeat(20)).in_order(&Order::Id);
    assert!(matches!(refused, Err(Error::InvalidArgument(why))
        if why == "a position in a list of a database's syncs can't continue a list of items in the order id"));
    assert!(matches!(item.in_log(), Err(Error::InvalidArgument(why))
        if why == "a position in a list of items in the order id can't continue a list of a database's syncs"));
    for id in [
        String::new(),
        "c1c1c1c1".to_owned(),
        "c1".repeat(19) + "c",
        "c1".repeat(21),
        "C1".repeat(20),
        "g1".repeat(20),
        "main".to_owned(),
        format!("--output={}", "a".repeat(31)),
        format!("{}^{{}}", "a".repeat(37)),
        format!("{}..{}", "a".repeat(19), "b".repeat(19)),
    ] {
        let text = format!("log.{id}");
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn a_clashs_position_is_its_item_and_field_good_for_a_list_of_clashes_alone() {
    let item: ItemId = ID.parse().unwrap();
    for (field, written) in [("title", "title"), ("a.b ", "a%2Eb%20"), ("", "")] {
        let position = Position::of_clash(item, field);
        assert_eq!(position.to_string(), format!("clash.{ID}.{written}"));
        assert_eq!(position.to_string().parse(), Ok(position.clone()));
        assert_eq!(position.in_clashes().unwrap(), (item, field));
    }
    let clash = Position::of_clash(item, "title");
    assert!(matches!(clash.in_log(), Err(Error::InvalidArgument(why))
        if why == "a position in a list of clashes can't continue a list of a database's syncs"));
    let by_id = Position::new(Order::Id, None, item);
    assert!(
        matches!(by_id.in_clashes(), Err(Error::InvalidArgument(why))
        if why == "a position in a list of items in the order id can't continue a list of clashes")
    );
    for text in [
        "clash".to_owned(),
        format!("clash.{ID}"),
        "clash.x.title".to_owned(),
        format!("clash.{ID}.a.b"),
        format!("clash.{ID}.a b"),
        format!("clash.{ID}.%2e"),
        format!("clash.{ID}.%"),
        format!("clash:desc.{ID}.title"),
    ] {
        assert_eq!(text.parse::<Position>(), Err(MalformedPosition), "{text:?}");
    }
}

#[test]
fn a_page_is_json_with_its_next_position_as_text_or_null() {
    let next = Position::new(Order::Creation, Some(5), ID.parse().unwrap());
    let page = |next| Page {
        entries: vec![1, 2],
        next,
    };
    assert_eq!(
        serde_json::to_string(&page(Some(next))).unwrap(),
        format!(r#"{{"entries":[1,2],"next":"created.5.{ID}"}}"#)
    );
    assert_eq!(
        serde_json::to_string(&page(None)).unwrap(),
        r#"{"entries":[1,2],"next":null}"#
    );
}
