# sidedb-cli

The `sidedb` command, for stores written by the [sidedb](https://crates.io/crates/sidedb) library.

```sh
cargo install sidedb-cli
sidedb export --json items.sqlite > items.json
```

`sidedb export --json` prints every item of a store as JSON: its fields, links and a summary of its history. It opens
the file read-only and changes nothing in it. The format is in [sidedb's docs](https://docs.rs/sidedb).

Apache-2.0.
