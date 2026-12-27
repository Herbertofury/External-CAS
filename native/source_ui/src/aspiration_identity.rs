// SPDX-License-Identifier: GPL-3.0-or-later
//! Carry the actual stored primary aspiration into the original SimInfo.
use crate::HostValue;
use sha2::{Digest, Sha256};
use std::ops::Range;

/// Read the optional SimData primary_aspiration field from the current native
/// record and its parsed wire ranges. The selected SimInfo movie expects a
/// String, which preserves the UInt64 track ID.
pub fn primary_aspiration(
    bytes: &[u8],
    expected_digest: &str,
    fields: impl IntoIterator<Item = (u32, u8, Range<usize>)>,
) -> Result<Option<HostValue>, String> {
    if bytes.is_empty() || format!("{:x}", Sha256::digest(bytes)) != expected_digest {
        return Err("Aspiration source differs from the selected native record".into());
    }
    let mut matches = fields.into_iter().filter(|(number, _, _)| *number == 34);
    let Some((_, wire, location)) = matches.next() else { return Ok(None) };
    if wire != 0 || matches.next().is_some() {
        return Err("Primary aspiration requires one native UInt64 varint".into());
    }
    let raw = bytes.get(location).ok_or("Primary aspiration field is outside the selected record")?;
    let (last, prefix) = raw.split_last().ok_or("Primary aspiration field is empty")?;
    if prefix.len() >= 10 || *last >= 128 || (prefix.len() == 9 && *last > 1)
        || prefix.iter().any(|byte| *byte < 128)
    {
        return Err("Primary aspiration is outside the native UInt64 wire representation".into());
    }
    let id = raw.iter().enumerate().fold(0u64, |value, (i, byte)| {
        value | (u64::from(byte & 127) << (i * 7))
    });
    Ok(Some(HostValue::String(id.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_aspiration_preserves_wide_native_ids_and_absence() {
        let bytes = [255, 255, 255, 255, 255, 255, 255, 255, 255, 1];
        let sha = format!("{:x}", Sha256::digest(bytes));
        assert_eq!(primary_aspiration(&bytes, &sha, [(34, 0, 0..10)]).unwrap(), Some(HostValue::String(u64::MAX.to_string())));
        assert_eq!(primary_aspiration(&bytes, &sha, [(33, 0, 0..10)]).unwrap(), None);
        assert!(primary_aspiration(&bytes, &sha, [(34, 1, 0..10)]).is_err());
        assert!(primary_aspiration(&bytes, &sha, [(34, 0, 0..9)]).is_err());
        assert!(primary_aspiration(&bytes, &sha, [(34, 0, 0..10), (34, 0, 0..10)]).is_err());
        assert!(primary_aspiration(&bytes, "", [(34, 0, 0..10)]).is_err());
    }

    #[test]
    #[ignore = "requires the exact reviewed capture and independently observed native field location"]
    fn retained_live_capture_preserves_the_selected_track_id() {
        let path = std::env::var_os("EXTERNAL_CAS_NATIVE_ASPIRATION_EVIDENCE").expect("select retained field evidence");
        let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let hex = data["native_hex"].as_str().unwrap();
        let bytes: Vec<_> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i+2], 16).unwrap()).collect();
        let begin = data["field_start"].as_u64().unwrap() as usize;
        let end = data["field_end"].as_u64().unwrap() as usize;
        assert_eq!(
            primary_aspiration(&bytes, data["native_sha256"].as_str().unwrap(), [(34, 0, begin..end)]).unwrap(),
            Some(HostValue::String(data["track_id"].as_str().unwrap().into())),
        );
    }
}
