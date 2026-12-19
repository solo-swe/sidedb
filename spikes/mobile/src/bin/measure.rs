//! Runs one scenario and prints its measurements as JSON lines: on Linux, or on an Android emulator through
//! `adb shell` (`android/measure.sh` builds, pushes and runs it).
//!
//! measure <folder> git <url> <data ref> <scenario> [numbers...]
//! measure <folder> s3 <endpoint> <bucket> <prefix> <scenario> [numbers...]
//!
//! Scenarios: `basics <items>`, `history <items> <edits> <per sync>`, `concurrent <items>`. For S3 the keys come from
//! `SPIKE_S3_ACCESS_KEY` and `SPIKE_S3_SECRET_KEY` (the local store's by default); for HTTPS git, a token from
//! `SPIKE_GIT_TOKEN`.

use std::process::ExitCode;

#[cfg(feature = "git")]
use sidedb_mobile_spike::GitLocation;
#[cfg(feature = "s3")]
use sidedb_mobile_spike::S3Location;
use sidedb_mobile_spike::{Scenario, SharedHome, run_scenario};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("measure: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let usage = || {
        "usage: measure <folder> git <url> <ref> | s3 <endpoint> <bucket> <prefix>, then a scenario"
            .to_owned()
    };
    let folder = args.first().ok_or_else(usage)?;
    let (remote, rest) = match args.get(1).map(String::as_str) {
        #[cfg(feature = "git")]
        Some("git") => {
            let token = std::env::var("SPIKE_GIT_TOKEN").ok();
            let remote = SharedHome::Git {
                location: GitLocation {
                    url: args.get(2).ok_or_else(usage)?.clone(),
                    data_ref: args.get(3).ok_or_else(usage)?.clone(),
                    username: token.as_ref().map(|_| "x-access-token".to_owned()),
                    token,
                    shallow: false,
                },
            };
            (remote, &args[4..])
        }
        #[cfg(feature = "s3")]
        Some("s3") => {
            let remote = SharedHome::S3 {
                location: S3Location {
                    endpoint: args.get(2).ok_or_else(usage)?.clone(),
                    region: "us-east-1".to_owned(),
                    bucket: args.get(3).ok_or_else(usage)?.clone(),
                    prefix: args.get(4).ok_or_else(usage)?.clone(),
                    access_key: std::env::var("SPIKE_S3_ACCESS_KEY")
                        .unwrap_or_else(|_| "sidedb".to_owned()),
                    secret_key: std::env::var("SPIKE_S3_SECRET_KEY")
                        .unwrap_or_else(|_| "sidedb-spike".to_owned()),
                },
            };
            (remote, &args[5..])
        }
        _ => return Err(usage()),
    };
    let number = |i: usize| -> Result<u32, String> {
        rest.get(i)
            .ok_or_else(usage)?
            .parse()
            .map_err(|e| format!("{}: {e}", rest[i]))
    };
    let scenario = match rest.first().map(String::as_str) {
        Some("basics") => Scenario::Basics { items: number(1)? },
        Some("history") => Scenario::History {
            items: number(1)?,
            edits: number(2)?,
            per_sync: number(3)?,
        },
        Some("concurrent") => Scenario::Concurrent { items: number(1)? },
        _ => return Err(usage()),
    };
    for measurement in run_scenario(folder.clone(), scenario, remote).map_err(|e| e.to_string())? {
        println!(
            "{}",
            serde_json::to_string(&measurement).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}
