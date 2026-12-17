# Changelog

What each release of sidedb and sidedb-cli changed. Before 1.0, a release may break the API and the data an earlier one
wrote (the design's §4.3); each break is named here under **Breaking**.

## Unreleased

### Breaking
- **An event's `what` is now `subject`**: `Event::subject`, `EventRule::subject`, `"subject"` in a schema's JSON and in
  `sidedb export --json --derived`. There is no alias: a schema version that names `what` doesn't read. A database
  whose schema has one opens read-only, as one whose schema a later sidedb wrote (`Error::NewerSchema` on a write).
  The index is rebuilt from the documents at the first open.

### Added
- **An event's group:** `EventRule::group` (an expression) and `Event::group` (a hook's), indexed. `EventQuery::group`
  narrows any event query to one group, and `Store::event_counts_by_group` counts every group's events in time buckets
  at once. The export's events have a `"group"` key.

### Fixed
- `Store::event_counts` with a width past half of `i64`'s range, or times near its earliest, failed with a SQLite
  type error: the bucket overflowed. A bucket that would start before the earliest `i64` now starts there.
