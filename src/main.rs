//! `sidedb export --json <store file>`: every item of a store as JSON on stdout (design §4.4), read without its
//! application's schema and without changing the file.

use std::io::Write;
use std::process::ExitCode;

const USAGE: &str = "usage: sidedb export --json <store file>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [command, format, path] = args.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if command != "export" || format != "--json" {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let exported = sidedb::Store::open_read_only(path).and_then(|store| {
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        store.export(&mut out)?;
        out.flush()?;
        Ok(())
    });
    match exported {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sidedb: {path}: {e}");
            ExitCode::FAILURE
        }
    }
}
