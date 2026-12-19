# SDB-54's spike: sidedb in a mobile app

Throwaway code, outside sidedb's workspace and CI. The findings are in
[docs/spikes/mobile.md](../../docs/spikes/mobile.md).

- `src/git.rs`: a transport through gix, with a push of its own (gix 0.91 has none).
- `src/s3.rs`: a transport to S3 or an S3-compatible store, with conditional writes.
- `src/lib.rs`: the scenarios and what they measure, and the UniFFI API an app calls.
- `src/bin/measure.rs`: runs a scenario, printing JSON lines.

It reaches sidedb's engine through `sidedb::fuzzing`, so it builds with `--cfg fuzzing` (`.cargo/config.toml`).
Cargo reads that file only from the folder it runs in: build with `sh cargo.sh build --release`, from anywhere.

## Running it

The machine is shared: the two servers take 1 CPU each, the emulator 2.

```sh
sg docker -c 'docker compose -f spikes/mobile/compose.yml up -d'     # git daemon, and RustFS for S3
sh spikes/mobile/cargo.sh build --release
spikes/mobile/target/release/measure /tmp/spike/a git git://127.0.0.1/data.git refs/sidedb/db/a basics 1000
spikes/mobile/target/release/measure /tmp/spike/b s3 http://127.0.0.1:9000 spike b/ basics 1000
```

Scenarios: `basics <items>`, `history <items> <edits> <edits per sync>`, `concurrent <items>`.

On Android:

```sh
sh spikes/mobile/android/setup.sh                        # JDK, SDK, NDK, emulator, ~10 GB in ~/.local/share/sidedb-android
sh spikes/mobile/android/build.sh                        # the .so for arm64 and x86_64, measure, the Kotlin bindings
sh spikes/mobile/android/sizes.sh                        # the library's size with each part
sg docker -c 'sh spikes/mobile/android/emulator.sh up'   # in a container: /dev/kvm through Docker
sh spikes/mobile/android/measure.sh a git git://10.0.2.2/data.git refs/sidedb/db/phone basics 1000
sg docker -c 'sh spikes/mobile/android/emulator.sh down'
sg docker -c 'docker compose -f spikes/mobile/compose.yml down -v'
```

Android's command-line tools collect usage metrics unless told not to; the emulator runs with `-no-metrics`.
