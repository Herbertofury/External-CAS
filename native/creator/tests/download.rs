mod common;
use common::{Fixture, HOUSEHOLD, SIM_ID, fast_settings};
use external_cas_creator::{
    CapturePlan, CaptureSource, Dimensions, DraftIdentity, MusicChoice, Review, RunStore,
    download::{
        HOUSEHOLD_ARCHIVE_KIND, HOUSEHOLD_ARCHIVE_PATH, HOUSEHOLD_RECEIPT_PATH,
        HouseholdArchiveReceipt, PUBLIC_ARCHIVE_PATH, PUBLIC_README_PATH,
        attach_reviewed_household_archive, export_household_share_pack, prepare_household_archive,
        verify_download_attachment, verify_household_archive,
    },
    hash_file, hex_sha256,
    share::{Platform, ShareArtifact, ShareRequest, export_from_run},
};
use external_cas_tray::{
    DocumentSummary, ProjectDraft, TrayDocument, create_project, scan_library,
};
use image::ImageEncoder;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const SECOND_SIM: u64 = 0x2222_3333;
const METADATA: &str = "0x00000000!0x000000000000004d.trayitem";

fn cancel() -> AtomicBool {
    AtomicBool::new(false)
}

// Independent structural fixture writer: two real native Sim messages, one
// deliberately outside the capture selection. No game/creator bytes are used.
fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 128 {
        out.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    out.push(value as u8);
    out
}
fn integer(field: u32, value: u64) -> Vec<u8> {
    [varint(u64::from(field) << 3), varint(value)].concat()
}
fn fixed(field: u32, value: u64) -> Vec<u8> {
    [
        varint(u64::from(field) << 3 | 1),
        value.to_le_bytes().to_vec(),
    ]
    .concat()
}
fn message(field: u32, bytes: &[u8]) -> Vec<u8> {
    [
        varint(u64::from(field) << 3 | 2),
        varint(bytes.len() as u64),
        bytes.to_vec(),
    ]
    .concat()
}
fn native_sim(id: u64, name: &str) -> Vec<u8> {
    let outfit = [
        integer(1, 90),
        integer(2, 0),
        message(5, &fixed(1, 0x1234)),
        message(7, &integer(1, 8)),
        message(12, &integer(1, 0)),
        message(777, b"unknown outfit state retained"),
    ]
    .concat();
    [
        fixed(1, id),
        fixed(4, 42),
        message(5, name.as_bytes()),
        message(6, b"Household"),
        integer(7, 2),
        integer(8, 32),
        message(21, &message(1, &outfit)),
        message(991, b"unknown native Sim state retained"),
    ]
    .concat()
}
fn two_sim_fixture() -> Fixture {
    let mut fixture = Fixture::new();
    let account = [
        integer(1, 7),
        integer(2, 42),
        message(3, b"Independent household fixture"),
        message(6, &native_sim(SIM_ID, "Captured")),
        message(6, &native_sim(SECOND_SIM, "Unselected")),
    ]
    .concat();
    let payload = message(1, &account);
    let bytes = [
        1u32.to_le_bytes().to_vec(),
        (payload.len() as u32 + 4).to_le_bytes().to_vec(),
        payload,
    ]
    .concat();
    fs::write(fixture.source.join(HOUSEHOLD), bytes).unwrap();
    let metadata_payload = [
        integer(1, 77),
        message(4, b"Independent household fixture"),
        message(10, &message(2, &integer(1, 2))),
    ]
    .concat();
    fs::write(
        fixture.source.join(METADATA),
        [
            0u32.to_le_bytes().to_vec(),
            (metadata_payload.len() as u32).to_le_bytes().to_vec(),
            metadata_payload,
        ]
        .concat(),
    )
    .unwrap();
    let library = scan_library(&fixture.source).unwrap();
    fixture.project = create_project(
        &library.groups[0],
        &fixture.root.path().join("two-member-project"),
    )
    .unwrap();
    fixture.draft = ProjectDraft::from_project(&fixture.project).unwrap();
    assert_eq!(fixture.draft.appearance().unwrap().len(), 2);
    fixture
}
fn selected_plan(fixture: &Fixture) -> CapturePlan {
    CapturePlan::from_draft(
        CaptureSource {
            project: fixture.project.directory.clone(),
            game_root: fixture.root.path().join("absent-game"),
            roots: vec![],
            diagnostic_packages: vec![],
            draft: DraftIdentity::read(&fixture.draft),
        },
        &fixture.draft,
        &[SIM_ID],
        fast_settings(),
        None,
    )
    .unwrap()
}
fn archive_members(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut entries = BTreeMap::new();
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).unwrap();
        let name = std::str::from_utf8(file.name_raw()).unwrap().to_owned();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert!(entries.insert(name, bytes).is_none());
    }
    entries
}
fn snapshot_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn recurse(root: &Path, directory: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                recurse(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    recurse(root, root, &mut out);
    out
}
fn approved_image(store: &mut RunStore) -> ShareRequest {
    let mut stage = store.stage("looks/fixture/still.png").unwrap();
    image::codecs::png::PngEncoder::new(stage.file())
        .write_image(
            &[10, 90, 230, 255].repeat(4),
            2,
            2,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    let image = store
        .commit(
            stage,
            None,
            "still",
            Some(Dimensions {
                width: 2,
                height: 2,
            }),
            Some(1),
        )
        .unwrap();
    store
        .review(
            &[image.path.clone()],
            Review::Approved,
            "Fixture visual approved",
        )
        .unwrap();
    ShareRequest {
        platform: Platform::ModTheSims,
        title: "Structural fixture household".into(),
        caption: "Explicit fixture only".into(),
        tags: vec!["fixture".into()],
        credits: vec![],
        artifacts: vec![ShareArtifact {
            relative_path: image.path,
            expected_sha256: image.sha256,
            approved: true,
            look_label: "Fixture capture".into(),
            alt_text: "Independent blue square".into(),
        }],
    }
}
fn approve_archive(store: &mut RunStore) {
    store
        .review(
            &[HOUSEHOLD_ARCHIVE_PATH.into()],
            Review::Approved,
            "Reviewed all household members and native files",
        )
        .unwrap();
}

#[test]
fn entire_household_download_preserves_current_saved_native_bytes_and_originals() {
    let mut fixture = two_sim_fixture();
    let original = snapshot_files(&fixture.source);
    let parent = snapshot_files(&fixture.project.directory);
    // Use the existing native edit/save machinery, then capture the new saved
    // revision. The archive must contain these bytes, not the baseline source.
    let slot = fixture
        .draft
        .slots()
        .unwrap()
        .into_iter()
        .find(|slot| slot.sim_id == SIM_ID)
        .unwrap();
    fixture
        .draft
        .apply_slot(0, &slot, 0x9988, slot.body_type)
        .unwrap();
    let saved = fixture
        .draft
        .save_as(&fixture.root.path().join("edited-snapshot"))
        .unwrap();
    fixture.draft = ProjectDraft::from_project(&saved).unwrap();
    fixture.project = saved;
    let current = snapshot_files(&fixture.project.directory);
    let plan = selected_plan(&fixture);
    assert_eq!(plan.inventory.len(), 1);
    let mut store = RunStore::create(&fixture.run_path(), plan.clone()).unwrap();
    assert!(
        store.manifest.artifacts.is_empty(),
        "Archive preparation is opt-in"
    );
    store.manifest.complete = true;
    store.save().unwrap();
    let receipt = prepare_household_archive(&mut store, &cancel()).unwrap();
    assert!(
        store.manifest.complete,
        "Download preparation must preserve completed capture status"
    );
    assert_eq!(
        store.manifest.artifacts[HOUSEHOLD_ARCHIVE_PATH].review,
        Review::Pending
    );
    assert_eq!(
        store.manifest.artifacts[HOUSEHOLD_ARCHIVE_PATH].kind,
        HOUSEHOLD_ARCHIVE_KIND
    );
    assert_eq!(receipt.household_sim_ids, vec![SIM_ID, SECOND_SIM]);
    assert_eq!(receipt.captured_sim_ids, vec![SIM_ID]);
    assert!(receipt.contains_entire_household);
    assert!(!receipt.contains_custom_content);
    assert!(!receipt.native_game_acceptance);
    assert_eq!(receipt.source_draft.revision, 1);
    let entries = archive_members(&store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap());
    assert_eq!(entries.len(), receipt.members.len());
    assert_eq!(entries.len(), 2);
    assert!(!entries.contains_key("README.txt"));
    assert!(!entries.contains_key("SHA256SUMS.json"));
    for doc in fixture.draft.documents() {
        assert_eq!(entries[&doc.filename], doc.bytes());
        let member = receipt
            .members
            .iter()
            .find(|m| m.filename == doc.filename)
            .unwrap();
        assert_eq!(member.sha256, hex_sha256(doc.bytes()));
        assert_eq!(member.bytes, doc.bytes().len() as u64);
        let parsed =
            TrayDocument::from_bytes(&doc.filename, entries[&doc.filename].clone()).unwrap();
        if let DocumentSummary::Household(household) = parsed.summary {
            assert_eq!(
                household
                    .sims
                    .iter()
                    .map(|sim| sim.sim_id.unwrap())
                    .collect::<Vec<_>>(),
                vec![SIM_ID, SECOND_SIM]
            );
        }
    }
    assert_ne!(entries[HOUSEHOLD], original[HOUSEHOLD]);
    assert!(
        entries[HOUSEHOLD]
            .windows(b"unknown native Sim state retained".len())
            .any(|w| w == b"unknown native Sim state retained")
    );
    assert_eq!(
        verify_household_archive(&store, &cancel()).unwrap(),
        receipt
    );
    let revision = store.manifest.revision;
    assert_eq!(
        prepare_household_archive(&mut store, &cancel()).unwrap(),
        receipt
    );
    assert_eq!(
        store.manifest.revision, revision,
        "Idempotent preparation does not rewrite files or approvals"
    );
    let mut second = RunStore::create(&fixture.root.path().join("second-capture"), plan).unwrap();
    let repeat = prepare_household_archive(&mut second, &cancel()).unwrap();
    assert_eq!(
        repeat.archive_sha256, receipt.archive_sha256,
        "Fixed native bytes must produce a deterministic ZIP"
    );
    assert_eq!(snapshot_files(&fixture.source), original);
    assert_eq!(
        snapshot_files(&fixture.root.path().join("two-member-project")),
        parent
    );
    assert_eq!(snapshot_files(&fixture.project.directory), current);
    if let Some(destination) = std::env::var_os("EXTERNAL_CAS_DOWNLOAD_PROOF") {
        let destination = PathBuf::from(destination);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
            .unwrap();
        std::io::copy(
            &mut File::open(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap()).unwrap(),
            &mut output,
        )
        .unwrap();
        output.sync_all().unwrap();
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination.with_extension("json"))
            .unwrap();
        output
            .write_all(&serde_json::to_vec_pretty(&receipt).unwrap())
            .unwrap();
        output.sync_all().unwrap();
    }
}

#[test]
fn missing_soundtrack_and_original_library_do_not_block_a_verified_saved_household() {
    let fixture = Fixture::new();
    let path = fixture.root.path().join("independent-fixture-music.wav");
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    writer.write_sample(0.0f32).unwrap();
    writer.finalize().unwrap();
    let music = MusicChoice {
        sha256: hash_file(&path).unwrap(),
        path: path.clone(),
        trim_start_ms: 0,
        trim_end_ms: None,
        memory_limit_bytes: 512 * 1024 * 1024,
        gain_db: 0.0,
        fade_in_ms: 0,
        fade_out_ms: 0,
        loop_source: false,
        title: "Fixture".into(),
        artist: String::new(),
        license: String::new(),
        source_url: String::new(),
    };
    let mut store = RunStore::create(
        &fixture.run_path(),
        fixture.plan_with_music(fast_settings(), Some(music)),
    )
    .unwrap();
    let plan_bytes = fs::read(store.root().join("capture-plan.json")).unwrap();
    fs::remove_file(path).unwrap();
    fs::rename(
        &fixture.source,
        fixture.root.path().join("original-library-moved"),
    )
    .unwrap();
    assert!(store.plan.verify_draft(&fixture.draft).is_err());
    let receipt = prepare_household_archive(&mut store, &cancel()).unwrap();
    assert_eq!(
        verify_household_archive(&store, &cancel()).unwrap(),
        receipt
    );
    assert_eq!(
        fs::read(store.root().join("capture-plan.json")).unwrap(),
        plan_bytes
    );
}

#[test]
fn refuses_unknown_native_files_unsafe_names_and_changed_source() {
    for name in ["private-notes.json", "mod.package", "subfolder"] {
        let fixture = Fixture::new();
        let mut store =
            RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
        let path = fixture.project.directory.join("native").join(name);
        if name == "subfolder" {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, b"private fixture bytes").unwrap();
        }
        let error = prepare_household_archive(&mut store, &cancel()).unwrap_err();
        assert!(error.contains("unlisted"), "{error}");
        assert!(store.manifest.artifacts.is_empty());
        assert!(!store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap().exists());
    }
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    let manifest = fixture.project.directory.join("ExternalCasProject.json");
    let original = fs::read(&manifest).unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&original).unwrap();
    json["files"][0]["filename"] = "../../private.txt".into();
    fs::write(&manifest, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    assert!(prepare_household_archive(&mut store, &cancel()).is_err());
    assert!(!fixture.root.path().join("private.txt").exists());
    assert!(store.manifest.artifacts.is_empty());
    fs::write(&manifest, original).unwrap();
    prepare_household_archive(&mut store, &cancel()).unwrap();
    let native = fixture.project.directory.join("native").join(HOUSEHOLD);
    let mut bytes = fs::read(&native).unwrap();
    let offset = bytes
        .windows(b"fixture unknown outfit bytes".len())
        .position(|w| w == b"fixture unknown outfit bytes")
        .unwrap();
    bytes[offset] = b'F';
    fs::write(&native, &bytes).unwrap();
    // Internally consistent replacement project still must fail the pinned
    // capture identity, rather than only its own manifest checksum.
    let mut json: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    for member in json["files"].as_array_mut().unwrap() {
        if member["filename"] == HOUSEHOLD {
            member["sha256"] = hex_sha256(&bytes).into();
        }
    }
    fs::write(&manifest, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    external_cas_tray::reopen_project(&fixture.project.directory).unwrap();
    assert!(
        verify_household_archive(&store, &cancel())
            .unwrap_err()
            .contains("current draft")
    );
}

#[test]
fn no_overwrite_cancel_and_partial_receipt_recovery_preserve_archive_approval() {
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    assert!(prepare_household_archive(&mut store, &AtomicBool::new(true)).is_err());
    assert!(store.manifest.artifacts.is_empty());
    assert!(!store.root().join("downloads").exists());
    fs::create_dir(store.root().join("downloads")).unwrap();
    fs::write(
        store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap(),
        b"unrelated original archive",
    )
    .unwrap();
    assert!(prepare_household_archive(&mut store, &cancel()).is_err());
    assert_eq!(
        fs::read(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap()).unwrap(),
        b"unrelated original archive"
    );
    assert!(store.manifest.artifacts.is_empty());
    // Remove only this independently authored collision to exercise the next
    // state of the same disposable fixture.
    fs::remove_file(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap()).unwrap();
    let receipt = prepare_household_archive(&mut store, &cancel()).unwrap();
    approve_archive(&mut store);
    let bytes = fs::read(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap()).unwrap();
    store
        .manifest
        .artifacts
        .remove(HOUSEHOLD_RECEIPT_PATH)
        .unwrap();
    fs::remove_file(store.path(HOUSEHOLD_RECEIPT_PATH).unwrap()).unwrap();
    store.save().unwrap();
    drop(store);
    let mut store = RunStore::open(&fixture.run_path()).unwrap();
    assert_eq!(
        prepare_household_archive(&mut store, &cancel()).unwrap(),
        receipt
    );
    assert_eq!(
        store.manifest.artifacts[HOUSEHOLD_ARCHIVE_PATH].review,
        Review::Approved
    );
    assert_eq!(
        fs::read(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap()).unwrap(),
        bytes
    );
    assert!(store.invalidate(&[HOUSEHOLD_ARCHIVE_PATH.into()]).is_err());
    assert!(store.invalidate(&[HOUSEHOLD_RECEIPT_PATH.into()]).is_err());
}

// Re-pin a deliberately hostile test ZIP so the native ZIP/readback checks,
// rather than a trivial external SHA mismatch, are the rejection oracle.
fn replace_archive(store: &mut RunStore, transform: impl FnOnce(&mut BTreeMap<String, Vec<u8>>)) {
    let path = store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap();
    let mut entries = archive_members(&path);
    transform(&mut entries);
    let mut writer = ZipWriter::new(File::create(&path).unwrap());
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (name, bytes) in entries {
        writer.start_file(name, options).unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().sync_all().unwrap();
    repin_archive(store);
}
fn repin_archive(store: &mut RunStore) {
    let path = store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap();
    let sha = hash_file(&path).unwrap();
    let bytes = fs::metadata(path).unwrap().len();
    let artifact = store
        .manifest
        .artifacts
        .get_mut(HOUSEHOLD_ARCHIVE_PATH)
        .unwrap();
    artifact.sha256 = sha.clone();
    artifact.bytes = bytes;
    let path = store.path(HOUSEHOLD_RECEIPT_PATH).unwrap();
    let mut receipt: HouseholdArchiveReceipt =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt.archive_sha256 = sha;
    receipt.archive_bytes = bytes;
    let json = serde_json::to_vec_pretty(&receipt).unwrap();
    fs::write(path, &json).unwrap();
    let artifact = store
        .manifest
        .artifacts
        .get_mut(HOUSEHOLD_RECEIPT_PATH)
        .unwrap();
    artifact.sha256 = hex_sha256(&json);
    artifact.bytes = json.len() as u64;
    store.save().unwrap();
    store.verify().unwrap();
}

#[test]
fn independent_archive_readback_rejects_unknown_members_traversal_and_hidden_suffix() {
    for unsafe_name in [
        "private-credentials.json",
        "../README.txt",
        "C:\\private.txt",
    ] {
        let fixture = Fixture::new();
        let mut store =
            RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
        prepare_household_archive(&mut store, &cancel()).unwrap();
        replace_archive(&mut store, |entries| {
            let bytes = entries.remove(METADATA).unwrap();
            entries.insert(unsafe_name.into(), bytes);
        });
        let error = verify_household_archive(&store, &cancel()).unwrap_err();
        assert!(
            error.contains("unexpected") || error.contains("unsafe"),
            "{unsafe_name}: {error}"
        );
    }
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    prepare_household_archive(&mut store, &cancel()).unwrap();
    OpenOptions::new()
        .append(true)
        .open(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap())
        .unwrap()
        .write_all(b"hidden private bytes")
        .unwrap();
    repin_archive(&mut store);
    assert!(
        verify_household_archive(&store, &cancel())
            .unwrap_err()
            .contains("trailing")
    );
}

#[test]
fn approved_download_attaches_separately_with_public_receipt_and_idempotent_verification() {
    let fixture = two_sim_fixture();
    let original = snapshot_files(&fixture.source);
    let mut store = RunStore::create(&fixture.run_path(), selected_plan(&fixture)).unwrap();
    let private = prepare_household_archive(&mut store, &cancel()).unwrap();
    let request = approved_image(&mut store);
    let pack = fixture.root.path().join("public-share-pack");
    let media = export_from_run(&store, &pack, &request, &cancel()).unwrap();
    assert_eq!(media.media.len(), 1);
    assert!(!pack.join("download").exists());
    assert!(
        attach_reviewed_household_archive(&store, &pack, &cancel())
            .unwrap_err()
            .contains("approve")
    );
    assert!(!pack.join("DOWNLOAD_INCOMPLETE").exists());
    approve_archive(&mut store);
    let public = attach_reviewed_household_archive(&store, &pack, &cancel()).unwrap();
    assert_eq!(public.archive_path, PUBLIC_ARCHIVE_PATH);
    assert_eq!(public.archive_sha256, private.archive_sha256);
    assert_eq!(public.household_member_count, 2);
    assert_eq!(public.captured_member_count, 1);
    assert_eq!(
        verify_download_attachment(&pack, &cancel()).unwrap(),
        public
    );
    let serialized = String::from_utf8(fs::read(pack.join("download.json")).unwrap()).unwrap();
    assert!(!serialized.contains(&fixture.root.path().to_string_lossy().to_string()));
    assert!(!serialized.contains("source_draft"));
    assert!(!serialized.contains("household_sim_ids"));
    let checksums: serde_json::Value = serde_json::from_str(&serialized).unwrap();
    assert_eq!(checksums["household_member_count"], 2);
    assert_eq!(checksums["captured_member_count"], 1);
    assert_eq!(
        checksums["members"].as_array().unwrap().len(),
        private.members.len()
    );
    let readme = fs::read(pack.join(PUBLIC_README_PATH)).unwrap();
    let public_text = std::str::from_utf8(&readme).unwrap();
    assert!(public_text.contains("ALL 2 Sims"));
    assert!(public_text.contains("capture selected 1 Sims"));
    assert!(public_text.contains("remain outside the ZIP"));
    let members = archive_members(&pack.join(PUBLIC_ARCHIVE_PATH));
    assert_eq!(members.len(), private.members.len());
    assert!(
        members
            .keys()
            .all(|name| external_cas_tray::TrayName::parse(name).is_ok())
    );
    fs::write(pack.join(PUBLIC_README_PATH), b"unreviewed public text").unwrap();
    assert!(
        verify_download_attachment(&pack, &cancel())
            .unwrap_err()
            .contains("README")
    );
    fs::write(pack.join(PUBLIC_README_PATH), readme).unwrap();
    assert!(!pack.join("downloads").exists());
    let before = snapshot_files(&pack);
    assert_eq!(
        attach_reviewed_household_archive(&store, &pack, &cancel()).unwrap(),
        public
    );
    assert_eq!(snapshot_files(&pack), before);
    assert_eq!(snapshot_files(&fixture.source), original);
    let shared: external_cas_creator::share::ShareReceipt =
        serde_json::from_slice(&fs::read(pack.join("share.json")).unwrap()).unwrap();
    assert_eq!(
        shared.media.len(),
        1,
        "ZIP is a separate reviewed download, never social media"
    );
    assert!(!pack.join("DOWNLOAD_INCOMPLETE").exists());
    store
        .review(
            &[HOUSEHOLD_ARCHIVE_PATH.into()],
            Review::Rejected,
            "Review withdrawn",
        )
        .unwrap();
    assert!(attach_reviewed_household_archive(&store, &pack, &cancel()).is_err());
    assert_eq!(snapshot_files(&pack), before);
}

#[test]
fn archive_only_curseforge_requires_explicit_approved_household_and_completed_attachment() {
    let fixture = two_sim_fixture();
    let mut store = RunStore::create(&fixture.run_path(), selected_plan(&fixture)).unwrap();
    prepare_household_archive(&mut store, &cancel()).unwrap();
    let mut request = ShareRequest {
        platform: Platform::CurseForge,
        title: "Independent two-member household".into(),
        caption: "Entire household, no CC".into(),
        tags: vec![],
        credits: vec![],
        artifacts: vec![],
    };
    let pack = fixture.root.path().join("archive-only-cf");
    assert!(export_household_share_pack(&store, &pack, &request, &cancel()).is_err());
    assert!(
        !pack.exists(),
        "Unapproved native data must fail before any public directory is made"
    );
    approve_archive(&mut store);
    assert!(export_from_run(&store, &pack, &request, &cancel()).is_err());
    assert!(!pack.exists(), "Ordinary media exports still require media");
    request.platform = Platform::Tumblr;
    assert!(export_household_share_pack(&store, &pack, &request, &cancel()).is_err());
    assert!(
        !pack.exists(),
        "Tumblr must not accept a ZIP as an image/video post"
    );
    request.platform = Platform::CurseForge;
    let (media, download) =
        export_household_share_pack(&store, &pack, &request, &cancel()).unwrap();
    assert!(media.media.is_empty());
    assert_eq!(fs::read_dir(pack.join("media")).unwrap().count(), 0);
    assert_eq!(download.household_member_count, 2);
    assert_eq!(download.captured_member_count, 1);
    assert_eq!(
        verify_download_attachment(&pack, &cancel()).unwrap(),
        download
    );
    assert!(!pack.join("INCOMPLETE").exists());
    assert!(!pack.join("DOWNLOAD_INCOMPLETE").exists());
    assert!(
        media
            .notices
            .iter()
            .any(|notice| notice.contains("entire-household"))
    );
    let source = fs::read(store.path(HOUSEHOLD_ARCHIVE_PATH).unwrap()).unwrap();
    assert_eq!(fs::read(pack.join(PUBLIC_ARCHIVE_PATH)).unwrap(), source);
    fs::write(
        pack.join("DOWNLOAD_INCOMPLETE"),
        b"Interrupted fixture attachment",
    )
    .unwrap();
    assert!(verify_download_attachment(&pack, &cancel()).is_err());
}

#[test]
fn pack_attachment_rejects_tampering_unrelated_destinations_partial_outputs_and_traversal() {
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    prepare_household_archive(&mut store, &cancel()).unwrap();
    approve_archive(&mut store);
    let request = approved_image(&mut store);
    let unrelated = fixture.root.path().join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("private.txt"), b"keep original").unwrap();
    assert!(attach_reviewed_household_archive(&store, &unrelated, &cancel()).is_err());
    assert_eq!(
        fs::read(unrelated.join("private.txt")).unwrap(),
        b"keep original"
    );
    assert!(!unrelated.join("DOWNLOAD_INCOMPLETE").exists());
    for (index, variant) in ["media", "unknown", "partial", "marker"].iter().enumerate() {
        let pack = fixture.root.path().join(format!("pack-{index}"));
        export_from_run(&store, &pack, &request, &cancel()).unwrap();
        match *variant {
            "media" => fs::write(pack.join("media/0001.png"), b"changed fixture pixels").unwrap(),
            "unknown" => fs::write(pack.join("private-receipt.json"), b"keep local").unwrap(),
            "partial" => {
                fs::create_dir(pack.join("download")).unwrap();
                fs::write(pack.join(PUBLIC_ARCHIVE_PATH), b"prior partial bytes").unwrap();
            }
            "marker" => fs::write(
                pack.join("DOWNLOAD_INCOMPLETE"),
                b"incomplete prior attempt",
            )
            .unwrap(),
            _ => unreachable!(),
        }
        let before = snapshot_files(&pack);
        assert!(
            attach_reviewed_household_archive(&store, &pack, &cancel()).is_err(),
            "{variant}"
        );
        assert_eq!(snapshot_files(&pack), before);
    }
    let pack = fixture.root.path().join("complete");
    export_from_run(&store, &pack, &request, &cancel()).unwrap();
    attach_reviewed_household_archive(&store, &pack, &cancel()).unwrap();
    let receipt = pack.join("download.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    json["archive_path"] = "../outside.zip".into();
    fs::write(receipt, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(verify_download_attachment(&pack, &cancel()).is_err());
    assert!(!fixture.root.path().join("outside.zip").exists());
}

#[cfg(unix)]
#[test]
fn native_and_public_link_substitution_are_refused() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let mut store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
    let native = fixture.project.directory.join("native").join(HOUSEHOLD);
    let parked = fixture.root.path().join("parked-household");
    fs::rename(&native, &parked).unwrap();
    symlink(&parked, &native).unwrap();
    assert!(prepare_household_archive(&mut store, &cancel()).is_err());
    fs::remove_file(&native).unwrap();
    fs::rename(&parked, &native).unwrap();
    prepare_household_archive(&mut store, &cancel()).unwrap();
    approve_archive(&mut store);
    let request = approved_image(&mut store);
    let pack = fixture.root.path().join("share");
    export_from_run(&store, &pack, &request, &cancel()).unwrap();
    let escaped = fixture.root.path().join("escaped-download");
    fs::create_dir(&escaped).unwrap();
    symlink(&escaped, pack.join("download")).unwrap();
    assert!(attach_reviewed_household_archive(&store, &pack, &cancel()).is_err());
    assert_eq!(fs::read_dir(escaped).unwrap().count(), 0);
}
