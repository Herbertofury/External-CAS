// SPDX-License-Identifier: GPL-3.0-or-later
//! Current imported-editor trait-vector projection, not a live game tracker.
//! The observed native callback returns the whole selected working vector;
//! original source UI performs its own classification afterwards.
use crate::HostValue;

/// Preserve the complete caller-observed working vector, including order and
/// duplicate IDs. None is unobserved and cannot become an observed empty array.
/// The caller owns the selected-Sim/revision/source-pin association.
pub fn project(observed: Option<&[u64]>) -> Result<HostValue, String> {
    let ids = observed.ok_or("Current working trait vector was not observed")?;
    Ok(HostValue::List(
        ids.iter()
            .map(|id| HostValue::String(id.to_string()))
            .collect(),
    ))
}

/// Reject a synthetic or lossy ID representation at the host-service boundary.
pub fn validate(packet: &HostValue) -> Result<(), String> {
    let HostValue::List(ids) = packet else {
        return Err("Equipped traits must be an observed full ID array".into());
    };
    for value in ids {
        let HostValue::String(raw) = value else {
            return Err("Equipped trait ID must be a UInt64 decimal String".into());
        };
        let id: u64 = raw
            .parse()
            .map_err(|_| "Equipped trait ID is outside UInt64")?;
        if id.to_string() != *raw {
            return Err("Equipped trait ID is not canonical UInt64 decimal".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_vector_keeps_full_width_duplicates_order_and_absence() {
        let ids = [u64::MAX, 7, u64::MAX, 0];
        let packet = project(Some(&ids)).unwrap();
        assert_eq!(
            packet,
            HostValue::List(vec![
                HostValue::String(u64::MAX.to_string()),
                HostValue::String("7".into()),
                HostValue::String(u64::MAX.to_string()),
                HostValue::String("0".into())
            ])
        );
        validate(&packet).unwrap();
        assert!(project(None).is_err());
        assert_eq!(project(Some(&[])).unwrap(), HostValue::List(vec![]));
    }
    #[test]
    fn lossy_or_noncanonical_host_ids_are_refused() {
        for value in [
            HostValue::Number(7.),
            HostValue::Null,
            HostValue::String("07".into()),
            HostValue::String("-1".into()),
            HostValue::String("18446744073709551616".into()),
        ] {
            assert!(validate(&HostValue::List(vec![value])).is_err());
        }
        assert!(validate(&HostValue::Null).is_err());
    }
}
