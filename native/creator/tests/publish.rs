//! Provider protocol and trust-boundary tests. Transport is entirely in memory:
//! no account, socket, local server, token environment, or remote write is used.
mod common;
use common::{Fixture, fast_settings};
use external_cas_creator::{
    Dimensions, Review, RunStore, download,
    publish::{
        self, Credential, Endpoint, HttpMethod, HttpRequest, HttpResponse, PublishDestination,
        PublishProfile, PublishState, ReleaseType, Transport, TransportError, TransportErrorKind,
        UPLOAD_CHUNK_BYTES,
    },
    share::{self, Platform, ShareArtifact, ShareRequest},
};
use image::ImageEncoder;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::VecDeque,
    fs,
    io::Write,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

fn cancel() -> AtomicBool {
    AtomicBool::new(false)
}
fn credential() -> Credential {
    Credential::new("TEST-ONLY-NEVER-A-LIVE-TOKEN".into()).unwrap()
}
fn profile(platform: Platform) -> PublishProfile {
    let mut p = PublishProfile::defaults(platform).unwrap();
    p.destination = match platform {
        Platform::Tumblr => PublishDestination::Tumblr {
            blog: "fixture-blog".into(),
        },
        Platform::X => PublishDestination::X {
            user_id: "123".into(),
        },
        Platform::CurseForge => PublishDestination::CurseForge {
            project_id: 456,
            game_version_ids: vec![789],
            release_type: ReleaseType::Release,
            display_name: "Reviewed household".into(),
        },
        _ => unreachable!(),
    };
    p
}

struct TestRun {
    fixture: Fixture,
    store: RunStore,
    pack: PathBuf,
    profile: PublishProfile,
}
impl TestRun {
    fn empty(platform: Platform) -> Self {
        let mut fixture = Fixture::new();
        if platform == Platform::CurseForge {
            // Independently authored native portrait fixture. The native parser
            // recognizes the real PNG payload; no proprietary thumbnail data.
            let name = "0x00000000!0x000000000000004d.hhi";
            let mut portrait = Vec::new();
            image::codecs::png::PngEncoder::new(&mut portrait)
                .write_image(
                    &[50, 80, 120, 255].repeat(4),
                    2,
                    2,
                    image::ExtendedColorType::Rgba8,
                )
                .unwrap();
            let parsed =
                external_cas_tray::TrayDocument::from_bytes(name, portrait.clone()).unwrap();
            assert!(
                matches!(parsed.summary, external_cas_tray::DocumentSummary::Portrait { ref container, .. } if container == "png")
            );
            fs::write(fixture.source.join(name), portrait).unwrap();
            let library = external_cas_tray::scan_library(&fixture.source).unwrap();
            fixture.project = external_cas_tray::create_project(
                &library.groups[0],
                &fixture.root.path().join("project-with-native-portrait"),
            )
            .unwrap();
            fixture.draft =
                external_cas_tray::ProjectDraft::from_project(&fixture.project).unwrap();
        }
        let store = RunStore::create(&fixture.run_path(), fixture.plan(fast_settings())).unwrap();
        let pack = fixture.root.path().join("public-share-pack");
        Self {
            fixture,
            store,
            pack,
            profile: profile(platform),
        }
    }
    fn image(platform: Platform, alt: &str) -> Self {
        let mut result = Self::empty(platform);
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &[20, 70, 130, 255].repeat(4),
                2,
                2,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        result.add(
            "look/front.png",
            "still",
            &png,
            Dimensions {
                width: 2,
                height: 2,
            },
            None,
        );
        result.pack(&["look/front.png"], alt);
        result
    }
    fn add(&mut self, path: &str, kind: &str, bytes: &[u8], size: Dimensions, frames: Option<u64>) {
        let mut stage = self.store.stage(path).unwrap();
        stage.file().write_all(bytes).unwrap();
        self.store
            .commit(stage, None, kind, Some(size), frames)
            .unwrap();
        self.store
            .review(
                &[path.into()],
                Review::Approved,
                "Reviewed synthetic protocol fixture",
            )
            .unwrap();
    }
    fn request(&self, paths: &[&str], alt: &str) -> ShareRequest {
        ShareRequest {
            platform: self.profile.platform(),
            title: "Lookbook".into(),
            caption: "Four seasons".into(),
            tags: vec!["Sims4".into()],
            credits: vec!["Music: original composition".into()],
            artifacts: paths
                .iter()
                .map(|path| ShareArtifact {
                    relative_path: (*path).into(),
                    expected_sha256: self.store.manifest.artifacts[*path].sha256.clone(),
                    approved: true,
                    look_label: "Everyday".into(),
                    alt_text: alt.into(),
                })
                .collect(),
        }
    }
    fn pack(&self, paths: &[&str], alt: &str) {
        share::export_from_run(
            &self.store,
            &self.pack,
            &self.request(paths, alt),
            &cancel(),
        )
        .unwrap();
    }
    fn preview(&self) -> publish::PublishPreview {
        publish::preview_from_run(&self.store, &self.pack, &self.profile, &cancel()).unwrap()
    }
    fn publish(&self, fake: &mut Fake, stopped: &AtomicBool) -> publish::PublishOutcome {
        let preview = self.preview();
        publish::publish_with_transport(
            &self.store,
            &self.pack,
            &self.profile,
            &preview.fingerprint,
            &credential(),
            fake,
            stopped,
        )
        .unwrap()
    }
}

#[derive(Debug)]
struct Seen {
    endpoint: Endpoint,
    method: HttpMethod,
    path: String,
    content_type: Option<String>,
    body: Vec<u8>,
}
enum Step {
    Reply(u16, Value),
    Empty(u16),
    Fail(TransportError),
    Crash,
}
type CallHook = Box<dyn FnMut(usize, &AtomicBool)>;
struct Fake {
    steps: VecDeque<Step>,
    calls: Vec<Seen>,
    waits: usize,
    hook: Option<CallHook>,
}
impl Fake {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: steps.into(),
            calls: vec![],
            waits: 0,
            hook: None,
        }
    }
    fn none() -> Self {
        Self::new(vec![])
    }
}
impl Transport for Fake {
    fn execute(
        &mut self,
        request: HttpRequest<'_>,
        cancel: &AtomicBool,
    ) -> std::result::Result<HttpResponse, TransportError> {
        assert!(request.timeout <= Duration::from_secs(15 * 60));
        assert_eq!(request.response_limit, publish::MAX_RESPONSE_BYTES);
        let mut body = Vec::new();
        request.body.read_to_end(&mut body).unwrap();
        assert_eq!(
            body.len() as u64,
            request.content_length,
            "exact multipart byte count"
        );
        self.calls.push(Seen {
            endpoint: request.endpoint,
            method: request.method,
            path: request.path,
            content_type: request.content_type,
            body,
        });
        if let Some(hook) = self.hook.as_mut() {
            hook(self.calls.len(), cancel);
        }
        match self.steps.pop_front().expect("Unexpected HTTP request") {
            Step::Reply(status, body) => Ok(HttpResponse {
                status,
                body: serde_json::to_vec(&body).unwrap(),
            }),
            Step::Empty(status) => Ok(HttpResponse {
                status,
                body: vec![],
            }),
            Step::Fail(error) => Err(error),
            Step::Crash => panic!("Simulated process interruption after durable intent"),
        }
    }
    fn wait(&mut self, duration: Duration, cancel: &AtomicBool) -> Result<(), String> {
        assert!(duration <= Duration::from_secs(60));
        self.waits += 1;
        if cancel.load(Ordering::Relaxed) {
            Err("Publication canceled".into())
        } else {
            Ok(())
        }
    }
}
fn x_identity() -> Step {
    Step::Reply(200, json!({"data":{"id":"123"}}))
}
fn x_image() -> Step {
    Step::Reply(200, json!({"data":{"id":"201","expires_after_secs":86400}}))
}
fn x_post() -> Step {
    Step::Reply(201, json!({"data":{"id":"999","text":"accepted"}}))
}
fn tumblr_identity() -> Step {
    Step::Reply(
        200,
        json!({"response":{"user":{"blogs":[{"name":"fixture-blog"}]}}}),
    )
}

#[test]
fn profile_and_credential_cannot_select_unrelated_environment_secrets() {
    let test = TestRun::image(Platform::Tumblr, "");
    let mut invalid = test.profile.clone();
    invalid.token_env = "GITHUB_TOKEN".into();
    assert!(invalid.validate().is_err());
    invalid.token_env = "EXTERNAL_CAS_X_TOKEN".into();
    assert!(invalid.validate().is_err());
    invalid = test.profile.clone();
    invalid.destination = PublishDestination::Tumblr {
        blog: "foo/../../evil".into(),
    };
    assert!(invalid.validate().is_err());
    let path = test
        .fixture
        .root
        .path()
        .join("private-publish-profile.json");
    test.profile.save(&path).unwrap();
    assert_eq!(PublishProfile::load(&path).unwrap(), test.profile);
    assert!(!fs::read_to_string(&path).unwrap().contains("TEST-ONLY"));
    assert_eq!(format!("{:?}", credential()), "Credential([redacted])");
    assert!(Credential::new("abc\r\nAuthorization: injected".into()).is_err());
    let mut raw = serde_json::to_value(&test.profile).unwrap();
    raw["token"] = json!("should never deserialize");
    assert!(serde_json::from_value::<PublishProfile>(raw).is_err());
    assert!(PublishProfile::defaults(Platform::LoversLab).is_err());
}

#[test]
fn tumblr_uploads_concrete_npf_and_never_modifies_pack_or_logs_token() {
    let test = TestRun::image(Platform::Tumblr, "A blue dress");
    let pack_before = fs::read(test.pack.join("share.json")).unwrap();
    let image = fs::read(test.pack.join("media/0001.png")).unwrap();
    let mut fake = Fake::new(vec![
        tumblr_identity(),
        Step::Reply(201, json!({"meta":{"status":201},"response":{"id":"321"}})),
    ]);
    let outcome = test.publish(&mut fake, &cancel());
    assert!(outcome.complete);
    assert_eq!(outcome.state, PublishState::Published);
    assert_eq!(
        outcome.url.as_deref(),
        Some("https://www.tumblr.com/fixture-blog/321")
    );
    assert_eq!(fake.calls.len(), 2);
    assert_eq!(fake.calls[0].path, "/v2/user/info");
    let post = &fake.calls[1];
    assert_eq!(post.endpoint, Endpoint::Tumblr);
    assert_eq!(post.method, HttpMethod::Post);
    assert_eq!(post.path, "/v2/blog/fixture-blog/posts");
    assert!(
        post.content_type
            .as_ref()
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    let text = String::from_utf8_lossy(&post.body);
    assert!(text.contains("name=\"json\"\r\nContent-Type: application/json"));
    assert!(text.contains("\"identifier\":\"media_0\""));
    assert!(text.contains("\"state\":\"published\""));
    assert!(text.contains("\"alt_text\":\"A blue dress\""));
    assert!(text.contains("Music: original composition"));
    assert!(post.body.windows(image.len()).any(|w| w == image));
    assert_eq!(fs::read(test.pack.join("share.json")).unwrap(), pack_before);
    let journal = fs::read_to_string(
        test.store
            .root()
            .join(format!("publish/{}.json", outcome.operation_id)),
    )
    .unwrap();
    assert!(!journal.contains("TEST-ONLY-NEVER-A-LIVE-TOKEN"));
    assert!(journal.contains("321"));
    let mut never = Fake::none();
    let previous = test.publish(&mut never, &cancel());
    assert_eq!(previous.remote_ids, outcome.remote_ids);
    assert!(
        previous.complete && never.calls.is_empty(),
        "successful operation is idempotent"
    );
}

#[test]
fn current_review_pack_hash_and_preview_are_authoritative_before_first_request() {
    let mut test = TestRun::image(Platform::X, "");
    let preview = test.preview();
    test.store
        .review(&["look/front.png".into()], Review::Rejected, "Revoked")
        .unwrap();
    let mut fake = Fake::none();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            &preview.fingerprint,
            &credential(),
            &mut fake,
            &cancel()
        )
        .is_err()
    );
    assert!(fake.calls.is_empty());
    test.store
        .review(&["look/front.png".into()], Review::Approved, "Rechecked")
        .unwrap();
    let path = test.pack.join("share.json");
    let bytes = fs::read(&path).unwrap();
    let mut receipt: Value = serde_json::from_slice(&bytes).unwrap();
    receipt["caption"] = json!("An altered caption after preview");
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            &preview.fingerprint,
            &credential(),
            &mut fake,
            &cancel()
        )
        .unwrap_err()
        .contains("changed after preview")
    );
    fs::write(&path, bytes).unwrap();
    let image = test.pack.join("media/0001.png");
    let mut altered = fs::read(&image).unwrap();
    altered[20] ^= 1;
    fs::write(image, altered).unwrap();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            &preview.fingerprint,
            &credential(),
            &mut fake,
            &cancel()
        )
        .is_err()
    );
    assert!(fake.calls.is_empty());
}

#[test]
fn internal_artifact_marked_approved_never_becomes_publishable() {
    let mut test = TestRun::image(Platform::X, "");
    test.store
        .manifest
        .artifacts
        .get_mut("look/front.png")
        .unwrap()
        .kind = "music_edit_receipt".into();
    test.store.save().unwrap();
    let mut fake = Fake::none();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            "not-a-valid-preview",
            &credential(),
            &mut fake,
            &cancel()
        )
        .is_err()
    );
    assert!(fake.calls.is_empty());
}

#[test]
fn x_identity_simple_image_metadata_and_post_use_current_documented_shapes() {
    let test = TestRun::image(Platform::X, "Creator outfit preview");
    let mut fake = Fake::new(vec![
        x_identity(),
        x_image(),
        Step::Reply(200, json!({"data":{"id":"201","associated_metadata":{}}})),
        x_post(),
    ]);
    let outcome = test.publish(&mut fake, &cancel());
    assert!(outcome.complete);
    assert_eq!(
        fake.calls
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>(),
        [
            "/2/users/me",
            "/2/media/upload",
            "/2/media/metadata",
            "/2/tweets"
        ]
    );
    let metadata: Value = serde_json::from_slice(&fake.calls[2].body).unwrap();
    assert_eq!(
        metadata,
        json!({"id":"201","metadata":{"alt_text":{"text":"Creator outfit preview"}}})
    );
    let post: Value = serde_json::from_slice(&fake.calls[3].body).unwrap();
    assert_eq!(post["media"]["media_ids"], json!(["201"]));
    assert_eq!(
        post["text"],
        "Lookbook\n\nFour seasons\n\nMusic: original composition\n\n#Sims4"
    );
    assert_eq!(outcome.url.as_deref(), Some("https://x.com/i/status/999"));
    let wrong = TestRun::image(Platform::X, "");
    let mut fake = Fake::new(vec![Step::Reply(200, json!({"data":{"id":"9999"}}))]);
    let outcome = wrong.publish(&mut fake, &cancel());
    assert_eq!(outcome.state, PublishState::Prepared);
    assert!(!outcome.complete);
    assert_eq!(
        fake.calls.len(),
        1,
        "wrong account must fail before any upload"
    );
}

fn large_valid_gif() -> Vec<u8> {
    let mut bytes = Vec::new();
    let palette: Vec<u8> = (0..=255u8)
        .flat_map(|n| [n, n.rotate_left(2), n.rotate_left(4)])
        .collect();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 1024, 1024, &palette).unwrap();
        let mut seed = 0x1357_2468u32;
        for _ in 0..4 {
            let indices = (0..1024 * 1024)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            encoder
                .write_frame(&gif::Frame {
                    width: 1024,
                    height: 1024,
                    delay: 10,
                    buffer: Cow::Owned(indices),
                    ..Default::default()
                })
                .unwrap();
        }
    }
    assert!(
        (bytes.len() as u64) > UPLOAD_CHUNK_BYTES && (bytes.len() as u64) < 2 * UPLOAD_CHUNK_BYTES
    );
    bytes
}

#[test]
fn x_gif_streams_exact_chunks_then_bounded_status_before_post() {
    let mut test = TestRun::empty(Platform::X);
    let bytes = large_valid_gif();
    test.add(
        "look/spin.gif",
        "turntable_gif",
        &bytes,
        Dimensions {
            width: 1024,
            height: 1024,
        },
        Some(4),
    );
    test.pack(&["look/spin.gif"], "");
    let mut fake = Fake::new(vec![
        x_identity(),
        Step::Reply(202, json!({"data":{"id":"202","expires_after_secs":86400}})),
        Step::Empty(204),
        Step::Empty(204),
        Step::Reply(
            200,
            json!({"data":{"id":"202","processing_info":{"state":"pending","check_after_secs":1}}}),
        ),
        Step::Reply(
            200,
            json!({"data":{"id":"202","processing_info":{"state":"succeeded"}}}),
        ),
        x_post(),
    ]);
    let outcome = test.publish(&mut fake, &cancel());
    assert!(outcome.complete);
    assert_eq!(fake.waits, 1);
    assert_eq!(
        fake.calls
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>(),
        [
            "/2/users/me",
            "/2/media/upload/initialize",
            "/2/media/upload/202/append",
            "/2/media/upload/202/append",
            "/2/media/upload/202/finalize",
            "/2/media/upload?command=STATUS&media_id=202",
            "/2/tweets"
        ]
    );
    let init: Value = serde_json::from_slice(&fake.calls[1].body).unwrap();
    assert_eq!(
        init,
        json!({"media_type":"image/gif","total_bytes":bytes.len(),"media_category":"tweet_gif"})
    );
    for (index, chunk) in bytes.chunks(UPLOAD_CHUNK_BYTES as usize).enumerate() {
        let body = &fake.calls[index + 2].body;
        assert!(
            String::from_utf8_lossy(body)
                .contains(&format!("name=\"segment_index\"\r\n\r\n{index}\r\n"))
        );
        assert!(
            body.windows(chunk.len()).any(|w| w == chunk),
            "the original exact segment is sent once"
        );
        assert!(
            body.len() < chunk.len() + 1024,
            "multipart overhead stays bounded"
        );
    }
}

#[test]
fn known_partial_x_upload_resumes_without_reupload_and_cancel_never_creates_post() {
    let test = TestRun::image(Platform::X, "");
    let stopped = cancel();
    let mut first = Fake::new(vec![x_identity(), x_image()]);
    first.hook = Some(Box::new(|calls, stop| {
        if calls == 2 {
            stop.store(true, Ordering::Relaxed);
        }
    }));
    let outcome = test.publish(&mut first, &stopped);
    assert_eq!(outcome.state, PublishState::Uploaded);
    assert!(!outcome.complete);
    assert_eq!(outcome.remote_ids, ["201"]);
    assert_eq!(first.calls.len(), 2);
    stopped.store(false, Ordering::Relaxed);
    let mut resume = Fake::new(vec![x_identity(), x_post()]);
    let outcome = test.publish(&mut resume, &stopped);
    assert!(outcome.complete);
    assert_eq!(
        resume
            .calls
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>(),
        ["/2/users/me", "/2/tweets"]
    );
}

#[test]
fn ambiguous_post_and_interrupted_intent_never_replay() {
    for crash in [false, true] {
        let test = TestRun::image(Platform::X, "");
        let final_step = if crash {
            Step::Crash
        } else {
            Step::Fail(TransportError {
                kind: TransportErrorKind::Timeout,
                may_have_been_sent: true,
            })
        };
        let mut first = Fake::new(vec![x_identity(), x_image(), final_step]);
        if crash {
            assert!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || test.publish(&mut first, &cancel())
                ))
                .is_err()
            );
        } else {
            let outcome = test.publish(&mut first, &cancel());
            assert_eq!(outcome.state, PublishState::Uncertain);
            assert!(!outcome.complete);
        }
        let mut never = Fake::none();
        let previous = test.publish(&mut never, &cancel());
        assert_eq!(previous.state, PublishState::Uncertain);
        assert!(!previous.complete && never.calls.is_empty());
        assert_eq!(previous.remote_ids, ["201"]);
    }
}

#[test]
fn verified_snapshot_survives_pack_change_after_preflight_without_sending_new_bytes() {
    let test = TestRun::image(Platform::Tumblr, "");
    let image_path = test.pack.join("media/0001.png");
    let original = fs::read(&image_path).unwrap();
    let mut fake = Fake::new(vec![
        tumblr_identity(),
        Step::Reply(201, json!({"response":{"id":"321"}})),
    ]);
    fake.hook = Some(Box::new(move |call, _| {
        if call == 1 {
            fs::write(&image_path, b"unreviewed replacement").unwrap();
        }
    }));
    let result = test.publish(&mut fake, &cancel());
    assert!(result.complete);
    assert!(
        fake.calls[1]
            .body
            .windows(original.len())
            .any(|w| w == original)
    );
    assert!(!String::from_utf8_lossy(&fake.calls[1].body).contains("unreviewed replacement"));
}

#[test]
fn curseforge_requires_distinct_approved_archive_and_reports_uploaded_not_published() {
    let mut test = TestRun::image(Platform::CurseForge, "Cover image");
    assert!(publish::preview_from_run(&test.store, &test.pack, &test.profile, &cancel()).is_err());
    download::prepare_household_archive(&mut test.store, &cancel()).unwrap();
    assert!(
        download::attach_reviewed_household_archive(&test.store, &test.pack, &cancel()).is_err()
    );
    test.store
        .review(
            &[download::HOUSEHOLD_ARCHIVE_PATH.into()],
            Review::Approved,
            "Entire household reviewed",
        )
        .unwrap();
    download::attach_reviewed_household_archive(&test.store, &test.pack, &cancel()).unwrap();
    let preview = test.preview();
    assert_eq!(preview.media.len(), 1);
    assert_eq!(preview.media[0].mime, "application/zip");
    let mut fake = Fake::new(vec![Step::Reply(200, json!({"id":654}))]);
    let outcome = test.publish(&mut fake, &cancel());
    assert!(outcome.complete);
    assert_eq!(outcome.state, PublishState::Uploaded);
    assert_eq!(outcome.remote_ids, ["654"]);
    assert_eq!(fake.calls[0].endpoint, Endpoint::CurseForge);
    assert_eq!(fake.calls[0].path, "/api/projects/456/upload-file");
    let body = String::from_utf8_lossy(&fake.calls[0].body);
    assert!(body.contains("name=\"metadata\""));
    assert!(body.contains("\"gameVersions\":[789]"));
    assert!(body.contains("\"releaseType\":\"release\""));
    assert!(body.contains("filename=\"household.zip\""));
    assert!(
        !body.contains("0001.png"),
        "gallery media is not smuggled into a file-upload API"
    );
    test.store
        .review(
            &[download::HOUSEHOLD_ARCHIVE_PATH.into()],
            Review::Rejected,
            "Approval revoked",
        )
        .unwrap();
    let mut never = Fake::none();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            &preview.fingerprint,
            &credential(),
            &mut never,
            &cancel()
        )
        .is_err()
    );
    assert!(never.calls.is_empty());
}

#[test]
fn refused_service_response_stays_incomplete_and_is_not_automatic_retry() {
    let test = TestRun::image(Platform::Tumblr, "");
    let mut fake = Fake::new(vec![
        tumblr_identity(),
        Step::Reply(429, json!({"detail":"TEST-ONLY-NEVER-A-LIVE-TOKEN"})),
    ]);
    let outcome = test.publish(&mut fake, &cancel());
    assert_eq!(outcome.state, PublishState::Prepared);
    assert!(!outcome.complete);
    assert!(outcome.message.contains("429"));
    assert!(
        !outcome.message.contains("TEST-ONLY"),
        "server-reflected secrets must not enter errors"
    );
    assert_eq!(fake.calls.len(), 2);
}

#[test]
fn prefixed_x_media_ids_remain_distinct_from_numeric_account_and_post_ids() {
    let test = TestRun::image(Platform::X, "");
    let mut fake = Fake::new(vec![
        x_identity(),
        Step::Reply(
            200,
            json!({"data":{"id":"3_1895000000000000000","expires_after_secs":86400}}),
        ),
        x_post(),
    ]);
    let outcome = test.publish(&mut fake, &cancel());
    assert!(outcome.complete);
    let posted: Value = serde_json::from_slice(&fake.calls[2].body).unwrap();
    assert_eq!(
        posted["media"]["media_ids"],
        json!(["3_1895000000000000000"])
    );
}

#[test]
fn curseforge_archive_only_pack_can_upload_without_an_unrelated_image() {
    let mut test = TestRun::empty(Platform::CurseForge);
    download::prepare_household_archive(&mut test.store, &cancel()).unwrap();
    test.store
        .review(
            &[download::HOUSEHOLD_ARCHIVE_PATH.into()],
            Review::Approved,
            "Reviewed download",
        )
        .unwrap();
    let request = test.request(&[], "");
    download::export_household_share_pack(&test.store, &test.pack, &request, &cancel()).unwrap();
    let preview = test.preview();
    assert_eq!(preview.media.len(), 1);
    assert_eq!(preview.media[0].file, "download/household.zip");
    let mut fake = Fake::new(vec![Step::Reply(200, json!({"id":654}))]);
    assert!(test.publish(&mut fake, &cancel()).complete);
    assert_eq!(fake.calls.len(), 1);
}

#[test]
fn malformed_success_is_uncertain_and_canceled_preflight_has_no_request() {
    let test = TestRun::image(Platform::Tumblr, "");
    let preview = test.preview();
    let stopped = AtomicBool::new(true);
    let mut never = Fake::none();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            &preview.fingerprint,
            &credential(),
            &mut never,
            &stopped
        )
        .is_err()
    );
    assert!(never.calls.is_empty());
    assert!(!test.store.root().join("publish").exists());
    let mut fake = Fake::new(vec![tumblr_identity(), Step::Empty(201)]);
    let outcome = test.publish(&mut fake, &cancel());
    assert_eq!(outcome.state, PublishState::Uncertain);
    assert!(!outcome.complete);
    assert_eq!(
        test.publish(&mut never, &cancel()).state,
        PublishState::Uncertain
    );
    assert!(never.calls.is_empty());
}

#[test]
fn media_id_cannot_inject_paths_and_exact_pack_bytes_are_preview_bound() {
    let test = TestRun::image(Platform::X, "");
    let preview = test.preview();
    let path = test.pack.join("share.json");
    let original = fs::read(&path).unwrap();
    let mut different = original.clone();
    different.push(b'\n');
    fs::write(&path, different).unwrap();
    let mut never = Fake::none();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            &preview.fingerprint,
            &credential(),
            &mut never,
            &cancel()
        )
        .is_err()
    );
    assert!(never.calls.is_empty());
    fs::write(&path, original).unwrap();
    let mut fake = Fake::new(vec![
        x_identity(),
        Step::Reply(
            200,
            json!({"data":{"id":"201&media_id=999","expires_after_secs":86400}}),
        ),
    ]);
    let outcome = test.publish(&mut fake, &cancel());
    assert_eq!(outcome.state, PublishState::Uncertain);
    assert!(!outcome.complete);
    assert_eq!(fake.calls.len(), 2);
}

#[test]
fn curseforge_refuses_source_without_required_native_portrait_before_network() {
    let mut test = TestRun::empty(Platform::X); // The generic two-file fixture has no HHI/SGI.
    test.profile = profile(Platform::CurseForge);
    download::prepare_household_archive(&mut test.store, &cancel()).unwrap();
    test.store
        .review(
            &[download::HOUSEHOLD_ARCHIVE_PATH.into()],
            Review::Approved,
            "Reviewed generic archival snapshot",
        )
        .unwrap();
    download::export_household_share_pack(
        &test.store,
        &test.pack,
        &test.request(&[], ""),
        &cancel(),
    )
    .unwrap();
    let error =
        publish::preview_from_run(&test.store, &test.pack, &test.profile, &cancel()).unwrap_err();
    assert!(error.contains(".hhi or .sgi"), "{error}");
    let mut never = Fake::none();
    assert!(
        publish::publish_with_transport(
            &test.store,
            &test.pack,
            &test.profile,
            "unconfirmed",
            &credential(),
            &mut never,
            &cancel()
        )
        .is_err()
    );
    assert!(never.calls.is_empty());
}
