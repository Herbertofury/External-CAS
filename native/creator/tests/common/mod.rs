//! Independently authored protobuf/Tray bytes. These are deliberately tiny
//! structural fixtures, never proprietary game resources or real Sim evidence.
#![allow(dead_code)]
use external_cas_creator::{
    CapturePlan, CaptureSettings, CaptureSource, Dimensions, DraftIdentity, FrameRate, MusicChoice,
};
use external_cas_tray::{ProjectDraft, TrayProject, create_project, scan_library};
use std::{fs, path::PathBuf};

pub const SIM_ID: u64 = 0x1234_5678;
pub const HOUSEHOLD: &str = "0x00000000!0x000000000000004d.householdbinary";
const METADATA: &str = "0x00000000!0x000000000000004d.trayitem";

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub source: PathBuf,
    pub project: TrayProject,
    pub draft: ProjectDraft,
}
impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("original-tray");
        fs::create_dir(&source).unwrap();
        fs::write(source.join(HOUSEHOLD), household()).unwrap();
        fs::write(source.join(METADATA), metadata()).unwrap();
        let library = scan_library(&source).unwrap();
        assert_eq!(library.groups.len(), 1);
        let project =
            create_project(&library.groups[0], &root.path().join("project-copy")).unwrap();
        let draft = ProjectDraft::from_project(&project).unwrap();
        Self {
            root,
            source,
            project,
            draft,
        }
    }
    pub fn plan(&self, settings: CaptureSettings) -> CapturePlan {
        self.plan_with_music(settings, None)
    }
    pub fn plan_with_music(
        &self,
        settings: CaptureSettings,
        music: Option<MusicChoice>,
    ) -> CapturePlan {
        CapturePlan::from_draft(
            CaptureSource {
                project: self.project.directory.clone(),
                game_root: self.root.path().join("synthetic-source-scope"),
                roots: vec![],
                diagnostic_packages: vec![],
                draft: DraftIdentity::read(&self.draft),
            },
            &self.draft,
            &[],
            settings,
            music,
        )
        .unwrap()
    }
    pub fn run_path(&self) -> PathBuf {
        self.root.path().join("capture-run")
    }
}

pub fn fast_settings() -> CaptureSettings {
    CaptureSettings {
        still_size: Dimensions {
            width: 16,
            height: 32,
        },
        video_size: Dimensions {
            width: 16,
            height: 32,
        },
        gif_size: Dimensions {
            width: 16,
            height: 32,
        },
        fps: FrameRate {
            numerator: 10,
            denominator: 1,
        },
        gif_fps: FrameRate {
            numerator: 5,
            denominator: 1,
        },
        standing_ms: 400,
        turntable_ms: 400,
        cinematic_ms: 400,
        transition_frames: 0,
        animate_standing: false,
        animate_turntable: false,
        animate_cinematic: false,
        allow_unqualified: true,
        ..Default::default()
    }
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 128 {
        bytes.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}
fn integer(field: u32, value: u64) -> Vec<u8> {
    let mut bytes = varint(u64::from(field) << 3);
    bytes.extend(varint(value));
    bytes
}
fn fixed64(field: u32, value: u64) -> Vec<u8> {
    let mut bytes = varint(u64::from(field) << 3 | 1);
    bytes.extend(value.to_le_bytes());
    bytes
}
fn message(field: u32, value: &[u8]) -> Vec<u8> {
    let mut bytes = varint(u64::from(field) << 3 | 2);
    bytes.extend(varint(value.len() as u64));
    bytes.extend(value);
    bytes
}
fn outfit(id: u64, category: u64) -> Vec<u8> {
    [
        integer(1, id),
        integer(2, category),
        message(5, &fixed64(1, id + 100)),
        message(7, &integer(1, 8)),
        message(12, &integer(1, 0)),
        message(701, b"fixture unknown outfit bytes"),
    ]
    .concat()
}
fn household() -> Vec<u8> {
    let occult = [
        integer(1, 4),
        message(21, &message(1, &outfit(12, 999))),
        message(990, b"unknown alternate form"),
    ]
    .concat();
    let empty = [
        integer(1, 128),
        message(991, b"unknown empty form remains present"),
    ]
    .concat();
    let tracker = [
        message(3, &occult),
        message(3, &empty),
        message(992, b"unknown tracker field"),
    ]
    .concat();
    let sim = [
        fixed64(1, SIM_ID),
        fixed64(4, 42),
        message(5, b"Fixture"),
        message(6, b"Creator"),
        integer(7, 2),
        integer(8, 32),
        message(
            21,
            &[message(1, &outfit(10, 0)), message(1, &outfit(11, 0))].concat(),
        ),
        message(30, &message(17, &tracker)),
        message(993, b"unknown original Sim state"),
    ]
    .concat();
    let account = [
        integer(1, 7),
        integer(2, 42),
        message(3, b"Structural fixture"),
        message(6, &sim),
    ]
    .concat();
    let payload = message(1, &account);
    let mut bytes = 1u32.to_le_bytes().to_vec();
    bytes.extend((payload.len() as u32 + 4).to_le_bytes());
    bytes.extend(payload);
    bytes
}
fn metadata() -> Vec<u8> {
    // Deliberately distinct metadata identity: only native Sim identity counts.
    let sim = [
        message(3, b"Fixture"),
        message(4, b"Creator"),
        integer(5, 9876),
        integer(6, 2),
        integer(9, 32),
    ]
    .concat();
    let family = [integer(1, 1), message(2, &sim)].concat();
    let payload = [
        integer(1, 77),
        message(4, b"Structural creator fixture"),
        message(10, &message(2, &family)),
    ]
    .concat();
    let mut bytes = 0u32.to_le_bytes().to_vec();
    bytes.extend((payload.len() as u32).to_le_bytes());
    bytes.extend(payload);
    bytes
}
