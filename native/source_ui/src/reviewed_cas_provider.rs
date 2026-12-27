// SPDX-License-Identifier: GPL-3.0-or-later
//! Executing provider combinations reviewed for these source UI contracts.
use external_cas_assets::ResourceKey;
use external_cas_fidelity::installed::{GFX_TYPE, SourcePin};

pub(crate) const MAIN: u64 = 0xdf09_d526_f4c7_7b95;
pub(crate) const LIBRARY: u64 = 0x89d1_3757_c58c_2e05;
const PRODUCT: u64 = 0x1227_2e1a_c0c1_f8e2;
pub(crate) const STOCK_MAIN: &str = "9fc8a98c142a76af0ec5669249f612e3ca432ab8394ed7506b2dffd1a47038ed";
const STOCK_LIBRARY: &str = "356e7637b00b1fef55c7e62a646305404d453e5f3ecec2b7c7d8f723680b83ce";
pub(crate) const EXPANSION_MAIN: &str = "e4eb894942a23429c4b778a8a2ad0f511852d05f87f76380e73f3653038b85a7";
pub(crate) const EXPANSION_LIBRARY: &str = "27d33356493b7a1aed8c968b07714441bf6696826000c547f346024b66f291e9";
// A single compatibility fingerprint keeps individual private package
// index and payload fingerprints local to the reviewed source selection.
const PAIR_APPROVAL: &str = "a36381e6c2a5686820ad3ce8826f2cbd80845ed57cf2018e55c4d516af353183";

fn approved_pair(main: &SourcePin, library: &SourcePin, product: &SourcePin) -> bool {
    use sha2::{Digest, Sha256};
    let mut proof = Sha256::new();
    proof.update(b"external-cas/palette-pair/1\0");
    for value in [&main.payload_sha256, &library.payload_sha256, &main.index_sha256,
                  &product.payload_sha256, &product.index_sha256] {
        if value.len()!=64 || !value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
            return false;
        }
        proof.update(value.as_bytes());
    }
    format!("{:x}", proof.finalize()) == PAIR_APPROVAL
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewedCasProvider {
    Stock,
    Expansion,
    PalettePair,
}

fn unique(pins: &[SourcePin], instance: u64) -> Option<&SourcePin> {
    let key = ResourceKey::new(GFX_TYPE, 0, instance);
    let mut matching = pins.iter().filter(|pin| pin.key == key);
    let selected = matching.next()?;
    matching.next().is_none().then_some(selected)
}

pub(crate) fn pinned(pins: &[SourcePin], instance: u64, digest: &str) -> bool {
    unique(pins, instance).is_some_and(|pin| pin.payload_sha256 == digest)
}

pub(crate) fn classify(pins: &[SourcePin]) -> Option<ReviewedCasProvider> {
    let main = unique(pins, MAIN)?;
    let library = unique(pins, LIBRARY)?;
    if main.provider_path != library.provider_path || main.index_sha256 != library.index_sha256 {
        return None;
    }
    match (main.payload_sha256.as_str(), library.payload_sha256.as_str()) {
        (STOCK_MAIN, STOCK_LIBRARY) => Some(ReviewedCasProvider::Stock),
        (EXPANSION_MAIN, EXPANSION_LIBRARY) => Some(ReviewedCasProvider::Expansion),
        _ if main.ordinal == 1 && library.ordinal == 0 =>
        {
            let product = unique(pins, PRODUCT)?;
            (product.provider_path != main.provider_path
                && approved_pair(main, library, product)
                && product.ordinal == 0)
                .then_some(ReviewedCasProvider::PalettePair)
        }
        _ => None,
    }
}
