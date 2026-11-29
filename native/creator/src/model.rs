use crate::{Result, hash_file};
use external_cas_tray::{CreatorCapturePlan, ProjectDraft};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dimensions {
    pub width: u32,
    pub height: u32,
}
impl Dimensions {
    pub fn rgba_len(self) -> Result<usize> {
        if self.width == 0 || self.height == 0 {
            return Err("Capture dimensions must be positive".into());
        }
        usize::try_from(u64::from(self.width) * u64::from(self.height))
            .ok()
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| "Capture pixel allocation overflows this platform".into())
    }
    pub fn array(self) -> [u32; 2] {
        [self.width, self.height]
    }
}

/// Integer time is authoritative. No playback clock or dropped UI frame affects export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRate {
    pub numerator: u32,
    pub denominator: u32,
}
impl FrameRate {
    pub fn validate(self) -> Result<()> {
        if self.numerator == 0 || self.denominator == 0 {
            return Err("Frame rate numerator and denominator must be positive".into());
        }
        Ok(())
    }
    pub fn seconds(self, frame: u64) -> f64 {
        frame as f64 * f64::from(self.denominator) / f64::from(self.numerator)
    }
    pub fn frames_for_ms(self, millis: u32) -> Result<u32> {
        self.validate()?;
        let numerator = u64::from(millis) * u64::from(self.numerator);
        let divisor = 1000 * u64::from(self.denominator);
        u32::try_from(numerator.div_ceil(divisor))
            .map_err(|_| "Capture duration exceeds the supported frame count".into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    Standing,
    Turntable,
    Cinematic,
}
impl Motion {
    pub const ALL: [Self; 3] = [Self::Standing, Self::Turntable, Self::Cinematic];
    pub fn name(self) -> &'static str {
        match self {
            Self::Standing => "standing",
            Self::Turntable => "turntable",
            Self::Cinematic => "cinematic",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureSettings {
    pub still_size: Dimensions,
    pub video_size: Dimensions,
    pub gif_size: Dimensions,
    pub fps: FrameRate,
    pub gif_fps: FrameRate,
    pub standing_ms: u32,
    pub turntable_ms: u32,
    pub cinematic_ms: u32,
    pub stills: bool,
    pub gifs: bool,
    pub videos: bool,
    pub cinematic: bool,
    pub combined_film: bool,
    /// Lossless per-frame PNG masters remain independent of lossy video and GIF derivatives.
    pub keep_frame_masters: bool,
    pub animate_standing: bool,
    /// Freeze pose during an orbit by default: its first/last boundary is then seamless.
    pub animate_turntable: bool,
    pub animate_cinematic: bool,
    pub h264_qp: u8,
    pub gif_quality: u8,
    pub transition_frames: u32,
    /// Explicit preview export. Incomplete renderer evidence is always retained.
    pub allow_unqualified: bool,
}
impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            still_size: Dimensions {
                width: 4320,
                height: 7680,
            },
            video_size: Dimensions {
                width: 2160,
                height: 3840,
            },
            gif_size: Dimensions {
                width: 720,
                height: 1280,
            },
            fps: FrameRate {
                numerator: 60,
                denominator: 1,
            },
            gif_fps: FrameRate {
                numerator: 25,
                denominator: 1,
            },
            standing_ms: 6000,
            turntable_ms: 8000,
            cinematic_ms: 8000,
            stills: true,
            gifs: true,
            videos: true,
            cinematic: true,
            combined_film: true,
            keep_frame_masters: true,
            animate_standing: true,
            animate_turntable: false,
            animate_cinematic: true,
            h264_qp: 14,
            gif_quality: 100,
            transition_frames: 24,
            allow_unqualified: false,
        }
    }
}
impl CaptureSettings {
    pub fn validate(&self) -> Result<()> {
        self.still_size.rgba_len()?;
        self.video_size.rgba_len()?;
        self.gif_size.rgba_len()?;
        self.fps.validate()?;
        self.gif_fps.validate()?;
        if self.video_size.width % 2 != 0 || self.video_size.height % 2 != 0 {
            return Err(
                "H.264 video dimensions must be even; no automatic cropping is performed".into(),
            );
        }
        if self.gif_size.width > u16::MAX.into() || self.gif_size.height > u16::MAX.into() {
            return Err("GIF dimensions exceed the format's 16-bit extent".into());
        }
        if u64::from(self.gif_fps.numerator) > 100 * u64::from(self.gif_fps.denominator) {
            return Err("GIF cannot represent frame durations shorter than one centisecond".into());
        }
        if self.gif_quality == 0 || self.gif_quality > 100 || self.h264_qp > 51 {
            return Err("GIF quality must be 1–100 and H.264 QP 0–51".into());
        }
        if !(self.stills || self.gifs || self.videos || self.keep_frame_masters) {
            return Err("Select at least one capture output".into());
        }
        if self.combined_film && (!self.videos || !self.cinematic) {
            return Err("The combined film needs cinematic video cuts enabled".into());
        }
        for motion in Motion::ALL {
            let n = self.frame_count(motion)?;
            if n < 2 {
                return Err(format!("{} needs at least two frames", motion.name()));
            }
        }
        if self.transition_frames >= self.frame_count(Motion::Cinematic)? / 2 {
            return Err("A transition must be shorter than half a cinematic cut".into());
        }
        Ok(())
    }
    pub fn duration_ms(&self, motion: Motion) -> u32 {
        match motion {
            Motion::Standing => self.standing_ms,
            Motion::Turntable => self.turntable_ms,
            Motion::Cinematic => self.cinematic_ms,
        }
    }
    pub fn frame_count(&self, motion: Motion) -> Result<u32> {
        self.fps.frames_for_ms(self.duration_ms(motion))
    }
    pub fn gif_frame_count(&self, motion: Motion) -> Result<u32> {
        self.gif_fps.frames_for_ms(self.duration_ms(motion))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftFile {
    pub filename: String,
    pub sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftIdentity {
    pub revision: u64,
    pub documents: Vec<DraftFile>,
}
impl DraftIdentity {
    pub fn read(draft: &ProjectDraft) -> Self {
        let mut documents = draft
            .documents()
            .iter()
            .map(|doc| DraftFile {
                filename: doc.filename.clone(),
                sha256: hex_sha256(doc.bytes()),
            })
            .collect::<Vec<_>>();
        documents.sort_by(|a, b| a.filename.cmp(&b.filename));
        Self {
            revision: draft.revision(),
            documents,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureSource {
    pub project: PathBuf,
    pub game_root: PathBuf,
    pub roots: Vec<PathBuf>,
    pub diagnostic_packages: Vec<PathBuf>,
    pub draft: DraftIdentity,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MusicChoice {
    pub path: PathBuf,
    pub sha256: String,
    pub trim_start_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_end_ms: Option<u64>,
    #[serde(
        default = "default_music_memory",
        skip_serializing_if = "is_default_music_memory"
    )]
    pub memory_limit_bytes: u64,
    pub gain_db: f32,
    pub fade_in_ms: u64,
    pub fade_out_ms: u64,
    pub loop_source: bool,
    pub title: String,
    pub artist: String,
    pub license: String,
    pub source_url: String,
}
fn default_music_memory() -> u64 {
    512 * 1024 * 1024
}
fn is_default_music_memory(value: &u64) -> bool {
    *value == default_music_memory()
}
impl MusicChoice {
    pub fn verify(&self) -> Result<()> {
        if !self.gain_db.is_finite() || !(-96.0..=36.0).contains(&self.gain_db) {
            return Err("Music gain must be finite and between -96 and +36 dB".into());
        }
        if self
            .trim_end_ms
            .is_some_and(|end| end <= self.trim_start_ms)
        {
            return Err("Music trim end must follow trim start".into());
        }
        if self.memory_limit_bytes == 0 {
            return Err("Music memory budget must be positive".into());
        }
        if hash_file(&self.path)? != self.sha256 {
            return Err("Selected music changed since the capture plan was made".into());
        }
        Ok(())
    }
    pub fn credit(&self) -> String {
        [
            self.title.as_str(),
            self.artist.as_str(),
            self.license.as_str(),
            self.source_url.as_str(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub id: String,
    pub sim_id: u64,
    pub form: Option<usize>,
    pub occult_type: Option<u32>,
    pub outfit_index: usize,
    pub outfit_id: u64,
    pub category: Option<u32>,
    pub category_index: usize,
    pub form_sha256: String,
    pub outfit_sha256: String,
}
impl Look {
    /// Creator-facing descriptive text without the internal native Sim ID.
    pub fn public_label(&self) -> String {
        format!(
            "{} · category {} · outfit {}",
            self.form
                .map(|v| format!("Alternate form {}", v + 1))
                .unwrap_or_else(|| "Base form".into()),
            self.category
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".into()),
            self.category_index + 1
        )
    }
    pub fn label(&self) -> String {
        format!(
            "Sim {:016x} · {} · category {} · outfit {}",
            self.sim_id,
            self.form
                .map(|v| format!("alternate form {v}"))
                .unwrap_or_else(|| "base form".into()),
            self.category
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".into()),
            self.category_index + 1
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturePlan {
    pub schema: u32,
    pub source: CaptureSource,
    pub settings: CaptureSettings,
    pub music: Option<MusicChoice>,
    pub inventory: Vec<CreatorCapturePlan>,
    pub looks: Vec<Look>,
}
impl CapturePlan {
    pub fn from_draft(
        source: CaptureSource,
        draft: &ProjectDraft,
        sim_ids: &[u64],
        settings: CaptureSettings,
        music: Option<MusicChoice>,
    ) -> Result<Self> {
        settings.validate()?;
        if source.draft != DraftIdentity::read(draft) {
            return Err("Capture source does not match the current draft".into());
        }
        if let Some(music) = &music {
            music.verify()?;
        }
        let appearances = draft.appearance().map_err(|e| e.to_string())?;
        let mut unique = BTreeSet::new();
        for sim in &appearances {
            if !unique.insert(sim.sim_id) {
                return Err("Household contains ambiguous duplicate Sim identities".into());
            }
        }
        for id in sim_ids {
            if !unique.contains(id) {
                return Err(format!("Selected Sim {id:016x} is absent from the draft"));
            }
        }
        let mut inventory = Vec::new();
        for sim in appearances {
            if sim_ids.is_empty() || sim_ids.contains(&sim.sim_id) {
                inventory.push(
                    draft
                        .creator_capture_plan(sim.sim_id)
                        .map_err(|e| e.to_string())?,
                );
            }
        }
        if inventory.is_empty() {
            return Err("No native Sims were found in this household".into());
        }
        let looks = inventory
            .iter()
            .flat_map(|sim| {
                sim.looks.iter().map(move |look| {
                    let id = look.jobs[0]
                        .relative_path
                        .rsplit_once('/')
                        .expect("planner owns path")
                        .0
                        .to_owned();
                    Look {
                        id,
                        sim_id: sim.sim_id,
                        form: look.occult_form_index,
                        occult_type: look.occult_type,
                        outfit_index: look.outfit_index,
                        outfit_id: look.outfit_id,
                        category: look.category,
                        category_index: look.category_index,
                        form_sha256: look.form_sha256.clone(),
                        outfit_sha256: look.outfit_sha256.clone(),
                    }
                })
            })
            .collect::<Vec<_>>();
        if looks.is_empty() {
            return Err(
                "Stored forms have no outfits; no appearance is invented for capture".into(),
            );
        }
        Ok(Self {
            schema: SCHEMA_VERSION,
            source,
            settings,
            music,
            inventory,
            looks,
        })
    }
    pub fn fingerprint(&self) -> Result<String> {
        serde_json::to_vec(self)
            .map(|bytes| hex_sha256(&bytes))
            .map_err(|e| e.to_string())
    }
    pub fn verify_draft(&self, draft: &ProjectDraft) -> Result<()> {
        if self.schema != SCHEMA_VERSION {
            return Err("Unsupported creator plan schema".into());
        }
        self.settings.validate()?;
        let regenerated = Self::from_draft(
            self.source.clone(),
            draft,
            &self.inventory.iter().map(|s| s.sim_id).collect::<Vec<_>>(),
            self.settings.clone(),
            self.music.clone(),
        )?;
        if &regenerated != self {
            return Err("Capture plan inventory or settings changed; make a fresh plan".into());
        }
        Ok(())
    }
    pub fn combined_frames(&self, sim_id: u64) -> Result<u64> {
        let count = self.looks.iter().filter(|l| l.sim_id == sim_id).count() as u64;
        let frames = u64::from(self.settings.frame_count(Motion::Cinematic)?);
        count
            .checked_mul(frames)
            .and_then(|n| {
                n.checked_sub(count.saturating_sub(1) * u64::from(self.settings.transition_frames))
            })
            .ok_or_else(|| "Combined film length overflow".into())
    }
    pub fn estimate(&self) -> Result<CaptureEstimate> {
        let frames = [Motion::Standing, Motion::Turntable, Motion::Cinematic]
            .into_iter()
            .filter(|m| *m != Motion::Cinematic || self.settings.cinematic)
            .map(|m| self.settings.frame_count(m).map(u64::from))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .sum::<u64>();
        let per_frame = self.settings.video_size.rgba_len()? as u64;
        let raw_master_bytes = frames
            .checked_mul(self.looks.len() as u64)
            .and_then(|n| n.checked_mul(per_frame));
        Ok(CaptureEstimate { looks:self.looks.len(),stored_empty_forms:self.inventory.iter().map(|s|s.empty_forms.len()).sum(),
            motion_frames:frames*self.looks.len() as u64,uncompressed_master_bytes:raw_master_bytes,
            note:"PNG and video sizes depend on the scene. This is an uncompressed frame estimate, not a disk-space guarantee.".into() })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaptureEstimate {
    pub looks: usize,
    pub stored_empty_forms: usize,
    pub motion_frames: u64,
    pub uncompressed_master_bytes: Option<u64>,
    pub note: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    #[default]
    Pending,
    Approved,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    pub look_id: Option<String>,
    pub kind: String,
    pub sha256: String,
    pub bytes: u64,
    pub dimensions: Option<Dimensions>,
    pub frames: Option<u64>,
    pub review: Review,
    pub note: String,
}

pub fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
