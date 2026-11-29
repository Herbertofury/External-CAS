mod common;

use common::{Fixture, fast_settings};
use external_cas_creator::{
    Dimensions, Review, RunStore, media,
    publish::{PublishDestination, PublishProfile},
    share::Platform,
};
use std::{
    ffi::OsStr,
    fs,
    path::Path,
    process::{Command, Output},
};

fn invoke(executable: &OsStr, args: &[&OsStr]) -> Output {
    Command::new(executable)
        .args(args)
        .env_remove("EXTERNAL_CAS_TUMBLR_TOKEN")
        .env_remove("EXTERNAL_CAS_X_TOKEN")
        .env_remove("EXTERNAL_CAS_CURSEFORGE_TOKEN")
        .output()
        .unwrap()
}

fn success(executable: &OsStr, args: &[&OsStr]) -> serde_json::Value {
    let output = invoke(executable, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
#[ignore = "requires actual console executable in EXTERNAL_CAS_CLI; no accounts or network writes"]
fn console_household_download_review_attachment_and_publish_preflight() {
    let executable = std::env::var_os("EXTERNAL_CAS_CLI").expect("Set EXTERNAL_CAS_CLI");
    let fixture = Fixture::new();
    let original = fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap();
    let run = fixture.run_path();
    let mut store = RunStore::create(&run, fixture.plan(fast_settings())).unwrap();
    let size = Dimensions {
        width: 64,
        height: 128,
    };
    let mut staged = store.stage("review/hero.png").unwrap();
    media::write_png(staged.file(), size, &[37, 99, 170, 255].repeat(64 * 128)).unwrap();
    store
        .commit(staged, None, "still", Some(size), None)
        .unwrap();
    store
        .review(
            &["review/hero.png".into()],
            Review::Approved,
            "Independent fixture",
        )
        .unwrap();
    drop(store);

    let delivery = success(
        &executable,
        &[
            "delivery".as_ref(),
            "--run".as_ref(),
            run.as_os_str(),
            "--platform".as_ref(),
            "x".as_ref(),
            "--artifact".as_ref(),
            "review/hero.png".as_ref(),
        ],
    );
    assert_eq!(delivery["artifacts"][0]["path"], "review/hero.png");
    assert_eq!(delivery["artifacts"][0]["review"], "approved");
    assert!(
        !run.join("delivery").exists(),
        "A compatible original should not be encoded again"
    );

    // Creating a household download always needs the entire-household choice.
    let no_choice = invoke(
        &executable,
        &["download".as_ref(), "--run".as_ref(), run.as_os_str()],
    );
    assert!(!no_choice.status.success());
    assert!(!run.join("downloads/entire-household-tray.zip").exists());
    success(
        &executable,
        &[
            "download".as_ref(),
            "--run".as_ref(),
            run.as_os_str(),
            "--entire-household".as_ref(),
        ],
    );
    let store = RunStore::open(&run).unwrap();
    assert_eq!(
        store.manifest.artifacts["downloads/entire-household-tray.zip"].review,
        Review::Pending
    );
    drop(store);

    // Approving the image did not approve the new native household archive.
    let pack = fixture.root.path().join("public-pack");
    let share_args = [
        "share".as_ref(),
        "--run".as_ref(),
        run.as_os_str(),
        "--platform".as_ref(),
        "tumblr".as_ref(),
        "--out".as_ref(),
        pack.as_os_str(),
        "--include-household".as_ref(),
        "--caption".as_ref(),
        "A public fixture caption".as_ref(),
    ];
    assert!(!invoke(&executable, &share_args).status.success());
    assert!(
        !pack.exists(),
        "An unapproved archive must fail before creating a pack"
    );
    success(
        &executable,
        &[
            "review".as_ref(),
            "--run".as_ref(),
            run.as_os_str(),
            "--artifact".as_ref(),
            "downloads/entire-household-tray.zip".as_ref(),
            "--approve".as_ref(),
        ],
    );
    let receipt = success(&executable, &share_args);
    assert_eq!(receipt["status"], "prepared_not_published");
    assert_eq!(receipt["media"].as_array().unwrap().len(), 1);
    assert!(receipt.get("household_download").is_some());
    assert!(pack.join("download/household.zip").is_file());
    assert!(pack.join("download.json").is_file());
    assert!(!pack.join("DOWNLOAD_INCOMPLETE").exists());
    for name in ["share.json", "download.json"] {
        let public = fs::read_to_string(pack.join(name)).unwrap();
        assert!(!public.contains(&fixture.root.path().to_string_lossy().to_string()));
        assert!(!public.contains("token_env"));
        assert!(!public.contains("source_project"));
    }

    let template = success(
        &executable,
        &[
            "publish-profile".as_ref(),
            "--platform".as_ref(),
            "tumblr".as_ref(),
        ],
    );
    assert_eq!(template["token_env"], "EXTERNAL_CAS_TUMBLR_TOKEN");
    let mut profile = PublishProfile::defaults(Platform::Tumblr).unwrap();
    profile.destination = PublishDestination::Tumblr {
        blog: "fixture-blog".into(),
    };
    let profile_path = fixture.root.path().join("publication-profile.json");
    profile.save(&profile_path).unwrap();
    let preview_args = [
        "publish-preview".as_ref(),
        "--run".as_ref(),
        run.as_os_str(),
        "--pack".as_ref(),
        pack.as_os_str(),
        "--profile".as_ref(),
        profile_path.as_os_str(),
    ];
    let preview = success(&executable, &preview_args);
    assert_eq!(
        preview["media"].as_array().unwrap().len(),
        1,
        "ZIP must not become social media"
    );
    assert!(
        preview["text"]
            .as_str()
            .unwrap()
            .contains("A public fixture caption")
    );
    let fingerprint = preview["fingerprint"].as_str().unwrap();
    assert_eq!(fingerprint.len(), 64);

    // No confirm means no credentials, network, or journal mutation.
    let no_confirm = invoke(
        &executable,
        &[
            "publish".as_ref(),
            "--run".as_ref(),
            run.as_os_str(),
            "--pack".as_ref(),
            pack.as_os_str(),
            "--profile".as_ref(),
            profile_path.as_os_str(),
            "--fingerprint".as_ref(),
            fingerprint.as_ref(),
        ],
    );
    assert!(!no_confirm.status.success());
    assert!(String::from_utf8_lossy(&no_confirm.stderr).contains("--confirm"));
    assert!(!Path::new(&run).join("publish").exists());

    // A copied public file cannot preserve a revoked approval.
    success(
        &executable,
        &[
            "review".as_ref(),
            "--run".as_ref(),
            run.as_os_str(),
            "--artifact".as_ref(),
            "review/hero.png".as_ref(),
            "--reject".as_ref(),
        ],
    );
    assert!(!invoke(&executable, &preview_args).status.success());
    assert_eq!(
        fs::read(fixture.source.join(common::HOUSEHOLD)).unwrap(),
        original
    );
}
