use super::*;
use crate::{Error, Position};

const BY_TIME: [Order; 4] = [
    Order::Creation,
    Order::CreationNewestFirst,
    Order::LastUpdate,
    Order::LastUpdateNewestFirst,
];

#[test]
fn a_list_by_id_is_one_section_from_its_position() {
    let id = ItemId::generate();
    let query = Query::kind("task");
    assert_eq!(
        listed_sections(&query).unwrap(),
        [Section::ById { after: None }]
    );
    let after = query.after(Position::new(Order::Id, None, id));
    assert_eq!(
        listed_sections(&after).unwrap(),
        [Section::ById { after: Some(id) }]
    );
}

#[test]
fn a_list_by_time_reads_the_items_with_one_and_then_those_without_from_its_position() {
    let id = ItemId::generate();
    let without_time = Section::WithoutTime { after: None };
    for order in BY_TIME {
        let query = Query::all().order(order.clone());
        let after = |time| {
            let position = Position::new(order.clone(), time, id);
            listed_sections(&query.clone().after(position)).unwrap()
        };
        assert_eq!(
            listed_sections(&query).unwrap(),
            [Section::WithTime { after: None }, without_time]
        );
        assert_eq!(
            after(Some(-5)),
            [
                Section::WithTime {
                    after: Some((-5, id))
                },
                without_time
            ]
        );
        assert_eq!(after(None), [Section::WithoutTime { after: Some(id) }]);
    }
}

#[test]
fn a_position_of_another_order_is_refused() {
    let position = Position::new(Order::Creation, Some(1), ItemId::generate());
    for order in [Order::Id, Order::CreationNewestFirst, Order::LastUpdate] {
        let query = Query::all().order(order).after(position.clone());
        for sections in [listed_sections(&query), counted_sections(&query)] {
            assert!(matches!(sections, Err(Error::InvalidArgument(_))));
        }
    }
}

#[test]
fn a_count_of_every_item_is_one_section_and_one_of_a_page_is_the_pages() {
    let id = ItemId::generate();
    for order in BY_TIME {
        let query = Query::all().order(order.clone());
        assert_eq!(
            counted_sections(&query).unwrap(),
            [Section::ById { after: None }]
        );
        let position = Position::new(order, Some(5), id);
        for page in [query.clone().limit(3), query.clone().after(position)] {
            assert_eq!(
                counted_sections(&page).unwrap(),
                listed_sections(&page).unwrap()
            );
        }
    }
}
