//! Someone who can write to the cloud storage cannot read or forge the vault, but can put
//! back an earlier copy. Merging it as new would bring back old passwords and deleted hosts.
use super::*;

pub(super) const OLDER_COPY: &str = "The cloud holds an older copy than this device already synced.";
const REMEMBERED: usize = 32;

/// The copies this device took from or sent to one provider, newest last.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct AcceptedCopies {
    version: u64,
    digests: Vec<String>,
}

fn digest(file: &SyncedFile) -> String {
    use sha2::{Digest, Sha256};
    // Every upload is encrypted with a new nonce, so equal content means the same upload.
    format!("{:x}", Sha256::digest(file.payload.as_bytes()))
}

impl AcceptedCopies {
    /// An older copy the user chose to restore becomes the new starting point.
    pub(super) fn accept(&mut self, file: &SyncedFile) {
        let digest = digest(file);
        self.version = file.meta.version;
        self.digests.retain(|known| *known != digest);
        self.digests.push(digest);
        let excess = self.digests.len().saturating_sub(REMEMBERED);
        self.digests.drain(..excess);
    }

    fn is_older(&self, file: &SyncedFile) -> bool {
        let Some((latest, earlier)) = self.digests.split_last() else {
            return false;
        };
        let digest = digest(file);
        // The version is not authenticated, so an earlier upload counts whatever it claims.
        *latest != digest && (file.meta.version < self.version || earlier.contains(&digest))
    }
}

impl SyncRuntime {
    pub(super) fn is_older_copy(&self, provider: &str, file: &SyncedFile) -> bool {
        self.accepted_copies.get(provider).is_some_and(|copies| copies.is_older(file))
    }
}
