// SPDX-License-Identifier: GPL-3.0-or-later
//! Default-pronoun source strings, independent of any Sim's selected pronouns.
//! Only the observed M0/F0/N0 alternative grammar is supported here.
use crate::HostValue;
use external_cas_fidelity::{installed::SourcePin, localization::StringBank};

/// Native initializer286870 reads these keys in this exact order.
pub const DEFAULT_PRONOUN_KEYS: [u32; 5] = [
    0x1b9d_388e,
    0x72fb_e28d,
    0x89a2_aa3b,
    0x5e77_b2a8,
    0x8473_abb0,
];

#[derive(Clone, Debug)]
pub struct DefaultPronounStrings {
    /// Raw selected strings remain available for provenance and future grammar.
    pub source: [String; 5],
    /// Native service order: masculine0x1000, feminine0x2000, neutral0x3000.
    pub values: [String; 3],
    pub source_pins: Vec<SourcePin>,
}
impl DefaultPronounStrings {
    pub fn load(bank: &StringBank) -> Result<Self, String> {
        let source = DEFAULT_PRONOUN_KEYS
            .map(|key| bank.lookup(key).map(str::to_owned))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .map_err(|_| "Default pronoun source extent differs")?;
        let mut result = Self::from_source(source)?;
        result.source_pins = bank.source_pins();
        Ok(result)
    }
    pub fn from_source(source: [String; 5]) -> Result<Self, String> {
        let mut values: [String; 3] = Default::default();
        for raw in &source {
            let alternatives = observed_alternatives(raw)?;
            for (value, alternative) in values.iter_mut().zip(alternatives) {
                value.push_str(alternative);
                // Original initializer appends the separator after every field,
                // including the final reflexive field; do not trim it.
                value.push('|');
            }
        }
        Ok(Self {
            source,
            values,
            source_pins: Vec::new(),
        })
    }
    pub fn packet(&self) -> HostValue {
        HostValue::List(self.values.iter().cloned().map(HostValue::String).collect())
    }
}

/// Restrict the implementation to a complete, unique set of the observed
/// gender alternatives. Unknown/nested grammar is refused rather than echoed,
/// translated, normalized or treated as a Sim's actual selected identity.
fn observed_alternatives(raw: &str) -> Result<[&str; 3], String> {
    let mut rest = raw;
    let mut result: [Option<&str>; 3] = [None; 3];
    while !rest.is_empty() {
        let (index, body) = if let Some(body) = rest.strip_prefix("{M0.") {
            (0, body)
        } else if let Some(body) = rest.strip_prefix("{F0.") {
            (1, body)
        } else if let Some(body) = rest.strip_prefix("{N0.") {
            (2, body)
        } else {
            return Err("Default pronoun localization contains unqualified grammar".into());
        };
        let (text, remaining) = body
            .split_once('}')
            .ok_or("Default pronoun alternative is unterminated")?;
        if text.contains(['{', '|', '\0']) || result[index].replace(text).is_some() {
            return Err("Default pronoun alternative is nested, duplicated or contains a reserved delimiter".into());
        }
        rest = remaining;
    }
    result
        .map(|value| value.ok_or("Default pronoun gender alternative is absent"))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .try_into()
        .map_err(|_| "Default pronoun alternative extent differs".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_source_language_order_and_trailing_separator() {
        let source = [
            "{N0.γ}{M0.α}{F0.β}",
            "{M0.a}{F0.b}{N0.c}",
            "{M0.}{F0.B}{N0.C}",
            "{M0.x x}{F0.y'y}{N0.z-z}",
            "{M0.Z}{F0.Y}{N0.X}",
        ]
        .map(str::to_owned);
        let p = DefaultPronounStrings::from_source(source.clone()).unwrap();
        assert_eq!(p.source, source);
        assert_eq!(p.values, ["α|a||x x|Z|", "β|b|B|y'y|Y|", "γ|c|C|z-z|X|"]);
        assert_eq!(
            p.packet(),
            HostValue::List(p.values.into_iter().map(HostValue::String).collect())
        );
    }
    #[test]
    fn unknown_or_incomplete_grammar_never_becomes_defaults() {
        for bad in [
            "",
            "he",
            "{M0.a}{F0.b}",
            "{M0.a}{F0.b}{N0.c}{M0.d}",
            "{M0.a}{F0.b}{N1.c}",
            "{M0.a}{F0.b}{N0.c",
            "{M0.a}{F0.b}{N0.{x}}",
            "{M0.a|b}{F0.b}{N0.c}",
        ] {
            assert!(
                DefaultPronounStrings::from_source(std::array::from_fn(|_| bad.into())).is_err(),
                "{bad}"
            );
        }
    }
}
