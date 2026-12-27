//! Immutable native observations, without a history owner, generation or write grant.
use crate::{invalid, sha256, Result};
use crate::saves::SaveId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSnapshotSource {
    pub sim_id: SaveId,
    pub save_guid: SaveId,
    pub receipt_sha256: String,
    pub native_sha256: String,
}

impl NativeSnapshotSource {
    pub(crate) fn verify(&self, native: &[u8]) -> Result<()> {
        let digest = |value: &str| value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if self.sim_id.0 == 0 || self.save_guid.0 == 0 || !digest(&self.receipt_sha256)
            || !digest(&self.native_sha256) || native.is_empty() || native.len() > 7 * 1024 * 1024
            || sha256(native) != self.native_sha256 {
            return Err(invalid("Native snapshot identity or complete bytes differ"));
        }
        Ok(())
    }
}
