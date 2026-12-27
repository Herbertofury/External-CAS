// SPDX-License-Identifier: GPL-3.0-or-later
//! Qualified literal and typed branches of the original LocKey formatter.
//!
//! The original formatter searches for an opening brace before reading tokens.
//! With no opening brace it copies the selected source string unchanged, even
//! when a caller supplies unused tokens (the original trait sorter does this).
//! This is deliberately separate from grammar, token conversion and escaping.
use external_cas_fidelity::localization::{PinnedStringTable, STBL_TYPE, StringBank, StringTable};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
};

const GENERIC_SIM_NAME: u32 = 0x46df_998f;

/// Original STBL keys encode the selected language in the instance's high byte.
/// English is the currently qualified host locale; no filename inference.
pub fn locale_byte(locale: &str) -> Result<u8, String> {
    match locale.to_ascii_lowercase().as_str() {
        "en_us" => Ok(0),
        _ => Err("scoped original string bank locale is not yet qualified".into()),
    }
}

/// Admit caller-resolved full-TGI winners without rereading whole packages.
/// The caller owns provider precedence; the actor verifies retained bytes and
/// reconstructs its own index before executing source code. Different STBL
/// keys with conflicting text for one hash remain unavailable in StringBank.
pub fn validate_source_bank(
    bank: &StringBank,
    locale: &str,
    cancel: &AtomicBool,
) -> Result<StringBank, String> {
    let locale = locale_byte(locale)?;
    if bank.tables.is_empty() {
        return Err("scoped original string bank has no selected sources".into());
    }
    let mut keys = BTreeSet::new();
    let mut total = 0usize;
    let mut tables = Vec::with_capacity(bank.tables.len());
    for source in &bank.tables {
        if cancel.load(Ordering::Relaxed) {
            return Err("scoped original string bank validation cancelled".into());
        }
        let pin = &source.pin;
        if pin.key.type_id != STBL_TYPE || (pin.key.instance_id >> 56) as u8 != locale {
            return Err("scoped original string bank contains a wrong type/locale key".into());
        }
        if !keys.insert(pin.key) {
            return Err(
                "scoped original string bank has unresolved duplicate full-TGI winners".into(),
            );
        }
        if pin.index_sha256.len() != 64 || !pin.index_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("scoped original string bank index pin is invalid".into());
        }
        let raw = &source.table.source_bytes;
        total = total
            .checked_add(raw.len())
            .ok_or("scoped string byte overflow")?;
        if total > 512 * 1024 * 1024 {
            return Err("scoped original string bank exceeds byte budget".into());
        }
        if format!("{:x}", Sha256::digest(raw)) != pin.payload_sha256 {
            return Err("scoped original string table payload changed".into());
        }
        tables.push(PinnedStringTable {
            pin: pin.clone(),
            table: StringTable::parse(raw.clone())?,
        });
    }
    Ok(StringBank::from_tables(tables))
}

/// Resolve source text which does not consume its supplied tokens. Source
/// entry flags/conflicts and absent hashes retain StringBank's strict checks.
pub fn resolve_unformatted_text(
    bank: &StringBank,
    hash: u32,
    _token_count: usize,
    flags: u32,
) -> Result<&str, String> {
    if flags != 0 {
        return Err("localized flag formatter is not yet qualified".into());
    }
    let text = bank.lookup(hash)?;
    // Native lookup also normalizes escape sequences before the formatter.
    // Until that path is qualified, do not return raw escapes as final text.
    // Closing braces are conservatively excluded with opening braces.
    if text.contains(['{', '}', '\\', '\0']) {
        return Err(
            "localized grammar, escaping or token expansion requires a qualified formatter".into(),
        );
    }
    Ok(text)
}

/// An imported Sim can evaluate the paired English age labels in its
/// preference list. Do not consume another token, select a missing subject,
/// attempt general sentence grammar, or change the retained string table.
pub fn age_preference(text:&str,age:u32)->Result<&str,String> {
    let label=text.strip_prefix("{T0.").and_then(|pair|pair.strip_suffix('}'))
        .and_then(|pair|pair.split_once("}{DAE0."))
        .filter(|(young,older)| [*young,*older].iter().all(|part|
            !part.is_empty() && !part.contains(['{','}','\\','\0'])))
        .ok_or("Expected two complete localized preference labels")?;
    match age {
        8=>Ok(label.0),
        16|32|64=>Ok(label.1),
        _=>Err("The original age branches do not identify this age".into()),
    }
}

/// The installed English CAS name field sends a decimal identifier.
/// CASSimSelectorCellView.UpdateTooltips sends the string "0" to
/// Keys.GENERIC_SIM_NAME for the selected row. Resolve that selector only
/// against the ready, verified Sim in the active editor snapshot.
pub(crate) fn editor_text(
    hash:u32, template:&str, flags:u32, args:&[crate::HostValue],
    observed:Option<&crate::actor::ObservedSimInfo>,
) -> Option<String> {
    use crate::HostValue as V;
    if flags==4 && args.is_empty() && template=="…" {
        // A single Unicode ellipsis is already filename-safe. Other
        // filename transforms have their own escaping rules.
        return Some(template.to_owned());
    }
    if flags!=0{return None;}
    if template=="{0.SimName}" {
        let [V::Object(subject)]=args else{return None};
        let sim=observed?;
        let Some(V::String(id))=subject.get("simId") else{return None};
        if subject.len()!=1 || sim.sim_id==0 {
            return None;
        }
        let selected_row = hash == GENERIC_SIM_NAME && id == "0";
        if !selected_row && id != &sim.sim_id.to_string() {
            return None;
        }
        let name=[sim.first_name.as_str(),sim.last_name.as_str()].into_iter()
            .filter(|part|!part.is_empty()).collect::<Vec<_>>().join(" ");
        return (!name.is_empty() && name.len()<=1024 && !name.contains('\0')).then_some(name);
    }
    // Small, unsigned UI counters have no thousands, decimal or currency
    // conventions. Do not round, apply arbitrary grammar, or discard a token.
    if let [V::Number(a),V::Number(b)]=args &&
            [*a,*b].iter().all(|v|v.is_finite() && v.fract()==0. && (0.0..=999.0).contains(v)) &&
            template.matches("{0.Number}").count()==1 && template.matches("{1.Number}").count()==1 {
        let text=template.replace("{0.Number}",&(*a as u32).to_string())
            .replace("{1.Number}",&(*b as u32).to_string());
        if !text.contains(['{','}','\\','\0']){return Some(text);}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_assets::ResourceKey;
    use external_cas_fidelity::installed::SourcePin;

    fn table(text: &str, flags: u8) -> PinnedStringTable {
        let mut raw = b"STBL\x05\0\0".to_vec();
        raw.extend(1u64.to_le_bytes());
        raw.extend([0, 0]);
        raw.extend((text.len() as u32 + 1).to_le_bytes());
        raw.extend(7u32.to_le_bytes());
        raw.push(flags);
        raw.extend((text.len() as u16).to_le_bytes());
        raw.extend(text.as_bytes());
        PinnedStringTable {
            pin: SourcePin {
                provider_path: "own-fixture.package".into(),
                key: ResourceKey {
                    type_id: 0x220557da,
                    group_id: 0,
                    instance_id: 1,
                },
                ordinal: 0,
                index_sha256: "12".repeat(32),
                payload_sha256: format!("{:x}", Sha256::digest(&raw)),
            },
            table: StringTable::parse(raw).unwrap(),
        }
    }

    #[test]
    fn exact_name_counter_and_filename_envelopes_preserve_context() {
        use crate::HostValue as V;
        let sim=crate::actor::ObservedSimInfo{sim_id:u64::MAX,first_name:"Åda".into(),
            last_name:"Test".into(),age:Some(16),species_type:Some(1),gender:None,observed_fields:Default::default()};
        let id=|id:u64|[V::Object(std::collections::BTreeMap::from([("simId".into(),V::String(id.to_string()))]))];
        assert_eq!(editor_text(GENERIC_SIM_NAME,"{0.SimName}",0,&id(u64::MAX),Some(&sim)).as_deref(),Some("Åda Test"));
        assert!(editor_text(GENERIC_SIM_NAME,"{0.SimName}",0,&id(7),Some(&sim)).is_none());
        assert!(editor_text(GENERIC_SIM_NAME,"{0.SimName}",0,&id(u64::MAX),None).is_none());
        let counts=[V::Number(4.),V::Number(5.)];
        assert_eq!(editor_text(7,"{1.Number}/{0.Number}",0,&counts,None).as_deref(),Some("5/4"));
        assert!(editor_text(7,"{0.Number}{1.Number}{unknown}",0,&counts,None).is_none());
        assert!(editor_text(7,"{0.Number}{1.Number}",0,&[V::Number(4.5),V::Number(6.)],None).is_none());
        assert_eq!(editor_text(7,"…",4,&[],None).as_deref(),Some("…"));
        assert!(editor_text(7,"file?",4,&[],None).is_none());
    }

    #[test]
    fn selected_selector_row_uses_only_the_exact_generic_name_and_ready_sim() {
        use crate::{HostValue as V, actor::ObservedSimInfo};
        let sim = ObservedSimInfo {
            sim_id: 9_007_199_254_740_993,
            first_name: "Núria".into(),
            last_name: "Rao".into(),
            age: None,
            gender: None,
            species_type: None,
            observed_fields: Default::default(),
        };
        let template = "{0.SimName}";
        let token = |id| V::Object([("simId".into(), id)].into());
        let selected = [token(V::String("0".into()))];
        let format = |sim: Option<&ObservedSimInfo>| {
            editor_text(GENERIC_SIM_NAME, template, 0, &selected, sim)
        };
        assert_eq!(format(Some(&sim)).as_deref(), Some("Núria Rao"));
        let mut next = sim.clone();
        next.sim_id += 1;
        next.first_name = "Mai".into();
        assert_eq!(format(Some(&next)).as_deref(), Some("Mai Rao"));
        assert!(format(None).is_none());
        assert!(editor_text(7, template, 0, &selected, Some(&sim)).is_none());
        assert!(editor_text(GENERIC_SIM_NAME, "{0.FirstName}", 0, &selected, Some(&sim)).is_none());
        assert!(editor_text(GENERIC_SIM_NAME, template, 4, &selected, Some(&sim)).is_none());
        assert!(editor_text(GENERIC_SIM_NAME, template, 0, &[], Some(&sim)).is_none());
        assert!(editor_text(
            GENERIC_SIM_NAME, template, 0, &[selected[0].clone(), selected[0].clone()], Some(&sim)
        ).is_none());
        let extra = V::Object([
            ("simId".into(), V::String("0".into())),
            ("firstName".into(), V::String("Unverified".into())),
        ].into());
        for invalid in [token(V::String("00".into())), token(V::Number(0.)), extra] {
            assert!(editor_text(GENERIC_SIM_NAME, template, 0, &[invalid], Some(&sim)).is_none());
        }
        let invalid = ObservedSimInfo { sim_id: 0, ..sim };
        assert!(format(Some(&invalid)).is_none());
    }
    #[test]
    fn age_labels_require_one_observed_covered_age_and_no_other_tokens() {
        let template="{T0.First choice}{DAE0.Second choice}";
        assert_eq!(age_preference(template,8).unwrap(),"First choice");
        for age in [16,32,64]{assert_eq!(age_preference(template,age).unwrap(),"Second choice");}
        for age in [0,1,2,4,24,128] {assert!(age_preference(template,age).is_err());}
        for bad in ["{T1.A}{DAE1.B}","{T0.A}", "{T0.{0.Raw}}{DAE0.B}","{T0.A}{DAE0.}","{T0.A}{DAE0.B} tail"] {
            assert!(age_preference(bad,16).is_err());
        }
    }
    #[test]
    fn unused_tokens_preserve_exact_literal_unicode_and_empty_text() {
        for text in [
            "",
            "A",
            "fifteen letters!",
            "Long source string beyond short storage",
            "é – 漢字",
        ] {
            let bank = StringBank::from_tables(vec![table(text, 0)]);
            for count in [0, 1, 2, 255, usize::MAX] {
                assert_eq!(resolve_unformatted_text(&bank, 7, count, 0).unwrap(), text);
            }
            // Fidelity's original strict API remains unchanged.
            assert!(bank.resolve_literal(7, 1, 0).is_err());
        }
    }

    #[test]
    fn consumed_tokens_escapes_flags_and_source_ambiguity_remain_unavailable() {
        for text in [
            "{0.SimFirstName}",
            "{M0.his}{F0.her}",
            "unmatched }",
            "line\\nnext",
            "a\0b",
        ] {
            let bank = StringBank::from_tables(vec![table(text, 0)]);
            assert!(resolve_unformatted_text(&bank, 7, 1, 0).is_err());
        }
        let bank = StringBank::from_tables(vec![table("literal", 0)]);
        assert!(resolve_unformatted_text(&bank, 7, 1, 4).is_err());
        assert!(resolve_unformatted_text(&bank, 8, 1, 0).is_err());
        let bank = StringBank::from_tables(vec![table("one", 0), table("two", 0)]);
        assert!(resolve_unformatted_text(&bank, 7, 1, 0).is_err());
        let bank = StringBank::from_tables(vec![table("literal", 1)]);
        assert!(resolve_unformatted_text(&bank, 7, 1, 0).is_err());
    }

    #[test]
    fn scoped_bank_rechecks_raw_pins_locale_winners_and_cancellation() {
        let cancel = AtomicBool::new(false);
        let bank = StringBank::from_tables(vec![table("literal", 0)]);
        assert_eq!(
            validate_source_bank(&bank, "en_US", &cancel)
                .unwrap()
                .lookup(7)
                .unwrap(),
            "literal"
        );
        assert!(validate_source_bank(&bank, "fr_fr", &cancel).is_err());
        let mut damaged = bank.clone();
        damaged.tables[0].table.source_bytes[0] ^= 1;
        assert!(validate_source_bank(&damaged, "en_us", &cancel).is_err());
        let mut wrong_locale = bank.clone();
        wrong_locale.tables[0].pin.key.instance_id |= 1 << 56;
        assert!(validate_source_bank(&wrong_locale, "en_us", &cancel).is_err());
        let duplicate = StringBank::from_tables(vec![table("literal", 0), table("literal", 0)]);
        assert!(validate_source_bank(&duplicate, "en_us", &cancel).is_err());
        assert!(validate_source_bank(&bank, "en_us", &AtomicBool::new(true)).is_err());
        let empty = StringBank::from_tables(vec![]);
        assert!(validate_source_bank(&empty, "en_us", &cancel).is_err());
    }
}
