//! A scripted git for the git module's unit tests: each test lists the commands it expects, in order, with git's
//! answers. Object reads and writes are answered from a store of objects in memory. Real git is in `tests/git_*.rs`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::{Git, GitOutput, fnv1a};

/// What git answers one command.
pub(super) enum Answer {
    /// Succeeds, printing this.
    Prints(Vec<u8>),
    /// Fails, printing this on stderr.
    Fails(&'static str),
    /// Doesn't start.
    Unstartable,
    /// Answered from the objects: `hash-object` writes them, `cat-file` reads them.
    Objects,
}

pub(super) fn prints(text: &str) -> Answer {
    Answer::Prints(text.as_bytes().to_vec())
}

/// `git ls-tree -r -z`'s listing of these paths and objects.
pub(super) fn tree(entries: &[(&str, &str)]) -> Answer {
    let mut out = Vec::new();
    for (path, id) in entries {
        out.extend(format!("100644 blob {id}\t{path}\0").bytes());
    }
    Answer::Prints(out)
}

/// A command as the code under test ran it.
#[derive(Debug, Clone)]
pub(super) struct Call {
    pub(super) args: Vec<String>,
    pub(super) input: Option<Vec<u8>>,
    pub(super) env: Vec<(String, std::ffi::OsString)>,
}

#[derive(Default)]
struct Script {
    expected: VecDeque<(Vec<String>, Answer)>,
    calls: Vec<Call>,
    objects: HashMap<String, Vec<u8>>,
}

#[derive(Clone, Default)]
pub(super) struct ScriptedGit(Arc<Mutex<Script>>);

impl std::fmt::Debug for ScriptedGit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptedGit")
    }
}

/// A made-up object ID for `bytes`: 40 hex digits, the same for the same bytes.
pub(super) fn oid(bytes: &[u8]) -> String {
    format!("{:016x}{:024x}", fnv1a(bytes), bytes.len())
}

impl ScriptedGit {
    pub(super) fn expect(&self, args: &[&str], answer: Answer) {
        let args = args.iter().map(|a| (*a).to_owned()).collect();
        self.0.lock().unwrap().expected.push_back((args, answer));
    }

    /// Adds an object git has; its ID.
    pub(super) fn object(&self, bytes: &[u8]) -> String {
        let id = oid(bytes);
        self.0
            .lock()
            .unwrap()
            .objects
            .insert(id.clone(), bytes.to_vec());
        id
    }

    pub(super) fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap().calls.clone()
    }

    /// The last call that ran `git <first>`.
    pub(super) fn last(&self, first: &str) -> Call {
        self.calls()
            .into_iter()
            .rev()
            .find(|call| call.args[0] == first)
            .unwrap_or_else(|| panic!("no git {first}"))
    }

    pub(super) fn assert_done(&self) {
        let script = self.0.lock().unwrap();
        let left: Vec<_> = script.expected.iter().map(|(args, _)| args).collect();
        assert!(left.is_empty(), "never ran: {left:?}");
    }

    fn answer_from_objects(script: &mut Script, args: &[String], input: Option<&[u8]>) -> Vec<u8> {
        let input = input.unwrap_or_default();
        let mut out = Vec::new();
        match args
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["hash-object", "-w", "--no-filters", "--stdin-paths"] => {
                for path in String::from_utf8_lossy(input).lines() {
                    let bytes = std::fs::read(path).unwrap();
                    let id = oid(&bytes);
                    script.objects.insert(id.clone(), bytes);
                    out.extend(format!("{id}\n").bytes());
                }
            }
            ["hash-object", "-w", "--stdin"] => {
                let id = oid(input);
                script.objects.insert(id.clone(), input.to_vec());
                out.extend(format!("{id}\n").bytes());
            }
            ["cat-file", "--batch"] => {
                for id in String::from_utf8_lossy(input).lines() {
                    match script.objects.get(id) {
                        Some(bytes) => {
                            out.extend(format!("{id} blob {}\n", bytes.len()).bytes());
                            out.extend(bytes);
                            out.push(b'\n');
                        }
                        None => out.extend(format!("{id} missing\n").bytes()),
                    }
                }
            }
            ["cat-file", "blob", id] => out.clone_from(&script.objects[*id]),
            other => panic!("no objects answer git {other:?}"),
        }
        out
    }
}

impl Git for ScriptedGit {
    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput> {
        let mut script = self.0.lock().unwrap();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        script.calls.push(Call {
            args: args.clone(),
            input: input.map(<[u8]>::to_vec),
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        });
        let (expected, answer) = script
            .expected
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected git {args:?}"));
        assert_eq!(args, expected, "git's arguments");
        let succeeds = |stdout| GitOutput {
            success: true,
            stdout,
            stderr: Vec::new(),
        };
        match answer {
            Answer::Prints(stdout) => Ok(succeeds(stdout)),
            Answer::Fails(stderr) => Ok(GitOutput {
                success: false,
                stdout: Vec::new(),
                stderr: stderr.as_bytes().to_vec(),
            }),
            Answer::Unstartable => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "git: not found",
            )),
            Answer::Objects => Ok(succeeds(Self::answer_from_objects(
                &mut script,
                &args,
                input,
            ))),
        }
    }
}
