//! The encoding policy (design §4.3): Loro's docs promise no 1.x reads what a later 1.x wrote, so a store, local or
//! remote, records the Loro version that wrote it, and a sidedb whose Loro is older reads it but never writes it.

/// The Loro version this sidedb writes with: `loro` is pinned at it exactly.
pub(crate) const LORO_VERSION: &str = loro::LORO_VERSION;

/// Whether `found`, a Loro version a store records, is later than this sidedb's. A version that doesn't parse as
/// `major.minor.patch` counts as later: the store is read, never written.
pub(crate) fn is_newer_loro(found: &str) -> bool {
    match (parse(found), parse(LORO_VERSION)) {
        (Some(found), Some(ours)) => found > ours,
        _ => true,
    }
}

/// `major.minor.patch`, with any pre-release or build suffix left out of the comparison.
fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let parsed = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_or_unreadable_loro_version_is_newer() {
        let (major, minor, patch) = parse(LORO_VERSION).unwrap();
        let cases = [
            (LORO_VERSION.to_owned(), false),
            (format!("{major}.{minor}.{}", patch + 1), true),
            (format!("{major}.{}.0", minor + 1), true),
            (format!("{}.0.0", major + 1), true),
            (format!("{major}.{minor}.{patch}-beta.1"), false),
            ("0.1.0".to_owned(), false),
            ("1".to_owned(), true),
            ("1.2".to_owned(), true),
            ("1.2.3.4".to_owned(), true),
            ("one.two.three".to_owned(), true),
            (String::new(), true),
        ];
        for (found, newer) in cases {
            assert_eq!(is_newer_loro(&found), newer, "{found:?}");
        }
    }
}
