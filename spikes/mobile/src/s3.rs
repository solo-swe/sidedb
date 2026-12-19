//! A transport to an S3 bucket, or an S3-compatible store (RustFS, MinIO), with no server of sidedb's own.
//!
//! The layout under the database's prefix:
//! - `objects/<sha-256>`: each document, by its content's hash, written once (`If-None-Match: *`), never changed.
//! - `head.json`: every item's object and version. A sync's commit is one conditional `PUT` of it (`If-Match` the
//!   ETag it listed, or `If-None-Match: *` when there was none): a `412` is another replica's commit in between, the
//!   sync's [`TransportError::Conflict`], and the sync pulls and pushes again.
//!
//! `list` is a `GET` of the head with `If-None-Match` its last ETag: a `304` when nothing changed, the whole sync's one
//! request. The head grows with the items (about 90 bytes each), and is read whole whenever it changed.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rusty_s3::actions::{GetObject, PutObject, S3Action};
use rusty_s3::{Bucket, Credentials, UrlStyle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sidedb::fuzzing::{RemoteItem, ReplicaRecord, Transport, Version};
use sidedb::{ItemId, TransportError};

use crate::RequestCounter;

const SIGNED_FOR: Duration = Duration::from_secs(600);
const MAX_OBJECT: u64 = 64 << 20;

/// Where an S3 database is, and the keys to it; the application's credential provider gives them.
#[derive(Debug, Clone, uniffi::Record)]
pub struct S3Location {
    /// The store's endpoint, as `http://10.0.2.2:9000` or `https://s3.eu-central-1.amazonaws.com`.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// The database's prefix in the bucket, as `apps/tasks/`.
    pub prefix: String,
    pub access_key: String,
    pub secret_key: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Head {
    /// Item ID → its object's hash and its version (base64).
    items: BTreeMap<String, (String, String)>,
}

pub struct S3Transport {
    bucket: Bucket,
    credentials: Credentials,
    prefix: String,
    agent: ureq::Agent,
    counter: RequestCounter,
    /// The head as last read, and its ETag.
    head: Head,
    etag: Option<String>,
    /// Object hash → its bytes, for the fetches after a list.
    objects: HashMap<String, Vec<u8>>,
    pending: Vec<(ItemId, Vec<u8>, Version)>,
}

impl S3Transport {
    /// # Errors
    /// An endpoint that isn't an `http` or `https` URL.
    pub fn new(location: &S3Location, counter: RequestCounter) -> Result<Self, TransportError> {
        let endpoint = location
            .endpoint
            .parse()
            .map_err(|e| io(format!("the endpoint: {e}")))?;
        let bucket = Bucket::new(
            endpoint,
            UrlStyle::Path,
            location.bucket.clone(),
            location.region.clone(),
        )
        .map_err(|e| io(format!("the bucket: {e:?}")))?;
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        Ok(Self {
            bucket,
            credentials: Credentials::new(&location.access_key, &location.secret_key),
            prefix: location.prefix.clone(),
            agent,
            counter,
            head: Head::default(),
            etag: None,
            objects: HashMap::new(),
            pending: Vec::new(),
        })
    }

    /// Creates the bucket, if it isn't there: for the spike's local store.
    ///
    /// # Errors
    /// What the store answered, other than that the bucket is there.
    pub fn create_bucket(&self) -> Result<(), TransportError> {
        let url =
            rusty_s3::actions::CreateBucket::new(&self.bucket, &self.credentials).sign(SIGNED_FOR);
        let mut response = self
            .agent
            .put(url.as_str())
            .send_empty()
            .map_err(|e| io(format!("create the bucket: {e}")))?;
        let response = Response::read(&mut response, "the bucket")?;
        match response.status {
            200 | 409 => Ok(()),
            _ => Err(response.failed("create the bucket")),
        }
    }

    fn key(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    fn get(&mut self, key: &str, if_none_match: Option<&str>) -> Result<Response, TransportError> {
        let mut action = GetObject::new(&self.bucket, Some(&self.credentials), key);
        if let Some(etag) = if_none_match {
            action.headers_mut().insert("if-none-match", etag);
        }
        let url = action.sign(SIGNED_FOR);
        let mut request = self.agent.get(url.as_str());
        if let Some(etag) = if_none_match {
            request = request.header("if-none-match", etag);
        }
        self.counter.add_get();
        let mut response = request.call().map_err(|e| io(format!("GET {key}: {e}")))?;
        Response::read(&mut response, key)
    }

    fn put(
        &mut self,
        key: &str,
        body: &[u8],
        condition: Condition<'_>,
    ) -> Result<Response, TransportError> {
        let mut action = PutObject::new(&self.bucket, Some(&self.credentials), key);
        let (name, value) = match condition {
            Condition::Absent => ("if-none-match", "*"),
            Condition::Matches(etag) => ("if-match", etag),
        };
        action.headers_mut().insert(name, value);
        let url = action.sign(SIGNED_FOR);
        self.counter.add_put(body.len());
        let mut response = self
            .agent
            .put(url.as_str())
            .header(name, value)
            .send(body)
            .map_err(|e| io(format!("PUT {key}: {e}")))?;
        Response::read(&mut response, key)
    }
}

enum Condition<'a> {
    Absent,
    Matches(&'a str),
}

struct Response {
    status: u16,
    etag: Option<String>,
    body: Vec<u8>,
}

impl Response {
    fn read(
        response: &mut ureq::http::Response<ureq::Body>,
        key: &str,
    ) -> Result<Self, TransportError> {
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_OBJECT)
            .read_to_vec()
            .map_err(|e| io(format!("{key}: {e}")))?;
        Ok(Self { status, etag, body })
    }

    fn failed(&self, what: &str) -> TransportError {
        let text = String::from_utf8_lossy(&self.body);
        io(format!(
            "{what}: HTTP {}: {}",
            self.status,
            text.chars().take(300).collect::<String>()
        ))
    }
}

impl Transport for S3Transport {
    fn list(&mut self) -> Result<Vec<RemoteItem>, TransportError> {
        let key = self.key("head.json");
        let etag = self.etag.clone();
        let response = self.get(&key, etag.as_deref())?;
        match response.status {
            304 => {}
            404 => {
                self.head = Head::default();
                self.etag = None;
            }
            200 => {
                self.head = serde_json::from_slice(&response.body)
                    .map_err(|e| io(format!("head.json: {e}")))?;
                self.counter.add_received(response.body.len());
                self.etag = response.etag;
            }
            _ => return Err(response.failed("GET head.json")),
        }
        self.pending.clear();
        self.head
            .items
            .iter()
            .map(|(id, (_, version))| {
                let id = id
                    .parse()
                    .map_err(|_| io(format!("head.json: item ID {id}")))?;
                let bytes = BASE64
                    .decode(version)
                    .map_err(|_| TransportError::MalformedVersion)?;
                Ok(RemoteItem {
                    id,
                    version: Version::from_bytes(&bytes)?,
                })
            })
            .collect()
    }

    fn fetch(&mut self, id: ItemId) -> Result<Vec<u8>, TransportError> {
        let Some((hash, _)) = self.head.items.get(&id.to_string()).cloned() else {
            return Err(io(format!("no item {id}")));
        };
        if let Some(bytes) = self.objects.get(&hash) {
            return Ok(bytes.clone());
        }
        let key = self.key(&format!("objects/{hash}"));
        let response = self.get(&key, None)?;
        if response.status != 200 {
            return Err(response.failed("GET an object"));
        }
        self.counter.add_received(response.body.len());
        self.objects.insert(hash, response.body.clone());
        Ok(response.body)
    }

    fn store(
        &mut self,
        id: ItemId,
        document: &[u8],
        version: &Version,
        expected: Option<&Version>,
    ) -> Result<(), TransportError> {
        let listed = self.head.items.get(&id.to_string()).map(|(_, v)| v.clone());
        let expected = expected.map(|v| BASE64.encode(v.to_bytes()));
        if listed != expected {
            return Err(TransportError::Conflict);
        }
        self.pending.push((id, document.to_vec(), version.clone()));
        Ok(())
    }

    fn finish(
        &mut self,
        _record: &ReplicaRecord,
    ) -> Result<Vec<sidedb::ReplicaId>, TransportError> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let mut head = Head {
            items: self.head.items.clone(),
        };
        for (id, document, version) in std::mem::take(&mut self.pending) {
            let hash = hex(&Sha256::digest(&document));
            let key = self.key(&format!("objects/{hash}"));
            let response = self.put(&key, &document, Condition::Absent)?;
            // 412: the object is there already, with these bytes (its name is their hash)
            if response.status != 200 && response.status != 412 {
                return Err(response.failed("PUT an object"));
            }
            self.objects.insert(hash.clone(), document);
            head.items
                .insert(id.to_string(), (hash, BASE64.encode(version.to_bytes())));
        }
        let body = serde_json::to_vec(&head).map_err(|e| io(e.to_string()))?;
        let key = self.key("head.json");
        let etag = self.etag.clone();
        let condition = etag
            .as_deref()
            .map_or(Condition::Absent, Condition::Matches);
        let response = self.put(&key, &body, condition)?;
        match response.status {
            200 => {
                self.head = head;
                self.etag = response.etag;
                Ok(Vec::new())
            }
            412 | 409 => {
                self.counter.add_conflict();
                Err(TransportError::Conflict)
            }
            _ => Err(response.failed("PUT head.json")),
        }
    }
}

fn io(message: String) -> TransportError {
    TransportError::Io(std::io::Error::other(message))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
