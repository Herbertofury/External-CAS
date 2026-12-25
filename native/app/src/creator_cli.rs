//! Console commands are thin adapters over the same services as Creator Studio.
use crate::{creator_render, library::SourcePin};
use external_cas_creator::{self as creator, run::Renderer, *};
use external_cas_tray::{ProjectDraft, TrayProject};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct NativeRenderer {
    renderer: creator_render::HeadlessRenderer,
    draft: ProjectDraft,
    sources: creator_render::SourceOptions,
}
impl NativeRenderer {
    pub fn new(plan: &CapturePlan, draft: ProjectDraft) -> Result<Self> {
        plan.verify_draft(&draft)?;
        Ok(Self {
            renderer: creator_render::HeadlessRenderer::new()?,
            draft,
            sources: creator_render::SourceOptions {
                game_root: plan.source.game_root.clone(),
                roots: plan.source.roots.clone(),
                diagnostic_packages: plan.source.diagnostic_packages.clone(),
            },
        })
    }
}
impl Renderer for NativeRenderer {
    fn verify_plan(&self, plan: &CapturePlan) -> Result<()> {
        plan.verify_draft(&self.draft)
    }
    fn prepare(
        &mut self,
        look: &Look,
        previous: Option<&serde_json::Value>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(String),
    ) -> Result<serde_json::Value> {
        let expected: Option<Vec<SourcePin>> = previous
            .map(|r| {
                r.get("source_pins")
                    .cloned()
                    .ok_or("Prior capture has no source pin set")
            })
            .transpose()?
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| e.to_string())?;
        self.renderer.prepare_look(
            &self.draft,
            look.sim_id,
            look.form,
            look.outfit_index,
            &self.sources,
            expected,
            cancel,
            progress,
        )
    }
    fn render(
        &mut self,
        sample: creator::timeline::FrameSample,
        size: Dimensions,
        transparent: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        self.renderer.render(
            creator_render::RenderSample {
                yaw_radians: (sample.yaw_turns * std::f64::consts::TAU) as f32,
                time_seconds: sample.time_seconds,
                portrait_amount: sample.portrait_amount,
                animate: sample.animate,
            },
            size.array(),
            transparent,
            cancel,
        )
    }
    fn verify_sources(&self, cancel: &AtomicBool) -> Result<()> {
        self.renderer.verify_sources(cancel)
    }
}

pub fn load_project(path: &Path) -> Result<(TrayProject, ProjectDraft)> {
    let project = external_cas_tray::reopen_project(path).map_err(|e| e.to_string())?;
    let draft = ProjectDraft::from_project(&project).map_err(|e| e.to_string())?;
    Ok((project, draft))
}

const HELP: &str = r#"External CAS Creator Studio — native Rust CLI

Usage: external-cas-cli <command> [options]
       external-cas creator <command> [options]

Commands
  inventory    --project PATH
  defaults     Print the editable capture-settings JSON.
  plan         --project PATH --game-root PATH --run NEW_FOLDER [options]
  capture      --run FOLDER             Render the immutable plan.
  resume       --run FOLDER             Verify and reuse completed outputs.
  inspect      --run FOLDER             Read inventory, receipts and review state.
  verify       --run FOLDER             Hash all outputs and lossless master frames.
  review       --run FOLDER --artifact RELPATH [repeat] --approve|--reject|--pending
  regenerate   --run FOLDER --artifact RELPATH [repeat] [--prepare-only]
  delivery     --run FOLDER --platform tumblr|x --artifact RELPATH [repeat]
               Prepare platform-sized versions for review; preserve full-quality originals.
  download     --run FOLDER --entire-household  Prepare a household Tray ZIP for review.
  share        --run FOLDER --platform NAME --out NEW_FOLDER [--artifact RELPATH ...]
               [--include-household] Attach the separately approved household ZIP.
  publish-profile --platform NAME       Print an editable token-reference profile.
  publish-preview --run FOLDER --pack FOLDER --profile JSON
  publish      --run FOLDER --pack FOLDER --profile JSON --fingerprint SHA256 --confirm
  platforms    List current sharing capabilities and official documentation.
  music        --file PATH --out NEW_WAVE --duration-ms N [music options]
  doctor       Report codecs and optionally --gpu for a real offscreen probe.

Planning options
  --sim ID                 Repeat to select Sims; omission includes the household.
                           Decimal or 0x-prefixed hexadecimal stable Sim identity.
  --assets PATH            Repeat for configured installed CC roots.
  --character-assets PATH  Repeat for explicit diagnostic package scopes.
  --config JSON            Strict CaptureSettings object; use defaults as a template.
  --still-size WIDTHxHEIGHT --video-size WIDTHxHEIGHT --gif-size WIDTHxHEIGHT
  --fps NUM[/DEN] --gif-fps NUM[/DEN]
  --standing-ms N --turntable-ms N --cinematic-ms N --transition-frames N
  --qp 0..51 --gif-quality 1..100 --no-masters --no-gifs --no-videos --no-stills
  --no-cinematic --no-film --still-standing --animate-turntable
  --allow-preview          Explicitly permit current unqualified source rendering.

Music options
  --music FILE (plan) / --file FILE (music)
  --music-start-ms N --music-end-ms N --music-memory-mib N (default 512)
  --music-gain-db N --music-fade-in-ms N --music-fade-out-ms N
  --music-loop --music-title TEXT --music-artist TEXT --music-license TEXT
  --music-url URL

Review/share options
  --note TEXT --title TEXT --caption TEXT --tag TEXT [repeat] --credit TEXT [repeat]
  Platforms: tumblr, x, curseforge, loverslab, mod_the_sims.
  Only currently approved, byte-verified media enter share packs. The result contains
  the site's upload/compose URL; preparing a pack never claims a remote post.
  Household ZIPs contain the entire native household, including unselected Sims,
  without CC packages. Review downloads/entire-household-tray.zip before attaching it.
  Tumblr, X and existing CurseForge projects have explicit authenticated publication.
  Publish requires the exact preview fingerprint, --confirm, and the profile's named
  EXTERNAL_CAS_*_TOKEN environment variable. Profiles never contain token values.
  Live publication uses Windows HTTPS; preview and handoff remain available elsewhere.

--json-progress emits finite frame/job progress records on stderr.
Ctrl-C cancels at the next job/frame boundary; resume retains verified masters.
Sources remain read-only. Plans/receipts contain private source paths; share packs do not.
"#;

#[derive(Default)]
struct Arguments {
    values: BTreeMap<String, Vec<String>>,
    flags: BTreeSet<String>,
}
impl Arguments {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let flags = [
            "--approve",
            "--reject",
            "--pending",
            "--prepare-only",
            "--entire-household",
            "--include-household",
            "--confirm",
            "--gpu",
            "--allow-preview",
            "--no-masters",
            "--no-gifs",
            "--no-videos",
            "--no-stills",
            "--no-cinematic",
            "--no-film",
            "--still-standing",
            "--animate-turntable",
            "--music-loop",
            "--json-progress",
            "--help",
        ];
        let values = [
            "--project",
            "--game-root",
            "--run",
            "--sim",
            "--assets",
            "--character-assets",
            "--config",
            "--still-size",
            "--video-size",
            "--gif-size",
            "--fps",
            "--gif-fps",
            "--standing-ms",
            "--turntable-ms",
            "--cinematic-ms",
            "--transition-frames",
            "--qp",
            "--gif-quality",
            "--music",
            "--file",
            "--out",
            "--duration-ms",
            "--music-start-ms",
            "--music-end-ms",
            "--music-memory-mib",
            "--music-gain-db",
            "--music-fade-in-ms",
            "--music-fade-out-ms",
            "--music-title",
            "--music-artist",
            "--music-license",
            "--music-url",
            "--artifact",
            "--note",
            "--platform",
            "--title",
            "--caption",
            "--tag",
            "--credit",
            "--pack",
            "--profile",
            "--fingerprint",
        ];
        let mut result = Self::default();
        let mut args = args;
        while let Some(arg) = args.next() {
            if flags.contains(&arg.as_str()) {
                if !result.flags.insert(arg.clone()) {
                    return Err(format!("Repeated flag {arg}"));
                }
            } else if values.contains(&arg.as_str()) {
                let value = args
                    .next()
                    .ok_or_else(|| format!("{arg} requires a value"))?;
                if value.starts_with("--") {
                    return Err(format!("{arg} requires a value before {value}"));
                }
                let repeated = [
                    "--sim",
                    "--assets",
                    "--character-assets",
                    "--artifact",
                    "--tag",
                    "--credit",
                ]
                .contains(&arg.as_str());
                let entries = result.values.entry(arg.clone()).or_default();
                if !repeated && !entries.is_empty() {
                    return Err(format!("Repeated option {arg}"));
                }
                entries.push(value);
            } else {
                return Err(format!("Unknown option {arg}; see --help"));
            }
        }
        Ok(result)
    }
    fn validate_command(&self, command: &str) -> Result<()> {
        let allowed: &[&str] = match command {
            "defaults" | "platforms" => &[],
            "inventory" => &["--project"],
            "publish-profile" => &["--platform"],
            "publish-preview" => &["--run", "--pack", "--profile"],
            "publish" => &["--run", "--pack", "--profile", "--fingerprint", "--confirm"],
            "download" => &["--run", "--entire-household"],
            "plan" => &[
                "--project",
                "--game-root",
                "--run",
                "--sim",
                "--assets",
                "--character-assets",
                "--config",
                "--still-size",
                "--video-size",
                "--gif-size",
                "--fps",
                "--gif-fps",
                "--standing-ms",
                "--turntable-ms",
                "--cinematic-ms",
                "--transition-frames",
                "--qp",
                "--gif-quality",
                "--no-masters",
                "--no-gifs",
                "--no-videos",
                "--no-stills",
                "--no-cinematic",
                "--no-film",
                "--still-standing",
                "--animate-turntable",
                "--allow-preview",
                "--music",
            ],
            "capture" | "resume" => &["--run", "--json-progress"],
            "inspect" | "verify" => &["--run"],
            "review" => &[
                "--run",
                "--artifact",
                "--approve",
                "--reject",
                "--pending",
                "--note",
            ],
            "regenerate" => &["--run", "--artifact", "--prepare-only", "--json-progress"],
            "delivery" => &["--run", "--platform", "--artifact", "--json-progress"],
            "share" => &[
                "--run",
                "--platform",
                "--out",
                "--artifact",
                "--title",
                "--caption",
                "--tag",
                "--credit",
                "--include-household",
            ],
            "music" => &["--file", "--out", "--duration-ms"],
            "doctor" => &["--gpu"],
            _ => return Err(format!("Unknown command {command}; see --help")),
        };
        let music = [
            "--music-start-ms",
            "--music-end-ms",
            "--music-memory-mib",
            "--music-gain-db",
            "--music-fade-in-ms",
            "--music-fade-out-ms",
            "--music-loop",
            "--music-title",
            "--music-artist",
            "--music-license",
            "--music-url",
        ];
        for key in self.values.keys().chain(self.flags.iter()) {
            if key == "--help" || allowed.contains(&key.as_str()) {
                continue;
            }
            if matches!(command, "plan" | "music") && music.contains(&key.as_str()) {
                if command == "plan" && self.get("--music").is_none() {
                    return Err(format!("{key} requires --music FILE when planning"));
                }
                continue;
            }
            return Err(format!(
                "{key} is not supported by {command}; capture settings belong to an immutable plan"
            ));
        }
        Ok(())
    }
    fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .and_then(|v| v.first())
            .map(String::as_str)
    }
    fn required(&self, key: &str) -> Result<&str> {
        self.get(key).ok_or_else(|| format!("{key} is required"))
    }
    fn many(&self, key: &str) -> Vec<String> {
        self.values.get(key).cloned().unwrap_or_default()
    }
    fn flag(&self, key: &str) -> bool {
        self.flags.contains(key)
    }
    fn number<T: std::str::FromStr>(&self, key: &str, default: T) -> Result<T> {
        match self.get(key) {
            None => Ok(default),
            Some(value) => value
                .parse()
                .map_err(|_| format!("Invalid numeric value for {key}")),
        }
    }
}

pub fn main_args(args: Vec<String>) -> i32 {
    if args.is_empty() || args[0] == "help" || args[0] == "--help" {
        print!("{HELP}");
        return 0;
    }
    let command = &args[0];
    let options = match Arguments::parse(args[1..].iter().cloned()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if options.flag("--help") {
        print!("{HELP}");
        return 0;
    }
    if let Err(error) = options.validate_command(command) {
        eprintln!("{error}");
        return 2;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = cancel.clone();
    if let Err(error) = ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed)) {
        eprintln!("Cannot install cancellation handler: {error}");
        return 2;
    }
    match command_run(command, &options, &cancel) {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
            );
            if cancel.load(Ordering::Relaxed) {
                130
            } else if value.get("complete") == Some(&serde_json::Value::Bool(false)) {
                1
            } else {
                0
            }
        }
        Err(error) => {
            eprintln!(
                "{}",
                serde_json::json!({"error":error,"canceled":cancel.load(Ordering::Relaxed)})
            );
            if cancel.load(Ordering::Relaxed) {
                130
            } else {
                1
            }
        }
    }
}

fn command_run(
    command: &str,
    options: &Arguments,
    cancel: &AtomicBool,
) -> Result<serde_json::Value> {
    match command {
        "defaults" => serde_json::to_value(CaptureSettings::default()).map_err(|e| e.to_string()),
        "inventory" => {
            let (_, draft) = load_project(Path::new(options.required("--project")?))?;
            let inventory = draft
                .appearance()
                .map_err(|e| e.to_string())?
                .iter()
                .map(|s| {
                    draft
                        .creator_capture_plan(s.sim_id)
                        .map_err(|e| e.to_string())
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(serde_json::json!({"draft":DraftIdentity::read(&draft),"sims":inventory}))
        }
        "plan" => {
            let project_path = canonical(Path::new(options.required("--project")?))?;
            let (_, draft) = load_project(&project_path)?;
            let source = CaptureSource {
                project: project_path,
                game_root: canonical(Path::new(options.required("--game-root")?))?,
                roots: paths(options, "--assets")?,
                diagnostic_packages: paths(options, "--character-assets")?,
                draft: DraftIdentity::read(&draft),
            };
            let sims = options
                .many("--sim")
                .iter()
                .map(|s| parse_sim_id(s))
                .collect::<Result<Vec<_>>>()?;
            let plan = CapturePlan::from_draft(
                source,
                &draft,
                &sims,
                settings(options)?,
                music_choice(options, "--music")?,
            )?;
            let estimate = plan.estimate()?;
            let fingerprint = plan.fingerprint()?;
            let store = RunStore::create(Path::new(options.required("--run")?), plan)?;
            Ok(
                serde_json::json!({"status":"planned","run":store.root(),"plan_sha256":fingerprint,"estimate":estimate,"source_appearance_qualified":false}),
            )
        }
        "capture" | "resume" => capture(options, cancel, false),
        "regenerate" => capture(options, cancel, true),
        "inspect" | "verify" => {
            let store = RunStore::open(Path::new(options.required("--run")?))?;
            if command == "verify" {
                store.verify()?;
                let frames = creator::run::verify_masters(&store)?;
                return Ok(
                    serde_json::json!({"status":"verified","artifacts":store.manifest.artifacts.len(),"master_frames":frames}),
                );
            }
            Ok(serde_json::json!({"plan":store.plan,"manifest":store.manifest}))
        }
        "review" => {
            let mut store = RunStore::open(Path::new(options.required("--run")?))?;
            let chosen = [
                ("--approve", Review::Approved),
                ("--reject", Review::Rejected),
                ("--pending", Review::Pending),
            ]
            .into_iter()
            .filter(|(k, _)| options.flag(k))
            .collect::<Vec<_>>();
            if chosen.len() != 1 {
                return Err("Choose exactly one of --approve, --reject or --pending".into());
            }
            let count = store.review(
                &options.many("--artifact"),
                chosen[0].1,
                options.get("--note").unwrap_or(""),
            )?;
            Ok(
                serde_json::json!({"status":"reviewed","artifacts":count,"decision":chosen[0].1,"revision":store.manifest.revision}),
            )
        }
        "share" => share(options, cancel),
        "delivery" => {
            let mut store = RunStore::open(Path::new(options.required("--run")?))?;
            let platform = creator::share::Platform::parse(options.required("--platform")?)?;
            let json = options.flag("--json-progress");
            let summary = creator::delivery::prepare_for_platform(
                &mut store,
                platform,
                &options.many("--artifact"),
                cancel,
                &mut |message| {
                    if json {
                        eprintln!(
                            "{}",
                            serde_json::json!({"phase":"platform_delivery","message":message})
                        );
                    } else {
                        eprintln!("{message}");
                    }
                },
            )?;
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "download" => {
            if !options.flag("--entire-household") {
                return Err("Pass --entire-household to include every Sim in this household, including Sims not selected for capture; CC packages are excluded".into());
            }
            let mut store = RunStore::open(Path::new(options.required("--run")?))?;
            let receipt = creator::download::prepare_household_archive(&mut store, cancel)?;
            serde_json::to_value(receipt).map_err(|e| e.to_string())
        }
        "publish-profile" => {
            let platform = creator::share::Platform::parse(options.required("--platform")?)?;
            serde_json::to_value(creator::publish::PublishProfile::defaults(platform)?)
                .map_err(|e| e.to_string())
        }
        "publish-preview" | "publish" => publish(command, options, cancel),
        "platforms" => Ok(serde_json::json!(
            creator::share::Platform::ALL.map(|p| p.capability())
        )),
        "music" => music(options, cancel),
        "doctor" => {
            let mut value = serde_json::json!({"application":"External CAS Creator Studio","native_rust":true,"os":std::env::consts::OS,
                "codecs":{"still":"PNG RGBA/sRGB","gif":"imagequant + gif","video":"OxideAV H.264 / MP4","audio":"Symphonia / Rubato / OxideAV AAC"},
                "game_resources":"explicit local installation required for native Sim capture","source_appearance_qualified":false,
                "external_encoder_process_required":false});
            if options.flag("--gpu") {
                let mut renderer = creator_render::HeadlessRenderer::new()?;
                let rgba = renderer.render_fixture(
                    [67, 41],
                    creator_render::RenderSample::default(),
                    false,
                    cancel,
                )?;
                let adapter = renderer.adapter_info();
                value["gpu_probe"] = serde_json::json!({"status":"rendered","synthetic":true,"width":67,"height":41,"bytes":rgba.len(),"sha256":hex_sha256(&rgba),
                    "adapter":adapter.name,"backend":format!("{:?}",adapter.backend),"device_type":format!("{:?}",adapter.device_type)});
            }
            Ok(value)
        }
        _ => Err(format!("Unknown command {command}; see --help")),
    }
}

fn capture(
    options: &Arguments,
    cancel: &AtomicBool,
    regenerate: bool,
) -> Result<serde_json::Value> {
    let mut store = RunStore::open(Path::new(options.required("--run")?))?;
    if regenerate {
        store.invalidate(&options.many("--artifact"))?;
        if options.flag("--prepare-only") {
            return Ok(
                serde_json::json!({"status":"ready_to_regenerate","revision":store.manifest.revision}),
            );
        }
    }
    let (_, draft) = load_project(&store.source_project()?)?;
    let mut renderer = NativeRenderer::new(&store.plan, draft)?;
    let mut last_phase = String::new();
    let json = options.flag("--json-progress");
    let summary = creator::run::execute(&mut store, &mut renderer, cancel, |event| {
        if json {
            if let Ok(text) = serde_json::to_string(&event) {
                eprintln!("{text}");
            }
        } else {
            let phase = format!("{}:{}", event.look_id.as_deref().unwrap_or(""), event.phase);
            if phase != last_phase || event.phase == "failed" {
                eprintln!("{}: {}", event.phase, event.message);
                last_phase = phase;
            }
        }
    })?;
    serde_json::to_value(summary).map_err(|e| e.to_string())
}

fn share(options: &Arguments, cancel: &AtomicBool) -> Result<serde_json::Value> {
    let store = RunStore::open(Path::new(options.required("--run")?))?;
    let requested = options.many("--artifact");
    let mut artifacts = Vec::new();
    for artifact in store.manifest.artifacts.values() {
        let explicit = requested.contains(&artifact.path);
        if !(explicit || requested.is_empty() && artifact.review == Review::Approved) {
            continue;
        }
        if artifact.review != Review::Approved {
            return Err(format!("Approve {} before sharing", artifact.path));
        }
        if !creator::share::is_shareable_artifact(artifact) {
            if explicit {
                return Err("Choose a current image, GIF or video output for sharing".into());
            }
            continue;
        }
        store.verify_artifact(artifact)?;
        let label = artifact
            .look_id
            .as_ref()
            .and_then(|id| store.plan.looks.iter().find(|l| &l.id == id))
            .map(Look::public_label)
            .unwrap_or_else(|| "Complete Sim showcase".into());
        artifacts.push(creator::share::ShareArtifact {
            relative_path: artifact.path.clone(),
            expected_sha256: artifact.sha256.clone(),
            approved: true,
            look_label: label.clone(),
            alt_text: label,
        });
    }
    for requested in &requested {
        if !artifacts.iter().any(|a| &a.relative_path == requested) {
            return Err(format!(
                "Selected output is unavailable for sharing: {requested}"
            ));
        }
    }
    let mut credits = options.many("--credit");
    if let Some(music) = &store.plan.music {
        let credit = music.credit();
        if !credit.is_empty() {
            credits.push(credit);
        }
    }
    let request = creator::share::ShareRequest {
        platform: creator::share::Platform::parse(options.required("--platform")?)?,
        title: options.get("--title").unwrap_or("My Sim showcase").into(),
        caption: options.get("--caption").unwrap_or("").into(),
        tags: options.many("--tag"),
        credits,
        artifacts,
    };
    let destination = Path::new(options.required("--out")?);
    let (receipt, download) = if options.flag("--include-household") {
        let (receipt, download) =
            creator::download::export_household_share_pack(&store, destination, &request, cancel)?;
        (receipt, Some(download))
    } else {
        (
            creator::share::export_from_run(&store, destination, &request, cancel)?,
            None,
        )
    };
    let mut value = serde_json::to_value(receipt).map_err(|e| e.to_string())?;
    if let Some(download) = download {
        value["household_download"] = serde_json::to_value(download).map_err(|e| e.to_string())?;
    }
    Ok(value)
}

fn publish(command: &str, options: &Arguments, cancel: &AtomicBool) -> Result<serde_json::Value> {
    // A live CLI write must refer to the content the caller actually previewed.
    // Recomputing and accepting a fingerprint here would approve unseen changes.
    if command == "publish" && !options.flag("--confirm") {
        return Err("Publish sends this reviewed pack to the named account. Run publish-preview, then pass its --fingerprint SHA256 and --confirm to publish".into());
    }
    let expected = if command == "publish" {
        Some(options.required("--fingerprint")?)
    } else {
        None
    };
    let store = RunStore::open(Path::new(options.required("--run")?))?;
    let pack = Path::new(options.required("--pack")?);
    let profile =
        creator::publish::PublishProfile::load(Path::new(options.required("--profile")?))?;
    if let Some(expected) = expected {
        let outcome = creator::publish::publish_from_run(&store, pack, &profile, expected, cancel)?;
        serde_json::to_value(outcome).map_err(|e| e.to_string())
    } else {
        serde_json::to_value(creator::publish::preview_from_run(
            &store, pack, &profile, cancel,
        )?)
        .map_err(|e| e.to_string())
    }
}

fn music(options: &Arguments, cancel: &AtomicBool) -> Result<serde_json::Value> {
    let choice = music_choice(options, "--file")?.ok_or("--file is required")?;
    let duration = options.number::<u64>("--duration-ms", 0)?;
    let frames = duration.checked_mul(48).ok_or("Music duration overflows")?;
    let audio = creator::audio::render_edit(
        &creator::audio::AudioEdit {
            source_path: choice.path,
            expected_source_sha256: Some(choice.sha256),
            output_frames: frames,
            trim_start_ms: choice.trim_start_ms,
            trim_end_ms: choice.trim_end_ms,
            memory_limit_bytes: choice.memory_limit_bytes,
            gain_db: choice.gain_db,
            fade_in_ms: choice.fade_in_ms,
            fade_out_ms: choice.fade_out_ms,
            loop_source: choice.loop_source,
            credit: creator::audio::MusicCredit {
                title: choice.title,
                artist: choice.artist,
                source_url: Some(choice.source_url),
                license: Some(choice.license),
                attribution: String::new(),
            },
            ..Default::default()
        },
        cancel,
    )?;
    creator::audio::write_wave(Path::new(options.required("--out")?), &audio, cancel)?;
    Ok(
        serde_json::json!({"status":"saved","receipt":audio.receipt,"waveform":audio.waveform,"onset_suggestions_seconds":audio.beats_seconds}),
    )
}

fn canonical(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))
}
fn paths(options: &Arguments, key: &str) -> Result<Vec<PathBuf>> {
    options
        .many(key)
        .iter()
        .map(|p| canonical(Path::new(p)))
        .collect()
}
fn parse_sim_id(value: &str) -> Result<u64> {
    if let Some(hex) = value.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).map_err(|_| "Invalid hexadecimal Sim ID".into())
    } else {
        value
            .parse()
            .map_err(|_| "Sim ID must be decimal or 0x-prefixed hexadecimal".into())
    }
}
fn size(value: &str) -> Result<Dimensions> {
    let (w, h) = value
        .split_once('x')
        .ok_or("Dimensions need WIDTHxHEIGHT")?;
    let size = Dimensions {
        width: w.parse().map_err(|_| "Invalid width")?,
        height: h.parse().map_err(|_| "Invalid height")?,
    };
    size.rgba_len()?;
    Ok(size)
}
fn rate(value: &str) -> Result<FrameRate> {
    let (n, d) = value.split_once('/').unwrap_or((value, "1"));
    let rate = FrameRate {
        numerator: n.parse().map_err(|_| "Invalid frame rate")?,
        denominator: d.parse().map_err(|_| "Invalid frame denominator")?,
    };
    rate.validate()?;
    Ok(rate)
}

fn settings(options: &Arguments) -> Result<CaptureSettings> {
    let mut s = if let Some(path) = options.get("--config") {
        creator::store::read_json(Path::new(path))?
    } else {
        CaptureSettings::default()
    };
    if let Some(v) = options.get("--still-size") {
        s.still_size = size(v)?;
    }
    if let Some(v) = options.get("--video-size") {
        s.video_size = size(v)?;
    }
    if let Some(v) = options.get("--gif-size") {
        s.gif_size = size(v)?;
    }
    if let Some(v) = options.get("--fps") {
        s.fps = rate(v)?;
    }
    if let Some(v) = options.get("--gif-fps") {
        s.gif_fps = rate(v)?;
    }
    s.standing_ms = options.number("--standing-ms", s.standing_ms)?;
    s.turntable_ms = options.number("--turntable-ms", s.turntable_ms)?;
    s.cinematic_ms = options.number("--cinematic-ms", s.cinematic_ms)?;
    s.transition_frames = options.number("--transition-frames", s.transition_frames)?;
    s.h264_qp = options.number("--qp", s.h264_qp)?;
    s.gif_quality = options.number("--gif-quality", s.gif_quality)?;
    if options.flag("--no-masters") {
        s.keep_frame_masters = false;
    }
    if options.flag("--no-stills") {
        s.stills = false;
    }
    if options.flag("--no-gifs") {
        s.gifs = false;
    }
    if options.flag("--no-videos") {
        s.videos = false;
        s.combined_film = false;
    }
    if options.flag("--no-cinematic") {
        s.cinematic = false;
        s.combined_film = false;
    }
    if options.flag("--no-film") {
        s.combined_film = false;
    }
    if options.flag("--still-standing") {
        s.animate_standing = false;
    }
    if options.flag("--animate-turntable") {
        s.animate_turntable = true;
    }
    if options.flag("--allow-preview") {
        s.allow_unqualified = true;
    }
    s.validate()?;
    Ok(s)
}
fn music_choice(options: &Arguments, key: &str) -> Result<Option<MusicChoice>> {
    let Some(path) = options.get(key) else {
        return Ok(None);
    };
    let path = canonical(Path::new(path))?;
    Ok(Some(MusicChoice {
        sha256: hash_file(&path)?,
        path,
        trim_start_ms: options.number("--music-start-ms", 0)?,
        trim_end_ms: options
            .get("--music-end-ms")
            .map(|_| options.number("--music-end-ms", 0))
            .transpose()?,
        memory_limit_bytes: options
            .number::<u64>("--music-memory-mib", 512)?
            .checked_mul(1024 * 1024)
            .ok_or("Music memory budget overflows")?,
        gain_db: options.number("--music-gain-db", 0.)?,
        fade_in_ms: options.number("--music-fade-in-ms", 300)?,
        fade_out_ms: options.number("--music-fade-out-ms", 800)?,
        loop_source: options.flag("--music-loop"),
        title: options.get("--music-title").unwrap_or("").into(),
        artist: options.get("--music-artist").unwrap_or("").into(),
        license: options.get("--music-license").unwrap_or("").into(),
        source_url: options.get("--music-url").unwrap_or("").into(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_rejects_ambiguous_duplicate_and_truncated_options() {
        assert!(Arguments::parse(["--run", "--approve"].into_iter().map(String::from)).is_err());
        assert!(
            Arguments::parse(["--run", "a", "--run", "b"].into_iter().map(String::from)).is_err()
        );
        assert_eq!(parse_sim_id("0x2a").unwrap(), 42);
        assert_eq!(parse_sim_id("42").unwrap(), 42);
        assert!(parse_sim_id("sim-42").is_err());
        assert!(rate("60/0").is_err());
        assert!(size("0x100").is_err());
        let stale = Arguments::parse(
            ["--run", "capture", "--qp", "30"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert!(
            stale
                .validate_command("resume")
                .unwrap_err()
                .contains("--qp")
        );
        let orphan = Arguments::parse(["--music-loop"].into_iter().map(String::from)).unwrap();
        assert!(
            orphan
                .validate_command("plan")
                .unwrap_err()
                .contains("requires --music")
        );
        assert!(Arguments::default().validate_command("unknown").is_err());
        let music = Arguments::parse(
            [
                "--file",
                "track.wav",
                "--music-end-ms",
                "1000",
                "--music-memory-mib",
                "64",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap();
        assert!(music.validate_command("music").is_ok());
    }
}
