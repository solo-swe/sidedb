//! A transport to a git remote through gitoxide, in process: no `git` program, no clone the user sees.
//!
//! sidedb keeps a hidden bare repository per database (`<folder>/git`), with the same tree as its git-ref transport:
//! `items/<the ID's last two hex digits>/<id>.loro`. A sync:
//! - `list`: a gix fetch of the data ref into the hidden repository (the handshake and ref listing always, a pack only
//!   when the ref moved), then a read of the tree. Each blob's version is read from its header once, by blob ID.
//! - `store`: buffered.
//! - `finish`: the blobs, the changed trees and one commit written into the hidden repository, then a push.
//!
//! gix 0.91 can't push. The push here speaks git's receive-pack protocol itself over gix's transport (git://, or
//! HTTPS with a token): the ref update `old new ref` (refused when the ref is no longer at `old`: another replica
//! pushed; the sync's [`TransportError::Conflict`]), then a pack the spike writes, of whole objects (no deltas).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead as _, Write as _};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice as _};
use gix::objs::tree::{Entry, EntryKind};
use gix::protocol::transport::client::blocking_io::Transport as _;
use gix::protocol::transport::client::{MessageKind, TransportWithoutIO as _, WriteMode};
use gix::protocol::transport::{Protocol, Service};
use gix::{ObjectId, Repository};
use loro::LoroDoc;
use sidedb::fuzzing::{RemoteItem, ReplicaRecord, Transport, Version};
use sidedb::{ItemId, ReplicaId, TransportError};

use crate::RequestCounter;

const TRACKING_REF: &str = "refs/spike/remote";

/// Where a git database is shared, and how to reach it; a token for HTTPS comes from the application's credential
/// provider.
#[derive(Debug, Clone, uniffi::Record)]
pub struct GitLocation {
    /// `git://10.0.2.2/data.git` (the spike's server) or `https://github.com/owner/repo.git`.
    pub url: String,
    /// The ref the database lives in, as sidedb's: `refs/sidedb/db/<name>`.
    pub data_ref: String,
    /// For HTTPS: the user name and token to send (a GitHub token's user name is anything, as `x-access-token`).
    pub username: Option<String>,
    pub token: Option<String>,
    /// A new device's first fetch takes only the tip, not the history.
    pub shallow: bool,
}

pub struct GixTransport {
    repo: Repository,
    location: GitLocation,
    counter: RequestCounter,
    /// The remote's commit as last fetched or pushed.
    remote_commit: Option<ObjectId>,
    /// The listed tree: each item's blob.
    listed: BTreeMap<ItemId, ObjectId>,
    /// Blob → the version its header names.
    versions: HashMap<ObjectId, Version>,
    pending: Vec<(ItemId, Vec<u8>)>,
}

impl GixTransport {
    /// Opens or creates the hidden repository in `folder`.
    ///
    /// # Errors
    /// What gix can't open or create.
    pub fn open(
        folder: &Path,
        location: GitLocation,
        counter: RequestCounter,
    ) -> Result<Self, TransportError> {
        let path: PathBuf = folder.join("git");
        let repo = if path.join("HEAD").exists() {
            gix::open(&path).map_err(err)?
        } else {
            gix::init_bare(&path).map_err(err)?
        };
        let remote_commit = repo
            .try_find_reference(TRACKING_REF)
            .map_err(err)?
            .and_then(|r| r.target().try_id().map(ToOwned::to_owned));
        Ok(Self {
            repo,
            location,
            counter,
            remote_commit,
            listed: BTreeMap::new(),
            versions: HashMap::new(),
            pending: Vec::new(),
        })
    }

    fn fetch_ref(&mut self) -> Result<(), TransportError> {
        let spec = format!("+{}:{TRACKING_REF}", self.location.data_ref);
        let remote = self
            .repo
            .remote_at(self.location.url.as_str())
            .map_err(err)?
            .with_refspecs([spec.as_str()], gix::remote::Direction::Fetch)
            .map_err(err)?;
        let mut connection = remote.connect(gix::remote::Direction::Fetch).map_err(err)?;
        self.counter.add_connection();
        if let Some(credentials) = credentials(&self.location) {
            connection
                .transport_mut()
                .set_credentials(credentials)
                .map_err(err)?;
        }
        let prepare = connection
            .prepare_fetch(gix::progress::Discard, Default::default())
            .map_err(err)?;
        if prepare.ref_map().mappings.is_empty() {
            return Ok(()); // the remote has no such ref yet
        }
        let shallow = if self.location.shallow && self.remote_commit.is_none() {
            gix::remote::fetch::Shallow::DepthAtRemote(NonZeroU32::new(1).expect("1 isn't 0"))
        } else {
            gix::remote::fetch::Shallow::NoChange
        };
        let outcome = prepare
            .with_shallow(shallow)
            .receive(gix::progress::Discard, &AtomicBool::new(false))
            .map_err(err)?;
        // What came over the network: the pack, as received
        if let gix::remote::fetch::Status::Change {
            write_pack_bundle, ..
        } = outcome.status
        {
            if let Some(pack) = write_pack_bundle.data_path {
                let bytes = std::fs::metadata(&pack).map_or(0, |m| m.len());
                self.counter
                    .add_received(usize::try_from(bytes).unwrap_or(usize::MAX));
            }
            // A kept pack's marker, for an operation that's over
            if let Some(keep) = write_pack_bundle.keep_path {
                let _ = std::fs::remove_file(keep);
            }
        }
        self.remote_commit = self
            .repo
            .try_find_reference(TRACKING_REF)
            .map_err(err)?
            .and_then(|r| r.target().try_id().map(ToOwned::to_owned));
        Ok(())
    }

    fn read_tree(&mut self) -> Result<(), TransportError> {
        self.listed.clear();
        let Some(commit) = self.remote_commit else {
            return Ok(());
        };
        let tree = self
            .repo
            .find_commit(commit)
            .map_err(err)?
            .tree()
            .map_err(err)?;
        let Some(items) = tree.find_entry("items") else {
            return Ok(());
        };
        let items = self.repo.find_tree(items.oid()).map_err(err)?;
        for fan_out in items.iter() {
            let fan_out = fan_out.map_err(err)?;
            let dir = self.repo.find_tree(fan_out.oid()).map_err(err)?;
            for entry in dir.iter() {
                let entry = entry.map_err(err)?;
                let name = entry.filename().to_str_lossy();
                let Some(id) = name
                    .strip_suffix(".loro")
                    .and_then(|n| n.parse::<ItemId>().ok())
                else {
                    continue;
                };
                let blob = entry.oid().to_owned();
                if !self.versions.contains_key(&blob) {
                    let data = self.repo.find_blob(blob).map_err(err)?.data.clone();
                    let version = LoroDoc::decode_import_blob_meta(&data, true)
                        .map(|meta| Version::from_bytes(&meta.partial_end_vv.encode()))
                        .map_err(|_| TransportError::MalformedVersion)??;
                    self.versions.insert(blob, version);
                }
                self.listed.insert(id, blob);
            }
        }
        Ok(())
    }

    /// The objects of a new commit with the pending documents: the new blobs, every tree that changed, and the
    /// commit, in the order a pack takes them.
    fn write_commit(&mut self) -> Result<(ObjectId, Vec<ObjectId>), TransportError> {
        let mut new_objects = Vec::new();
        let mut items = self.listed.clone();
        let mut changed = std::collections::BTreeSet::new();
        for (id, document) in std::mem::take(&mut self.pending) {
            let blob = self.repo.write_blob(&document).map_err(err)?.detach();
            new_objects.push(blob);
            items.insert(id, blob);
            let text = id.to_string();
            changed.insert(text[text.len() - 2..].to_owned());
        }
        // The fan-out trees, then `items`, then the root: each written; only the changed ones are sent
        let mut fan_outs: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
        for (id, blob) in &items {
            let text = id.to_string();
            fan_outs
                .entry(text[text.len() - 2..].to_owned())
                .or_default()
                .push(Entry {
                    mode: EntryKind::Blob.into(),
                    filename: format!("{text}.loro").into(),
                    oid: *blob,
                });
        }
        let mut items_tree = Vec::new();
        for (name, mut entries) in fan_outs {
            entries.sort_by(|a, b| a.filename.cmp(&b.filename));
            let oid = self
                .repo
                .write_object(&gix::objs::Tree { entries })
                .map_err(err)?
                .detach();
            if changed.contains(&name) {
                new_objects.push(oid);
            }
            items_tree.push(Entry {
                mode: EntryKind::Tree.into(),
                filename: name.into(),
                oid,
            });
        }
        let items_oid = self
            .repo
            .write_object(&gix::objs::Tree {
                entries: items_tree,
            })
            .map_err(err)?
            .detach();
        let root = self
            .repo
            .write_object(&gix::objs::Tree {
                entries: vec![Entry {
                    mode: EntryKind::Tree.into(),
                    filename: "items".into(),
                    oid: items_oid,
                }],
            })
            .map_err(err)?
            .detach();
        new_objects.push(items_oid);
        new_objects.push(root);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let signature = gix::actor::Signature {
            name: "sidedb".into(),
            email: "sidedb@sidedb.invalid".into(),
            time: gix::date::Time {
                seconds: now,
                offset: 0,
            },
        };
        let commit = self
            .repo
            .write_object(&gix::objs::Commit {
                tree: root,
                parents: self.remote_commit.into_iter().collect(),
                author: signature.clone(),
                committer: signature,
                encoding: None,
                message: "sidedb sync\n".into(),
                extra_headers: Vec::new(),
            })
            .map_err(err)?
            .detach();
        new_objects.push(commit);
        Ok((commit, new_objects))
    }

    fn pack(&self, objects: &[ObjectId]) -> Result<Vec<u8>, TransportError> {
        let mut pack = Vec::new();
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(
            &u32::try_from(objects.len())
                .unwrap_or(u32::MAX)
                .to_be_bytes(),
        );
        for oid in objects {
            let object = self.repo.find_object(*oid).map_err(err)?;
            let kind: u8 = match object.kind {
                gix::object::Kind::Commit => 1,
                gix::object::Kind::Tree => 2,
                gix::object::Kind::Blob => 3,
                gix::object::Kind::Tag => 4,
            };
            let mut size = object.data.len();
            let mut byte = (kind << 4) | (size & 0x0f) as u8;
            size >>= 4;
            while size > 0 {
                pack.push(byte | 0x80);
                byte = (size & 0x7f) as u8;
                size >>= 7;
            }
            pack.push(byte);
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&object.data)?;
            pack.extend_from_slice(&encoder.finish()?);
        }
        let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
        hasher.update(&pack);
        let trailer = hasher.try_finalize().map_err(err)?;
        pack.extend_from_slice(trailer.as_bytes());
        Ok(pack)
    }

    fn push(&mut self, new: ObjectId, objects: &[ObjectId]) -> Result<(), TransportError> {
        let pack = self.pack(objects)?;
        let mut transport = gix::protocol::transport::client::blocking_io::connect::connect(
            self.location.url.as_str(),
            gix::protocol::transport::client::blocking_io::connect::Options {
                version: Protocol::V1,
                ..Default::default()
            },
        )
        .map_err(err)?;
        if let Some(credentials) = credentials(&self.location) {
            transport.set_credentials(credentials).map_err(err)?;
        }
        // The refs the remote advertises: read to the end, as the protocol asks, and the data ref's commit found
        let mut advertised = None;
        {
            let response = transport
                .handshake(Service::ReceivePack, &[])
                .map_err(err)?;
            if let Some(mut refs) = response.refs {
                let mut line = String::new();
                while refs.readline_str(&mut line)? > 0 {
                    let text = line.split('\0').next().unwrap_or_default().trim_end();
                    if let Some((oid, name)) = text.split_once(' ')
                        && name == self.location.data_ref
                    {
                        advertised = ObjectId::from_hex(oid.as_bytes()).ok();
                    }
                    line.clear();
                }
            }
        }
        if advertised != self.remote_commit {
            self.counter.add_conflict();
            return Err(TransportError::Conflict);
        }
        let zero = ObjectId::null(gix::hash::Kind::Sha1);
        let old = self.remote_commit.unwrap_or(zero);
        let mut writer = transport
            .request(WriteMode::Binary, MessageKind::Flush, false)
            .map_err(err)?;
        writer.write_all(
            format!("{old} {new} {}\0report-status\n", self.location.data_ref).as_bytes(),
        )?;
        writer.write_message(MessageKind::Flush)?;
        let (mut raw, mut reader) = writer.into_parts();
        raw.write_all(&pack)?;
        raw.flush()?;
        drop(raw);
        self.counter.add_put(pack.len());
        let mut report = Vec::new();
        let mut line = String::new();
        while reader.readline_str(&mut line)? > 0 {
            report.push(line.trim_end().to_owned());
            line.clear();
        }
        let _ = reader.fill_buf();
        let accepted = report.iter().any(|l| l == "unpack ok")
            && report
                .iter()
                .any(|l| l == &format!("ok {}", self.location.data_ref));
        if !accepted {
            if report.iter().any(|l| l.starts_with("ng ")) {
                self.counter.add_conflict();
                return Err(TransportError::Conflict);
            }
            return Err(TransportError::Io(std::io::Error::other(format!(
                "the push: {}",
                report.join("; ")
            ))));
        }
        self.repo
            .reference(
                TRACKING_REF,
                new,
                gix::refs::transaction::PreviousValue::Any,
                BString::from("sidedb push"),
            )
            .map_err(err)?;
        self.remote_commit = Some(new);
        Ok(())
    }

    /// The hidden repository's size on disk: what a device keeps, and, after a first sync, about what it downloaded.
    #[must_use]
    pub fn store_bytes(&self) -> u64 {
        crate::folder_bytes(self.repo.path())
    }
}

impl Transport for GixTransport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        self.pending.clear();
        self.fetch_ref()?;
        self.read_tree()?;
        Ok(self
            .listed
            .iter()
            .map(|(id, blob)| RemoteItem {
                id: *id,
                version: self.versions[blob].clone(),
            })
            .collect())
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        let blob = self
            .listed
            .get(&id)
            .ok_or_else(|| TransportError::Io(std::io::Error::other(format!("no item {id}"))))?;
        Ok(self.repo.find_blob(*blob).map_err(err)?.data.clone())
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        _version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        let listed = self.listed.get(&id).map(|blob| &self.versions[blob]);
        if listed != expected {
            return Err(TransportError::Conflict);
        }
        self.pending.push((id, document.to_vec()));
        Ok(())
    }

    fn finish(&mut self, _record: &ReplicaRecord) -> Result<Vec<ReplicaId>, TransportError> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let (commit, objects) = self.write_commit()?;
        self.push(commit, &objects)?;
        Ok(Vec::new())
    }
}

/// The HTTPS credentials the application's provider gave; none for git://.
fn credentials(location: &GitLocation) -> Option<gix::sec::identity::Credentials> {
    Some(gix::sec::identity::Credentials::UsernamePassword {
        username: location.username.clone()?,
        password: location.token.clone()?,
        oauth_refresh_token: None,
    })
}

fn err(e: impl std::fmt::Display) -> TransportError {
    TransportError::Git {
        command: "gix".into(),
        stderr: e.to_string(),
    }
}
