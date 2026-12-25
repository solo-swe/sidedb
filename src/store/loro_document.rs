use loro::{ExportMode, LoroDoc, VersionVector};

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoroSnapshot(Vec<u8>);

impl LoroSnapshot {
    pub(crate) fn of(doc: &LoroDoc) -> Result<Self> {
        Ok(Self(doc.export(ExportMode::snapshot())?))
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn decode(&self) -> Result<LoroDoc> {
        let doc = LoroDoc::new();
        doc.import(&self.0)?;
        Ok(doc)
    }
}

/// The changes a document has past some version of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoroUpdate(Vec<u8>);

impl LoroUpdate {
    pub(crate) fn since(version: &VersionVector, doc: &LoroDoc) -> Result<Self> {
        Ok(Self(doc.export(ExportMode::updates(version))?))
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Kept encoded: most reads only compare it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoroVersion(Vec<u8>);

impl LoroVersion {
    pub(crate) fn of(doc: &LoroDoc) -> Self {
        Self(doc.oplog_vv().encode())
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn decode(&self) -> Result<VersionVector> {
        Ok(VersionVector::decode(&self.0)?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredDocument {
    pub(crate) snapshot: LoroSnapshot,
    pub(crate) updates_since: Vec<LoroUpdate>,
}

impl StoredDocument {
    pub(crate) fn decode(self) -> Result<LoroDoc> {
        let doc = self.snapshot.decode()?;
        if !self.updates_since.is_empty() {
            let updates: Vec<Vec<u8>> = self.updates_since.into_iter().map(|u| u.0).collect();
            doc.import_batch(&updates)?;
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(doc: &LoroDoc) -> String {
        doc.get_text("title").to_string()
    }

    #[test]
    fn a_stored_document_decodes_to_the_one_it_was_made_of() {
        let doc = LoroDoc::new();
        doc.get_text("title").insert(0, "Sign").unwrap();
        doc.commit();
        let snapshot = LoroSnapshot::of(&doc).unwrap();
        assert_eq!(text_of(&snapshot.decode().unwrap()), "Sign");

        let mut updates_since = Vec::new();
        for added in ["-in", " page"] {
            let before = LoroVersion::of(&doc).decode().unwrap();
            let end = doc.get_text("title").len_unicode();
            doc.get_text("title").insert(end, added).unwrap();
            doc.commit();
            updates_since.push(LoroUpdate::since(&before, &doc).unwrap());
        }
        let stored = StoredDocument {
            snapshot,
            updates_since,
        };
        let decoded = stored.decode().unwrap();
        assert_eq!(text_of(&decoded), "Sign-in page");
        assert_eq!(decoded.oplog_vv(), doc.oplog_vv());
    }

    #[test]
    fn bytes_that_are_not_loros_are_refused() {
        let bytes = b"not loro".to_vec();
        assert!(LoroSnapshot::from_bytes(bytes.clone()).decode().is_err());
        assert!(LoroVersion::from_bytes(vec![0xff; 3]).decode().is_err());
        let stored = StoredDocument {
            snapshot: LoroSnapshot::of(&LoroDoc::new()).unwrap(),
            updates_since: vec![LoroUpdate::from_bytes(bytes)],
        };
        assert!(stored.decode().is_err());
    }
}
