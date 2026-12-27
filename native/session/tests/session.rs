use external_cas_session::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct PrivateRoot(PathBuf);
impl PrivateRoot {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "external-cas-session-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }
    fn store(&self) -> SessionStore {
        SessionStore::at(&self.0).unwrap()
    }
}
impl Drop for PrivateRoot {
    fn drop(&mut self) {
        // Only flat files from this exclusive test root are removed. No recursive
        // deletion or following links, including when a test failed midway.
        if let Ok(entries) = fs::read_dir(&self.0) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file()) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let _ = fs::remove_dir(&self.0);
    }
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn fixture(root: &PrivateRoot, name: &str, schema: u32, payload: Value) -> PathBuf {
    let payload = serde_json::to_string(&payload).unwrap();
    let snapshot = format!(
        "{{\"format\":\"external-cas-session\",\"schema\":{schema},\"created_unix_ns\":\"1\",\"payload_sha256\":\"{}\",\"payload\":{payload}}}",
        hash(payload.as_bytes())
    );
    let path = root.0.join(name);
    fs::write(&path, snapshot.as_bytes()).unwrap();
    commit(&path, 1);
    path
}
fn commit(path: &std::path::Path, schema: u32) {
    let bytes = fs::read(path).unwrap();
    fs::write(path.with_extension("complete"),serde_json::to_vec(&json!({"format":"external-cas-session-commit","schema":schema,"file_name":path.file_name().unwrap().to_str().unwrap(),"snapshot_sha256":hash(&bytes),"byte_length":bytes.len()})).unwrap()).unwrap();
}
fn latest_name() -> &'static str {
    "session-999999999999999999999999999999999999999-0000000000-00000000000000000000.json"
}

#[test]
fn complete_context_roundtrips_and_preserves_unknown_same_schema_fields() {
    let root = PrivateRoot::new();
    let store = root.store();
    let mut state = SessionState::default();
    state.roots = vec![root.0.join("game assets"), root.0.join("creator assets")];
    state.project_path = Some(root.0.join("verified-project"));
    state.recovery_project_path = Some(root.0.join("unsaved-draft"));
    let mut selection = ResourceSelection::new(
        "034AEECB:00000000:0123456789ABCDEF",
        root.0.join("selected.package"),
    );
    selection.payload_sha256 = Some("a".repeat(64));
    selection.source_index_sha256 = Some("b".repeat(64));
    selection
        .extra
        .insert("future-selection-mode".into(), json!({"value":8}));
    state.selection = Some(selection);
    state.rig = Some(PinnedFile::new(
        root.0.join("explicit.grannyrig"),
        "c".repeat(64),
    ));
    let mut clip = ClipSelection::new(
        "6B20C4F3:00000000:1234567890ABCDEF",
        root.0.join("poses.package"),
        "d".repeat(64),
    );
    clip.source_index_sha256 = Some("e".repeat(64));
    state.clip = Some(clip);
    state.tick = 15.25;
    state.camera = CameraState {
        yaw: 0.5,
        pitch: 0.2,
        distance: 4.,
        target: [0.2, 0.9, -0.1],
        ..Default::default()
    };
    state.camera.extra.insert("future-lens".into(), json!(42));
    state.ui_tab = "poses".into();
    state
        .extra
        .insert("future-state".into(), json!([1,2,{"preserved":true}]));
    let first = store.save(&state).unwrap();
    assert!(first.path.exists());
    assert!(first.marker_path.exists());
    let report = store.load().unwrap();
    assert_eq!(report.state, Some(state.clone()));
    assert!(!report.recovered_from_previous);
    assert!(report.issues.is_empty());
    let second = store.save(&report.state.unwrap()).unwrap();
    assert_ne!(first.path, second.path);
    assert!(first.path.exists());
    assert_eq!(store.load().unwrap().state, Some(state));
}
#[test]
fn save_after_clock_rollback_reopens_latest_committed_context() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = PrivateRoot::new();
    // This disposable checkpoint simulates a previous launch whose UTC clock
    // was one day ahead, without touching the real host clock.
    let future = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        + 86_400_000_000_000;
    let old = fixture(
        &root,
        &format!("session-{future:039}-0000000000-00000000000000000000.json"),
        1,
        json!({"ui_tab": "sims"}),
    );
    let bytes = fs::read_to_string(&old).unwrap().replace(
        "\"created_unix_ns\":\"1\"",
        &format!("\"created_unix_ns\":\"{future}\""),
    );
    fs::write(&old, bytes.as_bytes()).unwrap();
    commit(&old, 1);
    let before_marker = fs::read(old.with_extension("complete")).unwrap();

    let mut latest = old.clone();
    for tab in ["poses", "project"] {
        let store = root.store();
        let saved = store
            .save(&SessionState {
                ui_tab: tab.into(),
                ..Default::default()
            })
            .unwrap();
        // The envelope keeps real UTC for display and receipts. Only the
        // append-only filename's sort key advances past the old checkpoint.
        let new_envelope: Value = serde_json::from_slice(&fs::read(&saved.path).unwrap()).unwrap();
        let actual_time = new_envelope["created_unix_ns"]
            .as_str()
            .unwrap()
            .parse::<u128>()
            .unwrap();
        assert!(actual_time < future);
        let loaded = root.store().load().unwrap();
        assert_eq!(loaded.state.unwrap().ui_tab, tab);
        assert!(saved.path > latest, "recovery order must move forward");
        assert_eq!(loaded.snapshot.as_ref(), Some(&saved.path));
        assert!(loaded.issues.is_empty());
        latest = saved.path;
    }

    assert_eq!(fs::read(&old).unwrap(), bytes.as_bytes());
    assert_eq!(
        fs::read(old.with_extension("complete")).unwrap(),
        before_marker
    );
}

#[test]
fn warmed_save_preflight_keeps_the_verified_filename_ordering_floor() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = PrivateRoot::new();
    let store = root.store();
    let future = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        + 86_400_000_000_000;
    let checkpoint = fixture(
        &root,
        &format!("session-{future:039}-0000000000-00000000000000000000.json"),
        SESSION_SCHEMA,
        json!({"ui_tab":"poses"}),
    );
    let loaded = store.load().unwrap();
    assert_eq!(loaded.snapshot, Some(checkpoint));

    // load() warms the marker cache. Save must still retain its verified
    // filename order floor when UTC has moved backward or repeats.
    let saved = store
        .save(&SessionState {
            ui_tab: "project".into(),
            ..Default::default()
        })
        .unwrap();
    let saved_time: u128 = saved
        .path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("session-")
        .unwrap()
        .split('-')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(saved_time, future + 1);
    assert_eq!(store.load().unwrap().snapshot, Some(saved.path));
}

#[test]
fn torn_newest_snapshot_or_marker_falls_back_without_modifying_previous() {
    let root = PrivateRoot::new();
    let store = root.store();
    let first = store.save(&SessionState::default()).unwrap();
    let original = fs::read(&first.path).unwrap();
    let second = store
        .save(&SessionState {
            ui_tab: "project".into(),
            ..Default::default()
        })
        .unwrap();
    let second_bytes = fs::read(&second.path).unwrap();
    for n in [0, 1, second_bytes.len() / 2, second_bytes.len() - 1] {
        fs::write(&second.path, &second_bytes[..n]).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.state.unwrap().ui_tab, "wardrobe");
        assert!(loaded.recovered_from_previous);
        assert!(loaded.issues.iter().any(|i| i.kind == IssueKind::Invalid));
        assert_eq!(fs::read(&first.path).unwrap(), original);
    }
    fs::write(&second.path, &second_bytes).unwrap();
    let marker = fs::read(&second.marker_path).unwrap();
    fs::write(&second.marker_path, &marker[..marker.len() / 2]).unwrap();
    assert_eq!(store.load().unwrap().state.unwrap().ui_tab, "wardrobe");
}
#[test]
fn uncommitted_snapshot_is_retained_and_never_loaded() {
    let root = PrivateRoot::new();
    let store = root.store();
    store.save(&SessionState::default()).unwrap();
    let incomplete = root.0.join(latest_name());
    fs::write(&incomplete, b"{\"private\":\"torn").unwrap();
    let report = store.load().unwrap();
    assert_eq!(report.state.unwrap().ui_tab, "wardrobe");
    assert!(report.recovered_from_previous);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IssueKind::Incomplete)
    );
    assert!(incomplete.exists());
    store
        .save(&SessionState {
            ui_tab: "sims".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fs::read(&incomplete).unwrap(), b"{\"private\":\"torn");
}
#[test]
fn unknown_future_schema_is_preserved_falls_back_and_prevents_downgrade_writes() {
    let root = PrivateRoot::new();
    let store = root.store();
    store.save(&SessionState::default()).unwrap();
    let future = fixture(
        &root,
        latest_name(),
        2,
        json!({"futurePrivateState":"do not reinterpret"}),
    );
    let original = fs::read(&future).unwrap();
    let report = store.load().unwrap();
    assert_eq!(report.state.unwrap().ui_tab, "wardrobe");
    assert_eq!(report.future_schemas, [2]);
    assert!(report.recovered_from_previous);
    assert!(matches!(
        store.save(&SessionState::default()),
        Err(SessionError::FutureSchema { .. })
    ));
    assert_eq!(fs::read(&future).unwrap(), original);
}
#[test]
fn future_commit_marker_is_retained_without_assuming_its_payload_schema() {
    let root = PrivateRoot::new();
    let store = root.store();
    store.save(&SessionState::default()).unwrap();
    let future = fixture(&root, latest_name(), 99, json!({"encoding":"future"}));
    commit(&future, 2);
    let report = store.load().unwrap();
    assert_eq!(report.future_schemas, [2]);
    assert!(matches!(
        store.save(&SessionState::default()),
        Err(SessionError::FutureSchema { .. })
    ));
    assert!(future.exists());
}
fn older_name() -> &'static str {
    "session-000000000000000000000000000000000000001-0000000000-00000000000000000000.json"
}

#[test]
fn save_preflight_refuses_older_future_marker_or_verified_envelope() {
    for (envelope_schema, marker_schema, corrupt_header) in
        [(2, 1, false), (1, 2, true), (2, 1, true)]
    {
        let root = PrivateRoot::new();
        let store = root.store();
        let latest = store.save(&SessionState::default()).unwrap();
        let older = fixture(&root, older_name(), envelope_schema, json!({"kept": true}));
        commit(&older, marker_schema);
        if corrupt_header {
            // Keep the marker as written, but break the outer hash. A future
            // marker remains a guard without loading its unknown payload;
            // an unauthenticated future envelope is only an invalid file.
            fs::write(&older, b"torn after marker").unwrap();
        }
        let before = [
            fs::read(&older).unwrap(),
            fs::read(older.with_extension("complete")).unwrap(),
            fs::read(&latest.path).unwrap(),
        ];
        let loaded = store.load().unwrap();
        assert_eq!(loaded.snapshot, Some(latest.path.clone()));
        assert!(!loaded.recovered_from_previous);
        let should_refuse = marker_schema == 2 || !corrupt_header;
        assert_eq!(!loaded.future_schemas.is_empty(), should_refuse);
        let count_before = fs::read_dir(&root.0).unwrap().count();
        let saved = store.save(&SessionState {
            ui_tab: "project".into(),
            ..Default::default()
        });
        if should_refuse {
            assert!(matches!(saved, Err(SessionError::FutureSchema { .. })));
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), count_before);
        } else {
            assert_eq!(store.load().unwrap().snapshot, Some(saved.unwrap().path));
        }
        assert_eq!(fs::read(&older).unwrap(), before[0]);
        assert_eq!(
            fs::read(older.with_extension("complete")).unwrap(),
            before[1]
        );
        assert_eq!(fs::read(&latest.path).unwrap(), before[2]);
    }
}

#[test]
fn save_preflight_does_not_remove_older_payload_or_malformed_marker_diagnostics() {
    let root = PrivateRoot::new();
    let store = root.store();
    store.save(&SessionState::default()).unwrap();
    let older = fixture(&root, older_name(), 1, json!({"ui_tab": "poses"}));
    let old_bytes = fs::read_to_string(&older)
        .unwrap()
        .replace("poses", "other");
    fs::write(&older, old_bytes.as_bytes()).unwrap();
    commit(&older, 1);
    let malformed = root.0.join(latest_name());
    fs::write(&malformed, b"torn snapshot").unwrap();
    fs::write(malformed.with_extension("complete"), b"{").unwrap();
    let before = store.load().unwrap();
    assert!(before.recovered_from_previous);
    assert!(
        before
            .issues
            .iter()
            .any(|i| i.path == older && i.message.contains("payload hash"))
    );
    assert!(
        before
            .issues
            .iter()
            .any(|i| i.path == malformed && i.kind == IssueKind::Invalid)
    );

    let saved = store
        .save(&SessionState {
            ui_tab: "sims".into(),
            ..Default::default()
        })
        .unwrap();
    let restored = store.load().unwrap();
    assert_eq!(restored.snapshot, Some(saved.path));
    assert!(restored.recovered_from_previous);
    assert_eq!(restored.state.unwrap().ui_tab, "sims");
    assert_eq!(restored.issues.len(), before.issues.len());
    assert!(
        before
            .issues
            .iter()
            .zip(restored.issues)
            .all(|(a, b)| a.path == b.path && a.kind == b.kind && a.message == b.message)
    );
    assert_eq!(fs::read(&older).unwrap(), old_bytes.as_bytes());
    assert_eq!(fs::read(&malformed).unwrap(), b"torn snapshot");
    assert_eq!(
        fs::read(malformed.with_extension("complete")).unwrap(),
        b"{"
    );
}

#[test]
fn payload_hash_mismatch_refuses_a_recommitted_but_changed_known_snapshot() {
    let root = PrivateRoot::new();
    let store = root.store();
    store.save(&SessionState::default()).unwrap();
    let corrupt = fixture(&root, latest_name(), 1, json!({"ui_tab":"project"}));
    let bytes = fs::read_to_string(&corrupt)
        .unwrap()
        .replace("project", "changed");
    fs::write(&corrupt, bytes).unwrap();
    commit(&corrupt, 1);
    let report = store.load().unwrap();
    assert_eq!(report.state.unwrap().ui_tab, "wardrobe");
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.message.contains("payload hash"))
    );
}
#[test]
fn concurrent_writers_commit_distinct_snapshots_without_overwriting() {
    let root = PrivateRoot::new();
    let store = Arc::new(root.store());
    let writers = (0..24)
        .map(|i| {
            let store = store.clone();
            std::thread::spawn(move || {
                store
                    .save(&SessionState {
                        ui_tab: format!("writer-{i}"),
                        ..Default::default()
                    })
                    .unwrap()
            })
        })
        .collect::<Vec<_>>();
    let mut paths = writers
        .into_iter()
        .map(|w| w.join().unwrap().path)
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), 24);
    for path in &paths {
        assert!(path.exists());
        assert!(path.with_extension("complete").exists());
    }
    let report = store.load().unwrap();
    assert!(report.state.unwrap().ui_tab.starts_with("writer-"));
    assert!(report.issues.is_empty());
}
#[test]
fn failed_writes_leave_existing_context_and_user_files_untouched() {
    let root = PrivateRoot::new();
    let store = root.store();
    let receipt = store.save(&SessionState::default()).unwrap();
    let before = fs::read(&receipt.path).unwrap();
    let blocking = root.0.join("not-a-directory");
    fs::write(&blocking, b"original").unwrap();
    let bad = SessionStore::at(&blocking).unwrap();
    assert!(bad.save(&SessionState::default()).is_err());
    assert_eq!(fs::read(&blocking).unwrap(), b"original");
    assert_eq!(fs::read(&receipt.path).unwrap(), before);
}
#[test]
fn source_inventory_has_no_count_cap_and_oversize_payload_fails_without_truncation() {
    let root = PrivateRoot::new();
    let store = root.store();
    let mut state = SessionState::default();
    state.roots = (0..10001)
        .map(|i| root.0.join(format!("authorized-source-{i}")))
        .collect();
    store.save(&state).unwrap();
    assert_eq!(store.load().unwrap().state.unwrap().roots.len(), 10001);
    state
        .extra
        .insert("oversize".into(), json!("x".repeat(MAX_PAYLOAD_BYTES)));
    let before = fs::read_dir(&root.0).unwrap().count();
    assert!(store.save(&state).is_err());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), before);
    assert_eq!(store.load().unwrap().state.unwrap().roots.len(), 10001);
}
#[test]
fn invalid_context_is_not_persisted_and_empty_load_creates_nothing() {
    let root = PrivateRoot::new();
    let absent = root.0.join("absent");
    let store = SessionStore::at(&absent).unwrap();
    assert!(store.load().unwrap().state.is_none());
    assert!(!absent.exists());
    let mut state = SessionState::default();
    state.tick = f32::NAN;
    assert!(store.save(&state).is_err());
    state.tick = 0.;
    state.selection = Some(ResourceSelection::new("1234", root.0.join("x.package")));
    assert!(store.save(&state).is_err());
    state.selection = None;
    state.roots.push(PathBuf::from("relative"));
    assert!(store.save(&state).is_err());
    assert!(!absent.exists());
}

#[test]
fn colliding_extension_fields_never_commit_an_unreopenable_or_changed_session() {
    let root = PrivateRoot::new();
    let store = root.store();
    let known = SessionState {
        selection: Some(ResourceSelection::new(
            "034AEECB:00000000:0123456789ABCDEF",
            root.0.join("selected.package"),
        )),
        rig: Some(PinnedFile::new(root.0.join("rig.fixture"), "a".repeat(64))),
        clip: Some(ClipSelection::new(
            "6B20C4F3:00000000:1234567890ABCDEF",
            root.0.join("clip.package"),
            "b".repeat(64),
        )),
        ..Default::default()
    };
    let good = store.save(&known).unwrap();
    let count = fs::read_dir(&root.0).unwrap().count();
    for (field, value, get_extra) in [
        (
            "tick",
            json!(3),
            top_extra as fn(&mut SessionState) -> &mut Extensions,
        ),
        ("distance", json!(4), camera_extra),
        // This optional field is omitted when absent; a collision can silently
        // become the real value on reload instead of just producing an error.
        ("payload_sha256", json!("c".repeat(64)), selection_extra),
        ("sha256", json!("d".repeat(64)), rig_extra),
        ("provider_path", json!("other.package"), clip_extra),
    ] {
        let mut bad = known.clone();
        get_extra(&mut bad).insert(field.into(), value);
        assert!(
            matches!(store.save(&bad), Err(SessionError::Invalid(reason)) if reason.contains(field)),
            "reserved field {field} was not rejected"
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), count);
        let loaded = store.load().unwrap();
        assert_eq!(loaded.snapshot, Some(good.path.clone()));
        assert_eq!(loaded.state, Some(known.clone()));
        assert!(loaded.issues.is_empty());
    }
}

#[test]
fn warmed_append_guard_detects_recommitted_future_envelope_with_restored_timestamps() {
    let root = PrivateRoot::new();
    let store = root.store();
    let receipt = store.save(&SessionState::default()).unwrap();
    // save() has already cached this exact known completion marker.
    let snapshot_time = fs::metadata(&receipt.path).unwrap().modified().unwrap();
    let marker_time = fs::metadata(&receipt.marker_path)
        .unwrap()
        .modified()
        .unwrap();
    let mut envelope: Value = serde_json::from_slice(&fs::read(&receipt.path).unwrap()).unwrap();
    envelope["schema"] = json!(SESSION_SCHEMA + 1);
    fs::write(&receipt.path, serde_json::to_vec(&envelope).unwrap()).unwrap();
    // Even a current-schema marker must not hide a valid future envelope.
    commit(&receipt.path, SESSION_SCHEMA);
    for (path, time) in [
        (&receipt.path, snapshot_time),
        (&receipt.marker_path, marker_time),
    ] {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }
    let snapshot = fs::read(&receipt.path).unwrap();
    let marker = fs::read(&receipt.marker_path).unwrap();
    let before = fs::read_dir(&root.0).unwrap().count();
    assert!(matches!(
        store.save(&SessionState::default()),
        Err(SessionError::FutureSchema { versions }) if versions == vec![SESSION_SCHEMA + 1]
    ));
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), before);
    assert_eq!(fs::read(&receipt.path).unwrap(), snapshot);
    assert_eq!(fs::read(&receipt.marker_path).unwrap(), marker);
}

#[test]
fn warmed_append_guard_checks_new_future_markers_from_another_writer() {
    let root = PrivateRoot::new();
    let store = root.store();
    store.save(&SessionState::default()).unwrap();
    let path = fixture(
        &root,
        latest_name(),
        SESSION_SCHEMA + 3,
        json!({"newer":"untouched"}),
    );
    commit(&path, SESSION_SCHEMA + 3);
    let original = fs::read(&path).unwrap();
    assert!(matches!(
        store.save(&SessionState::default()),
        Err(SessionError::FutureSchema { versions }) if versions == vec![SESSION_SCHEMA + 3]
    ));
    assert_eq!(fs::read(&path).unwrap(), original);
}

type Extensions = std::collections::BTreeMap<String, Value>;

fn top_extra(session: &mut SessionState) -> &mut Extensions {
    &mut session.extra
}
fn camera_extra(session: &mut SessionState) -> &mut Extensions {
    &mut session.camera.extra
}
fn selection_extra(session: &mut SessionState) -> &mut Extensions {
    &mut session.selection.as_mut().unwrap().extra
}
fn rig_extra(session: &mut SessionState) -> &mut Extensions {
    &mut session.rig.as_mut().unwrap().extra
}
fn clip_extra(session: &mut SessionState) -> &mut Extensions {
    &mut session.clip.as_mut().unwrap().extra
}
