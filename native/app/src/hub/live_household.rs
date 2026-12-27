//! Read-only household imports. A member copy never changes the active game Sim.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::hub) struct Member {
    pub id: u64,
    pub name: String,
    pub instanced: bool,
}

pub(super) fn roster(status: &WorldStatus) -> Result<Vec<Member>, String> {
    let mut out = Vec::new();
    let household = status.selection.household_id.to_string();
    if !(1..=64).contains(&status.household_members.len()) {
        return Err("The household roster is empty or incomplete.".into());
    }
    for member in &status.household_members {
        let raw = member["id"]
            .as_str()
            .ok_or("Missing household member ID.")?;
        let id = raw
            .parse::<u64>()
            .ok()
            .filter(|v| *v > 0 && v.to_string() == raw)
            .ok_or("Invalid household member ID.")?;
        if member["household_id"].as_str() != Some(household.as_str())
            || out.iter().any(|m: &Member| m.id == id)
        {
            return Err("Household members changed or appear twice. Refresh Live Mode.".into());
        }
        let name = member["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Sim {id}"));
        let instanced = member["instanced"]
            .as_bool()
            .ok_or("Unknown household presence.")?;
        out.push(Member {
            id,
            name,
            instanced,
        });
    }
    if !out
        .iter()
        .any(|row| Some(row.id) == status.selection.active_sim_id && row.instanced)
    {
        return Err("The active Sim is no longer in this household.".into());
    }
    Ok(out)
}

fn check_roster(c: &mut OwnerClient, snapshot: &Current) -> Result<(), Failure> {
    let fresh = result(c.world_status())?;
    if fresh.selection != snapshot.world
        || roster(&fresh)? != snapshot.members
        || result(c.apex_status())?.pid != Some(snapshot.pid)
    {
        return Err("The active game or household changed. Existing tabs are safe.".into());
    }
    Ok(())
}

pub(super) fn open(
    c: &mut OwnerClient,
    snapshot: Current,
    requested: Option<u64>,
) -> Result<Change, Failure> {
    check_roster(c, &snapshot)?;
    let mut ids: Vec<_> = snapshot
        .members
        .iter()
        .filter(|row| row.instanced && requested.is_none_or(|id| id == row.id))
        .map(|row| row.id)
        .collect();
    if ids.is_empty() {
        return Err("This Sim is not available in the current household.".into());
    }
    // Open the currently controlled Sim last, so it stays selected in the hub.
    ids.sort_by_key(|&id| id == snapshot.sim.id);
    let mut pending = Vec::with_capacity(ids.len());
    for id in ids {
        let member = if id == snapshot.sim.id {
            snapshot.clone()
        } else {
            read_member(
                c,
                id,
                snapshot.world.clone(),
                snapshot.pid,
                snapshot.members.clone(),
            )?
        };
        if member.studio.pending_preview.is_some() {
            return Err("Resolve the pending preview before opening a household copy.".into());
        }
        let draft = open_card(c, &member)?;
        if draft.id != id {
            return Err("The verified Live record belongs to a different Sim.".into());
        }
        pending.push((member, draft));
    }
    // Recheck earlier members after the last read. Never publish a partial
    // group if another Sim was edited while these copies were being made.
    for (member, _) in &pending {
        let check = result(c.studio_status(member.sim.id, member.studio.current_form_flags))?;
        if check.pending_preview.is_some()
            || check.history_lane != member.studio.history_lane
            || check.revision != member.studio.revision
            || check.appearance_sha256 != member.studio.appearance_sha256
            || check.details.get("history_cursor") != member.studio.details.get("history_cursor")
        {
            return Err(
                "A household member changed during import. Refresh and review the latest version."
                    .into(),
            );
        }
    }
    check_roster(c, &snapshot)?;
    Ok(Change::Household(
        pending.into_iter().map(|(_, card)| card).collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn world() -> WorldStatus {
        serde_json::from_value(json!({
            "save_guid":"719","save_slot":3,"zone_id":"112","household_id":"887",
            "client_id":"1","active_sim_id":"18446744073709551610","world_revision":"test",
            "clock_speed":0,"household_members":[
                {"name":"One","id":"18446744073709551610","household_id":"887","instanced":true},
                {"name":"Two","id":"202","household_id":"887","instanced":true},
                {"name":"Away","id":"303","household_id":"887","instanced":false}]
        }))
        .unwrap()
    }

    #[test]
    fn valid_roster_preserves_large_ids_and_absent_members() {
        let members = roster(&world()).unwrap();
        assert_eq!(members.len(), 3);
        assert_eq!(members[0].id, 18446744073709551610);
        assert_eq!(members[1].name, "Two");
        assert!(!members[2].instanced);
    }

    #[test]
    fn foreign_duplicate_unknown_and_noncanonical_members_never_create_jobs() {
        for (key, value) in [
            ("id", json!("303")),
            ("id", json!("0202")),
            ("id", json!(202)),
            ("id", Value::Null),
            ("instanced", json!("true")),
            ("household_id", json!("888")),
        ] {
            let mut invalid = world();
            invalid.household_members[1][key] = value;
            assert!(roster(&invalid).is_err());
        }
        let mut invalid = world();
        invalid.household_members[0]["instanced"] = json!(false);
        assert!(roster(&invalid).is_err());
    }
}
