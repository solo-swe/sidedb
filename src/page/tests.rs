use super::*;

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
            let position = Position::new(order, time, id);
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
    assert_eq!(position.in_order(Order::Creation).unwrap(), (Some(5), id));
    let refused = position.in_order(Order::CreationNewestFirst).unwrap_err();
    assert!(matches!(&refused, Error::InvalidArgument(why)
        if why == "a position in the order created can't continue a list in the order created:desc"));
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
