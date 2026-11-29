//! Native Creator Studio controls. Finite workers own file IO, rendering and
//! encoding; the UI keeps only metadata and one bounded decoded preview.
use crate::creator_playback::{AudioSession, MotionPreview};
use eframe::egui;
use external_cas_creator::{
    self as creator, CapturePlan, CaptureSettings, CaptureSource, DraftIdentity, MusicChoice,
    Review, RunStore,
    run::{self, Progress},
    share::{self, Platform, ShareArtifact, ShareRequest},
    store::RunManifest,
};
use external_cas_tray::{ProjectDraft, TrayProject};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, String>;

struct SimChoice {
    id: u64,
    display_name: String,
    looks: usize,
    empty_forms: usize,
}
struct RunSnapshot {
    root: PathBuf,
    plan: CapturePlan,
    manifest: RunManifest,
}
enum Finished {
    Inventory(Vec<SimChoice>),
    Run(RunSnapshot),
    Preview {
        key: String,
        size: [usize; 2],
        rgba: Vec<u8>,
    },
    Share {
        directory: PathBuf,
        receipt: share::ShareReceipt,
    },
    Music {
        waveform: Vec<creator::audio::WaveformBin>,
        beats: Vec<f64>,
        seconds: f64,
        samples: Vec<f32>,
        sample_rate: u32,
    },
    ClipAudio {
        key: String,
        samples: Vec<f32>,
        sample_rate: u32,
    },
    Opened,
}
struct Worker {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Option<Progress>>>,
    receiver: mpsc::Receiver<Result<Finished>>,
}

struct MotionReview {
    root: PathBuf,
    key: String,
    decoder: MotionPreview,
    info: Option<creator::preview::PreviewInfo>,
    position: f64,
    anchor_position: f64,
    anchor: Instant,
    playing: bool,
    looping: bool,
    frame_start: f64,
    frame_end: f64,
}

pub struct State {
    pub open: bool,
    settings: CaptureSettings,
    choices: Vec<SimChoice>,
    selected_sims: BTreeSet<u64>,
    inventory_key: Option<(PathBuf, u64)>,
    parent_directory: Option<PathBuf>,
    run_name: String,
    music_enabled: bool,
    music_path: Option<PathBuf>,
    music_title: String,
    music_artist: String,
    music_license: String,
    music_url: String,
    music_trim_ms: u64,
    music_trim_end_ms: Option<u64>,
    music_memory_mib: u64,
    music_gain_db: f32,
    music_fade_in_ms: u64,
    music_fade_out_ms: u64,
    music_loop: bool,
    music_preview_ms: u32,
    music_waveform: Vec<creator::audio::WaveformBin>,
    music_beats: Vec<f64>,
    music_preview_seconds: f64,
    worker: Option<Worker>,
    status: String,
    error: Option<String>,
    run: Option<RunSnapshot>,
    selected_artifacts: BTreeSet<String>,
    filter: String,
    review_filter: Option<Review>,
    review_note: String,
    preview: Option<(String, egui::TextureHandle)>,
    motion: Option<MotionReview>,
    audio: Option<AudioSession>,
    audio_motion_key: Option<String>,
    platform: Platform,
    share_title: String,
    share_caption: String,
    share_tags: String,
    share_credits: String,
    last_share: Option<(PathBuf, share::ShareReceipt)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: false,
            settings: CaptureSettings::default(),
            choices: Vec::new(),
            selected_sims: BTreeSet::new(),
            inventory_key: None,
            parent_directory: None,
            run_name: format!("CreatorCapture-{}", timestamp()),
            music_enabled: false,
            music_path: None,
            music_title: String::new(),
            music_artist: String::new(),
            music_license: String::new(),
            music_url: String::new(),
            music_trim_ms: 0,
            music_trim_end_ms: None,
            music_memory_mib: 512,
            music_gain_db: 0.0,
            music_fade_in_ms: 300,
            music_fade_out_ms: 800,
            music_loop: true,
            music_preview_ms: 10_000,
            music_waveform: Vec::new(),
            music_beats: Vec::new(),
            music_preview_seconds: 0.0,
            worker: None,
            status: "Choose the Sims and capture settings, then generate a reviewable pack.".into(),
            error: None,
            run: None,
            selected_artifacts: BTreeSet::new(),
            filter: String::new(),
            review_filter: None,
            review_note: String::new(),
            preview: None,
            motion: None,
            audio: None,
            audio_motion_key: None,
            platform: Platform::Tumblr,
            share_title: String::new(),
            share_caption: String::new(),
            share_tags: "The Sims 4, Sims 4, Sim download".into(),
            share_credits: String::new(),
            last_share: None,
        }
    }
}

impl State {
    pub fn is_busy(&self) -> bool {
        self.worker.is_some()
    }
    pub fn cancel(&mut self) {
        if let Some(worker) = &self.worker {
            worker.cancel.store(true, Ordering::Relaxed);
        }
        self.stop_playback();
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        description: &str,
        work: impl FnOnce(
            Arc<AtomicBool>,
            Arc<Mutex<Option<Progress>>>,
            egui::Context,
        ) -> Result<Finished>
        + Send
        + 'static,
    ) {
        if self.worker.is_some() {
            self.error = Some("Wait for the current operation or cancel it first.".into());
            return;
        }
        self.error = None;
        self.status = description.into();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(None));
        let (sender, receiver) = mpsc::channel();
        let task_cancel = cancel.clone();
        let task_progress = progress.clone();
        let wake = ctx.clone();
        match std::thread::Builder::new().name("creator-studio".into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(task_cancel, task_progress, wake.clone())))
                .unwrap_or_else(|_| Err("Creator worker stopped unexpectedly; completed files and receipts remain available for resume.".into()));
            let _ = sender.send(result); wake.request_repaint();
        }) {
            Ok(_) => self.worker = Some(Worker { cancel, progress, receiver }),
            Err(error) => self.error = Some(format!("Could not start Creator Studio work: {error}")),
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let result = self
            .worker
            .as_ref()
            .map(|worker| worker.receiver.try_recv());
        match result {
            Some(Ok(result)) => {
                self.worker = None;
                match result {
                    Err(error) => {
                        self.status =
                            "The operation needs attention. Existing completed media is retained."
                                .into();
                        self.error = Some(error);
                    }
                    Ok(Finished::Inventory(choices)) => {
                        self.selected_sims = choices.iter().map(|s| s.id).collect();
                        self.choices = choices;
                        self.status =
                            "All stored outfits and alternate forms are selected by default."
                                .into();
                    }
                    Ok(Finished::Run(snapshot)) => {
                        let plan_changed = self.run.as_ref().is_none_or(|old| {
                            old.root != snapshot.root
                                || old.manifest.plan_sha256 != snapshot.manifest.plan_sha256
                        });
                        let changed = self.run.as_ref().is_none_or(|old| {
                            old.root != snapshot.root
                                || old.manifest.revision != snapshot.manifest.revision
                                || old.manifest.plan_sha256 != snapshot.manifest.plan_sha256
                        });
                        if changed {
                            self.last_share = None;
                        }
                        let motion_changed = self.motion.as_ref().is_some_and(|movie| {
                            movie.root != snapshot.root
                                || self
                                    .run
                                    .as_ref()
                                    .and_then(|old| old.manifest.artifacts.get(&movie.key))
                                    .map(|a| &a.sha256)
                                    != snapshot
                                        .manifest
                                        .artifacts
                                        .get(&movie.key)
                                        .map(|a| &a.sha256)
                        });
                        if motion_changed {
                            self.stop_playback();
                        }
                        self.status = if snapshot.manifest.complete {
                            format!(
                                "Capture complete: {} outputs are ready for review.",
                                snapshot.manifest.artifacts.len()
                            )
                        } else if snapshot.manifest.canceled {
                            "Capture canceled. Completed outputs are retained; resume when ready."
                                .into()
                        } else {
                            format!(
                                "Capture has {} unresolved jobs. Review the failures, then resume.",
                                snapshot.manifest.failures.len()
                            )
                        };
                        if self
                            .run
                            .as_ref()
                            .is_none_or(|old| old.root != snapshot.root)
                        {
                            self.selected_artifacts.clear();
                            self.preview = None;
                        } else {
                            self.selected_artifacts
                                .retain(|p| snapshot.manifest.artifacts.contains_key(p));
                        }
                        if let Some((key, _)) = &self.preview {
                            let previous = self
                                .run
                                .as_ref()
                                .and_then(|run| run.manifest.artifacts.get(key));
                            let current = snapshot.manifest.artifacts.get(key);
                            if previous.map(|a| &a.sha256) != current.map(|a| &a.sha256) {
                                self.preview = None;
                            }
                        }
                        if plan_changed {
                            self.stop_playback();
                            self.settings = snapshot.plan.settings.clone();
                            self.music_enabled = snapshot.plan.music.is_some();
                            if let Some(music) = &snapshot.plan.music {
                                self.music_path = Some(music.path.clone());
                                self.music_title = music.title.clone();
                                self.music_artist = music.artist.clone();
                                self.music_license = music.license.clone();
                                self.music_url = music.source_url.clone();
                                self.music_trim_ms = music.trim_start_ms;
                                self.music_trim_end_ms = music.trim_end_ms;
                                self.music_memory_mib =
                                    music.memory_limit_bytes.div_ceil(1024 * 1024);
                                self.music_gain_db = music.gain_db;
                                self.music_fade_in_ms = music.fade_in_ms;
                                self.music_fade_out_ms = music.fade_out_ms;
                                self.music_loop = music.loop_source;
                            } else {
                                self.music_path = None;
                                self.music_title.clear();
                                self.music_artist.clear();
                                self.music_license.clear();
                                self.music_url.clear();
                                self.music_trim_ms = 0;
                                self.music_trim_end_ms = None;
                                self.music_memory_mib = 512;
                                self.music_gain_db = 0.0;
                                self.music_fade_in_ms = 300;
                                self.music_fade_out_ms = 800;
                                self.music_loop = true;
                            }
                            self.music_waveform.clear();
                            self.music_beats.clear();
                            self.music_preview_seconds = 0.0;
                        }
                        self.run = Some(snapshot);
                    }
                    Ok(Finished::Preview { key, size, rgba }) => {
                        let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                        self.preview = Some((
                            key,
                            ctx.load_texture(
                                "creator-review-preview",
                                image,
                                egui::TextureOptions::LINEAR,
                            ),
                        ));
                        self.status =
                            "Preview loaded. Originals retain their full capture resolution."
                                .into();
                    }
                    Ok(Finished::Share { directory, receipt }) => {
                        self.status = format!(
                            "{} share pack prepared. Review the files, then use the site's publish action.",
                            receipt.platform.display_name
                        );
                        self.last_share = Some((directory, receipt));
                    }
                    Ok(Finished::Music {
                        waveform,
                        beats,
                        seconds,
                        samples,
                        sample_rate,
                    }) => {
                        self.music_waveform = waveform;
                        self.music_beats = beats;
                        self.music_preview_seconds = seconds;
                        self.status = "Edited music waveform and onset suggestions are ready. Markers are suggestions, not a verified beat grid.".into();
                        self.stop_playback();
                        if self.open {
                            match AudioSession::start(ctx, samples, sample_rate, true) {
                                Ok(audio) => self.audio = Some(audio),
                                Err(error) => self.error = Some(error),
                            }
                        }
                    }
                    Ok(Finished::ClipAudio {
                        key,
                        samples,
                        sample_rate,
                    }) => {
                        if self.open && self.motion.as_ref().is_some_and(|movie| movie.key == key) {
                            match AudioSession::start(ctx, samples, sample_rate, false) {
                                Ok(audio) => {
                                    if let Some(movie) = &mut self.motion {
                                        audio.seek(movie.position);
                                        audio.play();
                                        movie.anchor_position = movie.position;
                                        movie.anchor = Instant::now();
                                        movie.playing = true;
                                    }
                                    self.audio = Some(audio);
                                    self.audio_motion_key = Some(key);
                                }
                                Err(error) => self.error = Some(error),
                            }
                        }
                    }
                    Ok(Finished::Opened) => self.status =
                        "Opened the selected file with the operating system's default application."
                            .into(),
                }
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.worker = None;
                self.error =
                    Some("Creator worker disconnected. Completed files remain available.".into());
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        draft: Option<&ProjectDraft>,
        project: Option<&TrayProject>,
        game_root: Option<PathBuf>,
        roots: Vec<PathBuf>,
        diagnostic_packages: Vec<PathBuf>,
    ) {
        self.receive(ctx);
        let visible = self.open && !ctx.input(|input| input.viewport().minimized.unwrap_or(false));
        self.update_playback(ctx, visible);
        if !self.open {
            return;
        }
        let key = project
            .zip(draft)
            .map(|(p, d)| (p.directory.clone(), d.revision()));
        if self.worker.is_none() && key != self.inventory_key {
            self.inventory_key = key;
            self.choices.clear();
            self.selected_sims.clear();
            if let Some(draft) = draft.cloned() {
                self.start(
                    ctx,
                    "Reading every stored Sim, outfit and alternate form…",
                    move |cancel, _, _| {
                        let appearances = draft.appearance().map_err(|e| e.to_string())?;
                        let mut result = Vec::new();
                        for sim in appearances {
                            if cancel.load(Ordering::Relaxed) {
                                return Err("Inventory canceled".into());
                            }
                            let plan = external_cas_tray::plan_creator_captures(&sim)
                                .map_err(|e| e.to_string())?;
                            result.push(SimChoice {
                                id: sim.sim_id,
                                display_name: draft
                                    .documents()
                                    .iter()
                                    .find_map(|document| {
                                        if let external_cas_tray::DocumentSummary::Household(
                                            household,
                                        ) = &document.summary
                                        {
                                            household
                                                .sims
                                                .iter()
                                                .find(|member| member.sim_id == Some(sim.sim_id))
                                                .map(|member| {
                                                    format!(
                                                        "{} {}",
                                                        member.first_name.trim(),
                                                        member.last_name.trim()
                                                    )
                                                    .trim()
                                                    .to_owned()
                                                })
                                                .filter(|name| !name.is_empty())
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or_else(|| format!("Sim {:016x}", sim.sim_id)),
                                looks: plan.looks.len(),
                                empty_forms: plan.empty_forms.len(),
                            });
                        }
                        Ok(Finished::Inventory(result))
                    },
                );
            }
        }
        let mut open = self.open;
        egui::Window::new("Creator Studio").id(egui::Id::new("native-creator-studio")).order(egui::Order::Foreground).open(&mut open).default_size([860., 760.]).resizable(true).show(ctx, |ui| {
            ui.heading("Capture every look. Review it. Share it.");
            ui.label("Stills · standing GIF/video · full 360 · cinematic outfit cuts · complete Sim film");
            ui.label(egui::RichText::new(&self.status).strong());
            if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            if let Some(worker) = &self.worker {
                if let Ok(progress) = worker.progress.lock() { if let Some(progress) = &*progress {
                    ui.label(format!("{} · {} completed outputs", progress.message, progress.completed_artifacts));
                    if let (Some(frame), Some(frames)) = (progress.frame, progress.frames) {
                        if frames > 0 { ui.add(egui::ProgressBar::new(frame as f32 / frames as f32).text(format!("Frame {frame} / {frames}"))); }
                    }
                } }
                if ui.button("Cancel after current safe step").clicked() { worker.cancel.store(true, Ordering::Relaxed); }
            }
            ui.separator();
            egui::ScrollArea::vertical().id_salt("creator-content").show(ui, |ui| {
                self.capture_controls(ui, ctx, draft, game_root.clone(), roots.clone(), diagnostic_packages.clone());
                ui.separator(); self.review_controls(ui, ctx);
                ui.separator(); self.share_controls(ui, ctx);
            });
        });
        self.open = open;
        if !self.open {
            self.pause_playback();
        }
    }

    fn capture_controls(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        draft: Option<&ProjectDraft>,
        game_root: Option<PathBuf>,
        roots: Vec<PathBuf>,
        diagnostic_packages: Vec<PathBuf>,
    ) {
        let busy = self.worker.is_some();
        egui::CollapsingHeader::new("1. Sims and capture settings").default_open(self.run.is_none()).show(ui, |ui| {
            if draft.is_none() { ui.label("Open a Sim project to generate captures. You can still open and review an existing capture run below."); }
            if game_root.is_none() { ui.label("Configure the installed game source before generating a native Sim capture."); }
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Refresh Sim inventory").clicked() { self.inventory_key = None; ctx.request_repaint(); }
                    if ui.button("All Sims").clicked() { self.selected_sims = self.choices.iter().map(|s| s.id).collect(); }
                    if ui.button("Clear selection").clicked() { self.selected_sims.clear(); }
                });
                for choice in &self.choices {
                    let mut selected = self.selected_sims.contains(&choice.id);
                    if ui.checkbox(&mut selected, format!("{} — {} stored looks, {} empty forms", choice.display_name, choice.looks, choice.empty_forms)).on_hover_text(format!("Native Sim ID {:016x}", choice.id)).changed() {
                        if selected { self.selected_sims.insert(choice.id); } else { self.selected_sims.remove(&choice.id); }
                    }
                }
                ui.label("Every outfit slot in each selected Sim's base and stored alternate forms is included. Empty forms remain visible as unresolved state.");
                egui::Grid::new("creator-quality").num_columns(3).spacing([12., 6.]).show(ui, |ui| {
                    ui.label("Still master size"); dimensions(ui, &mut self.settings.still_size); ui.label("lossless PNG"); ui.end_row();
                    ui.label("Video master size"); dimensions(ui, &mut self.settings.video_size); ui.label("H.264 + optional AAC"); ui.end_row();
                    ui.label("GIF derivative size"); dimensions(ui, &mut self.settings.gif_size); ui.label("separate from masters"); ui.end_row();
                    ui.label("Video fps"); rate(ui, &mut self.settings.fps); ui.label("rational frames / second"); ui.end_row();
                    ui.label("GIF fps"); rate(ui, &mut self.settings.gif_fps); ui.label("GIF timing is in centiseconds"); ui.end_row();
                    ui.label("Standing / turntable / pan"); ui.horizontal(|ui| { for duration in [&mut self.settings.standing_ms, &mut self.settings.turntable_ms, &mut self.settings.cinematic_ms] { ui.add(egui::DragValue::new(duration).speed(100).suffix(" ms")); } }); ui.label("durations"); ui.end_row();
                    ui.label("Film transition"); ui.add(egui::DragValue::new(&mut self.settings.transition_frames).suffix(" frames")); ui.label("linear-light dissolve"); ui.end_row();
                    ui.label("H.264 QP / GIF quality"); ui.horizontal(|ui| { ui.add(egui::DragValue::new(&mut self.settings.h264_qp).range(0..=51)); ui.add(egui::DragValue::new(&mut self.settings.gif_quality).range(1..=100)); }); ui.label("lower QP / higher GIF value = more detail"); ui.end_row();
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.settings.stills, "Seven still views"); ui.checkbox(&mut self.settings.videos, "Videos");
                    ui.checkbox(&mut self.settings.gifs, "Standing + 360 GIFs"); ui.checkbox(&mut self.settings.cinematic, "Cinematic cuts");
                    ui.checkbox(&mut self.settings.combined_film, "Complete Sim film"); ui.checkbox(&mut self.settings.keep_frame_masters, "Keep every lossless frame");
                });
                ui.horizontal_wrapped(|ui| { ui.checkbox(&mut self.settings.animate_standing, "Standing idle"); ui.checkbox(&mut self.settings.animate_turntable, "Animate during 360"); ui.checkbox(&mut self.settings.animate_cinematic, "Animate during pans"); });
                ui.checkbox(&mut self.settings.allow_unqualified, "Allow current renderer preview captures with unresolved fidelity gates");
                ui.label(egui::RichText::new("Native appearance qualification is still open. Preview export preserves those findings; it does not certify game-identical appearance.").weak());
                let selected_looks = self.choices.iter().filter(|s| self.selected_sims.contains(&s.id)).map(|s| s.looks).sum::<usize>();
                let motion_frames = [creator::Motion::Standing, creator::Motion::Turntable, creator::Motion::Cinematic].into_iter().filter(|m| *m != creator::Motion::Cinematic || self.settings.cinematic).filter_map(|m| self.settings.frame_count(m).ok()).map(u64::from).sum::<u64>();
                if let Ok(bytes) = self.settings.video_size.rgba_len() {
                    ui.label(format!("{selected_looks} stored looks · approximately {} video-timeline frames · {:.1} GiB uncompressed frame data before PNG compression. Encoded sizes depend on the scene.", motion_frames * selected_looks as u64, bytes as f64 * motion_frames as f64 * selected_looks as f64 / 1073741824.0));
                }
                if let Err(error) = self.settings.validate() { ui.colored_label(ui.visuals().error_fg_color, error); }
            });
            self.music_controls(ui, ctx);
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Choose output parent folder…").clicked() { self.parent_directory = rfd::FileDialog::new().set_title("Choose a parent folder; a new capture folder will be created inside").pick_folder().or(self.parent_directory.clone()); }
                    if let Some(path) = &self.parent_directory { ui.label(path.display().to_string()); }
                });
                ui.horizontal(|ui| { ui.label("New capture folder"); ui.text_edit_singleline(&mut self.run_name); });
                if ui.add_enabled(draft.is_some() && game_root.is_some() && self.parent_directory.is_some() && !self.selected_sims.is_empty() && self.settings.validate().is_ok(), egui::Button::new("Generate all selected looks")).clicked() {
                    if let (Some(draft), Some(game_root), Some(parent)) = (draft.cloned(), game_root.clone(), self.parent_directory.clone()) {
                        let name = self.run_name.clone(); let settings = self.settings.clone(); let sims = self.selected_sims.iter().copied().collect::<Vec<_>>(); let music = self.music_choice();
                        self.stop_playback(); self.last_share = None;
                        self.start(ctx, "Saving an isolated source revision and preparing captures…", move |cancel, progress, wake| {
                            validate_folder_name(&name)?;
                            let mut music = music?;
                            if let Some(choice) = &mut music { choice.sha256 = creator::hash_file(&choice.path)?; }
                            let outer = parent.join(name);
                            std::fs::create_dir(&outer).map_err(|e| format!("Choose a new capture folder: {e}"))?;
                            let saved = draft.save_as_with_progress(&outer.join("source-project"), |_| !cancel.load(Ordering::Relaxed)).map_err(|e| e.to_string())?;
                            let draft = ProjectDraft::from_project(&saved).map_err(|e| e.to_string())?;
                            let source = CaptureSource { project: PathBuf::from("../source-project"), game_root, roots, diagnostic_packages, draft: DraftIdentity::read(&draft) };
                            let plan = CapturePlan::from_draft(source, &draft, &sims, settings, music)?;
                            let mut store = RunStore::create(&outer.join("capture"), plan.clone())?;
                            let mut renderer = crate::creator_cli::NativeRenderer::new(&plan, draft)?;
                            run::execute(&mut store, &mut renderer, &cancel, |message| { if let Ok(mut latest) = progress.lock() { *latest = Some(message); } wake.request_repaint(); })?;
                            Ok(Finished::Run(snapshot(&store)))
                        });
                    }
                }
            });
        });
    }

    fn music_choice(&self) -> Result<Option<MusicChoice>> {
        if !self.music_enabled {
            return Ok(None);
        }
        let path = self.music_path.clone().ok_or("Choose a music file")?;
        // Hashing runs in the worker: an empty hash here is filled before plan creation.
        Ok(Some(MusicChoice {
            path,
            sha256: String::new(),
            trim_start_ms: self.music_trim_ms,
            trim_end_ms: self.music_trim_end_ms,
            memory_limit_bytes: self
                .music_memory_mib
                .checked_mul(1024 * 1024)
                .ok_or("Music memory budget overflows")?,
            gain_db: self.music_gain_db,
            fade_in_ms: self.music_fade_in_ms,
            fade_out_ms: self.music_fade_out_ms,
            loop_source: self.music_loop,
            title: self.music_title.clone(),
            artist: self.music_artist.clone(),
            license: self.music_license.clone(),
            source_url: self.music_url.clone(),
        }))
    }

    fn music_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::CollapsingHeader::new("Music and waveform").show(ui, |ui| {
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                ui.checkbox(&mut self.music_enabled, "Include local music in videos");
                ui.horizontal(|ui| {
                    if ui.button("Choose music…").clicked() {
                        if let Some(path) = rfd::FileDialog::new().add_filter("Audio", &["wav", "mp3", "flac", "m4a", "aac", "ogg", "aiff", "alac"]).pick_file() { self.music_path = Some(path); self.music_enabled = true; self.music_waveform.clear(); self.music_beats.clear(); }
                    }
                    if let Some(path) = &self.music_path { ui.label(path.file_name().unwrap_or_default().to_string_lossy()); }
                });
                ui.horizontal_wrapped(|ui| { ui.label("Trim start"); ui.add(egui::DragValue::new(&mut self.music_trim_ms).speed(100).suffix(" ms")); ui.label("Gain"); ui.add(egui::DragValue::new(&mut self.music_gain_db).speed(0.5).range(-96.0..=36.0).suffix(" dB")); ui.checkbox(&mut self.music_loop, "Loop to fit"); });
                ui.horizontal_wrapped(|ui| {
                    let mut trim_end = self.music_trim_end_ms.is_some();
                    if ui.checkbox(&mut trim_end, "Set trim end").changed() {
                        self.music_trim_end_ms = trim_end.then_some(self.music_trim_ms.saturating_add(u64::from(self.music_preview_ms)));
                    }
                    if let Some(end) = &mut self.music_trim_end_ms { ui.add(egui::DragValue::new(end).speed(100).suffix(" ms")); }
                    ui.label("Working memory budget");
                    ui.add(egui::DragValue::new(&mut self.music_memory_mib).range(1..=u64::MAX / (1024 * 1024)).speed(64).suffix(" MiB"));
                });
                ui.label("The selected interval is decoded into memory. For long tracks, set a trim end or raise the explicit budget; oversized edits fail without truncation.");
                ui.horizontal(|ui| { ui.label("Fade in / out"); ui.add(egui::DragValue::new(&mut self.music_fade_in_ms).speed(100).suffix(" ms")); ui.add(egui::DragValue::new(&mut self.music_fade_out_ms).speed(100).suffix(" ms")); });
                egui::Grid::new("creator-music-credit").show(ui, |ui| {
                    ui.label("Track title"); ui.text_edit_singleline(&mut self.music_title); ui.end_row();
                    ui.label("Artist"); ui.text_edit_singleline(&mut self.music_artist); ui.end_row();
                    ui.label("License / permission"); ui.text_edit_singleline(&mut self.music_license); ui.end_row();
                    ui.label("Source link"); ui.text_edit_singleline(&mut self.music_url); ui.end_row();
                });
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.music_preview_ms).range(100..=600_000).speed(100).suffix(" ms analysis"));
                    if ui.add_enabled(self.music_path.is_some(), egui::Button::new("Preview edited music")).clicked() {
                        if let Some(path) = self.music_path.clone() {
                            let edit = creator::audio::AudioEdit { source_path: path, trim_start_ms: self.music_trim_ms, trim_end_ms: self.music_trim_end_ms, memory_limit_bytes: self.music_memory_mib.saturating_mul(1024 * 1024), loop_source: self.music_loop, gain_db: self.music_gain_db, fade_in_ms: self.music_fade_in_ms, fade_out_ms: self.music_fade_out_ms, output_frames: u64::from(self.music_preview_ms) * 48, ..Default::default() };
                            self.start(ctx, "Decoding music and preparing its edited waveform…", move |cancel, _, _| { let audio = creator::audio::render_edit(&edit, &cancel)?; Ok(Finished::Music { waveform: audio.waveform, beats: audio.beats_seconds, seconds: edit.output_frames as f64 / 48000.0, samples: audio.interleaved_stereo, sample_rate: audio.sample_rate }) });
                        }
                    }
                    if ui.add_enabled(self.music_path.is_some(), egui::Button::new("Listen in system player")).clicked() { if let Some(path) = self.music_path.clone() { self.open_file(ctx, path); } }
                });
                ui.label("Preview edited music renders the current trim, loop, fades and gain. After changing them, preview again to hear the new edit. The optional system-player action opens the original track.");
                if self.audio_motion_key.is_none() { self.audio_controls(ui); }
                if !self.music_waveform.is_empty() {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width().max(1.0), 85.0), egui::Sense::hover());
                    let color = ui.visuals().selection.bg_fill; let center = rect.center().y;
                    for (index, bin) in self.music_waveform.iter().enumerate() {
                        let x = rect.left() + index as f32 / self.music_waveform.len() as f32 * rect.width();
                        ui.painter().line_segment([egui::pos2(x, center - bin.maximum * 38.0), egui::pos2(x, center - bin.minimum * 38.0)], egui::Stroke::new(1.0, color));
                    }
                    for beat in &self.music_beats { let x = rect.left() + (*beat / self.music_preview_seconds) as f32 * rect.width(); ui.painter().line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], egui::Stroke::new(1.0, ui.visuals().text_color().gamma_multiply(0.4))); }
                    ui.label(format!("{:.2} seconds · {} suggested onsets · sample-peak guard -1 dBFS", self.music_preview_seconds, self.music_beats.len()));
                }
            });
        });
    }

    fn review_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("2. Review captured looks");
        let busy = self.worker.is_some();
        let soundtrack_selected = self.run.as_ref().is_some_and(|run| {
            self.selected_artifacts
                .iter()
                .filter_map(|path| run.manifest.artifacts.get(path))
                .any(|artifact| {
                    matches!(
                        artifact.kind.as_str(),
                        "music_master" | "music_edit_receipt"
                    )
                })
        });
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Open capture run…").clicked() {
                    if let Some(root) = rfd::FileDialog::new()
                        .set_title("Choose the folder containing creator-run.json")
                        .pick_folder()
                    {
                        self.stop_playback();
                        self.start(ctx, "Verifying capture receipts…", move |_, _, _| {
                            let store = RunStore::open(&root)?;
                            store.verify()?;
                            run::verify_masters(&store)?;
                            Ok(Finished::Run(snapshot(&store)))
                        });
                    }
                }
                if ui
                    .add_enabled(
                        self.run.is_some(),
                        egui::Button::new("Resume missing outputs"),
                    )
                    .clicked()
                {
                    self.resume(ctx, Vec::new());
                }
            });
        });
        let Some(view) = &self.run else {
            ui.label("Generate a capture or open an existing run to review its images and cuts.");
            return;
        };
        ui.label(view.root.display().to_string());
        if !view.manifest.failures.is_empty() {
            egui::CollapsingHeader::new(format!(
                "{} unresolved jobs",
                view.manifest.failures.len()
            ))
            .show(ui, |ui| {
                for (key, error) in &view.manifest.failures {
                    ui.label(format!("{key}: {error}"));
                }
            });
        }
        ui.horizontal(|ui| {
            ui.label("Find a form, outfit or output");
            ui.text_edit_singleline(&mut self.filter);
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.review_filter, None, "All");
            ui.selectable_value(&mut self.review_filter, Some(Review::Pending), "Pending");
            ui.selectable_value(&mut self.review_filter, Some(Review::Approved), "Approved");
            ui.selectable_value(&mut self.review_filter, Some(Review::Rejected), "Rejected");
        });
        let query = self.filter.to_lowercase();
        let items = view
            .manifest
            .artifacts
            .values()
            .filter(|artifact| {
                !artifact.kind.starts_with("history/")
                    && !artifact.path.ends_with(".json")
                    && self.review_filter.is_none_or(|r| r == artifact.review)
                    && artifact.path.to_lowercase().contains(&query)
            })
            .cloned()
            .collect::<Vec<_>>();
        let root = view.root.clone();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Select shown"))
                .clicked()
            {
                self.selected_artifacts
                    .extend(items.iter().map(|a| a.path.clone()));
                self.last_share = None;
            }
            if ui
                .add_enabled(!busy, egui::Button::new("Clear selection"))
                .clicked()
            {
                self.selected_artifacts.clear();
                self.last_share = None;
            }
            ui.label(format!("{} selected", self.selected_artifacts.len()));
        });
        let mut preview_action = None;
        let mut open_action = None;
        egui::ScrollArea::vertical()
            .id_salt("creator-artifacts")
            .max_height(250.0)
            .show_rows(ui, 29.0, items.len(), |ui, rows| {
                for index in rows {
                    let artifact = &items[index];
                    let mut selected = self.selected_artifacts.contains(&artifact.path);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Checkbox::new(&mut selected, ""))
                            .on_hover_text("Select this capture")
                            .changed()
                        {
                            self.last_share = None;
                            if selected {
                                self.selected_artifacts.insert(artifact.path.clone());
                            } else {
                                self.selected_artifacts.remove(&artifact.path);
                            }
                        }
                        ui.label(format!("{:?}", artifact.review));
                        ui.label(&artifact.path);
                        if ui.add_enabled(!busy, egui::Button::new("View")).clicked() {
                            preview_action = Some(artifact.path.clone());
                        }
                        if ui.add_enabled(!busy, egui::Button::new("Open")).clicked() {
                            open_action = Some(root.join(&artifact.path));
                        }
                    });
                }
            });
        if let Some(path) = preview_action {
            self.load_preview(ctx, root.clone(), path);
        }
        if let Some(path) = open_action {
            if let Ok(relative) = path.strip_prefix(&root) {
                self.open_capture(
                    ctx,
                    root.clone(),
                    relative.to_string_lossy().replace('\\', "/"),
                );
            }
        }
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.selected_artifacts.is_empty(),
                        egui::Button::new("Approve selected"),
                    )
                    .clicked()
                {
                    self.review(ctx, Review::Approved);
                }
                if ui
                    .add_enabled(
                        !self.selected_artifacts.is_empty(),
                        egui::Button::new("Reject selected"),
                    )
                    .clicked()
                {
                    self.review(ctx, Review::Rejected);
                }
                if ui
                    .add_enabled(
                        !self.selected_artifacts.is_empty(),
                        egui::Button::new("Reset review"),
                    )
                    .clicked()
                {
                    self.review(ctx, Review::Pending);
                }
                if ui
                    .add_enabled(
                        !self.selected_artifacts.is_empty() && !soundtrack_selected,
                        egui::Button::new("Regenerate selected"),
                    )
                    .clicked()
                {
                    self.resume(ctx, self.selected_artifacts.iter().cloned().collect());
                }
            });
            if soundtrack_selected { ui.label("Regenerate the soundtrack from the music controls in a new capture. Select only images or motion cuts for selective regeneration."); }
            ui.horizontal(|ui| {
                ui.label("Review note");
                ui.text_edit_singleline(&mut self.review_note);
            });
        });
        if let Some((key, texture)) = &self.preview {
            ui.label(key);
            let native = texture.size_vec2();
            let scale = (ui.available_width() / native.x)
                .min(400.0 / native.y)
                .min(1.0);
            ui.image((texture.id(), native * scale));
        }
        self.motion_controls(ui, ctx);
        ui.label("Native motion review decodes the captured file. Open remains available for an independent system-player check. Review approval is saved to the exact file checksum.");
    }

    fn review(&mut self, ctx: &egui::Context, review: Review) {
        let Some(root) = self.run.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        let paths = self.selected_artifacts.iter().cloned().collect::<Vec<_>>();
        let note = self.review_note.clone();
        self.start(ctx, "Saving review decisions…", move |_, _, _| {
            let mut store = RunStore::open(&root)?;
            store.review(&paths, review, &note)?;
            Ok(Finished::Run(snapshot(&store)))
        });
    }

    fn resume(&mut self, ctx: &egui::Context, invalidate: Vec<String>) {
        let Some(root) = self.run.as_ref().map(|r| r.root.clone()) else {
            return;
        };
        self.stop_playback();
        self.preview = None;
        self.last_share = None;
        self.start(
            ctx,
            "Resuming verified capture work…",
            move |cancel, progress, wake| {
                let mut store = RunStore::open(&root)?;
                if !invalidate.is_empty() {
                    store.invalidate(&invalidate)?;
                }
                let project = external_cas_tray::reopen_project(&store.source_project()?)
                    .map_err(|e| e.to_string())?;
                let draft = ProjectDraft::from_project(&project).map_err(|e| e.to_string())?;
                let mut renderer = crate::creator_cli::NativeRenderer::new(&store.plan, draft)?;
                run::execute(&mut store, &mut renderer, &cancel, |message| {
                    if let Ok(mut latest) = progress.lock() {
                        *latest = Some(message);
                    }
                    wake.request_repaint();
                })?;
                Ok(Finished::Run(snapshot(&store)))
            },
        );
    }

    fn load_preview(&mut self, ctx: &egui::Context, root: PathBuf, key: String) {
        self.stop_playback();
        if key.to_lowercase().ends_with(".mp4") || key.to_lowercase().ends_with(".gif") {
            match MotionPreview::open(ctx, root.clone(), key.clone()) {
                Ok(decoder) => {
                    self.preview = None;
                    self.motion = Some(MotionReview {
                        root,
                        looping: key.to_lowercase().ends_with(".gif"),
                        key,
                        decoder,
                        info: None,
                        position: 0.0,
                        anchor_position: 0.0,
                        anchor: Instant::now(),
                        playing: false,
                        frame_start: 0.0,
                        frame_end: 0.0,
                    });
                    self.status = "Opening the captured motion file for native review…".into();
                }
                Err(error) => self.error = Some(error),
            }
            return;
        }
        if key.to_lowercase().ends_with(".webm") {
            self.open_capture(ctx, root, key);
            return;
        }
        if key.to_lowercase().ends_with(".wav") {
            self.start(
                ctx,
                "Preparing the exported soundtrack for native review…",
                move |cancel, _, _| {
                    let store = RunStore::open(&root)?;
                    let artifact = store
                        .manifest
                        .artifacts
                        .get(&key)
                        .ok_or("Soundtrack receipt is absent")?;
                    store.verify_artifact(artifact)?;
                    let frames = artifact
                        .frames
                        .ok_or("Soundtrack has no duration receipt")?;
                    let budget = store
                        .plan
                        .music
                        .as_ref()
                        .map_or(512 * 1024 * 1024, |music| music.memory_limit_bytes);
                    let samples = creator::audio::read_wave_master(
                        &store.path(&key)?,
                        &artifact.sha256,
                        frames,
                        budget,
                        &cancel,
                    )?;
                    let waveform = creator::audio::waveform(&samples, 1024)?;
                    Ok(Finished::Music {
                        waveform,
                        beats: Vec::new(),
                        seconds: frames as f64 / 48000.0,
                        samples,
                        sample_rate: 48000,
                    })
                },
            );
            return;
        }
        self.start(
            ctx,
            "Decoding a bounded review preview…",
            move |cancel, _, _| {
                let store = RunStore::open(&root)?;
                let artifact = store
                    .manifest
                    .artifacts
                    .get(&key)
                    .ok_or("Selected capture has no receipt")?;
                store.verify_artifact(artifact)?;
                if cancel.load(Ordering::Relaxed) {
                    return Err("Preview canceled".into());
                }
                let mut reader =
                    image::ImageReader::open(store.path(&key)?).map_err(|e| e.to_string())?;
                let mut limits = image::Limits::default();
                limits.max_image_width = Some(32_768);
                limits.max_image_height = Some(32_768);
                limits.max_alloc = Some(512 * 1024 * 1024);
                reader.limits(limits);
                let image = reader
                    .decode()
                    .map_err(|e| e.to_string())?
                    .thumbnail(1024, 1024)
                    .to_rgba8();
                Ok(Finished::Preview {
                    key,
                    size: [image.width() as usize, image.height() as usize],
                    rgba: image.into_raw(),
                })
            },
        );
    }

    fn open_file(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.start(
            ctx,
            "Opening the selected file in its system application…",
            move |_, _, _| {
                open_system(&path)?;
                Ok(Finished::Opened)
            },
        );
    }

    fn stop_playback(&mut self) {
        self.motion = None;
        self.audio = None;
        self.audio_motion_key = None;
    }

    fn pause_playback(&mut self) {
        if let Some(movie) = &mut self.motion {
            movie.playing = false;
        }
        if let Some(audio) = &self.audio {
            audio.pause();
        }
    }

    fn update_playback(&mut self, ctx: &egui::Context, visible: bool) {
        if !visible {
            self.pause_playback();
            return;
        }
        if let Some(error) = self.audio.as_ref().and_then(AudioSession::take_error) {
            self.error = Some(error);
            self.audio = None;
            self.audio_motion_key = None;
            if let Some(movie) = &mut self.motion {
                movie.playing = false;
            }
        }
        if let Some(error) = self
            .motion
            .as_mut()
            .and_then(|movie| movie.decoder.take_error())
        {
            self.error = Some(error);
            self.stop_playback();
            self.preview = None;
            return;
        }
        if let Some(movie) = &mut self.motion {
            if movie.info.is_none() {
                movie.info = movie.decoder.info();
            }
            if let Some(frame) = movie.decoder.take_frame() {
                movie.frame_start = frame.timestamp_seconds;
                movie.frame_end = frame.timestamp_seconds + frame.duration_seconds;
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [frame.width as usize, frame.height as usize],
                    &frame.rgba,
                );
                if let Some((key, texture)) = &mut self.preview {
                    if key == &movie.key {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.preview = Some((
                            movie.key.clone(),
                            ctx.load_texture(
                                "creator-motion-review",
                                image,
                                egui::TextureOptions::LINEAR,
                            ),
                        ));
                    }
                } else {
                    self.preview = Some((
                        movie.key.clone(),
                        ctx.load_texture(
                            "creator-motion-review",
                            image,
                            egui::TextureOptions::LINEAR,
                        ),
                    ));
                }
            }
            if movie.playing {
                if let Some(info) = &movie.info {
                    let audio = self
                        .audio
                        .as_ref()
                        .filter(|_| self.audio_motion_key.as_ref() == Some(&movie.key));
                    let position = if let Some(audio) = audio {
                        audio.position()
                    } else {
                        movie.anchor_position + movie.anchor.elapsed().as_secs_f64()
                    };
                    let ended =
                        position >= info.duration_seconds || audio.is_some_and(AudioSession::ended);
                    if ended {
                        if movie.looping {
                            movie.position = 0.0;
                            movie.anchor_position = 0.0;
                            movie.anchor = Instant::now();
                            if let Some(audio) = audio {
                                audio.seek(0.0);
                                audio.play();
                            }
                            movie.decoder.seek(0.0);
                        } else {
                            movie.position = info.duration_seconds;
                            movie.playing = false;
                            if let Some(audio) = audio {
                                audio.pause();
                            }
                        }
                    } else {
                        movie.position = position;
                    }
                    if movie.playing {
                        if movie.position < movie.frame_start || movie.position >= movie.frame_end {
                            movie.decoder.seek(movie.position);
                        }
                        let interval = (info.duration_seconds / f64::from(info.frame_count.max(1)))
                            .clamp(0.008, 0.100);
                        ctx.request_repaint_after(Duration::from_secs_f64(interval));
                    }
                }
            }
        }
        if self.audio_motion_key.is_none() && self.audio.as_ref().is_some_and(AudioSession::playing)
        {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
    }

    fn audio_controls(&mut self, ui: &mut egui::Ui) {
        let Some(audio) = &self.audio else {
            return;
        };
        ui.horizontal(|ui| {
            if ui
                .button(if audio.playing() {
                    "Pause music"
                } else {
                    "Play music"
                })
                .clicked()
            {
                if audio.playing() {
                    audio.pause();
                } else {
                    audio.play();
                }
            }
            if ui.button("Stop music").clicked() {
                audio.pause();
                audio.seek(0.0);
            }
            ui.label(format!(
                "{:.2} / {:.2} seconds",
                audio.position(),
                audio.duration()
            ));
        });
        let mut position = audio.position();
        let response =
            ui.add(egui::Slider::new(&mut position, 0.0..=audio.duration()).text("Music position"));
        if response.changed() {
            audio.pause();
            audio.seek(position);
        }
    }

    fn motion_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(movie) = &mut self.motion else {
            return;
        };
        let Some(info) = &movie.info else {
            ui.label("Opening native motion decoder…");
            return;
        };
        let mut toggle = false;
        let mut seek = None;
        let mut stop = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.worker.is_none(),
                    egui::Button::new(if movie.playing {
                        "Pause clip"
                    } else {
                        "Play clip"
                    }),
                )
                .clicked()
            {
                toggle = true;
            }
            if ui.button("Stop clip").clicked() {
                stop = true;
            }
            ui.checkbox(&mut movie.looping, "Loop preview");
            ui.label(format!(
                "{} × {} · {} frames · {:.2} / {:.2} seconds",
                info.width, info.height, info.frame_count, movie.position, info.duration_seconds
            ));
        });
        let mut position = movie.position;
        if ui
            .add(
                egui::Slider::new(&mut position, 0.0..=info.duration_seconds).text("Clip position"),
            )
            .changed()
        {
            seek = Some(position);
        }
        if stop {
            seek = Some(0.0);
        }
        if let Some(position) = seek {
            movie.playing = false;
            movie.position = position;
            movie.anchor_position = position;
            movie.anchor = Instant::now();
            movie
                .decoder
                .seek(position.min((info.duration_seconds - 0.000001).max(0.0)));
            if let Some(audio) = &self.audio {
                audio.pause();
                audio.seek(position);
            }
        }
        if toggle {
            if movie.playing {
                self.pause_playback();
            } else {
                self.play_motion(ctx);
            }
        }
        #[cfg(not(windows))]
        if self
            .motion
            .as_ref()
            .and_then(|m| m.info.as_ref())
            .is_some_and(|i| i.has_audio)
        {
            ui.label("This host can review video frames. Native soundtrack playback is available in the Windows app; system playback remains available.");
        }
    }

    fn play_motion(&mut self, ctx: &egui::Context) {
        let Some(movie) = &mut self.motion else {
            return;
        };
        let Some(info) = &movie.info else {
            return;
        };
        if movie.position >= info.duration_seconds {
            movie.position = 0.0;
        }
        let use_audio = info.has_audio && cfg!(windows);
        if use_audio && (self.audio.is_none() || self.audio_motion_key.as_ref() != Some(&movie.key))
        {
            let root = movie.root.clone();
            let key = movie.key.clone();
            self.start(ctx, "Loading the verified edited soundtrack for synchronized preview…", move |cancel, _, _| {
                let store = RunStore::open(&root)?;
                let video = store.manifest.artifacts.get(&key).ok_or("Movie receipt is absent")?;
                store.verify_artifact(video)?;
                let video_frames = video.frames.ok_or("Movie has no frame-count receipt")?;
                let audio_path = format!("audio/{video_frames}-video-frames/soundtrack.wav");
                let master = store.manifest.artifacts.get(&audio_path).ok_or("The edited soundtrack master is absent; use the system player for this movie")?;
                store.verify_artifact(master)?;
                let frames = master.frames.ok_or("Soundtrack has no sample-count receipt")?;
                let budget = store.plan.music.as_ref().map_or(512 * 1024 * 1024, |music| music.memory_limit_bytes);
                let samples = creator::audio::read_wave_master(&store.path(&audio_path)?, &master.sha256, frames, budget, &cancel)?;
                Ok(Finished::ClipAudio { key, samples, sample_rate: 48000 })
            });
        } else {
            if !use_audio {
                self.audio = None;
                self.audio_motion_key = None;
            } else if let Some(audio) = &self.audio {
                audio.seek(movie.position);
                audio.play();
            }
            movie.anchor_position = movie.position;
            movie.anchor = Instant::now();
            movie.playing = true;
            ctx.request_repaint();
        }
    }

    fn open_capture(&mut self, ctx: &egui::Context, root: PathBuf, key: String) {
        self.start(
            ctx,
            "Verifying and opening the selected capture…",
            move |_, _, _| {
                let store = RunStore::open(&root)?;
                let artifact = store
                    .manifest
                    .artifacts
                    .get(&key)
                    .ok_or("Selected capture has no receipt")?;
                store.verify_artifact(artifact)?;
                open_system(&store.path(&key)?)?;
                Ok(Finished::Opened)
            },
        );
    }

    fn share_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("3. Share approved captures");
        let shareable_selected = self.run.as_ref().map_or(0, |run| {
            self.selected_artifacts
                .iter()
                .filter_map(|path| run.manifest.artifacts.get(path))
                .filter(|artifact| share::is_shareable_artifact(artifact))
                .count()
        });
        ui.label(format!(
            "{shareable_selected} image/GIF/video outputs selected for sharing."
        ));
        if shareable_selected < self.selected_artifacts.len() {
            ui.label("Soundtrack masters and internal receipts stay local and are excluded from sharing.");
        }
        ui.add_enabled_ui(self.worker.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| { for platform in Platform::ALL { ui.selectable_value(&mut self.platform, platform, platform.name()); } });
            ui.label(self.platform.capability().details);
            ui.horizontal(|ui| { ui.label("Title"); ui.text_edit_singleline(&mut self.share_title); });
            ui.label("Caption"); ui.add(egui::TextEdit::multiline(&mut self.share_caption).desired_rows(3).desired_width(f32::INFINITY));
            ui.horizontal(|ui| { ui.label("Tags, separated by commas"); ui.text_edit_singleline(&mut self.share_tags); });
            ui.label("Creator and CC credits / links (one per line)"); ui.add(egui::TextEdit::multiline(&mut self.share_credits).desired_rows(2).desired_width(f32::INFINITY));
            if ui.add_enabled(shareable_selected > 0, egui::Button::new("Prepare selected approved media…")).clicked() {
                if let (Some(view), Some(parent)) = (&self.run, rfd::FileDialog::new().set_title("Choose a parent folder for a new share pack").pick_folder()) {
                    let request = ShareRequest { platform: self.platform, title: self.share_title.clone(), caption: self.share_caption.clone(), tags: self.share_tags.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(), credits: self.share_credits.lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(), artifacts: self.selected_artifacts.iter().filter_map(|path| view.manifest.artifacts.get(path)).filter(|artifact| share::is_shareable_artifact(artifact)).map(|artifact| { let public_label = artifact.look_id.as_ref().and_then(|id| view.plan.looks.iter().find(|l| &l.id == id)).map(|l| l.public_label()).unwrap_or_else(|| artifact.kind.clone()); ShareArtifact { relative_path: artifact.path.clone(), expected_sha256: artifact.sha256.clone(), approved: artifact.review == Review::Approved, look_label: public_label.clone(), alt_text: public_label } }).collect() };
                    let root = view.root.clone(); let destination = parent.join(format!("Share-{}-{}", self.platform.slug(), timestamp()));
                    self.start(ctx, "Verifying approval and preparing the share pack…", move |cancel, _, _| { let store = RunStore::open(&root)?; let receipt = share::export_from_run(&store, &destination, &request, &cancel)?; Ok(Finished::Share { directory: destination, receipt }) });
                }
            }
            if let Some((directory, receipt)) = &self.last_share {
                ui.label(format!("Prepared: {}", directory.display()));
                ui.horizontal(|ui| {
                    if ui.button(format!("Open {} sharing page", receipt.platform.display_name)).clicked() { ctx.open_url(egui::OpenUrl::new_tab(&receipt.platform.handoff_url)); }
                    if ui.button("Copy caption and credits").clicked() { ctx.copy_text(format!("{}\n\n{}\n\n{}\n\n{}", receipt.title, receipt.caption, receipt.credits.join("\n"), receipt.tags.join(", "))); }
                });
                for notice in &receipt.notices { ui.label(notice); }
            }
            ui.label("A prepared pack is not a published post. The site confirms the selected account, media, caption and final publication.");
        });
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(worker) = &self.worker {
            worker.cancel.store(true, Ordering::Relaxed);
        }
    }
}
fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn snapshot(store: &RunStore) -> RunSnapshot {
    RunSnapshot {
        root: store.root().to_path_buf(),
        plan: store.plan.clone(),
        manifest: store.manifest.clone(),
    }
}
fn dimensions(ui: &mut egui::Ui, size: &mut creator::Dimensions) {
    ui.horizontal(|ui| {
        ui.add(egui::DragValue::new(&mut size.width).speed(16));
        ui.label("×");
        ui.add(egui::DragValue::new(&mut size.height).speed(16));
    });
}
fn rate(ui: &mut egui::Ui, rate: &mut creator::FrameRate) {
    ui.horizontal(|ui| {
        ui.add(egui::DragValue::new(&mut rate.numerator));
        ui.label("/");
        ui.add(egui::DragValue::new(&mut rate.denominator));
    });
}
fn validate_folder_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
        Err("Use a single new folder name without path separators".into())
    } else {
        Ok(())
    }
}
fn open_system(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err("The selected file no longer exists".into());
    }
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(path)
        .spawn()
        .map_err(|e| format!("Could not open the system application: {e}"))?;
    Ok(())
}
