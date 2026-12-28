//! A scripted git for the git module's unit tests: each test lists the commands it expects, in order, with git's
//! answers. Object reads and writes are answered from a store of objects in memory. Real git is in `tests/git_*.rs`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::{Git, GitOutput, fnv1a};

/// An expected argument that matches any.
pub(crate) const ANY: &str = "*";

/// What git answers one command.
#[derive(Clone)]
pub(crate) enum Answer {
    /// Succeeds, printing this.
    Prints(Vec<u8>),
    /// Fails, printing this on stderr.
    Fails(&'static str),
    /// Doesn't start.
    Unstartable,
    /// Answered from the objects: `cat-file` reads them.
    Objects,
    /// `fast-import` reads its stream: its blobs go in the objects, and `get-mark` prints a blob's ID, or this for the
    /// commit.
    Imports(&'static str),
}

/// A file of a commit in a fast-import stream: where its bytes come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FileSource {
    Mark(usize),
    Inline(Vec<u8>),
}

/// What a `git fast-import` stream says, read as git reads it: every piece of data by its length.
#[derive(Debug, Default)]
pub(crate) struct ImportedStream {
    /// Each blob's mark and bytes, in order.
    pub(crate) blobs: Vec<(usize, Vec<u8>)>,
    /// The commit's lines before its message (`commit <ref>`, `mark`, `author`, `committer`) and after it (`from`,
    /// `merge`).
    pub(crate) commit: Vec<String>,
    pub(crate) message: Vec<u8>,
    /// Its `M` lines' paths, each with its mode and bytes.
    pub(crate) files: Vec<(String, String, FileSource)>,
    /// The marks asked for, in order.
    pub(crate) get_marks: Vec<usize>,
    pub(crate) done: bool,
}

impl ImportedStream {
    /// Reads a stream; a command this scripted git doesn't know fails the test.
    pub(crate) fn read(stream: &[u8]) -> Self {
        /// `data <n>`, its bytes and the newline after them
        fn data(header: &str, rest: &mut &[u8]) -> Vec<u8> {
            let size: usize = header.strip_prefix("data ").unwrap().parse().unwrap();
            let bytes = rest[..size].to_vec();
            assert_eq!(rest[size], b'\n', "data ends its line");
            *rest = &rest[size + 1..];
            bytes
        }
        fn next_line(rest: &mut &[u8]) -> String {
            let end = rest.iter().position(|b| *b == b'\n').unwrap();
            let text = String::from_utf8(rest[..end].to_vec()).unwrap();
            *rest = &rest[end + 1..];
            text
        }
        let mut read = Self::default();
        let mut rest = stream;
        while !rest.is_empty() {
            let command = next_line(&mut rest);
            if command == "blob" {
                let mark: usize = next_line(&mut rest)
                    .strip_prefix("mark :")
                    .unwrap()
                    .parse()
                    .unwrap();
                let header = next_line(&mut rest);
                read.blobs.push((mark, data(&header, &mut rest)));
            } else if command.starts_with("commit ") {
                read.commit.push(command);
                loop {
                    let header = next_line(&mut rest);
                    if header.starts_with("data ") {
                        read.message = data(&header, &mut rest);
                        break;
                    }
                    read.commit.push(header);
                }
                loop {
                    let entry = next_line(&mut rest);
                    if entry.is_empty() {
                        break;
                    }
                    if entry.starts_with("from ") || entry.starts_with("merge ") {
                        read.commit.push(entry);
                        continue;
                    }
                    let mut parts = entry.splitn(4, ' ');
                    let (Some("M"), Some(mode), Some(source), Some(path)) =
                        (parts.next(), parts.next(), parts.next(), parts.next())
                    else {
                        panic!("a file command this git doesn't know: {entry:?}");
                    };
                    let source = if source == "inline" {
                        let header = next_line(&mut rest);
                        FileSource::Inline(data(&header, &mut rest))
                    } else {
                        FileSource::Mark(source.strip_prefix(':').unwrap().parse().unwrap())
                    };
                    read.files.push((path.to_owned(), mode.to_owned(), source));
                }
            } else if let Some(mark) = command.strip_prefix("get-mark :") {
                read.get_marks.push(mark.parse().unwrap());
            } else if command == "done" {
                read.done = true;
            } else {
                panic!("a command this git doesn't know: {command:?}");
            }
        }
        read
    }

    /// The file at `path`: its mode and bytes, a marked blob's looked up.
    pub(crate) fn file(&self, path: &str) -> (String, Vec<u8>) {
        let (_, mode, source) = self
            .files
            .iter()
            .find(|(p, _, _)| p == path)
            .unwrap_or_else(|| panic!("no file {path}"));
        let bytes = match source {
            FileSource::Inline(bytes) => bytes.clone(),
            FileSource::Mark(mark) => self
                .blobs
                .iter()
                .find(|(m, _)| m == mark)
                .unwrap()
                .1
                .clone(),
        };
        (mode.clone(), bytes)
    }
}

pub(crate) fn prints(text: &str) -> Answer {
    Answer::Prints(text.as_bytes().to_vec())
}

/// `git ls-tree -r -z`'s listing of these paths and objects.
pub(crate) fn tree(entries: &[(&str, &str)]) -> Answer {
    let mut out = Vec::new();
    for (path, id) in entries {
        out.extend(format!("100644 blob {id}\t{path}\0").bytes());
    }
    Answer::Prints(out)
}

/// A command as the code under test ran it.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub(crate) args: Vec<String>,
    pub(crate) input: Option<Vec<u8>>,
}

#[derive(Default)]
struct Script {
    expected: VecDeque<(Vec<String>, Answer)>,
    calls: Vec<Call>,
    objects: HashMap<String, Vec<u8>>,
}

#[derive(Clone, Default)]
pub(crate) struct ScriptedGit(Arc<Mutex<Script>>);

impl std::fmt::Debug for ScriptedGit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptedGit")
    }
}

/// A made-up object ID for `bytes`: 40 hex digits, the same for the same bytes.
pub(crate) fn oid(bytes: &[u8]) -> String {
    format!("{:016x}{:024x}", fnv1a(bytes), bytes.len())
}

impl ScriptedGit {
    pub(crate) fn expect(&self, args: &[&str], answer: Answer) {
        let args = args.iter().map(|a| (*a).to_owned()).collect();
        self.0.lock().unwrap().expected.push_back((args, answer));
    }

    /// Adds an object git has; its ID.
    pub(crate) fn object(&self, bytes: &[u8]) -> String {
        let id = oid(bytes);
        self.0
            .lock()
            .unwrap()
            .objects
            .insert(id.clone(), bytes.to_vec());
        id
    }

    pub(crate) fn calls(&self) -> Vec<Call> {
        // Also after a test's assertion panicked with the script locked
        let script = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        script.calls.clone()
    }

    /// The last call that ran `git <first>`.
    pub(crate) fn last(&self, first: &str) -> Call {
        self.calls()
            .into_iter()
            .rev()
            .find(|call| call.args[0] == first)
            .unwrap_or_else(|| panic!("no git {first}"))
    }

    pub(crate) fn assert_done(&self) {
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

    /// `fast-import`'s answer: the stream's blobs stored, and a line per `get-mark`, `commit` for a mark no blob has.
    fn import(script: &mut Script, input: Option<&[u8]>, commit: &str) -> Vec<u8> {
        let stream = ImportedStream::read(input.expect("fast-import reads a stream"));
        assert!(stream.done, "a stream ends with done");
        let mut out = Vec::new();
        for mark in stream.get_marks {
            let id = match stream.blobs.iter().find(|(m, _)| *m == mark) {
                Some((_, bytes)) => {
                    let id = oid(bytes);
                    script.objects.insert(id.clone(), bytes.clone());
                    id
                }
                None => commit.to_owned(),
            };
            out.extend(format!("{id}\n").bytes());
        }
        out
    }
}

impl Git for ScriptedGit {
    /// One beat for each command
    fn run_beating(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        heartbeat: &dyn Fn(),
    ) -> std::io::Result<GitOutput> {
        heartbeat();
        self.run(args, input, &[])
    }

    fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        _env: &[(&str, &std::ffi::OsStr)],
    ) -> std::io::Result<GitOutput> {
        let mut script = self.0.lock().unwrap();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        script.calls.push(Call {
            args: args.clone(),
            input: input.map(<[u8]>::to_vec),
        });
        let (expected, answer) = script
            .expected
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected git {args:?}"));
        // `*` stands for an argument made unique per run, such as a temporary ref's name
        let matches = args.len() == expected.len()
            && args.iter().zip(&expected).all(|(a, e)| e == ANY || a == e);
        assert!(matches, "git's arguments: {args:?}, expected {expected:?}");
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
            Answer::Imports(commit) => Ok(succeeds(Self::import(&mut script, input, commit))),
        }
    }
}
