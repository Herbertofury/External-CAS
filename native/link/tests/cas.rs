// SPDX-License-Identifier: GPL-3.0-or-later
use external_cas_link::{
    LinkError,
    cas::{
        CasDraftOrigin, CasObservation, CasObservationState, PROFILE_CAS_FOLDER, ProfileCasClient,
    },
    live::to_hex,
};
use std::fs;

const OBSERVATION: &str = r#"{
    "protocol":1,"session_nonce":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"sequence":1,"state":"Active",
    "target":{"save_guid":"3","household_id":"4","sim_id":"18446744073709551615",
              "owner_id":"vampire/dark","native_generation":"18446744073709551614",
              "native_session":9,"form_flags":4,"form_layer":1,"outfit_type":3,"outfit_index":1},
    "parts":[{"part_key":"0x8000000000000002","body_type":6,"color":"18446744073709551615","layer":0}],
    "coverage":{"outfit_parts_complete":true,"observed_lanes":{},"missing":["morphs-and-sliders"]}
}"#;

fn observation() -> CasObservation {
    serde_json::from_str(OBSERVATION).unwrap()
}

#[test]
fn whole_packed_color_and_exact_bound_target_survive_the_wire() {
    let observed = observation();
    let target = observed.target.as_ref().unwrap();
    assert_eq!(target.sim_id, u64::MAX);
    assert_eq!(observed.parts[0].color, u64::MAX);
    let binding = observed
        .bind_draft(target, CasDraftOrigin::Tray, [8; 32])
        .unwrap();
    let review = observed
        .prepare_color(binding, observed.parts[0].key(), u64::MAX, 9)
        .unwrap();
    assert_eq!(
        serde_json::to_value(&review).unwrap()["before"],
        u64::MAX.to_string()
    );
    review
        .validate_for(&observed, review.review_sha256)
        .unwrap();
    let mut changed = observed.clone();
    changed.target.as_mut().unwrap().form_layer = 0;
    assert!(matches!(
        review.validate_for(&changed, review.review_sha256),
        Err(LinkError::Stale(_))
    ));
    let mut changed = observed.clone();
    changed.sequence += 2; // The Sim was selected again after visiting a different target.
    assert!(matches!(
        review.validate_for(&changed, review.review_sha256),
        Err(LinkError::Stale(_))
    ));
    let mut changed = observed.clone();
    changed
        .coverage
        .observed_lanes
        .insert("active-panel-preset".into(), [3; 32]);
    assert!(matches!(
        review.validate_for(&changed, review.review_sha256),
        Err(LinkError::Stale(_))
    ));
    let mut modified = review.clone();
    modified.after = 10;
    assert!(matches!(
        modified.validate_for(&observed, review.review_sha256),
        Err(LinkError::Invalid(_))
    ));
}

#[test]
fn duplicate_part_or_different_draft_target_cannot_prepare_apply() {
    let mut observed = observation();
    let mut wrong = observed.target.as_ref().unwrap().clone();
    wrong.outfit_index = 0;
    assert!(
        observed
            .bind_draft(&wrong, CasDraftOrigin::Save, [8; 32])
            .is_err()
    );
    observed.parts.push(observed.parts[0].clone());
    let binding = observed
        .bind_draft(
            observed.target.as_ref().unwrap(),
            CasDraftOrigin::Live,
            [8; 32],
        )
        .unwrap();
    assert!(
        observed
            .prepare_color(binding, observed.parts[0].key(), u64::MAX, 4)
            .is_err()
    );
}

#[test]
fn profile_client_reads_and_checks_pairing_but_write_remains_gated() {
    let temp = scratch();
    let nonce = ProfileCasClient::invite(temp.path()).unwrap();
    let client = ProfileCasClient::open(temp.path(), nonce).unwrap();
    let mut observed = observation();
    let path = temp
        .path()
        .join(PROFILE_CAS_FOLDER)
        .join(to_hex(&nonce))
        .join("observation.json");
    fs::write(&path, serde_json::to_vec(&observed).unwrap()).unwrap();
    assert!(matches!(client.observe(), Err(LinkError::Stale(_))));
    observed.session_nonce = nonce;
    fs::write(&path, serde_json::to_vec(&observed).unwrap()).unwrap();
    let observed = client.observe().unwrap();
    let binding = observed
        .bind_draft(
            observed.target.as_ref().unwrap(),
            CasDraftOrigin::Tray,
            [7; 32],
        )
        .unwrap();
    let review = observed
        .prepare_color(binding, observed.parts[0].key(), u64::MAX, 10)
        .unwrap();
    assert!(matches!(
        client.apply_color(&review, review.review_sha256),
        Err(LinkError::Unsupported(_))
    ));
    assert_eq!(client.observe().unwrap(), observed);
}

#[cfg(windows)]
#[test]
fn windows_watch_delivers_atomic_updates_and_rejects_replayed_sequence() {
    use std::time::Duration;
    let temp = scratch();
    let nonce = ProfileCasClient::invite(temp.path()).unwrap();
    let client = ProfileCasClient::open(temp.path(), nonce).unwrap();
    let directory = temp.path().join(PROFILE_CAS_FOLDER).join(to_hex(&nonce));
    let mut watch = client.watch().unwrap();
    let mut observed = observation();
    observed.session_nonce = nonce;
    let publish = |observation: &CasObservation| {
        fs::write(
            directory.join("observation.part"),
            serde_json::to_vec(observation).unwrap(),
        )
        .unwrap();
        fs::rename(
            directory.join("observation.part"),
            directory.join("observation.json"),
        )
        .unwrap();
    };
    publish(&observed);
    assert_eq!(
        watch.wait_next(Duration::from_secs(1)).unwrap(),
        Some(&observed)
    );
    observed.sequence = 2;
    observed.state = CasObservationState::Unavailable;
    observed.target = None;
    observed.parts.clear();
    observed.coverage = Default::default();
    publish(&observed);
    assert_eq!(
        watch.wait_next(Duration::from_secs(1)).unwrap(),
        Some(&observed)
    );
    observed.sequence = 1;
    publish(&observed);
    assert!(matches!(
        watch.wait_next(Duration::from_secs(1)),
        Err(LinkError::Replay)
    ));
}

#[cfg(windows)]
#[test]
fn a_new_invitation_revokes_the_old_atomic_observation_without_a_game_event() {
    use std::time::Duration;
    let temp = scratch();
    let nonce = ProfileCasClient::invite(temp.path()).unwrap();
    let client = ProfileCasClient::open(temp.path(), nonce).unwrap();
    let directory = temp.path().join(PROFILE_CAS_FOLDER).join(to_hex(&nonce));
    let mut observed = observation();
    observed.session_nonce = nonce;
    fs::write(
        directory.join("observation.json"),
        serde_json::to_vec(&observed).unwrap(),
    )
    .unwrap();
    let mut watcher = client.watch().unwrap();
    assert_eq!(watcher.current(), Some(&observed));
    assert_ne!(ProfileCasClient::invite(temp.path()).unwrap(), nonce);
    assert!(matches!(
        watcher.wait_next(Duration::from_secs(1)),
        Err(LinkError::Stale(_))
    ));
    assert!(watcher.current().is_none());
    assert!(matches!(client.observe(), Err(LinkError::Stale(_))));
}

fn scratch() -> tempfile::TempDir {
    std::env::var_os("EXTERNAL_CAS_TEST_SCRATCH").map_or_else(
        || tempfile::tempdir().unwrap(),
        |root| tempfile::tempdir_in(root).unwrap(),
    )
}
