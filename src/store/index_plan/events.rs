//! Where a list of events starts.

use crate::{EventQuery, ItemId};

/// The row a page of events starts after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EventStart {
    pub(crate) time: i64,
    pub(crate) item: ItemId,
    pub(crate) seq: i64,
}

/// The query with one bound where the list starts, the position's or the window's, whichever is further on: given both,
/// SQLite may seek to the window's and read every event up to the position.
pub(crate) fn with_one_start(
    query: &EventQuery,
    after: Option<EventStart>,
) -> (EventQuery, Option<EventStart>) {
    let after = after.filter(|start| {
        if query.newest_first {
            query.until.is_none_or(|until| start.time < until)
        } else {
            query.from.is_none_or(|from| start.time >= from)
        }
    });
    let mut query = query.clone();
    if after.is_some() {
        if query.newest_first {
            query.until = None;
        } else {
            query.from = None;
        }
    }
    (query, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_starts_at_its_position_or_at_its_window_whichever_is_further_on() {
        let oldest = EventQuery::new().from(10).until(100);
        let newest = oldest.clone().newest_first();
        let item = ItemId::generate();
        // (the query, the position's time, whether the page starts there, the window left)
        for (query, time, at_the_position, window) in [
            (&oldest, 9, false, (Some(10), Some(100))),
            (&oldest, 10, true, (None, Some(100))),
            (&oldest, 100, true, (None, Some(100))),
            (&newest, 100, false, (Some(10), Some(100))),
            (&newest, 99, true, (Some(10), None)),
            (&newest, 9, true, (Some(10), None)),
            (&EventQuery::new(), i64::MIN, true, (None, None)),
            (
                &EventQuery::new().newest_first(),
                i64::MAX,
                true,
                (None, None),
            ),
        ] {
            let start = EventStart { time, item, seq: 7 };
            let (left, after) = with_one_start(query, Some(start));
            assert_eq!(after, at_the_position.then_some(start), "{query:?} {time}");
            assert_eq!((left.from, left.until), window, "{query:?} {time}");
        }
        for query in [&oldest, &newest] {
            let (left, after) = with_one_start(query, None);
            assert_eq!((left.from, left.until), (Some(10), Some(100)));
            assert_eq!(after, None);
        }
    }
}
