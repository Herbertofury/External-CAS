// SPDX-License-Identifier: GPL-3.0-or-later
//! Source UI string hashing, qualified against the installed native kernels.
//! The byte fold is ASCII lowercase; bytes >=128 are sign-extended before XOR.
use crate::{HostReply, HostValue};

fn bytes(input: &str) -> impl Iterator<Item = u8> + '_ {
    input
        .as_bytes()
        .iter()
        .copied()
        .take_while(|byte| *byte != 0)
}
pub fn generate_hash32(input: &str) -> u32 {
    bytes(input).fold(0x811c_9dc5u32, |hash, byte| {
        hash.wrapping_mul(0x0100_0193) ^ (byte.to_ascii_lowercase() as i8 as i32 as u32)
    })
}
pub fn generate_hash64(input: &str) -> u64 {
    bytes(input).fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        hash.wrapping_mul(0x0100_0000_01b3) ^ (byte.to_ascii_lowercase() as i8 as i64 as u64)
    })
}
pub fn reply(name: &str, payload: Option<&HostValue>) -> HostReply {
    let Some(HostValue::String(text)) = payload else {
        return HostReply::Unavailable("Original string hash input is not a String".into());
    };
    if text.len() > 1024 * 1024 {
        return HostReply::Unavailable("Original string hash input exceeds byte budget".into());
    }
    HostReply::Value(match name {
        "GenerateHash32" => HostValue::Number(f64::from(generate_hash32(text))),
        "GenerateHash64" => HostValue::String(generate_hash64(text).to_string()),
        _ => return HostReply::Unavailable("Unknown original string hash service".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strings_match_original_kernel_vectors_with_exact_types_and_nul_semantics() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../evidence/ui-hash-vectors.json")).unwrap();
        for row in vectors["string_vectors"].as_array().unwrap() {
            let text = row["text"].as_str().unwrap();
            assert_eq!(
                generate_hash32(text).to_string(),
                row["32"].as_str().unwrap()
            );
            assert_eq!(
                generate_hash64(text).to_string(),
                row["64"].as_str().unwrap()
            );
        }
        assert_eq!(generate_hash32("a\0b"), generate_hash32("a"));
        assert_eq!(generate_hash64("a\0b"), generate_hash64("a"));
        assert!(matches!(
            reply("GenerateHash64", Some(&HostValue::String("ABC".into()))),
            HostReply::Value(HostValue::String(_))
        ));
        assert!(matches!(
            reply("GenerateHash32", Some(&HostValue::String("ABC".into()))),
            HostReply::Value(HostValue::Number(_))
        ));
        assert!(matches!(
            reply("GenerateHash32", Some(&HostValue::Null)),
            HostReply::Unavailable(_)
        ));
    }
}
