//! A list of items read a page at a time (ADR-009): every order and size, what changes between two pages, and what is
//! refused.

use std::collections::HashMap;
use std::time::Duration;

use super::author_tests::{T, ada, create, item, store_by, unstamped_document};
use super::*;
use crate::Order;

const ORDERS: [Order; 5] = [
    Order::Id,
    Order::Creation,
    Order::CreationNewestFirst,
    Order::LastUpdate,
    Order::LastUpdateNewestFirst,
];

/// Every page of `query`, `size` items each, from its start.
fn pages(store: &Store, query: &Query, size: u32) -> Vec<Vec<ItemId>> {
    let query = query.clone().limit(size);
    let mut page = store.list(&query).unwrap();
    let mut pages = Vec::new();
    loop {
        pages.push(page.entries);
        let Some(next) = page.next else {
            return pages;
        };
        page = store.list(&query.clone().after(next)).unwrap();
    }
}

/// An item written before sidedb recorded who and when, or one that claims to be created at `created`.
fn merge_unstamped(store: &mut Store, created: Option<i64>) -> ItemId {
    let id = ItemId::generate();
    let created = created.map(|at| HashMap::from([("at".to_owned(), LoroValue::I64(at))]).into());
    store
        .merge(id, &unstamped_document(id, "old", created))
        .unwrap()
        .unwrap();
    id
}

/// Items created and updated at times that differ, that are equal, and that are missing, one of them negative; one
/// deleted
fn store_of_many() -> Store {
    let (mut store, clock) = store_by(Some(ada()));
    let mut ids = Vec::new();
    for n in 0..9 {
        ids.push(create(&mut store, &format!("task {n}")));
        // Three at each time
        if n % 3 == 2 {
            clock.advance(Duration::from_secs(1));
        }
        if n % 4 == 0 {
            merge_unstamped(&mut store, None);
        }
    }
    merge_unstamped(&mut store, Some(-5));
    for n in [4, 0, 7] {
        store.put(Change::update(ids[n]).set("done", true)).unwrap();
        clock.advance(Duration::from_secs(1));
    }
    store.put(Change::update(ids[5]).delete()).unwrap();
    store
}

/// What a list in `order` is, sorted here from the items: those with a time first, ties by ID.
fn sorted(store: &Store, mut ids: Vec<ItemId>, order: &Order) -> Vec<ItemId> {
    let time = |id: ItemId| match order {
        Order::Id => None,
        Order::Creation | Order::CreationNewestFirst => item(store, id).created_at(),
        Order::LastUpdate | Order::LastUpdateNewestFirst => item(store, id).last_updated_at(),
        Order::By(_) => panic!("by fields: order_tests"),
    };
    ids.sort_by_key(|id| (time(*id), *id));
    if matches!(
        order,
        Order::CreationNewestFirst | Order::LastUpdateNewestFirst
    ) {
        ids.reverse();
    }
    // Stable: each part stays in its order
    ids.sort_by_key(|id| *order != Order::Id && time(*id).is_none());
    ids
}

#[test]
fn the_pages_of_every_order_and_size_are_the_list() {
    let store = store_of_many();
    let queries = [
        Query::kind("task"),
        Query::all(),
        Query::kind("task").with_deleted(),
        Query::kind("task").created_by("Ada"),
        Query::kind("task").created_between(T, T + 1_001),
        Query::kind("review"),
    ];
    for query in queries {
        for order in ORDERS {
            let query = query.clone().order(order.clone());
            let listed = store.query(&query).unwrap();
            assert_eq!(listed, sorted(&store, listed.clone(), &order), "{query:?}");
            for size in 1..=u32::try_from(listed.len()).unwrap() + 1 {
                let pages = pages(&store, &query, size);
                assert_eq!(pages.concat(), listed, "{size} of {query:?}");
                // Full but for the last, which is never empty unless the list is
                let (last, full) = pages.split_last().unwrap();
                assert!(full.iter().all(|page| page.len() == size as usize));
                assert_eq!(last.is_empty(), listed.is_empty());
            }
        }
    }
}

#[test]
fn a_list_its_ids_and_its_count_go_on_from_a_position() {
    let store = store_of_many();
    for order in ORDERS {
        let query = Query::kind("task").order(order.clone());
        let listed = store.query(&query).unwrap();
        assert_eq!(store.count(&query).unwrap(), listed.len());
        for read in 1..listed.len() {
            let limit = u32::try_from(read).unwrap();
            let next = store
                .list(&query.clone().limit(limit))
                .unwrap()
                .next
                .unwrap();
            let rest = query.clone().after(next);
            assert_eq!(store.query(&rest).unwrap(), listed[read..], "{order:?}");
            assert_eq!(store.count(&rest).unwrap(), listed.len() - read);
            // Without a limit the page is the rest of the list
            let page = store.list(&rest).unwrap();
            assert_eq!((&page.entries[..], page.next), (&listed[read..], None));
            assert_eq!(store.count(&rest.clone().limit(0)).unwrap(), 0);
            for limit in [1, 4, 99] {
                let few = rest.clone().limit(limit);
                let want = &listed[read..listed.len().min(read + limit as usize)];
                assert_eq!(store.query(&few).unwrap(), want);
                assert_eq!(store.count(&few).unwrap(), want.len());
            }
        }
    }
}

/// Four items created and updated a second apart, and the page of the first two in `order`.
fn half_read(order: Order) -> (Store, Vec<ItemId>, Query) {
    let (mut store, clock) = store_by(Some(ada()));
    for n in 0..4 {
        create(&mut store, &format!("task {n}"));
        clock.advance(Duration::from_secs(1));
    }
    let query = Query::kind("task").order(order).limit(2);
    let listed = store.query(&query.clone().limit(4)).unwrap();
    let page = store.list(&query).unwrap();
    assert_eq!(page.entries, listed[..2]);
    (store, listed, query.after(page.next.unwrap()))
}

#[test]
fn an_item_edited_between_two_pages_is_read_as_its_order_says() {
    for order in ORDERS {
        let edited = |n: usize| {
            let (mut store, listed, rest) = half_read(order.clone());
            store
                .put(Change::update(listed[n]).set("done", true))
                .unwrap();
            let after = store.query(&rest.limit(9)).unwrap();
            (listed, after)
        };
        // One already read
        let (listed, after) = edited(0);
        let mut want = listed[2..].to_vec();
        if order == Order::LastUpdate {
            want.push(listed[0]);
        }
        assert_eq!(after, want, "{order:?}");
        // One not yet read
        let (listed, after) = edited(2);
        let want = match order {
            Order::LastUpdate => vec![listed[3], listed[2]],
            Order::LastUpdateNewestFirst => vec![listed[3]],
            _ => listed[2..].to_vec(),
        };
        assert_eq!(after, want, "{order:?}");
    }
}

#[test]
fn an_item_that_arrives_between_two_pages_is_read_when_it_sorts_after_the_position() {
    for order in ORDERS {
        let (mut store, listed, rest) = half_read(order.clone());
        // Synced in, created before all the others elsewhere, and one just created here
        let early = merge_unstamped(&mut store, Some(5));
        let late = create(&mut store, "late");
        let mut want = listed[2..].to_vec();
        match order {
            // Its ID is a newer one, whatever time it claims
            Order::Id => want.extend([early, late]),
            Order::Creation => want.push(late),
            // The early one records no update: with those that record none, last both ways
            Order::LastUpdate => want.extend([late, early]),
            _ => want.push(early),
        }
        assert_eq!(store.query(&rest.limit(9)).unwrap(), want, "{order:?}");
    }
}

#[test]
fn an_item_deleted_between_two_pages_is_left_out_and_its_position_still_marks_its_place() {
    for order in [Order::Id, Order::Creation, Order::CreationNewestFirst] {
        let (mut store, listed, rest) = half_read(order);
        // The position's own item, and one not yet read
        for n in [1, 2] {
            store.put(Change::update(listed[n]).delete()).unwrap();
        }
        let page = store.list(&rest).unwrap();
        assert_eq!((page.entries, page.next), (vec![listed[3]], None));
    }
}

#[test]
fn a_position_goes_on_with_other_filters_and_not_in_another_order() {
    for order in ORDERS {
        let (store, listed, _) = half_read(order.clone());
        let query = Query::kind("task").order(order.clone()).limit(2);
        let next = store.list(&query).unwrap().next.unwrap();
        let others = Query::all().order(order.clone()).created_by("Ada");
        assert_eq!(
            store.query(&others.after(next.clone())).unwrap(),
            listed[2..]
        );
        for other in ORDERS.into_iter().filter(|other| *other != order) {
            let query = Query::kind("task").order(other.clone()).after(next.clone());
            let refused = [
                store.query(&query).map(drop),
                store.list(&query).map(drop),
                store.count(&query).map(drop),
                // What nothing can match too
                store.query(&query.clone().is_in("done", [])).map(drop),
            ];
            for refused in refused {
                assert!(
                    matches!(refused, Err(Error::InvalidArgument(_))),
                    "{order:?} in {other:?}: {refused:?}"
                );
            }
        }
    }
}

#[test]
fn a_page_of_no_items_is_refused_and_one_nothing_matches_is_the_last() {
    let store = store_of_many();
    assert!(matches!(
        store.list(&Query::all().limit(0)),
        Err(Error::InvalidArgument(why)) if why.contains("limit is at least 1")
    ));
    for order in ORDERS {
        let nothing = Query::kind("task").is_in("done", []).order(order).limit(5);
        let page = store.list(&nothing).unwrap();
        assert_eq!((page.entries, page.next), (vec![], None));
        assert_eq!(store.count(&nothing).unwrap(), 0);
    }
    let whole = store.list(&Query::all().limit(u32::MAX)).unwrap();
    assert_eq!(whole.entries, store.query(&Query::all()).unwrap());
    assert_eq!(whole.next, None);
}
