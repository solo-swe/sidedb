use super::{LIST_DIFF_CELLS, Step, align, list_ops};
use crate::Scalar;
use crate::change::FieldOp;

fn s(v: &str) -> Scalar {
    Scalar::from(v)
}

/// The list `ops` make of `current`
fn applied(current: &[Scalar], ops: &[FieldOp]) -> Vec<Scalar> {
    let mut list = current.to_vec();
    for op in ops {
        match op {
            FieldOp::ListInsert(_, at, value) => list.insert(*at, value.clone()),
            FieldOp::ListDelete(_, at) => {
                list.remove(*at);
            }
            other => panic!("not a list op: {other:?}"),
        }
    }
    list
}

#[test]
fn a_list_is_set_back_by_the_fewest_deletes_and_inserts() {
    let cases: [(&[&str], &[&str], usize); 10] = [
        (&[], &[], 0),
        (&["a"], &[], 1),
        (&[], &["a"], 1),
        (&["a", "b", "c"], &["a", "b", "c"], 0),
        (&["a", "b", "c"], &["a", "c"], 1),
        (&["a", "c"], &["a", "b", "c"], 1),
        (&["a", "b"], &["b", "a"], 2),
        (&["x", "a", "y"], &["a"], 2),
        (&["a", "b", "c", "d"], &["d", "c", "b", "a"], 6),
        (&["a", "a", "b"], &["a", "b", "b"], 2),
    ];
    for (past, current, count) in cases {
        let past: Vec<Scalar> = past.iter().copied().map(s).collect();
        let current: Vec<Scalar> = current.iter().copied().map(s).collect();
        let mut ops = Vec::new();
        list_ops("notes", &past, &current, &mut ops);
        assert_eq!(applied(&current, &ops), past, "{past:?} from {current:?}");
        assert_eq!(ops.len(), count, "{past:?} from {current:?}: {ops:?}");
    }
}

#[test]
fn a_list_too_long_to_diff_is_replaced_between_its_common_ends() {
    // Two lists with nothing in common, just past the table's size
    let side = 1 + LIST_DIFF_CELLS.isqrt();
    let int = |n: usize| i64::try_from(n).unwrap();
    let past: Vec<Scalar> = (0..side).map(|n| Scalar::Int(int(n))).collect();
    let current: Vec<Scalar> = (0..side).map(|n| Scalar::Int(-int(n) - 1)).collect();
    let steps = align(&past, &current);
    assert_eq!(steps.len(), 2 * side);
    assert!(steps[..side].iter().all(|s| *s == Step::Delete));
    let mut ops = Vec::new();
    list_ops("notes", &past, &current, &mut ops);
    assert_eq!(applied(&current, &ops), past);
}
