#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod cas_ui;
mod hub;
mod sim_portraits;
mod character_view;
mod color_controls;
mod draft_archive;
mod gallery;
mod library;
mod persistence;
mod prepared_disk;
mod profiling;
mod startup_diagnostics;
mod room_view;
mod room_selection;
mod source_ui;
mod storage;
mod static_icons;
mod trait_metadata;
mod household_ui;
mod original_appearance;
mod original_aspirations;
mod preference_items;
mod scene_binding_check;
mod pack_capabilities;
mod sim_info_ui;
mod skin_tone_ui;
mod selected_swatch_ui;
mod trait_groups_ui;
mod trait_catalog_ui;
mod available_traits;
mod trait_registry_disk;
mod ui_strings;
mod room_disk;
mod browse_view;
mod preference_sources;
mod ui_source_epoch;
mod source_catalog;
mod cheat_sheet;
mod texture;
mod viewport;
mod wardrobe_evidence;

use eframe::egui;
use sha2::Digest;
use external_cas_assets::ResourceKey;
use external_cas_session::{
    CameraState, ClipSelection, PinnedFile, ResourceSelection, SessionState,
};
use library::Event;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Startup {
    workspace: bool,
    workspace_sources: Vec<PathBuf>,
    workspace_forms: Option<(PathBuf, String)>,
    workspace_live: Option<PathBuf>,
    workspace_owner: Option<external_cas_link::owner::OwnerBinding>,
    workspace_record: Option<(PathBuf,String)>,
    workspace_preview: bool,
    workspace_open_active: bool,
    workspace_open_household: bool,
    workspace_live_member: Option<u64>,
    workspace_review: bool,
    workspace_page: Option<hub::Page>,
    workspace_member: Option<u64>,
    workspace_open_all: bool,
    workspace_room: bool,
    diagnostic_area: Option<external_cas_room::SourceUiCameraArea>,
    viewport_size: Option<[u32;2]>,
    roots: Vec<PathBuf>,
    ui_assets: Option<PathBuf>,
    source_ui_root: Option<String>,
    movie_overrides: Vec<external_cas_fidelity::installed::SourcePin>,
    source_ui_locale: Option<String>,
    source_ui_strings: Option<PathBuf>,
    game_root: Option<PathBuf>,
    room_selection: room_selection::RoomSelection,
    base_room_only: bool,
    sim_view: bool,
    animate_idle: bool,
    character_assets: Vec<PathBuf>,
    selection: Option<ResourceKey>,
    hidden: bool,
    report: Option<PathBuf>,
    capture: Option<PathBuf>,
    exit_on_ready: bool,
    close_after_ms: Option<u64>,
    diagnostic_timeout_ms: Option<u64>,
    wait_prepared_cache: bool,
    switch_slots: std::collections::VecDeque<usize>,
    rig: Option<PathBuf>,
    pose: Option<ResourceKey>,
    tick: f32,
    project: Option<PathBuf>,
    data_paths: storage::DataPaths,
    selection_provider: Option<PathBuf>,
    pose_provider: Option<PathBuf>,
    tick_provided: bool,
    camera: Option<CameraState>,
    tab: Option<String>,
    apply_selected_slot: Option<usize>,
    apply_color_slot: Option<usize>,
    selection_requested: bool,
    pose_requested: bool,
    query: Option<String>,
    catalog_columns: Option<usize>,
    profile_frames: usize,
    profile_scroll: bool,
    color_shift: Option<u64>,
    requested_color: Option<u64>,
}
impl Startup {
    /// An explicit item-preview CLI request takes precedence; a saved item
    /// selection is browser context and does not change a saved whole-Sim view.
    fn whole_sim_mode(&self, state: &SessionState) -> bool {
        self.sim_view || (!self.selection_requested && state.extra
            .get("whole_sim_view").and_then(|v| v.as_bool()).unwrap_or(true))
    }
    fn parse() -> Result<Self, String> {
        Self::parse_args(std::env::args().skip(1))
    }
    fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut out = Self::default();
        let mut portable_root = None;
        let mut session_root = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--workspace" => out.workspace = true,
                "--apex-preview" => {
                    out.workspace=true;
                    out.workspace_preview=true;
                }
                "--apex-open-active" => {
                    if out.workspace_open_household || out.workspace_live_member.is_some() {
                        return Err("Choose one Live import mode".into());
                    }
                    out.workspace=true;
                    out.workspace_open_active=true;
                }
                "--apex-open-household" | "--apex-open-member" => {
                    if out.workspace_open_active || out.workspace_open_household || out.workspace_live_member.is_some() {
                        return Err("Choose one Live import mode".into());
                    }
                    out.workspace=true;
                    if arg=="--apex-open-household" {
                        out.workspace_open_household=true;
                    } else {
                        let id=args.next().ok_or("Provide a decimal household member ID")?;
                        out.workspace_live_member=Some(id.parse::<u64>().ok().filter(|v|*v>0 && v.to_string()==id)
                            .ok_or("Use the exact positive decimal household member ID")?);
                    }
                }
                "--apex-record" => {
                    let path=absolute_path(args.next().ok_or("Provide an Apex history receipt path")?.into())?;
                    let sha=args.next().ok_or("Provide the exact receipt SHA-256")?;
                    external_cas_link::live::parse_hex::<32>(&sha).map_err(|e|e.to_string())?;
                    out.workspace_record=Some((path,sha));
                    out.workspace=true;
                }
                "--workspace-room" => {
                    out.workspace = true;
                    out.workspace_room = true;
                }
                "--source-camera-area" => {
                    if out.diagnostic_area.is_some() {
                        return Err("Choose one verified camera area per diagnostic run".into());
                    }
                    out.diagnostic_area=Some(match args.next().as_deref() {
                        Some("personality")=>external_cas_room::SourceUiCameraArea::Personality,
                        Some("clothing")=>external_cas_room::SourceUiCameraArea::ClothingCatalog,
                        _=>return Err("Choose personality or clothing for the source camera area".into()),
                    });
                }
                "--viewport" => {
                    let size=args.next().ok_or("Use WIDTHxHEIGHT")?;
                    let (width,height)=size.split_once('x').ok_or("Use WIDTHxHEIGHT")?;
                    let width=width.parse::<u32>().map_err(|_|"Invalid viewport width")?;
                    let height=height.parse::<u32>().map_err(|_|"Invalid viewport height")?;
                    if !(1000..=7680).contains(&width)||!(650..=4320).contains(&height){
                        return Err("Choose a viewport between 1000x650 and 7680x4320.".into())
                    }
                    out.viewport_size=Some([width,height]);
                }
                "--apex-owner" => {
                    let exe=args.next().ok_or("Provide the trusted installed Sims CLI path")?;
                    let expected=args.next().ok_or("Provide the SHA-256 of the Sims CLI")?;
                    let config=args.next().ok_or("Provide the local read and write grant configuration")?;
                    let pin=external_cas_link::live::parse_hex::<32>(&expected).map_err(|e|e.to_string())?;
                    out.workspace_owner=Some(external_cas_link::owner::OwnerBinding::new(exe,pin,config)
                        .map_err(|e|e.to_string())?);
                    out.workspace=true;
                }
                "--workspace-page" => {
                    out.workspace = true;
                    out.workspace_page = Some(hub::Page::parse(&args.next().ok_or("Missing workspace page")?)?);
                }
                "--workspace-open-all" => {
                    out.workspace = true;
                    out.workspace_open_all = true;
                }
                "--workspace-sim" => {
                    out.workspace = true;
                    let id = args.next().ok_or("Provide a decimal Sim ID")?;
                    out.workspace_member = Some(id.parse::<u64>().ok().filter(|v|*v>0&&v.to_string()==id)
                        .ok_or("Use the exact positive decimal Sim ID")?);
                }
                "--workspace-source" => {
                    out.workspace = true;
                    let path = args.next().ok_or("Provide a .save, Tray folder or project")?;
                    out.workspace_sources.push(absolute_path(path.into())?);
                }
                "--workspace-forms" => {
                    if out.workspace_forms.is_some() {
                        return Err("Choose one verified forms export.".into());
                    }
                    let path = args.next().ok_or("Provide the verified forms export path.")?;
                    let sha = args.next().ok_or("Provide the trusted verified forms SHA-256.")?;
                    external_cas_link::live::parse_hex::<32>(&sha).map_err(|error| error.to_string())?;
                    out.workspace_forms = Some((absolute_path(path.into())?, sha.to_ascii_lowercase()));
                    out.workspace = true;
                }
                "--workspace-live" => {
                    out.workspace = true;
                    out.workspace_live = Some(absolute_path(args.next().ok_or("Provide the paired profile folder")?.into())?);
                }
                "--workspace-review" => {
                    out.workspace = true;
                    out.workspace_review = true;
                }
                "--assets" => out.roots.push(PathBuf::from(
                    args.next().ok_or("--assets requires a path")?,
                )),
                "--source-ui-overrides" => {
                    if !out.movie_overrides.is_empty(){return Err("Choose a single reviewed movie provider file".into());}
                    let file=absolute_path(args.next().ok_or("Supply a local movie selection JSON file")?.into())?;
                    let pin=args.next().ok_or("Supply the SHA-256 of the reviewed movie selection")?;
                    out.movie_overrides=source_ui::read_movie_overrides(&file,&pin)?;
                }
                "--ui-assets" => {
                    out.ui_assets = Some(absolute_path(
                        args.next()
                            .ok_or("--ui-assets requires a package path")?
                            .into(),
                    )?)
                }
                "--game-root" => {
                    out.game_root = Some(absolute_path(
                        args.next()
                            .ok_or("--game-root requires an installed game directory")?
                            .into(),
                    )?)
                }
                "--source-ui-root" => {
                    out.source_ui_root = Some(
                        args.next()
                            .ok_or("--source-ui-root requires an original movie name")?,
                    )
                }
                "--source-ui-locale" => {
                    out.source_ui_locale = Some(
                        args.next()
                            .ok_or("--source-ui-locale requires an installed ll_cc locale")?,
                    )
                }
                "--source-ui-strings" => {
                    out.source_ui_strings = Some(absolute_path(
                        args.next()
                            .ok_or("--source-ui-strings requires an explicit locale package")?
                            .into(),
                    )?)
                }
                "--room-mods" => {
                    if out.room_selection.root.is_some() {return Err("Choose one room Mods folder".into());}
                    out.room_selection.root = Some(absolute_path(args.next().ok_or("--room-mods requires a Mods folder")?.into())?);
                }
                "--room-package" => out.room_selection.packages.push(absolute_path(
                    args.next().ok_or("--room-package requires a selected local package")?.into())?),
                "--offline-room-preview" => out.room_selection.offline_preview = true,
                "--base-room-only" => out.base_room_only = true,
                "--sim-view" => out.sim_view = true,
                "--animate-idle" => out.animate_idle = true,
                "--character-assets" => out.character_assets.push(absolute_path(
                    args.next()
                        .ok_or("--character-assets requires an explicit diagnostic package scope")?
                        .into(),
                )?),
                "--select" => {
                    out.selection_requested = true;
                    out.selection = Some(
                        args.next()
                            .ok_or("--select requires a TGI")?
                            .parse()
                            .map_err(|e| format!("{e}"))?,
                    )
                }
                "--report" => {
                    out.report = Some(args.next().ok_or("--report requires a path")?.into())
                }
                "--capture" => {
                    out.capture = Some(args.next().ok_or("--capture requires a path")?.into())
                }
                "--hidden" => out.hidden = true,
                "--exit-on-ready" => out.exit_on_ready = true,
                "--diagnostic-timeout-ms" => {
                    let value: u64 = args.next().ok_or("--diagnostic-timeout-ms requires milliseconds")?
                        .parse().map_err(|_| "Invalid diagnostic deadline")?;
                    if !(1..=900_000).contains(&value) { return Err("Diagnostic deadline must be 1–900000 ms".into()); }
                    out.diagnostic_timeout_ms = Some(value);
                }
                "--wait-prepared-cache" => out.wait_prepared_cache = true,
                "--close-after-ms" => out.close_after_ms = Some(
                    args.next().ok_or("--close-after-ms requires milliseconds")?
                        .parse().map_err(|_| "Invalid --close-after-ms")?,
                ),
                "--switch-slots" => out.switch_slots = args.next().ok_or("--switch-slots requires slot indices")?
                    .split(',').map(|value|value.parse::<usize>().map_err(|_|"Invalid --switch-slots index"))
                    .collect::<Result<_,_>>()?,
                "--rig" => out.rig = Some(args.next().ok_or("--rig requires a path")?.into()),
                "--pose" => {
                    out.pose_requested = true;
                    out.pose = Some(
                        args.next()
                            .ok_or("--pose requires a TGI")?
                            .parse()
                            .map_err(|e| format!("{e}"))?,
                    )
                }
                "--pose-tick" => {
                    out.tick_provided = true;
                    out.tick = args
                        .next()
                        .ok_or("--pose-tick requires a number")?
                        .parse()
                        .map_err(|e| format!("{e}"))?;
                    if !out.tick.is_finite() || out.tick < 0. {
                        return Err("Invalid source tick".into());
                    }
                }
                "--project" => {
                    out.project = Some(args.next().ok_or("--project requires a path")?.into())
                }
                "--session-root" => {
                    session_root = Some(absolute_path(
                        args.next().ok_or("--session-root requires a path")?.into(),
                    )?)
                }
                "--portable-root" => {
                    portable_root = Some(absolute_path(
                        args.next().ok_or("--portable-root requires a path")?.into(),
                    )?)
                }
                "--select-provider" => {
                    out.selection_provider = Some(absolute_path(
                        args.next()
                            .ok_or("--select-provider requires a path")?
                            .into(),
                    )?)
                }
                "--pose-provider" => {
                    out.pose_provider = Some(absolute_path(
                        args.next().ok_or("--pose-provider requires a path")?.into(),
                    )?)
                }
                "--tab" => out.tab = Some(args.next().ok_or("--tab requires a name")?),
                "--query" => out.query = Some(args.next().ok_or("--query requires text")?),
                "--catalog-columns" => {
                    let count: usize = args
                        .next()
                        .ok_or("--catalog-columns requires 1–4")?
                        .parse()
                        .map_err(|e| format!("{e}"))?;
                    if !(1..=4).contains(&count) {
                        return Err("Catalog columns must be 1–4".into());
                    }
                    out.catalog_columns = Some(count);
                }
                "--profile-frames" => {
                    out.profile_frames = args
                        .next()
                        .ok_or("--profile-frames requires a count")?
                        .parse()
                        .map_err(|e| format!("{e}"))?;
                    if !(1..=36000).contains(&out.profile_frames) {
                        return Err("Profile frames must be 1–36000".into());
                    }
                }
                "--profile-scroll" => out.profile_scroll = true,
                "--color-shift" => {
                    let value = args
                        .next()
                        .ok_or("--color-shift requires 16 hexadecimal digits")?;
                    if value.len() != 16 {
                        return Err("--color-shift requires 16 hexadecimal digits".into());
                    }
                    out.color_shift =
                        Some(u64::from_str_radix(&value, 16).map_err(|e| e.to_string())?);
                    out.requested_color = out.color_shift;
                }
                "--apply-selected-to-slot" => {
                    out.apply_selected_slot = Some(
                        args.next()
                            .ok_or("--apply-selected-to-slot requires an index")?
                            .parse()
                            .map_err(|e| format!("{e}"))?,
                    )
                }
                "--apply-color-to-slot" => {
                    out.apply_color_slot = Some(
                        args.next()
                            .ok_or("--apply-color-to-slot requires an index")?
                            .parse()
                            .map_err(|e| format!("{e}"))?,
                    )
                }
                "--camera" => {
                    let values = args
                        .next()
                        .ok_or("--camera requires yaw,pitch,distance,x,y,z")?
                        .split(',')
                        .map(str::parse::<f32>)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?;
                    if values.len() != 6 || values.iter().any(|v| !v.is_finite()) || values[2] <= 0.
                    {
                        return Err("Invalid camera values".into());
                    }
                    out.camera = Some(CameraState {
                        yaw: values[0],
                        pitch: values[1],
                        distance: values[2],
                        target: [values[3], values[4], values[5]],
                        ..Default::default()
                    });
                }
                _ => return Err(format!("Unknown argument: {arg}")),
            }
        }
        if out.diagnostic_timeout_ms.is_some() && !out.exit_on_ready {
            return Err("A diagnostic deadline requires --exit-on-ready".into());
        }
        if out.workspace_forms.is_some() && out.workspace_sources.is_empty() {
            return Err("--workspace-forms requires --workspace-source for the matching native save.".into());
        }
        out.room_selection.validate()?;
        if !out.movie_overrides.is_empty() && out.source_ui_root.is_none(){
            return Err("Movie selection requires an explicit original UI root and locale".into());
        }
        if out.diagnostic_area.is_some() && (!out.hidden || out.source_ui_root.is_some()) {
            return Err("Camera area selection requires a hidden diagnostic with no active original movie".into());
        }
        if out.base_room_only && out.room_selection.root.is_some() {
            return Err("Choose either the base room or a Mods selection".into());
        }
        if out.source_ui_root.is_some()
            && (out.ui_assets.is_none()
                || out.source_ui_locale.is_none()
                || out.source_ui_strings.is_none())
        {
            return Err(
                "Original UI inspection requires explicit --ui-assets, --source-ui-locale and --source-ui-strings"
                    .into(),
            );
        }
        out.roots = out
            .roots
            .into_iter()
            .map(absolute_path)
            .collect::<Result<_, _>>()?;
        out.rig = out.rig.map(absolute_path).transpose()?;
        out.project = out.project.map(absolute_path).transpose()?;
        let portable_root = storage::launch_portable_root(
            portable_root,
            !out.exit_on_ready && session_root.is_none(),
            std::env::current_exe,
        )?;
        out.data_paths = storage::DataPaths::resolve(
            portable_root,
            session_root,
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            std::env::var_os("EXTERNAL_CAS_CATALOG_PATH").map(PathBuf::from),
        )?;
        Ok(out)
    }
}

#[cfg(test)]
mod startup_storage_tests {
    use super::*;

    #[test]
    fn unattended_diagnostic_deadline_is_explicit_and_bounded() {
        let options = Startup::parse_args(["--hidden", "--exit-on-ready", "--diagnostic-timeout-ms", "45000"]
            .into_iter().map(str::to_owned)).unwrap();
        assert_eq!(startup_diagnostics::timeout(options.hidden, options.exit_on_ready,
            options.diagnostic_timeout_ms), Some(Duration::from_secs(45)));
        for args in [vec!["--diagnostic-timeout-ms", "100"],
            vec!["--exit-on-ready", "--diagnostic-timeout-ms", "0"],
            vec!["--exit-on-ready", "--diagnostic-timeout-ms", "900001"]] {
            assert!(Startup::parse_args(args.into_iter().map(str::to_owned)).is_err());
        }
    }

    #[test]
    fn portable_root_argument_resolves_from_launch_directory() {
        let options = Startup::parse_args(
            ["--portable-root", "separate portable data", "--exit-on-ready"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert!(options.exit_on_ready);
        let root = std::env::current_dir().unwrap().join("separate portable data");
        assert_eq!(options.data_paths.session_root, Some(root.join("Session")));
        assert_eq!(options.data_paths.recovery_root, Some(root.join("Recovery")));
        assert_eq!(
            options.data_paths.catalog_path,
            Some(root.join("Catalog").join("metadata-v1.sqlite"))
        );
    }

    #[test]
    fn portable_root_argument_rejects_a_second_session_location() {
        let options = Startup::parse_args(
            ["--session-root", "legacy", "--portable-root", "portable"]
                .into_iter()
                .map(str::to_owned),
        );
        assert!(matches!(options, Err(message) if message.contains("cannot be combined")));
    }
}

fn main() -> eframe::Result {
    let startup = match Startup::parse() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    storage::set_worker_paths(&startup.data_paths);
    let size=startup.viewport_size.unwrap_or([1440,900]);
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([size[0] as f32,size[1] as f32])
        .with_min_inner_size([1000., 650.])
        .with_active(false);
    let viewport = if startup.hidden {
        // eframe shows a new window after its first paint. Keep unattended
        // diagnostics off the desktop even for that first presentation.
        viewport.with_taskbar(false).with_position([-32_000., -32_000.]).with_visible(false)
    } else {
        viewport
    };
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let diagnostic_failed = Arc::new(AtomicBool::new(false));
    let result_failed = diagnostic_failed.clone();
    let diagnostic_report = startup.report.clone();
    let diagnostic_capture_requested = startup.capture.is_some();
    let result = eframe::run_native(
        "External CAS",
        options,
        Box::new(move |cc| Ok(Box::new(Studio::new(cc, startup, diagnostic_failed)))),
    );
    if let Err(error) = &result {
        let report = serde_json::json!({"application":"External CAS","end_to_end_accepted":false,
            "ready_after_ms":null,"diagnostic":{"outcome":"failed","failure":"native_window_initialization",
            "blocked_stages":["native_window"]},"errors":[error.to_string()],
            "capture":{"status":if diagnostic_capture_requested {"not_saved"} else {"not_requested"},
            "reason":"native_window_initialization"}});
        if let Some(path) = &diagnostic_report {
            if let Err(error) = startup_diagnostics::write_report(path, report.to_string().as_bytes()) {
                eprintln!("Could not write startup failure report: {error}");
            }
        }
    }
    if result_failed.load(Ordering::Relaxed) {
        std::process::exit(1);
    }
    result
}
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Library,
    Sims,
    Poses,
    Project,
}
impl Tab {
    fn name(self) -> &'static str {
        match self {
            Self::Library => "wardrobe",
            Self::Sims => "sims",
            Self::Poses => "poses",
            Self::Project => "project",
        }
    }
    fn parse(value: &str) -> Option<Self> {
        match value {
            "wardrobe" | "library" => Some(Self::Library),
            "sims" => Some(Self::Sims),
            "poses" => Some(Self::Poses),
            "project" => Some(Self::Project),
            _ => None,
        }
    }
}
fn absolute_path(path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        std::env::current_dir()
            .map(|root| root.join(path))
            .map_err(|e| e.to_string())
    }
}
fn hash_string(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
/// Keep native OS path bytes intact, including non-Unicode Windows names.
/// Normal and verbatim drive/UNC spellings share a key. No filesystem access.
fn provider_key(path: &std::path::Path) -> Vec<u8> {
    let bytes = path.as_os_str().as_encoded_bytes();
    #[cfg(windows)]
    {
        let mut key: Vec<u8> = bytes.iter().map(|&c| {
            if c == b'/' { b'\\' } else { c.to_ascii_lowercase() }
        }).collect();
        if key.starts_with(br"\\?\unc\") {
            key.drain(..6);
            key[0] = b'\\';
        } else if key.starts_with(br"\\?\") {
            key.drain(..4);
        }
        key
    }
    #[cfg(not(windows))]
    bytes.to_vec()
}
fn same_provider_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b || provider_key(a) == provider_key(b)
}
/// A persisted Wardrobe receipt is not authority for Whole-Sim or an
/// unprepared scene. Whole-Sim draft operations must recheck its live pins.
fn draft_source_pins(
    scene_is_current: bool,
    whole_sim: bool,
    wardrobe_pins: Option<&serde_json::Value>,
    live_character_pins: Option<&[library::SourcePin]>,
) -> Vec<library::SourcePin> {
    match (scene_is_current, whole_sim) {
        (false, _) => Vec::new(),
        (true, true) => live_character_pins.unwrap_or_default().to_vec(),
        (true, false) => wardrobe_pins
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default(),
    }
}

fn saved_whole_sim_view(state: &SessionState, explicit_selection: bool) -> Option<bool> {
    if explicit_selection {
        return None;
    }
    state.extra.get("whole_sim_view").and_then(|v| v.as_bool())
}

#[derive(Default)]
struct SessionUi {
    worker: Option<persistence::Persistence>,
    state: SessionState,
    loading: bool,
    saving: bool,
    dirty_at: Option<Instant>,
    last_saved: Option<SessionState>,
    last_save_elapsed_ms: Option<f64>,
    snapshot: Option<PathBuf>,
    error: Option<String>,
    restored: bool,
    restore_pending: bool,
    restore_selection: Option<ResourceSelection>,
    restore_whole_sim: Option<bool>,
    restore_clip: Option<ClipSelection>,
    restore_pins: Option<Vec<library::SourcePin>>,
    restore_camera: Option<CameraState>,
    restore_tab: Option<Tab>,
    restore_project: Option<storage::ProjectOpen>,
    restore_rig: Option<PinnedFile>,
    restore_bind_pose: bool,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct InstalledUiContext {
    provider: PathBuf,
    pins: Vec<external_cas_fidelity::installed::SourcePin>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct CharacterContext {
    identity: character_view::Identity,
    pins: Vec<library::SourcePin>,
}
#[derive(Default)]
struct SwitchProbe {
    pending: std::collections::VecDeque<usize>,
    active: Option<(usize, Instant, Option<u64>)>,
    records: Vec<serde_json::Value>,
}
impl SwitchProbe {
    fn finished(&self) -> bool { self.pending.is_empty() && self.active.is_none() }
}
struct Studio {
    workspace: hub::Workspace,
    viewport: viewport::Viewport,
    ui_assets: cas_ui::InstalledUiState,
    source_ui: Option<source_ui::State>,
    ui_restore_required: bool,
    ui_discovery_attempted: bool,
    room: room_view::RoomState,
    character: character_view::CharacterState,
    presented_character: Option<character_view::Identity>,
    pending_character_color: Option<(Option<character_view::ColorPreview>, Instant)>,
    whole_sim: bool,
    cas_panel_open: bool,
    close_started_at: Option<Instant>,
    close_interrupted_loading: bool,
    switch_probe: SwitchProbe,
    sim_camera_initialized: bool,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    library: Option<Arc<library::Library>>,
    selected_library: Option<Arc<library::Library>>,
    browse: browse_view::State,
    browse_epoch: u64,
    browse_at_close: Option<serde_json::Value>,
    rows: Vec<usize>,
    gallery_groups: Vec<library::GalleryGroup>,
    gallery: gallery::Gallery,
    colors: color_controls::ColorEditor,
    native_colors: library::ColorCache,
    query: String,
    body: Option<u32>,
    query_changed: Option<Instant>,
    search_elapsed: Duration,
    search_cache_used: bool,
    search_requested_at: Option<Instant>,
    search_first_frame_ms: Option<f64>,
    search_thumbnails_ready_ms: Option<f64>,
    initial_ready_ms: Option<f64>,
    first_character_frame: Option<u64>,
    native_first_presented_ms: Option<f64>,
    native_first_presented_during_browse: bool,
    scan_cancel: Arc<AtomicBool>,
    search_cancel: Arc<AtomicBool>,
    preview_cancel: Arc<AtomicBool>,
    scan_gen: u64,
    search_gen: u64,
    preview_gen: u64,
    tray_gen: u64,
    project_gen: u64,
    scanning: bool,
    searching: bool,
    preparing: bool,
    working_project: bool,
    selected: Option<usize>,
    status: String,
    warnings: Vec<String>,
    errors: Vec<String>,
    tray: Option<external_cas_tray::TrayLibrary>,
    project: Option<external_cas_tray::TrayProject>,
    tab: Tab,
    vertices: usize,
    triangles: usize,
    preview_elapsed: Duration,
    preview_fully_transparent: Option<bool>,
    startup: Startup,
    started: Instant,
    ready: bool,
    capture_requested: bool,
    capture_requested_at: Option<Instant>,
    forms_ready_at: Option<Instant>,
    diagnostic_capture: Option<serde_json::Value>,
    report_written: bool,
    draft: Option<external_cas_tray::ProjectDraft>,
    slot: Option<usize>,
    geometries: Vec<external_cas_assets::Geometry>,
    rig: Option<external_cas_animation::Rig>,
    bind: Option<external_cas_animation::BindPose>,
    pose_globals: Vec<external_cas_animation::Matrix4>,
    clip: Option<external_cas_animation::Clip>,
    native_idle: Option<external_cas_animation::Clip>,
    clip_is_native_idle: bool,
    rig_loading: bool,
    clip_loading: bool,
    skin_bound: bool,
    tick: f32,
    playing: bool,
    playback_clock: Instant,
    pose_last: Option<f32>,
    pose_status: String,
    rig_gen: u64,
    clip_gen: u64,
    pose_palette_sha256: Option<String>,
    scene_name: Option<String>,
    diagnostic_failed: Arc<AtomicBool>,
    scene_generation: u64,
    recovery_location: Option<PathBuf>,
    session: SessionUi,
    startup_started: bool,
    pending_scan_roots: Vec<PathBuf>,
    initial_scan: bool,
    pending_rig: Option<(u64, PathBuf, Option<String>)>,
    pending_clip: Option<(u64, ClipSelection, Option<String>, bool)>,
    pose_reset: bool,
    closing: bool,
    allow_close: bool,
    profile: profiling::Profile,
}
impl Studio {
    fn new(
        cc: &eframe::CreationContext<'_>,
        startup: Startup,
        diagnostic_failed: Arc<AtomicBool>,
    ) -> Self {
        cc.egui_ctx.set_theme(egui::ThemePreference::Dark);
        let mut style = (*cc.egui_ctx.global_style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = egui::Color32::from_rgb(24, 28, 29);
        style.visuals.window_fill = egui::Color32::from_rgb(30, 35, 35);
        style.visuals.selection.bg_fill = egui::Color32::from_rgb(65, 95, 82);
        style.visuals.widgets.active.bg_fill = egui::Color32::from_rgb(68, 108, 88);
        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(48, 65, 58);
        style.spacing.item_spacing = egui::vec2(9., 9.);
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(22.));
        cc.egui_ctx.set_global_style(style);
        let (tx, rx) = mpsc::channel();
        let mut out = Self {
            workspace: hub::Workspace::new(&startup),
            viewport: viewport::Viewport::new(
                cc.wgpu_render_state.clone().expect("wgpu is required"),
            ),
            ui_assets: cas_ui::InstalledUiState::new(),
            source_ui: None,
            ui_restore_required: false,
            ui_discovery_attempted: false,
            room: room_view::RoomState::default(),
            character: character_view::CharacterState::default(),
            presented_character: None,
            pending_character_color: None,
            cas_panel_open: !startup.sim_view && startup.project.is_none(),
            close_started_at: None,
            close_interrupted_loading: false,
            switch_probe: SwitchProbe { pending: startup.switch_slots.clone(), ..Default::default() },
            whole_sim: startup.sim_view || !startup.selection_requested,
            sim_camera_initialized: false,
            tx,
            rx,
            library: None,
            selected_library: None,
            browse: browse_view::State::default(),
            browse_epoch: 1u64<<63,
            browse_at_close: None,
            rows: Vec::new(),
            gallery_groups: Vec::new(),
            gallery: gallery::Gallery::new(),
            colors: color_controls::ColorEditor::default(),
            native_colors: library::ColorCache::default(),
            query: String::new(),
            body: None,
            query_changed: None,
            search_elapsed: Duration::ZERO,
            search_cache_used: false,
            search_requested_at: None,
            search_first_frame_ms: None,
            search_thumbnails_ready_ms: None,
            initial_ready_ms: None,
            first_character_frame: None,
            native_first_presented_ms: None,
            native_first_presented_during_browse: false,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            search_cancel: Arc::new(AtomicBool::new(false)),
            preview_cancel: Arc::new(AtomicBool::new(false)),
            scan_gen: 0,
            search_gen: 0,
            preview_gen: 0,
            tray_gen: 0,
            project_gen: 0,
            scanning: false,
            searching: false,
            preparing: false,
            working_project: false,
            selected: None,
            status: "Choose your installed content to begin".into(),
            warnings: Vec::new(),
            errors: Vec::new(),
            tray: None,
            project: None,
            tab: Tab::Library,
            vertices: 0,
            triangles: 0,
            preview_elapsed: Duration::ZERO,
            preview_fully_transparent: None,
            startup,
            started: Instant::now(),
            ready: false,
            capture_requested: false,
            capture_requested_at: None,
            forms_ready_at: None,
            diagnostic_capture: None,
            report_written: false,
            draft: None,
            slot: None,
            geometries: Vec::new(),
            rig: None,
            bind: None,
            pose_globals: Vec::new(),
            clip: None,
            native_idle: None,
            clip_is_native_idle: false,
            rig_loading: false,
            clip_loading: false,
            skin_bound: false,
            tick: 0.,
            playing: false,
            playback_clock: Instant::now(),
            pose_last: None,
            pose_status: "Choose a source rig and an installed pose".into(),
            rig_gen: 0,
            clip_gen: 0,
            pose_palette_sha256: None,
            scene_name: None,
            diagnostic_failed,
            scene_generation: 0,
            recovery_location: None,
            session: SessionUi::default(),
            startup_started: false,
            pending_scan_roots: Vec::new(),
            initial_scan: false,
            pending_rig: None,
            pending_clip: None,
            pose_reset: false,
            closing: false,
            allow_close: false,
            profile: profiling::Profile::new(),
        };
        out.viewport.source_area=out.startup.diagnostic_area;
        if let Some(query) = out.startup.query.clone() {
            out.query = query;
        }
        out.colors.expanded_by_default = out.startup.requested_color.is_some();
        if let Some(columns) = out.startup.catalog_columns {
            out.gallery.columns = columns;
        }
        if out.startup.source_ui_root.is_none() {
            if let Some(path) = out.startup.ui_assets.clone() {
                out.ui_assets.load(&cc.egui_ctx, path);
            }
        }
        if let Some(root) = out.startup.source_ui_root.clone() {
            out.source_ui = Some(source_ui::State::start(
                cc.wgpu_render_state.clone().expect("wgpu is required"),
                cc.egui_ctx.clone(),
                out.startup
                    .ui_assets
                    .clone()
                    .expect("source package validated"),
                root,
                out.startup
                    .source_ui_locale
                    .clone()
                    .expect("locale validated"),
                out.startup
                    .source_ui_strings
                    .clone()
                    .expect("locale package validated"),
                out.startup.movie_overrides.clone(),
            ));
        }
        if !out.startup.exit_on_ready || out.startup.data_paths.session_root.is_some() {
            match persistence::Persistence::start(out.startup.data_paths.session_root.clone()) {
                Ok(worker) => {
                    out.session.worker = Some(worker);
                    out.session.loading = true;
                    out.status = "Restoring the last verified local editor context…".into();
                }
                Err(error) => {
                    out.errors
                        .push(format!("Session storage unavailable: {error}"));
                    out.session.error = Some(error);
                    out.begin_startup();
                }
            }
        } else {
            out.begin_startup();
        }
        out
    }
    fn begin_startup(&mut self) {
        if self.startup_started {
            return;
        }
        self.startup_started = true;
        if !self.startup.base_room_only && self.startup.room_selection.root.is_none() {
            if let Some(value) = self.session.state.extra.get("room_selection_v1") {
                match serde_json::from_value::<room_selection::RoomSelection>(value.clone()) {
                    Ok(choice) if choice.validate().is_ok() => self.startup.room_selection = choice,
                    _ => self.errors.push("Saved room settings require review. The original session is retained.".into()),
                }
            }
        }
        self.room.selection = self.startup.room_selection.clone();
        self.whole_sim = self.startup.whole_sim_mode(&self.session.state);
        self.session.restore_pending = true;
        if let Some(camera) = self.startup.camera.clone() {
            self.session.restore_camera = Some(camera);
        }
        if let Some(tab) = self.startup.tab.as_deref() {
            if let Some(tab) = Tab::parse(tab) {
                self.session.restore_tab = Some(tab);
                self.session.state.ui_tab = tab.name().into();
            } else {
                self.errors.push("Unknown requested UI tab".into());
            }
        }
        self.ready = self.startup.roots.is_empty();
        if !self.startup.roots.is_empty() {
            self.initial_scan = true;
            self.begin_scan(self.startup.roots.clone());
        }
        if let Some(path) = self.startup.rig.clone() {
            let expected = self
                .session
                .restore_rig
                .as_ref()
                .filter(|p| p.path == path)
                .map(|p| p.sha256.clone());
            self.load_rig(path, expected);
        }
        if let Some(path) = self.startup.project.clone() {
            self.open_project(path);
        } else if let Some(request) = self.session.restore_project.take() {
            self.open_project_request(request);
        }
    }
    fn drain_session(&mut self, ctx: &egui::Context) {
        loop {
            let reply = self
                .session
                .worker
                .as_ref()
                .and_then(|worker| worker.poll());
            let Some(reply) = reply else {
                break;
            };
            match reply {
                persistence::Reply::Loaded(result) => {
                    self.session.loading = false;
                    match result {
                        Ok(report) => {
                            self.session.snapshot = report.snapshot;
                            if report.recovered_from_previous {
                                self.warnings.push("The newest session was incomplete or unsupported; a previous verified context was recovered.".into());
                            }
                            for issue in report.issues {
                                self.warnings
                                    .push(format!("Session recovery: {}", issue.message));
                            }
                            if !report.future_schemas.is_empty() {
                                let error = format!(
                                    "A newer session schema {:?} is preserved. This build will not overwrite that context.",
                                    report.future_schemas
                                );
                                self.session.error = Some(error.clone());
                                self.errors.push(error);
                            }
                            if let Some(state) = report.state {
                                self.session.restored = true;
                                self.session.last_saved = Some(state.clone());
                                self.session.state = state.clone();
                                if self.startup.game_root.is_none() {
                                    self.startup.game_root = state
                                        .extra
                                        .get("game_root")
                                        .and_then(|v| v.as_str())
                                        .map(PathBuf::from);
                                }
                                if let Some(value) = state.extra.get("color_previews") {
                                    match serde_json::from_value(value.clone()){Ok(colors)=>self.colors=colors,Err(error)=>self.errors.push(format!("Saved color previews are invalid; original context preserved: {error}"))}
                                }
                                if self.startup.ui_assets.is_none() {
                                    if let Some(value) = state.extra.get("installed_ui") {
                                        match serde_json::from_value::<InstalledUiContext>(value.clone()) {
                                            Ok(ui)=>{
                                                self.ui_restore_required=true;
                                                self.ui_assets.load_pinned(ctx,ui.provider,ui.pins);
                                            }
                                            Err(error)=>self.errors.push(format!("Saved installed UI context is invalid; original snapshot preserved: {error}")),
                                        }
                                    }
                                }
                                let same_scope = self.startup.roots.is_empty()
                                    || self.startup.roots == state.roots;
                                if self.startup.roots.is_empty() {
                                    self.startup.roots = state.roots.clone();
                                }
                                // Capture the saved view before reusing the diagnostic
                                // selection flag for a recalled Wardrobe resource.
                                self.session.restore_whole_sim = saved_whole_sim_view(
                                    &state,
                                    self.startup.selection_requested,
                                );
                                if same_scope && self.startup.selection.is_none() {
                                    self.session.restore_selection = state.selection.clone();
                                }
                                if same_scope && self.startup.pose.is_none() {
                                    self.session.restore_clip = state.clip.clone();
                                    self.startup.pose_requested = state.clip.is_some();
                                }
                                if self.startup.rig.is_none() {
                                    self.session.restore_rig = state.rig.clone();
                                    self.startup.rig =
                                        state.rig.as_ref().map(|rig| rig.path.clone());
                                }
                                if !self.startup.tick_provided && self.startup.pose.is_none() {
                                    self.startup.tick = state.tick;
                                }
                                if self.startup.project.is_none() {
                                    match storage::ProjectOpen::saved(&state, &self.startup.data_paths) {
                                        Ok(request) => self.session.restore_project = request,
                                        Err(error) => self.errors.push(format!(
                                            "{error}; use Open a recovery revision to inspect a draft explicitly."
                                        )),
                                    }
                                }
                                self.session.restore_camera = Some(state.camera.clone());
                                self.session.restore_tab = Tab::parse(&state.ui_tab);
                                if self.session.restore_tab.is_none() {
                                    self.warnings.push("Saved tab is not supported by this build; its identifier is retained.".into());
                                }
                                self.session.restore_bind_pose =
                                    state.extra.get("pose_mode").and_then(|v| v.as_str())
                                        == Some("bind");
                                if let Some(value) = state.extra.get("preview_source_pins") {
                                    match serde_json::from_value::<Vec<library::SourcePin>>(
                                        value.clone(),
                                    ) {
                                        Ok(pins) => self.session.restore_pins = Some(pins),
                                        Err(error) => self.errors.push(format!(
                                            "Saved preview receipt is invalid: {error}"
                                        )),
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            self.errors.push(format!(
                                "Session could not be read; files are preserved: {error}"
                            ));
                            self.session.error = Some(error);
                        }
                    }
                    if !self.closing {
                        self.begin_startup();
                    }
                }
                persistence::Reply::Saved { state, result, elapsed_ms } => {
                    self.session.last_save_elapsed_ms = Some(elapsed_ms);
                    self.session.saving = false;
                    match result {
                        Ok(receipt) => {
                            self.session.last_saved = Some(state);
                            self.session.snapshot = Some(receipt.path);
                            self.session.error = None;
                        }
                        Err(error) => {
                            self.errors.push(format!("Editor context was not saved; prior snapshots are retained: {error}"));
                            self.session.error = Some(error);
                        }
                    }
                }
            }
        }
    }
    fn mark_session_dirty(&mut self) {
        if self.session.worker.is_some() {
            self.session.dirty_at = Some(Instant::now());
        }
    }
    fn context_snapshot(&self) -> SessionState {
        let mut state = self.session.state.clone();
        if self.scanning && (self.character.receipt.as_ref().is_some_and(|receipt|
            self.whole_sim && receipt.identity.roots == self.pending_scan_roots)
            || (!self.whole_sim && self.selected_library.is_some() && !self.preparing
                && self.scene_generation==self.preview_gen && self.scene_name.is_some()))
        {
            state.roots = self.pending_scan_roots.clone();
        }
        state
            .extra
            .insert("whole_sim_view".into(), serde_json::json!(self.whole_sim));
        if let Some(character) = &self.character.receipt {
            state.extra.insert(
                "character_source_context".into(),
                serde_json::json!(CharacterContext {
                    identity: character.identity.clone(),
                    pins: character.source_pins.clone()
                }),
            );
        }
        if self.room.source.is_some() {
            if self.startup.base_room_only {
                state.extra.remove("room_selection_v1");
            } else if self.room.selection.root.is_some() {
                state.extra.insert("room_selection_v1".to_owned(), serde_json::json!(&self.room.selection));
            }
            if let Some(root) = &self.room.requested_root {
                state
                    .extra
                    .insert("game_root".into(), serde_json::json!(root));
            }
        }
        if let Some(slot) = self
            .draft
            .as_ref()
            .and_then(|d| self.slot.and_then(|i| d.slot_at(i).cloned()))
        {
            if let Ok(value) = serde_json::to_value(slot) {
                state.extra.insert("editing_target".into(), value);
            }
        } else {
            state.extra.remove("editing_target");
        }
        if let Ok(value) = serde_json::to_value(self.colors.snapshot()) {
            state.extra.insert("color_previews".into(), value);
        }
        if let Some(provider) = &self.ui_assets.provider {
            if let Ok(value) = serde_json::to_value(InstalledUiContext {
                provider: provider.clone(),
                pins: self.ui_assets.pins.clone(),
            }) {
                state.extra.insert("installed_ui".into(), value);
            }
        }
        state.camera.yaw = self.viewport.camera.yaw;
        state.camera.pitch = self.viewport.camera.pitch;
        state.camera.distance = self.viewport.camera.distance;
        state.camera.target = self.viewport.camera.target;
        state.camera.extra.insert(
            "fov_degrees".into(),
            serde_json::json!(self.viewport.camera.fov_degrees),
        );
        state.camera.extra.insert("source_cas".into(),serde_json::json!(self.viewport.camera.source_cas));
        state.extra.insert(
            "model_yaw".into(),
            serde_json::json!(self.viewport.model_yaw),
        );
        if self.clip.is_some() {
            state.tick = self.tick;
            state.extra.insert(
                "pose_mode".into(),
                serde_json::json!(if self.pose_reset { "bind" } else { "sample" }),
            );
            if self.clip_is_native_idle {
                if let Some(clip) = &self.clip {
                    state.extra.insert(
                        "native_idle".into(),
                        serde_json::json!({"name":clip.name(),"sha256":hash_string(&clip.sha256)}),
                    );
                }
            } else {
                state.extra.remove("native_idle");
            }
        }
        state
    }
    fn save_session(&mut self, force: bool) {
        if self.session.worker.is_none()
            || self.session.loading
            || self.session.saving
            || self.session.error.is_some()
        {
            return;
        }
        let qualified_page_preview=!self.whole_sim && self.selected_library.is_some()
            && !self.preparing && self.scene_generation==self.preview_gen && self.scene_name.is_some();
        if !self.closing && ((self.scanning && !qualified_page_preview && (!self.whole_sim
            || self.character.receipt.as_ref().is_none_or(|receipt| receipt.identity.roots != self.pending_scan_roots)))
            || self.ui_assets.is_loading()
            || self.preparing
            || self.working_project
            || self.rig_loading
            || self.clip_loading
            || self.session.restore_pending)
        {
            return;
        }
        if !force
            && !self
                .session
                .dirty_at
                .is_some_and(|at| at.elapsed() >= Duration::from_millis(450))
        {
            return;
        }
        let state = self.context_snapshot();
        if self.session.last_saved.as_ref() == Some(&state) {
            self.session.dirty_at = None;
            return;
        }
        match self.session.worker.as_ref().unwrap().save(state) {
            Ok(()) => {
                self.session.saving = true;
                self.session.dirty_at = None;
            }
            Err(error) => {
                self.errors
                    .push(format!("Session writer unavailable: {error}"));
                self.session.error = Some(error);
            }
        }
    }
    fn restore_needs_library(&self) -> bool {
        self.startup.selection.is_some() || self.session.restore_selection.is_some()
            || self.startup.pose.is_some() || self.session.restore_clip.is_some()
    }
    fn finish_restore(&mut self) {
        if !self.startup_started
            || !self.session.restore_pending
            || (self.scanning && self.restore_needs_library())
            || self.preparing
            || self.working_project
            || self.rig_loading
            || self.clip_loading
        {
            return;
        }
        if let Some(camera) = self.session.restore_camera.take() {
            self.viewport.camera.source_cas=camera.extra.get("source_cas").and_then(|v|v.as_bool()).unwrap_or(false);
            self.viewport.camera.yaw = camera.yaw;
            self.viewport.camera.pitch = camera.pitch;
            self.viewport.camera.distance = camera.distance;
            self.viewport.camera.target = camera.target;
            if let Some(fov) = camera
                .extra
                .get("fov_degrees")
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && (1.0..=120.0).contains(v))
            {
                self.viewport.camera.fov_degrees = fov as f32;
            }
        }
        if let Some(yaw) = self
            .session
            .state
            .extra
            .get("model_yaw")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
        {
            self.viewport.model_yaw = yaw as f32;
        }
        if let Some(tab) = self.session.restore_tab.take() {
            self.tab = tab;
        }
        if let Some(value) = self.session.state.extra.get("editing_target") {
            match serde_json::from_value::<external_cas_tray::OutfitSlot>(value.clone()) {
                Ok(target) => {
                    self.slot = self
                        .draft
                        .as_ref()
                        .and_then(|d| d.slot_view().position(|slot| slot == &target));
                    if self.slot.is_none() {
                        self.warnings.push("The saved outfit target no longer matches the verified project; select the intended Sim and slot explicitly.".into());
                    }
                }
                Err(error) => self.errors.push(format!(
                    "Saved outfit target is invalid; prior context preserved: {error}"
                )),
            }
        }
        if let Some(whole) = self
            .startup
            .sim_view
            .then_some(true)
            .or(self.session.restore_whole_sim.take())
        {
            self.whole_sim = whole;
        }
        self.session.restore_pending = false;
        self.initial_scan = false;
        self.mark_session_dirty();
    }
    fn startup_edit(&mut self) {
        if !self.startup_started
            || self.session.loading
            || self.session.restore_pending
            || self.scanning
            || self.preparing
            || self.working_project
            || self.rig_loading
            || self.clip_loading
        {
            return;
        }
        if self.startup.apply_selected_slot.is_none() {
            if let Some(index) = self.startup.apply_color_slot.take() {
                let color = self
                    .startup
                    .requested_color
                    .map(external_cas_material::color::PackedColorShift)
                    .or_else(|| self.colors.value());
                let slot = self
                    .draft
                    .as_ref()
                    .and_then(|d| d.slot_at(index).cloned());
                if let (Some(slot), Some(color)) = (slot, color) {
                    let item = self
                        .library
                        .as_ref()
                        .and_then(|l| self.selected.and_then(|i| l.items.get(i)));
                    let key = library::SlotColorKey {
                        sim_id: slot.sim_id,
                        form: slot.occult_form_index,
                        outfit_index: slot.outfit_index,
                        outfit_id: slot.outfit_id,
                        part_index: slot.part_index,
                    };
                    if let Some(expected) =
                        self.native_colors.values.get(&key).copied().filter(|_| {
                            item.is_some_and(|i| {
                                i.key.instance_id == slot.part_id && i.body_type == slot.body_type
                            })
                        })
                    {
                        self.slot = Some(index);
                        self.activate_item_colors(true);
                        if let Some(draft) = self
                            .colors
                            .active
                            .as_ref()
                            .and_then(|key| self.colors.contexts.get_mut(key))
                        {
                            draft.current = color;
                        }
                        if let Err(error) = self.viewport.set_item_color_shift(color) {
                            self.errors.push(error);
                            return;
                        }
                        self.start_draft_change(library::DraftChange::ColorShift {
                            slot,
                            expected,
                            value: color.0,
                            materialize: expected.is_none(),
                        });
                        return;
                    }
                }
                self.errors.push("Requested color edit has no matching native outfit slot, color data and verified item preview".into());
            }
            return;
        }
        let index = self.startup.apply_selected_slot.take().unwrap();
        let slot = self
            .draft
            .as_ref()
            .and_then(|d| d.slot_at(index).cloned());
        if let (Some(slot), Some(selected)) = (slot, self.selected) {
            if self.scene_generation == self.preview_gen && self.scene_name.is_some() {
                self.slot = Some(index);
                self.start_draft_change(library::DraftChange::Apply {
                    index: selected,
                    slot,
                });
                return;
            }
        }
        self.errors.push(
            "Requested diagnostic edit has no verified matching project slot and loaded item"
                .into(),
        );
    }
    fn handle_close(&mut self, ctx: &egui::Context) {
        let requested = ctx.input(|input| input.viewport().close_requested())
            || self.startup.close_after_ms.is_some_and(|ms| self.started.elapsed().as_millis() >= u128::from(ms));
        if requested && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if requested && !self.allow_close && !self.closing {
            if let Err(reason)=self.workspace.prepare_close(){
                self.startup.close_after_ms=None;
                self.workspace.report_issue(reason);
                ctx.request_repaint();
                return
            }
            self.closing = true;
            self.close_started_at = Some(Instant::now());
            self.close_interrupted_loading = !self.ready || self.scanning || self.preparing
                || self.working_project || self.session.loading || self.character.loading
                || self.room.loading || self.ui_assets.is_loading()
                || self.source_ui.as_ref().is_some_and(|source| source.loading);
            self.playing = false;
            // Preserve the last qualified scene context before canceling reads.
            // Draft mutations retain their writer and finish verified recovery.
            self.session.state = self.context_snapshot();
            self.scan_cancel.store(true, Ordering::Relaxed);
            self.search_cancel.store(true, Ordering::Relaxed);
            self.preview_cancel.store(true, Ordering::Relaxed);
            self.browse_at_close=Some(self.browse.report());
            self.browse.clear();
            self.scanning = false;
            self.searching = false;
            self.preparing = false;
            self.rig_loading = false;
            self.clip_loading = false;
            self.query_changed = None;
            self.mark_session_dirty();
        }
        if !self.closing || self.allow_close {
            return;
        }
        if self.working_project || self.session.loading {
            return;
        }
        // No editor work is possible before initial session recovery completes.
        // Closing there leaves that existing session unchanged.
        if self.startup_started {
            self.save_session(true);
        }
        if self.session.saving {
            return;
        }
        if self.session.error.is_some() && !self.startup.exit_on_ready {
            return;
        }
        self.allow_close = true;
        if self.startup.close_after_ms.is_some() && !self.report_written {
            if let Some(path) = &self.startup.report {
                let report = serde_json::json!({
                    "application":"External CAS", "close_during_startup":self.close_interrupted_loading,
                    "close_requested_after_ms":self.startup.close_after_ms,
                    "close_admitted_after_ms":self.started.elapsed().as_secs_f64()*1000.,
                    "close_wait_ms":self.close_started_at.map(|at|at.elapsed().as_secs_f64()*1000.),
                    "session_saved":self.session.snapshot.is_some(),
                    "session_last_save_elapsed_ms":self.session.last_save_elapsed_ms,
                    "session_error":self.session.error,"pending_draft_write":self.working_project,
                    "read_work_canceled":true,"end_to_end_accepted":false,
                    "native_first_presented_ms":self.native_first_presented_ms,
                    "native_first_presented_during_browse":self.native_first_presented_during_browse,
                    "presented_character":self.presented_character,
                    "native_character":self.character.receipt,
                    "native_source_catalog":self.character.source_catalog_status(),
                    "paged_browse":self.browse_at_close,
                    "native_room_timings":self.room.timings,
                    "pose_palette_sha256":self.pose_palette_sha256,
                    "browse_completed":self.library.is_some(),
                    "errors":self.errors
                });
                if let Err(error) = std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()) {
                    self.errors.push(format!("Close diagnostic could not be written: {error}"));
                }
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    fn start_scan(&mut self, roots: Vec<PathBuf>) {
        self.gallery.reset(self.scan_gen.wrapping_add(1));
        self.initial_scan = false;
        self.session.restore_selection = None;
        self.session.restore_clip = None;
        self.session.restore_pins = None;
        self.begin_scan(roots);
    }
    fn begin_scan(&mut self, roots: Vec<PathBuf>) {
        self.browse.clear();
        self.selected_library=None;
        self.selected=None;
        self.pending_scan_roots = roots.clone();
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_cancel = Arc::new(AtomicBool::new(false));
        self.scan_gen += 1;
        self.scanning = true;
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview_gen += 1;
        self.preparing = false;
        self.status = "Discovering authorized local packages…".into();
        self.ready = false;
        let (generation, cancel, tx) = (self.scan_gen, self.scan_cancel.clone(), self.tx.clone());
        let cache = self.startup.data_paths.catalog_path.clone();
        let optional_index = self.whole_sim && self.draft.is_some() && !self.restore_needs_library();
        std::thread::spawn(move || library::scan(roots, generation, cancel, cache, optional_index, tx));
    }
    fn start_search(&mut self) {
        if self.scanning && self.browse.available() {
            self.search_requested_at=Some(self.query_changed.unwrap_or_else(Instant::now));
            self.search_first_frame_ms=None;
            self.search_thumbnails_ready_ms=None;
            self.searching=true;
            self.browse.request(self.query.clone(),self.body,false);
            self.query_changed=None;
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_cancel = Arc::new(AtomicBool::new(false));
        self.search_gen += 1;
        self.search_requested_at = Some(self.query_changed.unwrap_or_else(Instant::now));
        self.search_first_frame_ms = None;
        self.search_thumbnails_ready_ms = None;
        self.searching = true;
        let (library, query, body, generation, cancel, tx) = (
            library.clone(),
            self.query.clone(),
            self.body,
            self.search_gen,
            self.search_cancel.clone(),
            self.tx.clone(),
        );
        std::thread::spawn(move || library::search(library, query, body, generation, cancel, tx));
        self.query_changed = None;
    }
    fn select(&mut self, index: usize) {
        // A user choice while the project is reopening beats the saved view.
        self.session.restore_whole_sim = None;
        self.select_with_pins(index, None);
    }
    fn select_with_pins(&mut self, index: usize, expected_pins: Option<Vec<library::SourcePin>>) {
        let library=if self.scanning {self.browse.library.clone()}else{self.library.clone()};
        let Some(library)=library else{return;};
        self.select_in_library(library,index,expected_pins);
    }
    fn selected_library(&self)->Option<&Arc<library::Library>> {
        self.selected_library.as_ref().or(self.library.as_ref())
    }
    fn select_in_library(&mut self,library:Arc<library::Library>,index:usize,expected_pins:Option<Vec<library::SourcePin>>) {
        if index>=library.items.len(){return;}
        self.selected_library=Some(library.clone());
        self.whole_sim = false;
        self.character.stop();
        self.selected = Some(index);
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview_cancel = Arc::new(AtomicBool::new(false));
        self.preview_gen += 1;
        self.preparing = true;
        self.ready = false;
        self.status = "Loading original geometry and material…".into();
        let (library, generation, cancel, tx) = (
            library,
            self.preview_gen,
            self.preview_cancel.clone(),
            self.tx.clone(),
        );
        std::thread::spawn(move || {
            if let Some(pins) = &expected_pins {
                if let Err(error) = library::verify_source_pins(pins, &cancel) {
                    let _=tx.send(Event::Preview{generation,result:Err(format!("Saved appearance sources changed; reselect explicitly to inspect current content. {error}"))});
                    return;
                }
            }
            library::prepare(library, index, generation, cancel, expected_pins, tx)
        });
    }
    fn item_context(library: &library::Library, index: usize) -> Result<ResourceSelection, String> {
        let item = library.items.get(index).ok_or("Selected item is absent")?;
        let (package, _) = library
            .catalog
            .provider(item.source)
            .ok_or("Selected provider is absent")?;
        let mut context = ResourceSelection::new(item.key.to_string(), package.path.clone());
        context.payload_sha256 = Some(hash_string(&item.payload_sha256));
        context.source_index_sha256 = Some(hash_string(&package.index_sha256));
        Ok(context)
    }
    fn choose_clip(
        &mut self,
        library: Arc<library::Library>,
        provider: external_cas_assets::scan::Provider,
        expected: Option<ClipSelection>,
    ) {
        self.clip_is_native_idle = false;
        let Some((package, entry)) = library.catalog.provider(provider) else {
            self.errors.push("Pose provider is absent".into());
            return;
        };
        let mut context =
            ClipSelection::new(entry.key.to_string(), package.path.clone(), String::new());
        context.source_index_sha256 = Some(hash_string(&package.index_sha256));
        if let Some(saved) = &expected {
            if saved.key != context.key
                || !same_provider_path(&saved.provider_path, &context.provider_path)
                || saved
                    .source_index_sha256
                    .as_ref()
                    .is_some_and(|hash| Some(hash) != context.source_index_sha256.as_ref())
            {
                self.errors.push("Saved pose provider or package index changed; choose the current pose explicitly.".into());
                return;
            }
            context.extra = saved.extra.clone();
        }
        self.clip_loading = true;
        self.clip_gen += 1;
        let generation = self.clip_gen;
        self.playing = false;
        self.pose_reset = true;
        self.pose_last = Some(self.tick);
        self.viewport.reset_pose();
        self.pose_palette_sha256 = None;
        let restoring = expected.is_some();
        let expected_payload = expected.map(|saved| saved.payload_sha256);
        self.pending_clip = Some((generation, context, expected_payload, restoring));
        let tx = self.tx.clone();
        std::thread::spawn(move || library::load_pose(library, provider, generation, tx));
    }
    fn drain(&mut self,ctx:&egui::Context) {
        if self.browse.poll(){
            self.browse_epoch=self.browse_epoch.wrapping_add(1);
            self.gallery.reset(self.browse_epoch);
            self.searching=false;
            self.search_cache_used=true;
            self.search_elapsed=Duration::from_secs_f64(self.browse.latest_ms().unwrap_or(0.)/1000.);
        }
        while let Ok(event) = self.rx.try_recv() {
            // Closing cancels read results, while a pending draft/recovery
            // transaction keeps its original generation and acceptance checks.
            if self.closing && !matches!(&event, Event::Project { .. } | Event::Draft { .. } | Event::Export { .. }) {
                continue;
            }
            match event {
                Event::BrowseSource{generation,catalog} if generation==self.scan_gen=>{
                    if let Some(path)=self.startup.data_paths.catalog_path.clone(){
                        self.browse.start(catalog,path,ctx.clone(),self.query.clone(),self.body);
                    }
                },
                Event::Progress {
                    generation,
                    message,
                } if generation == self.scan_gen => self.status = message,
                Event::Library{generation,result:Ok(library)} if generation==self.scan_gen && self.selected_library.is_some()=>{
                    // A page selection keeps its own immutable item table and
                    // receipt. Completing the index cannot reinterpret its index.
                    self.scanning=false;
                    self.session.state.roots=self.pending_scan_roots.clone();
                    self.library=Some(library);
                    self.browse.clear();
                    self.start_search();
                    self.mark_session_dirty();
                },
                Event::Library { generation, result } if generation == self.scan_gen => {
                    self.scanning = false;
                    self.preview_cancel.store(true, Ordering::Relaxed);
                    self.preview_gen += 1;
                    self.preparing = false;
                    match result {
                        Ok(library) => {
                            self.status = format!(
                                "{} appearance items · {} packages",
                                library.items.len(),
                                library.catalog.packages.len()
                            );
                            self.rows = (0..library.items.len()).collect();
                            self.gallery_groups.clear();
                            self.gallery.reset(self.scan_gen);
                            self.selected = None;
                            if !self.whole_sim {
                                self.clear_scene();
                            }
                            // A browse result may arrive after the complete Sim.
                            // Preserve its actual idle unless an external pose was
                            // requested or this is an isolated item preview.
                            if !self.whole_sim || !self.clip_is_native_idle
                                || self.startup.pose.is_some()
                                || self.session.restore_clip.is_some()
                            {
                                self.clip_gen += 1;
                                self.clip = None;
                                self.pending_clip = None;
                                self.clip_loading = false;
                            }
                            let saved_selection = self.session.restore_selection.take();
                            let requested_key = self.startup.selection.take().or_else(|| {
                                saved_selection.as_ref().and_then(|s| s.key.parse().ok())
                            });
                            let requested_provider =
                                self.startup.selection_provider.take().or_else(|| {
                                    saved_selection.as_ref().map(|s| s.provider_path.clone())
                                });
                            let matches = library
                                .items
                                .iter()
                                .enumerate()
                                .filter(|(_, item)| {
                                    Some(item.key) == requested_key
                                        && requested_provider.as_ref().is_none_or(|path| {
                                            library.catalog.provider(item.source).is_some_and(
                                                |(p, _)| same_provider_path(&p.path, path),
                                            )
                                        })
                                })
                                .map(|(i, _)| i)
                                .collect::<Vec<_>>();
                            let selected = if requested_key.is_none() {
                                None
                            } else if matches.len() == 1 {
                                let index = matches[0];
                                let current = Self::item_context(&library, index);
                                if let Some(saved) = &saved_selection {
                                    match current {
                                        Ok(current)
                                            if saved.payload_sha256.is_some()
                                                && saved.payload_sha256
                                                    == current.payload_sha256
                                                && saved
                                                    .source_index_sha256
                                                    .as_ref()
                                                    .is_none_or(|h| {
                                                        Some(h)
                                                            == current.source_index_sha256.as_ref()
                                                    })
                                                && self
                                                    .session
                                                    .restore_pins
                                                    .as_ref()
                                                    .is_some_and(|pins| !pins.is_empty()) =>
                                        {
                                            Some(index)
                                        }
                                        _ => {
                                            self.errors.push("Saved appearance content or its dependency receipt changed/is unavailable; select current content explicitly.".into());
                                            None
                                        }
                                    }
                                } else {
                                    Some(index)
                                }
                            } else {
                                self.errors.push(format!("Requested appearance has {} matching providers; no source was chosen.",matches.len()));
                                None
                            };
                            self.session.state.roots = self.pending_scan_roots.clone();
                            if saved_selection.is_none() {
                                self.session.state.selection = None;
                                self.session.state.extra.remove("preview_source_pins");
                            }
                            let saved_clip = self.session.restore_clip.take();
                            if saved_clip.is_none() {
                                self.session.state.clip = None;
                            }
                            let pose_key =
                                self.startup.pose.take().or_else(|| {
                                    saved_clip.as_ref().and_then(|s| s.key.parse().ok())
                                });
                            let pose_provider =
                                self.startup.pose_provider.take().or_else(|| {
                                    saved_clip.as_ref().map(|s| s.provider_path.clone())
                                });
                            let pose_matches = library
                                .poses
                                .iter()
                                .filter(|(provider, key, _)| {
                                    Some(*key) == pose_key
                                        && pose_provider.as_ref().is_none_or(|path| {
                                            library.catalog.provider(*provider).is_some_and(
                                                |(p, _)| same_provider_path(&p.path, path),
                                            )
                                        })
                                })
                                .map(|(provider, _, _)| *provider)
                                .collect::<Vec<_>>();
                            self.library = Some(library.clone());
                            self.start_search();
                            self.mark_session_dirty();
                            if let Some(index) = selected {
                                let pins = if saved_selection.is_some() {
                                    self.session.restore_pins.take()
                                } else {
                                    None
                                };
                                self.select_with_pins(index, pins);
                            } else {
                                self.ready = true;
                            }
                            if pose_key.is_some() {
                                if pose_matches.len() == 1 {
                                    self.choose_clip(library, pose_matches[0], saved_clip);
                                } else {
                                    self.errors.push(format!("Requested pose has {} matching providers; no source was chosen.",pose_matches.len()));
                                }
                            }
                        }
                        Err(error) => {
                            self.status = error.clone();
                            self.errors.push(error);
                            self.ready = true;
                        }
                    }
                }
                Event::Search {
                    generation,
                    rows,
                    elapsed,
                    cache_used,
                    groups,
                } if generation == self.search_gen => {
                    self.rows = rows;
                    self.gallery_groups = groups;
                    self.searching = false;
                    self.search_elapsed = elapsed;
                    self.search_cache_used = cache_used;
                }
                Event::Preview { generation, result } if generation == self.preview_gen => {
                    self.preparing = false;
                    match result {
                        Ok(preview) => match self.viewport.set_wardrobe_parts(preview.parts) {
                            Ok(()) => {
                                self.vertices = preview.vertices;
                                self.triangles = preview.triangles;
                                self.preview_elapsed = preview.elapsed;
                                self.preview_fully_transparent = Some(preview.fully_transparent);
                                self.warnings.extend(preview.warnings);
                                self.geometries = preview.geometries;
                                self.scene_name = self
                                    .selected_library()
                                    .and_then(|l| self.selected.and_then(|i| l.items.get(i)))
                                    .map(|i| i.name.clone());
                                self.scene_generation = self.preview_gen;
                                if let Some((library, index)) =
                                    self.selected_library().zip(self.selected)
                                {
                                    if let Ok(mut context) = Self::item_context(library, index) {
                                        if let Some(previous) =
                                            self.session.state.selection.as_ref().filter(|p| {
                                                p.key == context.key
                                                    && p.provider_path == context.provider_path
                                            })
                                        {
                                            context.extra = previous.extra.clone();
                                        }
                                        self.session.state.selection = Some(context);
                                    }
                                }
                                match serde_json::to_value(&preview.source_pins) {
                                    Ok(value) => {
                                        self.session
                                            .state
                                            .extra
                                            .insert("preview_source_pins".into(), value);
                                    }
                                    Err(error) => {
                                        self.session.error = Some(error.to_string());
                                        self.errors.push(format!(
                                            "Preview receipt could not be persisted: {error}"
                                        ));
                                    }
                                }
                                self.bind_scene();
                                self.activate_item_colors(true);
                                self.status = "Original item loaded · bind geometry preview".into();
                                self.mark_session_dirty();
                            }
                            Err(e) => {
                                self.clear_scene();
                                self.errors.push(e.clone());
                                self.status = e;
                            }
                        },
                        Err(e) => {
                            self.clear_scene();
                            self.status = e.clone();
                            self.errors.push(e);
                        }
                    }
                    self.ready = true;
                }
                Event::Tray { generation, result } if generation == self.tray_gen => match result {
                    Ok(tray) => {
                        self.status = format!(
                            "{} households · {} file issues",
                            tray.groups.len(),
                            tray.issues.len()
                        );
                        self.tray = Some(tray);
                    }
                    Err(e) => self.errors.push(e),
                },
                Event::Export { generation, result } if generation == self.project_gen => {
                    self.working_project = false;
                    match result {
                        Ok(receipt) => {
                            self.status = format!("Exported and verified {} Tray files", receipt.file_count);
                        }
                        Err(error) => {
                            self.status = "Tray export stopped. Your project is unchanged.".into();
                            self.errors.push(error);
                        }
                    }
                }
                Event::Project {
                    generation,
                    recovery,
                    result,
                } if generation == self.project_gen => {
                    self.working_project = false;
                    self.ready = true;
                    match result {
                        Ok(prepared) => {
                            let path = prepared.project.directory.clone();
                            if recovery {
                                self.recovery_location = Some(path);
                            } else {
                                storage::remember_project(&mut self.session.state, path);
                                self.recovery_location = None;
                            }
                            self.status = "Project reopened and byte-verified".into();
                            self.draft = prepared.draft;
                            self.native_colors = prepared.colors;
                            if let Some(error) = prepared.draft_error {
                                self.errors.push(error);
                            }
                            self.project = Some(prepared.project);
                            self.character.stop();
                            self.slot = None;
                            self.tab = Tab::Project;
                            self.mark_session_dirty();
                        }
                        Err(e) => {
                            if recovery {
                                self.errors.push(format!(
                                    "{e}; use Open a recovery revision to inspect a draft explicitly."
                                ));
                            } else {
                                self.errors.push(e);
                            }
                        }
                    }
                }
                Event::Rig { generation, result } if generation == self.rig_gen => {
                    self.rig_loading = false;
                    let pending = self.pending_rig.take();
                    match result {
                        Ok(rig) => {
                            let observed = hash_string(&rig.sha256);
                            if let Some((_, path, expected)) = pending {
                                if expected.as_ref().is_some_and(|hash| hash != &observed) {
                                    self.errors.push("Saved rig bytes changed; choose the rig explicitly to inspect current content.".into());
                                    continue;
                                }
                                match rig.bind_pose() {
                                    Ok(bind) => {
                                        let mut context = PinnedFile::new(path, observed);
                                        if let Some(previous) = self
                                            .session
                                            .state
                                            .rig
                                            .as_ref()
                                            .filter(|p| p.path == context.path)
                                        {
                                            context.extra = previous.extra.clone();
                                        }
                                        self.session.state.rig = Some(context);
                                        self.bind = Some(bind);
                                        self.rig = Some(rig);
                                        self.bind_scene();
                                        self.mark_session_dirty();
                                    }
                                    Err(e) => self.errors.push(e.to_string()),
                                }
                            } else {
                                self.errors
                                    .push("Rig load has no matching source request".into());
                            }
                        }
                        Err(e) => self.errors.push(e),
                    }
                }
                Event::Clip { generation, result } if generation == self.clip_gen => {
                    self.clip_loading = false;
                    let pending = self.pending_clip.take();
                    match result {
                        Ok(clip) => {
                            if let Some((_, mut context, expected, restoring)) = pending {
                                let observed = hash_string(&clip.sha256);
                                if expected.as_ref().is_some_and(|hash| hash != &observed) {
                                    self.errors.push("Saved pose payload changed; choose the current pose explicitly.".into());
                                    continue;
                                }
                                context.payload_sha256 = observed;
                                self.session.state.clip = Some(context);
                                self.tick = if restoring || self.startup.tick_provided {
                                    self.startup.tick.min(clip.max_tick().unwrap_or(0) as f32)
                                } else {
                                    0.
                                };
                                self.pose_reset = restoring && self.session.restore_bind_pose;
                                self.startup.tick_provided = false;
                                self.clip = Some(clip);
                                self.pose_last = None;
                                self.playing = false;
                                self.pose_status = "Pose decoded · explicit preview policy".into();
                                self.mark_session_dirty();
                            } else {
                                self.errors
                                    .push("Pose load has no matching source request".into());
                            }
                        }
                        Err(e) => self.errors.push(e),
                    }
                }
                Event::Draft {
                    generation,
                    scan_generation,
                    selection_generation,
                    base_revision,
                    result,
                } if generation == self.project_gen => {
                    self.working_project = false;
                    if scan_generation != self.scan_gen
                        || selection_generation != self.preview_gen
                        || self
                            .draft
                            .as_ref()
                            .is_none_or(|d| d.revision() != base_revision)
                    {
                        self.status =
                            "Selection changed while validating the edit; active draft retained"
                                .into();
                        continue;
                    }
                    match result {
                        Ok((draft, recovery, colors)) => {
                            if self.workspace.in_room.is_some(){
                                if let Err(error) = self.workspace.store_room_edit(&draft){
                                    self.status = "Previous draft retained".into();
                                    self.errors.push(error);
                                    continue;
                                }
                            }else if recovery.is_none(){
                                self.errors.push("No verified recovery for this edit. Keeping the prior draft.".into());
                                continue;
                            }
                            let active = self.draft.as_ref()
                                .and_then(|d| self.slot.and_then(|i| d.slot_at(i)));
                            self.slot = active.and_then(|old| {
                                draft.slot_view().position(|slot| {
                                    slot.sim_id == old.sim_id
                                        && slot.sim_index == old.sim_index
                                        && slot.occult_form_index == old.occult_form_index
                                        && slot.outfit_id == old.outfit_id
                                        && slot.outfit_index == old.outfit_index
                                        && slot.category == old.category
                                        && slot.part_index == old.part_index
                                        && slot.body_type == old.body_type
                                })
                            });
                            self.native_colors = colors;
                            self.draft = Some(draft);
                            self.recovery_location = recovery.map(|recovery| recovery.remember(
                                &mut self.session.state,
                                self.startup.data_paths.portable,
                            ));
                            self.status = "Draft updated and recovery revision verified".into();
                            self.mark_session_dirty();
                        }
                        Err(error) => {
                            self.status = "Edit was not applied".into();
                            if self.closing {
                                self.session.error = Some(format!("Edit recovery failed; the prior draft is preserved. {error}"));
                            }
                            self.errors.push(error);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fn clear_scene(&mut self) {
        self.presented_character = None;
        self.pending_character_color = None;
        self.preview_fully_transparent = None;
        self.colors.active = None;
        let _ = self.viewport.set_parts(Vec::new());
        self.scene_name = None;
        self.scene_generation = 0;
        self.geometries.clear();
        self.vertices = 0;
        self.triangles = 0;
        self.skin_bound = false;
        self.playing = false;
        self.pose_last = None;
        self.pose_palette_sha256 = None;
    }
    fn show_sim(&mut self) {
        self.session.restore_whole_sim = None;
        self.cas_panel_open = false;
        self.whole_sim = true;
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview_gen += 1;
        self.preparing = false;
        self.character.stop();
        self.session.state.extra.remove("character_source_context");
        self.mark_session_dirty();
    }
    fn refresh_character(&mut self, ctx: &egui::Context) {
        if !self.whole_sim
            || self.session.loading
            || self.session.restore_pending
            || self.working_project
        {
            return;
        }
        let Some(root) = self.room.requested_root.clone() else {
            return;
        };
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        // Pending roots are already the user's requested scope. The independent
        // native catalog validates that scope without waiting for browse rows.
        let source_roots = if self.scanning { &self.pending_scan_roots }
            else { &self.session.state.roots };
        let slot = self.slot.and_then(|i| draft.slot_at(i));
        let sim_id = slot.map(|s| s.sim_id);
        let form = slot.and_then(|s| s.occult_form_index);
        let outfit = slot.map(|s| s.outfit_index);
        let preview_color = slot.and_then(|slot| {
            let item = self
                .library
                .as_ref()
                .and_then(|l| self.selected.and_then(|i| l.items.get(i)))?;
            if item.key.instance_id != slot.part_id || item.body_type != slot.body_type {
                return None;
            }
            let expected = self
                .native_colors
                .values
                .get(&library::SlotColorKey {
                    sim_id: slot.sim_id,
                    form: slot.occult_form_index,
                    outfit_index: slot.outfit_index,
                    outfit_id: slot.outfit_id,
                    part_index: slot.part_index,
                })
                .copied()?;
            let value = self.colors.value()?.0;
            if value
                == expected.unwrap_or(external_cas_material::color::PackedColorShift::NEUTRAL.0)
            {
                return None;
            }
            Some(character_view::ColorPreview {
                slot: slot.clone(),
                expected,
                value,
            })
        });
        if self.character.requested.as_ref().is_some_and(|old| {
            old.revision == draft.revision()
                && sim_id.is_none_or(|id| old.sim_id == id)
                && old.form == form
                && old.outfit_index == outfit
                && old.game_root == root
                && old.roots == *source_roots
                && old.diagnostic_packages == self.startup.character_assets
                && old.preview_color == preview_color
        }) {
            return;
        }
        match character_view::Request::from_draft(
            draft,
            sim_id,
            form,
            outfit,
            root,
            source_roots.clone(),
            self.startup.character_assets.clone(),
            preview_color,
        ) {
            Ok(mut request) => {
                if let Some(value) = self.session.state.extra.get("character_source_context") {
                    match serde_json::from_value::<CharacterContext>(value.clone()) {
                        Ok(saved)
                            if saved.identity.revision == request.identity.revision
                                && saved.identity.native_sha256 == request.identity.native_sha256
                                && saved.identity.sim_id == request.identity.sim_id
                                && saved.identity.form == request.identity.form
                                && saved.identity.outfit_index == request.identity.outfit_index
                                && same_provider_path(
                                    &saved.identity.game_root,
                                    &request.identity.game_root,
                                ) =>
                        {
                            request.expected_pins = Some(saved.pins)
                        }
                        Ok(_) => {}
                        Err(error) => {
                            self.errors.push(format!("Saved Sim source context is invalid; original context retained: {error}"));
                            self.whole_sim = false;
                            return;
                        }
                    }
                }
                // Only a changed preview for the same exact native appearance
                // can retain the current frame. A different Sim/outfit/source
                // never inherits another character's visible scene.
                let color_only = self.presented_character.as_ref().is_some_and(|old| {
                    old.sim_id == request.identity.sim_id
                        && old.native_sha256 == request.identity.native_sha256
                        && old.revision == request.identity.revision
                        && old.form == request.identity.form
                        && old.outfit_index == request.identity.outfit_index
                        && old.game_root == request.identity.game_root
                        && old.roots == request.identity.roots
                        && old.diagnostic_packages == request.identity.diagnostic_packages
                });
                if color_only {
                    let now = Instant::now();
                    match &self.pending_character_color {
                        Some((value,since)) if value == &request.identity.preview_color => {
                            let debounce = Duration::from_millis(100);
                            if now.duration_since(*since) < debounce {
                                ctx.request_repaint_after(debounce - now.duration_since(*since));
                                return;
                            }
                        }
                        _ => {
                            self.pending_character_color = Some((request.identity.preview_color.clone(),now));
                            ctx.request_repaint_after(Duration::from_millis(100));
                            return;
                        }
                    }
                }
                self.pending_character_color = None;
                self.preview_cancel.store(true, Ordering::Relaxed);
                self.preview_gen += 1;
                self.preparing = false;
                if !color_only {
                    self.clear_scene();
                } else {
                    // The last pinned result stays visible while the new
                    // per-slot atlas is prepared; it is never labelled final.
                    self.character.status = "Updating this slot’s color preview…".into();
                }
                self.character.load(request, ctx);
            }
            Err(error) => {
                self.errors.push(error);
                self.whole_sim = false;
            }
        }
    }
    /// Drives the same selected-slot and native viewport path as the editor.
    /// Completion requires a later rendered frame of the accepted identity.
    fn advance_switch_probe(&mut self, ctx: &egui::Context) {
        if self.switch_probe.finished() || self.working_project || self.session.loading
            || self.session.restore_pending || self.scanning { return; }
        let Some(draft) = self.draft.as_ref() else { return; };
        let Ok(slots) = draft.slots() else { return; };
        if self.switch_probe.active.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
            let failed = !self.character.loading && self.character.requested.is_some()
                && self.character.receipt.is_none() && !self.errors.is_empty();
            let timed_out = self.switch_probe.active.as_ref().is_some_and(|(_,at,_)|at.elapsed() > Duration::from_secs(90));
            if failed || timed_out {
                let (index,at,_) = self.switch_probe.active.take().unwrap();
                let error = format!("Switch slot {index} failed: {} · {:?}",self.character.status,self.errors);
                eprintln!("[external-cas-switch] {error}");
                self.switch_probe.records.push(serde_json::json!({"slot_index":index,"error":error,
                    "elapsed_ms":at.elapsed().as_secs_f64()*1000.,"requested":self.character.requested,
                    "presented":self.presented_character}));
                self.switch_probe.pending.clear();
                self.errors.push(error);
                return;
            }
        }
        if let Some((index, started, ready_frame)) = self.switch_probe.active.as_mut() {
            if self.character.loading { return; }
            let Some(receipt) = self.character.receipt.as_ref() else { return; };
            let Some(slot) = slots.get(*index) else { return; };
            if self.presented_character.as_ref() != Some(&receipt.identity)
                || receipt.identity.sim_id != slot.sim_id
                || receipt.identity.form != slot.occult_form_index
                || receipt.identity.outfit_index != Some(slot.outfit_index) { return; }
            let marker = ready_frame.get_or_insert(self.viewport.rendered_frames);
            if self.viewport.rendered_frames <= *marker {
                ctx.request_repaint();
                return;
            }
            self.switch_probe.records.push(serde_json::json!({
                "slot_index":index,"input_to_presented_ms":started.elapsed().as_secs_f64()*1000.,
                "identity":receipt.identity,"meshes":receipt.meshes,
                "vertices":receipt.vertices,"triangles":receipt.triangles,
                "source_pins_sha256":hash_string(&sha2::Sha256::digest(serde_json::to_vec(&receipt.source_pins).unwrap())),
                "pose_palette_sha256":self.pose_palette_sha256,
                "preparation_timings":receipt.preparation_timings,
                "rendered_frame":self.viewport.rendered_frames
            }));
            eprintln!("[external-cas-switch] slot {index} presented in {:.3} ms; prepared cache {}",started.elapsed().as_secs_f64()*1000.,receipt.preparation_timings.prepared_cache_reused);
            self.switch_probe.active = None;
        }
        if let Some(index) = self.switch_probe.pending.pop_front() {
            if slots.get(index).is_none() {
                self.errors.push(format!("Requested switch slot {index} is absent"));
                self.switch_probe.pending.clear();
                return;
            }
            self.slot = Some(index);
            self.whole_sim = true;
            eprintln!("[external-cas-switch] selecting slot {index}; Sim {} outfit {}",slots[index].sim_id,slots[index].outfit_index);
            self.switch_probe.active = Some((index,Instant::now(),None));
            ctx.request_repaint();
        }
    }
    fn poll_character(&mut self) {
        if let Some(result) = self.character.poll() {
            match result {
                Ok(prepared)
                    if self.whole_sim
                        && self.character.requested.as_ref()
                            == Some(&prepared.receipt.identity)
                        && self.draft.as_ref().is_some_and(|d| {
                            d.revision() == prepared.receipt.identity.revision
                        }) =>
                {
                    let camera = self.viewport.camera;
                    let first_view = !self.sim_camera_initialized
                        && !self.session.restored
                        && self.startup.camera.is_none();
                    match self.viewport.set_parts(prepared.parts) {
                        Ok(()) => {
                            self.first_character_frame.get_or_insert(self.viewport.rendered_frames);
                            self.presented_character = Some(prepared.receipt.identity.clone());
                            self.viewport.bind_editor_portrait_subject(&prepared.receipt.identity);
                            self.viewport.camera = if first_view {
                                match self.room.default_source_camera(prepared.receipt.age,prepared.receipt.species) {
                                    Ok(camera)=>{self.sim_camera_initialized=true;camera},
                                    Err(error)=> {
                                        if !self.room.loading {
                                            self.room.issues.push(format!("Original camera context not applied: {error}"));
                                            self.sim_camera_initialized=true;
                                        }
                                        camera
                                    }
                                }
                            } else {
                                self.sim_camera_initialized=true;
                                camera
                            };
                            self.vertices = prepared.receipt.vertices;
                            self.triangles = prepared.receipt.triangles;
                            self.preview_elapsed = prepared.elapsed;
                            self.geometries = prepared.geometries;
                            match prepared.rig.bind_pose() {
                                Ok(bind) => {
                                    self.bind = Some(bind);
                                    self.rig = Some(prepared.rig);
                                    self.bind_scene();
                                    self.native_idle = prepared.idle;
                                    if (self.clip.is_none() || self.clip_is_native_idle)
                                        && self.native_idle.is_some()
                                        && !self.session.restore_bind_pose
                                    {
                                        let same_idle = self.clip_is_native_idle
                                            && self
                                                .clip
                                                .as_ref()
                                                .zip(self.native_idle.as_ref())
                                                .is_some_and(|(a, b)| a.sha256 == b.sha256);
                                        let restored_idle = self
                                            .session
                                            .state
                                            .extra
                                            .get("native_idle")
                                            .and_then(|v| v.get("sha256"))
                                            .and_then(|v| v.as_str())
                                            .is_some_and(|h| {
                                                self.native_idle
                                                    .as_ref()
                                                    .is_some_and(|c| hash_string(&c.sha256) == h)
                                            });
                                        self.clip = self.native_idle.clone();
                                        self.clip_is_native_idle = true;
                                        self.pose_reset = false;
                                        self.tick = if self.startup.tick_provided || restored_idle {
                                            self.startup.tick.min(
                                                self.clip
                                                    .as_ref()
                                                    .and_then(|c| c.max_tick())
                                                    .unwrap_or(0)
                                                    as f32,
                                            )
                                        } else if same_idle {
                                            self.tick
                                        } else {
                                            0.
                                        };
                                        self.startup.tick_provided = false;
                                        self.pose_last = None;
                                        self.playing = !self.startup.exit_on_ready || self.startup.animate_idle;
                                    }
                                }
                                Err(error) => self.errors.push(error.to_string()),
                            }
                            self.scene_generation = self.preview_gen;
                            self.scene_name = Some(format!(
                                "Native Sim {:016X}",
                                prepared.receipt.identity.sim_id
                            ));
                            self.status = format!("Sim preview   ·   {} meshes",prepared.receipt.meshes);
                            self.character.status = self.status.clone();
                            // Whole-Sim has its own character_source_context
                            // snapshot. Keep the last verified Wardrobe receipt.
                            self.character.receipt = Some(prepared.receipt);
                            self.mark_session_dirty();
                        }
                        Err(error) => self.errors.push(error),
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    self.status = "Native Sim could not be rendered".into();
                    self.character.status = error.clone();
                    self.errors.push(error);
                }
            }
            self.ready = true;
        }
        if self.character.loading {
            self.status = self.character.status.clone();
        }
    }
    fn start_draft_change(&mut self, change: library::DraftChange) {
        let Some(draft) = self.draft.clone() else {
            return;
        };
        if self.working_project {
            return;
        }
        self.working_project = true;
        self.project_gen += 1;
        let source_pins = draft_source_pins(
            self.scene_name.is_some()
                && self.scene_generation == self.preview_gen
                && !self.preparing
                && !self.scanning
                && !self.character.loading,
            self.whole_sim,
            self.session.state.extra.get("preview_source_pins"),
            self.character
                .receipt
                .as_ref()
                .map(|receipt| receipt.source_pins.as_slice()),
        );
        let (library, generation, scan_generation, selection_generation, tx) = (
            self.selected_library().cloned(),
            self.project_gen,
            self.scan_gen,
            self.preview_gen,
            self.tx.clone(),
        );
        let recovery = self.startup.data_paths.recovery_root.clone();
        std::thread::spawn(move || {
            library::change_draft(
                draft,
                change,
                library,
                source_pins,
                generation,
                scan_generation,
                selection_generation,
                recovery,
                tx,
            )
        });
    }
    fn load_rig(&mut self, path: PathBuf, expected: Option<String>) {
        self.rig_loading = true;
        self.rig_gen += 1;
        let generation = self.rig_gen;
        let tx = self.tx.clone();
        self.pending_rig = Some((generation, path.clone(), expected));
        std::thread::spawn(move || {
            let result = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|raw| {
                    external_cas_animation::Rig::parse(&raw).map_err(|e| e.to_string())
                });
            let _ = tx.send(Event::Rig { generation, result });
        });
    }
    fn bind_scene(&mut self) {
        self.pose_globals.clear();
        self.playing = false;
        self.pose_last = None;
        self.skin_bound = false;
        self.pose_palette_sha256 = None;
        self.viewport.reset_pose();
        let Some(rig) = &self.rig else {
            return;
        };
        let result = (|| -> Result<Vec<Vec<viewport::Vertex>>, String> {
            if rig.bones.len() > 256 {
                return Err("This rig exceeds the qualified viewport bone palette".into());
            }
            self.geometries
                .iter()
                .map(|geometry| {
                    if let Some(error) = &geometry.palette_error {
                        return Err(error.clone());
                    }
                    geometry
                        .vertices
                        .iter()
                        .map(|vertex| {
                            if !vertex.has_skin {
                                return Err("Geometry has no complete skin binding".into());
                            }
                            let mut joints = [0u16; 4];
                            for i in 0..4 {
                                if vertex.raw_weights[i] == 0 {
                                    continue;
                                }
                                let hash = *geometry
                                    .bone_palette
                                    .get(vertex.joints[i] as usize)
                                    .ok_or("Vertex joint is outside its source palette")?;
                                joints[i] =
                                    u16::try_from(rig.bone_index(hash).map_err(|e| e.to_string())?)
                                        .map_err(|e| e.to_string())?;
                            }
                            Ok(viewport::Vertex {
                                position: vertex.position,
                                normal: vertex.normal,
                                uv: vertex.uv,
                                joints,
                                weights: vertex.weights,
                                tangent: vertex.tangent.filter(|t| t.iter().all(|x| x.is_finite())).unwrap_or_default(),
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
                .collect()
        })();
        match result.and_then(|parts| self.viewport.set_skin_vertices(&parts)) {
            Ok(()) => {
                self.skin_bound = !self.geometries.is_empty();
                self.pose_status = format!("{} bones · exact GEOM hash binding", rig.bones.len());
            }
            Err(error) => {
                self.pose_status = error.clone();
                self.errors.push(error);
            }
        }
    }
    fn update_pose(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.playback_clock).as_secs_f32();
        self.playback_clock = now;
        let (Some(rig), Some(bind), Some(clip)) = (&self.rig, &self.bind, &self.clip) else {
            return;
        };
        if !self.skin_bound || self.pose_reset {
            return;
        }
        if self.playing {
            let tick_length = clip
                .codec
                .as_ref()
                .map(|c| c.tick_length)
                .filter(|t| t.is_finite() && *t > 0.)
                .unwrap_or(1. / 30.);
            self.tick += elapsed / tick_length;
            let end = clip.max_tick().unwrap_or(0) as f32;
            if self.tick > end {
                self.tick = 0.;
            }
        }
        if self.pose_last == Some(self.tick) {
            return;
        }
        let options = external_cas_animation::SampleOptions {
            ancillary_policy: external_cas_animation::AncillaryPolicy::PreserveAndIgnore,
            unsupported_channels:
                external_cas_animation::UnsupportedChannelPolicy::PreserveAndSkipNonBoneTracks,
            ..Default::default()
        };
        match clip.sample_with_bind(rig,bind,self.tick,options).map_err(|e|e.to_string()).and_then(|pose| {
            self.viewport.set_palette(&pose.palette)?;
            self.pose_globals = pose.global;
            use sha2::Digest;
            self.pose_palette_sha256=Some(format!("{:x}",sha2::Sha256::digest(bytemuck::cast_slice(&pose.palette))));
            self.pose_status=format!("{} bone components · {} events / {} IK slots retained · {} other tracks retained",pose.edited_channels,pose.ignored_events,pose.ignored_ik_slots,pose.skipped_channels.len());
            Ok(())
        }) {
            Ok(())=>{self.pose_last=Some(self.tick);}
            Err(error)=>{self.playing=false;self.pose_last=Some(self.tick);self.pose_status=error;self.pose_palette_sha256=None;self.viewport.reset_pose();}
        }
    }
    fn scan_tray(&mut self, path: PathBuf) {
        self.tray_gen += 1;
        let generation = self.tray_gen;
        let tx = self.tx.clone();
        self.status = "Reading native households…".into();
        std::thread::spawn(move || {
            let result = external_cas_tray::scan_library(&path).map_err(|e| e.to_string());
            let _ = tx.send(Event::Tray { generation, result });
        });
    }
    fn open_project(&mut self, path: PathBuf) {
        self.open_project_request(storage::ProjectOpen::Explicit(path));
    }
    fn open_project_request(&mut self, request: storage::ProjectOpen) {
        self.project_gen += 1;
        let generation = self.project_gen;
        let tx = self.tx.clone();
        self.working_project = true;
        self.ready = false;
        std::thread::spawn(move || {
            let recovery = request.is_recovery();
            let result = library::prepare_project(request.reopen());
            let _ = tx.send(Event::Project {
                generation,
                recovery,
                result,
            });
        });
    }
    fn import_group(&mut self, index: usize, destination: PathBuf) {
        let Some(group) = self
            .tray
            .as_ref()
            .and_then(|t| t.groups.get(index))
            .cloned()
        else {
            return;
        };
        self.project_gen += 1;
        let generation = self.project_gen;
        let tx = self.tx.clone();
        self.working_project = true;
        std::thread::spawn(move || {
            let result =
                library::project_ready(external_cas_tray::create_project(&group, &destination));
            let _ = tx.send(Event::Project {
                generation,
                recovery: false,
                result,
            });
        });
    }
    fn activate_item_colors(&mut self, force: bool) {
        if self.preparing || self.scene_name.is_none() {
            return;
        }
        let Some((library, index)) = self.selected_library().cloned().zip(self.selected) else {
            return;
        };
        let item = &library.items[index];
        let Some((package, _)) = library.catalog.provider(item.source) else {
            return;
        };
        let slot = self
            .draft
            .as_ref()
            .and_then(|d| self.slot.and_then(|i| d.slot_at(i).cloned()));
        let (native_target, base) =
            if let Some(slot) = slot.filter(|s| s.body_type == item.body_type) {
                let key = library::SlotColorKey {
                    sim_id: slot.sim_id,
                    form: slot.occult_form_index,
                    outfit_index: slot.outfit_index,
                    outfit_id: slot.outfit_id,
                    part_index: slot.part_index,
                };
                if self.native_colors.issue.is_some() {
                    self.colors.active = None;
                    return;
                }
                let Some(value) = self.native_colors.values.get(&key) else {
                    self.colors.active = None;
                    return;
                };
                (
                    format!(
                        "sim={}:form={:?}:outfit={}:index={}:part={}",
                        slot.sim_id,
                        slot.occult_form_index,
                        slot.outfit_id,
                        slot.outfit_index,
                        slot.part_index
                    ),
                    external_cas_material::color::PackedColorShift(
                        value.unwrap_or(external_cas_material::color::PackedColorShift::NEUTRAL.0),
                    ),
                )
            } else {
                (
                    "independent-item-preview".into(),
                    external_cas_material::color::PackedColorShift::NEUTRAL,
                )
            };
        let project = self
            .session
            .state
            .project_path
            .as_ref()
            .or_else(|| self.project.as_ref().map(|p| &p.directory))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = format!(
            "{project}|{native_target}|{}|{}|{}",
            item.key,
            package.path.display(),
            hash_string(&item.payload_sha256)
        );
        let previous = self.colors.value();
        let previous_target = self.colors.active.clone();
        self.colors.activate(target, base);
        if let Some(value) = self.startup.color_shift.take() {
            let shift = external_cas_material::color::PackedColorShift(value);
            if shift.preview_supported() {
                if let Some(draft) = self
                    .colors
                    .active
                    .as_ref()
                    .and_then(|k| self.colors.contexts.get_mut(k))
                {
                    draft.current = shift;
                }
                self.mark_session_dirty();
            } else {
                self.errors.push("Requested color shift has an unqualified preview range; original bits remain preserved".into());
            }
        }
        if !self.whole_sim
            && (force || previous != self.colors.value() || previous_target != self.colors.active)
        {
            if let Some(shift) = self.colors.value() {
                if let Err(error) = self.viewport.set_item_color_shift(shift) {
                    self.warnings.push(error);
                }
            }
        }
    }
    fn library_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Your wardrobe");
        ui.label(egui::RichText::new("Installed game and creator content").weak());
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add folder").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    self.start_scan(vec![path]);
                }
            }
            if ui.button("Open packages").clicked() {
                if let Some(paths) = rfd::FileDialog::new()
                    .add_filter("Sims packages", &["package"])
                    .pick_files()
                {
                    self.start_scan(paths);
                }
            }
        });
        if self.scanning {
            ui.horizontal(|ui| {
                ui.spinner();
                if ui.button("Cancel discovery").clicked() {
                    self.scan_cancel.store(true, Ordering::Relaxed);
                }
            });
        }
        ui.separator();
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Search names, packages or resource IDs")
                .desired_width(f32::INFINITY),
        );
        if response.changed() {
            self.query_changed = Some(Instant::now());
            self.search_cancel.store(true, Ordering::Relaxed);
            self.search_gen += 1;
            self.searching = true;
        }
        let previous = self.body;
        egui::ComboBox::from_id_salt("body_filter")
            .selected_text(
                self.body
                    .map(library::body_label)
                    .unwrap_or("All appearance slots".into()),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.body, None, "All appearance slots");
                for body in [2, 5, 6, 7, 8] {
                    ui.selectable_value(&mut self.body, Some(body), library::body_label(body));
                }
            });
        if self.body != previous {
            self.query_changed = Some(Instant::now() - Duration::from_millis(200));
            self.search_gen += 1;
            self.searching = true;
        }
        let paged=self.scanning&&self.browse.library.is_some();
        if paged{self.browse.controls(ui,&self.query,self.body);}
        let display_library=if paged{self.browse.library.clone()}else{self.library.clone()};
        if let Some(library) = display_library {
            self.activate_item_colors(false);
            let active_library = self.selected_library().cloned();
            let selected = self.selected.and_then(|i| active_library.as_ref()?.items.get(i));
            if let Some(item) = selected {
                ui.collapsing("Selected item: source evidence", |ui| {
                    let evidence = item.indexed_appearance_evidence();
                    let preview = wardrobe_evidence::SelectedPreview::from_view(
                        self.whole_sim,
                        self.preparing,
                        self.preview_gen,
                        self.scene_name.as_ref().map(|_| self.scene_generation),
                    );
                    ui.label(format!("Source package: {}", item.source_label));
                    ui.label(format!("Resource key: {}", item.key));
                    ui.label(preview.review_label());
                    ui.label(evidence.slot.review_label());
                    ui.label(evidence.preview.review_label());
                    ui.label(evidence.morph_review_label());
                });
            }
            let metadata = selected.and_then(|item| item.color_sliders);
            if self.colors.show(
                ui,
                (!self.scanning||self.selected_library.is_some()) && !self.preparing,
                metadata,
                self.preview_fully_transparent,
            ) {
                if let Some(shift) = self.colors.value().filter(|_| !self.whole_sim) {
                    if let Err(error) = self.viewport.set_item_color_shift(shift) {
                        self.warnings.push(error);
                    }
                }
                self.mark_session_dirty();
            }
            if let Some(slot) = self
                .draft
                .as_ref()
                .and_then(|d| self.slot.and_then(|i| d.slot_at(i).cloned()))
            {
                let item = self.selected.and_then(|i| active_library.as_ref().and_then(|library|library.items.get(i)));
                if item.is_some_and(|i| {
                    i.key.instance_id == slot.part_id && i.body_type == slot.body_type
                }) {
                    let key = library::SlotColorKey {
                        sim_id: slot.sim_id,
                        form: slot.occult_form_index,
                        outfit_index: slot.outfit_index,
                        outfit_id: slot.outfit_id,
                        part_index: slot.part_index,
                    };
                    let expected = self.native_colors.values.get(&key).copied();
                    let current = self.colors.value();
                    let conflict = self
                        .colors
                        .active
                        .as_ref()
                        .and_then(|k| self.colors.contexts.get(k))
                        .is_some_and(|d| d.conflict);
                    let enabled = !self.working_project
                        && !self.character.loading
                        && !self.preparing
                        && (!self.scanning||self.selected_library.is_some())
                        && !conflict
                        && expected.is_some()
                        && current.is_some()
                        && self.scene_generation == self.preview_gen;
                    if expected == Some(None) {
                        ui.label(egui::RichText::new("Applying will add native color values; other slots retain neutral colors.").size(10.));
                    }
                    if ui
                        .add_enabled(
                            enabled,
                            egui::Button::new("Apply colors to this outfit slot"),
                        )
                        .clicked()
                    {
                        self.start_draft_change(library::DraftChange::ColorShift {
                            slot,
                            expected: expected.flatten(),
                            value: current.unwrap().0,
                            materialize: expected == Some(None),
                        });
                    }
                }
            }
            ui.label(
                egui::RichText::new(format!(
                    "{} results · {} unsupported",
                    if paged{library.items.len()}else{self.rows.len()},
                    library.unsupported.len()
                ))
                .weak(),
            );
            let highlighted=active_library.as_ref().and_then(|active|{
                let item=active.items.get(self.selected?)?;
                if !Arc::ptr_eq(&active.catalog,&library.catalog){return None;}
                library.find_item(item.source,item.key,item.payload_sha256)
            });
            let groups=if paged{&self.browse.groups}else{&self.gallery_groups};
            let selected = self.gallery.show(
                ui,
                library.clone(),
                groups,
                highlighted,
                !self.scanning||paged,
            );
            if paged{self.browse.note_drawn(self.viewport.rendered_frames);}
            if let Some(index) = selected {
                self.select_in_library(library,index,None);
            }
        } else if !self.scanning {
            ui.add_space(24.);
            ui.label("Choose a package or content folder. Resources are decoded locally in Rust.");
        }
    }
    fn sims_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Your Sims");
        ui.label("Read native Tray households into a separate project.");
        if ui.button("Browse Tray folder").clicked() {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                self.scan_tray(path);
            }
        }
        ui.separator();
        let mut selected = None;
        if let Some(tray) = &self.tray {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (i, group) in tray.groups.iter().enumerate() {
                    ui.group(|ui| {
                        ui.strong(&group.metadata.name);
                        for sim in &group.metadata.sims {
                            ui.label(format!("{} {}", sim.first_name, sim.last_name));
                        }
                        for missing in &group.missing {
                            ui.colored_label(
                                egui::Color32::LIGHT_YELLOW,
                                format!("Missing {missing}"),
                            );
                        }
                        if ui
                            .add_enabled(
                                !self.working_project && group.missing.is_empty(),
                                egui::Button::new("Import a preserved copy"),
                            )
                            .clicked()
                        {
                            selected = Some(i);
                        }
                    });
                }
                for issue in &tray.issues {
                    ui.label(&issue.message);
                }
            });
        }
        if let Some(index) = selected {
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Choose a new project folder")
                .save_file()
            {
                self.import_group(index, path);
            }
        }
    }
    fn export_to_folder(&mut self, path: PathBuf) {
        if self.working_project {
            return;
        }
        let (Some(draft), Some(project)) = (&self.draft, &self.project) else { return; };
        let snapshot = self.recovery_location.clone().unwrap_or_else(|| project.directory.clone());
        let revision = draft.revision();
        let files = draft.documents().iter().map(|doc| {
            (doc.filename.clone(), doc.sha256.clone())
        }).collect::<Vec<_>>();
        let tx = self.tx.clone();
        self.project_gen += 1;
        let generation = self.project_gen;
        self.working_project = true;
        self.status = "Verifying Tray files for export…".into();
        let launched = std::thread::Builder::new().name("tray-export".into()).spawn(move || {
            let result = (|| -> Result<_, String> {
                let current = external_cas_tray::reopen_project(&snapshot).map_err(|e| e.to_string())?;
                let saved_revision = current.manifest.draft.as_ref().map_or(0, |d| d.revision);
                if saved_revision != revision || files.len() != current.documents.len()
                    || !current.documents.iter().zip(&files)
                        .all(|(doc,(name,hash))| doc.filename == *name && doc.sha256 == *hash)
                {
                    return Err("The saved revision differs from the editor. Reopen it before exporting.".into());
                }
                external_cas_tray::export_native(&current, &path).map_err(|e| e.to_string())
            })();
            let _ = tx.send(Event::Export {generation, result});
        });
        if let Err(error) = launched {
            self.working_project = false;
            self.errors.push(format!("Could not start the export worker. {error}"));
        }
    }
    fn project_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Your project");
        if ui.button("Open Sims & history    F6").clicked(){hub::resume(self)}
        if self.draft.is_some()
            && ui
                .add_enabled(!self.character.loading, egui::Button::new("View full Sim"))
                .clicked()
        {
            self.show_sim();
        }
        if self.character.loading {
            ui.spinner();
            ui.label(&self.character.status);
        }
        if ui
            .add_enabled(!self.working_project, egui::Button::new("Reopen project"))
            .clicked()
        {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                self.open_project(path);
            }
        }
        if ui
            .add_enabled(
                !self.working_project,
                egui::Button::new("Open a recovery revision"),
            )
            .clicked()
        {
            if let Some(root) = &self.startup.data_paths.recovery_root {
                if let Some(path) = rfd::FileDialog::new().set_directory(root).pick_folder() {
                    self.open_project(path);
                }
            }
        }
        if self.working_project {
            ui.spinner();
        }
        if self.project.is_some() && self.draft.is_some() && ui.add_enabled(!self.working_project,
            egui::Button::new("Export Tray files…")).on_hover_text(
                "Write a new folder with only the verified household files. Existing portraits are preserved.").clicked()
            && let Some(path) = rfd::FileDialog::new().set_title("Name a new export folder outside the game").save_file() {
            self.export_to_folder(path);
        }
        if let Some(path) = &self.recovery_location {
            ui.label("Latest recovery revision verified");
            ui.label(egui::RichText::new(path.display().to_string()).small());
        }
        if let Some(error) = self.session.error.clone() {
            ui.colored_label(egui::Color32::LIGHT_RED, format!("Editor context: {error}"));
            if ui.button("Retry editor context save").clicked() {
                self.session.error = None;
                self.mark_session_dirty();
            }
        }
        if let Some(project) = &self.project {
            if let Some(household) = project.household() {
                ui.strong(&household.family_name);
                ui.label(format!(
                    "{} Sims · native version {}",
                    household.sims.len(),
                    household.version
                ));
                for sim in &household.sims {
                    ui.label(format!("{} {}", sim.first_name, sim.last_name));
                }
                for warning in &household.warnings {
                    ui.label(warning);
                }
            }
            ui.label(format!(
                "{} original files preserved and SHA-256 verified",
                project.documents.len()
            ));
            ui.label("Native household editing and game acceptance remain under development.");
        }
        let mut change = None;
        let active_library=self.selected_library().cloned();
        if let Some(draft) = &mut self.draft {
            ui.separator();
            ui.strong(format!("Draft revision {}", draft.revision()));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.working_project && draft.can_undo(),
                        egui::Button::new("Undo"),
                    )
                    .clicked()
                {
                    change = Some(library::DraftChange::Undo);
                }
                if ui
                    .add_enabled(
                        !self.working_project && draft.can_redo(),
                        egui::Button::new("Redo"),
                    )
                    .clicked()
                {
                    change = Some(library::DraftChange::Redo);
                }
            });
            let previous_slot = self.slot;
            let total = draft.slot_view().len();
            ui.label(format!("{total} outfit parts"));
            egui::ScrollArea::vertical()
                .id_salt("project-slots")
                .max_height(258.)
                .show_rows(ui, 44., total, |ui, visible| {
                    for i in visible {
                        let Some(slot) = draft.slot_at(i) else { continue; };
                        let form = slot.occult_form_index.map_or_else(
                            || "Base".to_owned(), |n| format!("Occult form {}", n + 1));
                        let caption = format!(
                            "Sim {} · {form} · Outfit {}\n{} · Slot {}",
                            slot.sim_index + 1, slot.outfit_index + 1,
                            library::body_label(slot.body_type), slot.part_index + 1);
                        ui.push_id(i, |ui| {
                            ui.selectable_value(&mut self.slot, Some(i), caption)
                                .on_hover_text(format!("Outfit {} · category {}\nPart {:016X}",
                                    slot.outfit_id, slot.category, slot.part_id));
                        });
                    }
                });
            if self.slot != previous_slot {
                self.session.dirty_at = self.session.worker.as_ref().map(|_| Instant::now());
            }
            if let (Some(slot), Some(item)) = (
                self.slot.and_then(|i| draft.slot_at(i)),
                active_library.as_ref().and_then(|l| self.selected.and_then(|i| l.items.get(i))),
            ) {
                ui.label(format!("Selected wardrobe item: {}", item.name));
                if ui
                    .add_enabled(
                        !self.working_project
                            && (!self.scanning||self.selected_library.is_some())
                            && !self.preparing
                            && self.scene_generation == self.preview_gen
                            && self.scene_name.is_some()
                            && slot.body_type == item.body_type,
                        egui::Button::new("Apply item to draft slot"),
                    )
                    .clicked()
                {
                    if let Some(index) = self.selected {
                        change = Some(library::DraftChange::Apply {
                            index,
                            slot: slot.clone(),
                        });
                    }
                }
                ui.label(egui::RichText::new("Body slot checked. Sim eligibility, game load order and native acceptance remain unverified.").small());
            }
            if ui
                .add_enabled(
                    !self.working_project,
                    egui::Button::new("Save as new project revision"),
                )
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Choose a new revision folder")
                    .save_file()
                {
                    let draft = draft.clone();
                    let tx = self.tx.clone();
                    self.project_gen += 1;
                    let generation = self.project_gen;
                    self.working_project = true;
                    std::thread::spawn(move || {
                        let result = library::project_ready(draft.save_as(&path));
                        let _ = tx.send(Event::Project {
                            generation,
                            recovery: false,
                            result,
                        });
                    });
                }
            }
        }
        if let Some(change) = change {
            self.start_draft_change(change);
        }
    }
    fn poses_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Poses & animation");
        if self.whole_sim
            && self.native_idle.is_some()
            && ui.button("Reset to native CAS idle").clicked()
        {
            self.clip = self.native_idle.clone();
            self.clip_is_native_idle = true;
            self.tick = 0.;
            self.pose_reset = false;
            self.pose_last = None;
            self.playing = true;
        }
        if ui.button("Choose source rig").clicked() {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Sims rig", &["grannyrig"])
                .pick_file()
            {
                self.load_rig(path, None);
            }
        }
        if self.rig_loading || self.clip_loading {
            ui.spinner();
        }
        if let Some(rig) = &self.rig {
            ui.label(format!("{} bones · caller-selected rig", rig.bones.len()));
        }
        ui.label(egui::RichText::new("Original game timing and rig selection remain unverified. Events, IK and non-bone tracks are retained without execution.").small());
        ui.separator();
        if self.clip.is_some() {
            let name = self.clip.as_ref().unwrap().name().to_owned();
            let max_tick = self.clip.as_ref().unwrap().max_tick().unwrap_or(0) as f32;
            ui.strong(name);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.skin_bound,
                        egui::Button::new(if self.playing { "Pause" } else { "Play" }),
                    )
                    .clicked()
                {
                    self.playing = !self.playing;
                    self.pose_reset = false;
                    self.playback_clock = Instant::now();
                    self.mark_session_dirty();
                }
                if ui.button("Reset to bind pose").clicked() {
                    self.playing = false;
                    self.pose_reset = true;
                    self.tick = 0.;
                    self.pose_last = Some(0.);
                    self.pose_palette_sha256 = None;
                    self.pose_status = "Bind geometry restored".into();
                    self.viewport.reset_pose();
                    self.mark_session_dirty();
                }
            });
            if ui
                .add(egui::Slider::new(&mut self.tick, 0.0..=max_tick).text("Source tick"))
                .changed()
            {
                self.pose_reset = false;
                self.pose_last = None;
                self.mark_session_dirty();
            }
        }
        ui.label(&self.pose_status);
        ui.separator();
        let mut chosen = None;
        if let Some(library) = self.library.clone() {
            ui.label(format!("{} installed clips", library.poses.len()));
            egui::ScrollArea::vertical().show_rows(ui, 46., library.poses.len(), |ui, range| {
                for i in range {
                    let (provider, key, label) = &library.poses[i];
                    if ui
                        .add_sized(
                            [ui.available_width(), 42.],
                            egui::Button::new(format!("{label}\n{key}")),
                        )
                        .clicked()
                    {
                        chosen = Some(*provider);
                    }
                }
            });
            if let Some(provider) = chosen {
                self.choose_clip(library, provider, None);
            }
        }
    }
    fn diagnostic_pending(&self) -> Vec<&'static str> {
        let mut stages = Vec::new();
        for (pending, name) in [
            (!self.ready, "initial_ready"), (!self.workspace.ready(), "workspace"),
            (!self.switch_probe.finished(), "switch_probe"), (self.ui_assets.is_loading(), "installed_ui"),
            (self.source_ui.as_ref().is_some_and(|s| !s.capture_ready()), "source_ui_capture_ready"),
            (self.room.loading, "room"), (self.character.loading, "character"),
            (!self.profile.finished(self.startup.profile_frames), "profile_frames"),
            (self.searching, "search"), (self.query_changed.is_some(), "query_debounce"),
            (self.gallery.pending, "gallery"), (self.preparing, "item_preparation"),
            (self.scanning, "discovery"), (self.working_project, "project_io"),
            (self.rig_loading, "rig"), (self.clip_loading, "clip"),
            (self.session.loading, "session_load"), (self.session.restore_pending, "session_restore"),
            (self.session.saving, "session_save"),
            (self.capture_requested && self.diagnostic_capture.is_none(), "screenshot"),
        ] { if pending { stages.push(name); } }
        stages
    }
    fn capture_and_report(&mut self, ctx: &egui::Context) {
        if self.report_written { return; }
        // Screenshot events last one frame. Keep their result even if another
        // preparation gate changes on the frame that delivers the image.
        if self.capture_requested && self.diagnostic_capture.is_none() {
            for event in ctx.input(|i| i.events.clone()) {
                if let egui::Event::Screenshot { image, .. } = event {
                    if let Some(path) = &self.startup.capture {
                        let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                        use external_cas_material::viewport_capture::{CaptureError, write_new_capture};
                        let outcome = u32::try_from(image.size[0])
                            .and_then(|width| u32::try_from(image.size[1]).map(|height| (width, height)))
                            .map_err(|_| CaptureError::InvalidPixels)
                            .and_then(|(width, height)| write_new_capture(path, &bytes, width, height));
                        self.diagnostic_capture = Some(match outcome {
                            Ok(frame) => serde_json::json!({"status":"saved", "width":frame.width, "height":frame.height}),
                            Err(e) => {
                                self.errors.push(format!("Diagnostic capture was not saved: {e}"));
                                serde_json::json!({"status":"not_saved", "reason":e.code()})
                            }
                        });
                        break;
                    }
                }
            }
        }
        let pending = self.diagnostic_pending();
        let workspace = self.workspace.report();
        let terminal = !self.errors.is_empty() || self.session.error.is_some()
            || self.source_ui.as_ref().is_some_and(|s| s.error.is_some())
            || workspace["issues"].as_array().is_some_and(|issues| !issues.is_empty());
        let limit = startup_diagnostics::timeout(self.startup.hidden, self.startup.exit_on_ready,
                                                self.startup.diagnostic_timeout_ms);
        let capture_elapsed = self.capture_requested_at.filter(|_| self.diagnostic_capture.is_none()).map(|at| at.elapsed());
        let failure = self.startup.exit_on_ready.then(|| startup_diagnostics::failure(
            self.started.elapsed(), limit, terminal, capture_elapsed)).flatten();
        if self.startup.exit_on_ready {
            if let Some(wake) = startup_diagnostics::wake_after(self.started.elapsed(), limit, capture_elapsed) {
                ctx.request_repaint_after(wake);
            }
        }
        if startup_diagnostics::report_due(&pending, failure) {
            if let Some(reason) = failure { self.errors.push(format!("Diagnostic terminated: {reason}")); }
            if failure.is_none() && self.startup.wait_prepared_cache && self.character.receipt.as_ref()
                .is_some_and(|receipt| !receipt.preparation_timings.prepared_disk_reused) {
                match self.character.prepared_disk_status() {
                    Some(status) if status.phase=="complete" => {},
                    Some(status) if matches!(status.phase.as_str(),""|"encoding"|"writing") => {
                        let ready_ms=self.initial_ready_ms.unwrap_or(self.started.elapsed().as_secs_f64()*1000.);
                        if self.started.elapsed().as_secs_f64()*1000.-ready_ms < 30_000. {
                            ctx.request_repaint_after(Duration::from_millis(20));
                            return;
                        }
                        self.errors.push("Prepared-scene publication did not finish within the diagnostic wait".into());
                    },
                    Some(status)=>self.errors.push(format!("Prepared-scene publication was unavailable: {}",status.issue.unwrap_or(status.phase))),
                    None=>self.errors.push("Prepared-scene publication was not available for the requested diagnostic".into()),
                }
                self.startup.wait_prepared_cache=false;
            }
            if failure.is_none() && self.startup.exit_on_ready && self.session.worker.is_some() {
                self.save_session(true);
                if self.session.saving {
                    return;
                }
            }
            if failure.is_none() && self.startup.exit_on_ready && self.startup.capture.is_some()
                && !self.capture_requested && workspace["verified_forms"].is_object()
            {
                // The modal exists during its first transparent layout pass.
                // Ask for a new frame once its native egui transition has finished.
                // No interactive repaint loop or change to animation timing.
                let since = self.forms_ready_at.get_or_insert_with(Instant::now);
                let fade = Duration::from_secs_f32(ctx.global_style().animation_time.clamp(0., 1.));
                let wait = (fade + Duration::from_millis(35)).saturating_sub(since.elapsed());
                if !wait.is_zero() {
                    ctx.request_repaint_after(wait);
                    return;
                }
            }
            if failure.is_none() && self.startup.capture.is_some() && !self.capture_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
                self.capture_requested = true;
                self.capture_requested_at = Some(Instant::now());
                ctx.request_repaint();
                return;
            }
            let capture = if failure.is_some() {
                self.diagnostic_capture.clone().unwrap_or_else(|| if self.startup.capture.is_some() {
                    serde_json::json!({"status":"not_saved","reason":failure,"requested":self.capture_requested})
                } else { serde_json::json!({"status":"not_requested"}) })
            } else if self.startup.capture.is_none() {
                serde_json::json!({"status":"not_requested"})
            } else if let Some(capture) = self.diagnostic_capture.clone() { capture }
            else { return; };
            let adapter = self.viewport.adapter_info();
            let report = serde_json::json!({"application":"External CAS","native_ui":"eframe + wgpu","gpu_adapter":{"name":adapter.name,"backend":format!("{:?}",adapter.backend)},"renderer":"Rust GPU diffuse cutout bind-geometry preview","end_to_end_accepted":false,"ready_after_ms":self.started.elapsed().as_secs_f64()*1000.,"packages":self.library.as_ref().map(|l|l.catalog.packages.len()),"items":self.library.as_ref().map(|l|l.items.len()),"unsupported_items":self.library.as_ref().map(|l|l.unsupported.len()),"discovery_ms":self.library.as_ref().map(|l|l.elapsed.as_secs_f64()*1000.),"cache_hits":self.library.as_ref().map(|l|l.cache_hits),"cache_misses":self.library.as_ref().map(|l|l.cache_misses),"cache_issues":self.library.as_ref().map(|l|l.cache_issues.len()),"preview_ms":self.preview_elapsed.as_secs_f64()*1000.,"vertices":self.vertices,"triangles":self.triangles,"rendered_frames":self.viewport.rendered_frames,"status":self.status,"warnings":self.warnings,"errors":self.errors,"pose_status":self.pose_status,"pose_tick":self.tick,"pose_palette_sha256":self.pose_palette_sha256,"rig_bones":self.rig.as_ref().map(|r|r.bones.len()),"project_native_files":self.project.as_ref().map(|p|p.documents.len()),"draft_slots":self.draft.as_ref().map(|d|d.slot_view().len()),"draft_revision":self.draft.as_ref().map(|d|d.revision()),"recovery_revision_loaded":self.project.as_ref().zip(self.recovery_location.as_ref()).is_some_and(|(p,path)|same_provider_path(&p.directory,path)),"session_enabled":self.session.worker.is_some(),"session_restored":self.session.restored,"session_saved":self.session.snapshot.is_some(),"session_error":self.session.error,"session_last_save_elapsed_ms":self.session.last_save_elapsed_ms,"model_yaw":self.viewport.model_yaw,"framing_offset":self.viewport.framing_offset,"playing":self.playing,"camera":{"yaw":self.viewport.camera.yaw,"pitch":self.viewport.camera.pitch,"distance":self.viewport.camera.distance,"target":self.viewport.camera.target},"ui_tab":self.tab.name()});
            let mut report = report;
            report["workspace"] = workspace;
            report["diagnostic"] = serde_json::json!({"outcome":if failure.is_some(){"failed"}else{"completed"},
                "failure":failure,"blocked_stages":pending,"deadline_ms":limit.map(|d|d.as_millis()),
                "capture_requested":self.capture_requested,"profile_frames_requested":self.startup.profile_frames,
                "profile_frames_completed":self.profile.frames()});
            if failure.is_some() { report["ready_after_ms"] = serde_json::Value::Null; }
            report["editor_floor_shadow_active"]=serde_json::json!(self.viewport.editor_floor_shadow_active());
            report["capture"] = capture;
            report["profile"] = self.profile.report();
            report["query"] = serde_json::json!(self.query);
            report["search_ms"] = serde_json::json!(self.search_elapsed.as_secs_f64() * 1000.);
            report["cache_scan_stages"] =
                serde_json::json!(self.library.as_ref().map(|library| &library.cache_stats));
            report["search_indexed"] = serde_json::json!(self.search_cache_used);
            report["initial_ready_ms"] = serde_json::json!(self.initial_ready_ms);
            report["native_first_presented_ms"] = serde_json::json!(self.native_first_presented_ms);
            report["native_first_presented_during_browse"] = serde_json::json!(self.native_first_presented_during_browse);
            report["query_to_results_ui_submission_ms"] =
                serde_json::json!(self.search_first_frame_ms);
            report["query_to_visible_thumbnails_ready_ms"] =
                serde_json::json!(self.search_thumbnails_ready_ms);
            report["catalog_designs"] = serde_json::json!(self.gallery_groups.len());
            report["thumbnail_loads"] = serde_json::json!(self.gallery.loaded);
            report["thumbnail_unavailable"] = serde_json::json!(self.gallery.unavailable);
            report["thumbnail_last_batch_ms"] = serde_json::json!(self.gallery.batch_ms);
            report["paged_browse"]=self.browse.report();
            report["preview_color_shift"] =
                serde_json::json!(self.colors.value().map(|v| format!("{:016X}", v.0)));
            let target = self
                .draft
                .as_ref()
                .and_then(|d| self.slot.and_then(|i| d.slot_at(i).cloned()));
            let native_color = target.as_ref().and_then(|slot| {
                self.native_colors.values.get(&library::SlotColorKey {
                    sim_id: slot.sim_id,
                    form: slot.occult_form_index,
                    outfit_index: slot.outfit_index,
                    outfit_id: slot.outfit_id,
                    part_index: slot.part_index,
                })
            });
            report["native_color_target"] = serde_json::json!(target);
            report["native_color_slot_present"] = serde_json::json!(native_color.is_some());
            report["native_color_shift"] =
                serde_json::json!(native_color.copied().flatten().map(|v| format!("{v:016X}")));
            report["installed_ui_status"] = serde_json::json!(self.ui_assets.status);
            report["requested_original_movie_overrides"]=serde_json::json!(self.startup.movie_overrides);
            report["source_ui_runtime"] = self
                .source_ui
                .as_ref()
                .map(|s| s.report())
                .unwrap_or(serde_json::Value::Null);
            report["native_room_status"] = serde_json::json!(self.room.status);
            report["whole_sim_view"] = serde_json::json!(self.whole_sim);
            report["native_character"] = serde_json::json!(self.character.receipt);
            report["native_character_status"] = serde_json::json!(self.character.status);
            report["gpu_material_shifts"] = serde_json::json!(self.viewport.material_shifts());
            report["installed_cas_camera_contexts"] =
                serde_json::json!(self.room.tuning.as_ref().map(|t| &t.cameras));
            report["installed_cas_lighting_profiles"] =
                serde_json::json!(self.room.tuning.as_ref().map(|t| &t.lighting));
            report["installed_cas_active_lighting"] = serde_json::json!(self.room.active_lighting);
            report["source_cas_camera"] = serde_json::json!({
                "source_orbital_and_fov_equations":self.viewport.camera.source_cas,
                "area":self.viewport.source_area,
                "diagnostic_area_requested":self.startup.diagnostic_area,
                "area_pan_active":self.viewport.camera.source_cas && self.viewport.source_area.is_some(),
                "fov_degrees":self.viewport.camera.fov_degrees,
                "source_fov_semantics":"horizontal at4:3 reference aspect",
                "explicit_preview_clips":[0.01,200.],
                "coordinate_origin":"first room object used by the room mesh renderer",
                "native_sim_world_anchor_qualified":false,
                "native_clip_policy_qualified":false,
                "complete_camera_behavior_qualified":false
            });
            report["native_room_issues"] = serde_json::json!(self.room.issues);
            if let Some(scene) = &self.room.source {
                report["room_selection"] = serde_json::json!({
                    "request": &self.room.selection,
                    "game_version": scene.game_version,
                    "selected_mod_resources": self.room.selection.provider_count(scene),
                    "configured_mod_scope": self.room.selection.root.is_some(),
                    "config_pins": &scene.config_pins,
                    "decisions": &scene.provider_decisions
                });
            }
            report["native_room_meshes"] =
                serde_json::json!(self.room.source.as_ref().map(|s| s.meshes.len()));
            report["native_room_texture_pins"] = serde_json::json!(
                self.room.source.as_ref().map(|s| s
                    .textures
                    .iter()
                    .map(|t| &t.source.pin)
                    .collect::<Vec<_>>())
            );
            report["installed_ui_issues"] = serde_json::json!(self.ui_assets.issues);
            report["native_room_timings"] = serde_json::json!(self.room.timings);
            report["native_source_catalog"] = serde_json::json!(self.character.source_catalog_status());
            report["native_prepared_cache"] = serde_json::json!(self.character.prepared_cache_status());
            report["native_prepared_disk"] = serde_json::json!(self.character.prepared_disk_status());
            report["combined_tuning_cache"] = serde_json::json!(external_cas_character::combined_tuning_cache_stats());
            report["character_switch_sequence"] = serde_json::json!(self.switch_probe.records);
            report["installed_ui_source_pins"] = serde_json::json!(self.ui_assets.pins);
            let failed = failure.is_some() || !self.errors.is_empty()
                || self.source_ui.as_ref().is_some_and(|s| s.failed())
                || (self.startup.game_root.is_some() && self.room.source.is_none())
                || (self.startup.sim_view && self.character.receipt.is_none())
                || ((self.startup.source_ui_root.is_none() && self.startup.ui_assets.is_some() || self.ui_restore_required)
                    && self.ui_assets.provider.is_none())
                || self.session.error.is_some()
                || (self.startup.selection_requested && self.vertices == 0)
                || (self.startup.pose_requested && !self.pose_reset && self.pose_palette_sha256.is_none());
            report["diagnostic"]["outcome"] = serde_json::json!(if failed {"failed"} else {"completed"});
            if let Some(path) = &self.startup.report {
                let result = (|| -> std::io::Result<()> {
                    startup_diagnostics::write_report(path, &serde_json::to_vec_pretty(&report)?)
                })();
                if let Err(e) = result {
                    eprintln!("Could not write diagnostic report: {e}");
                    self.errors
                        .push(format!("Could not write diagnostic report: {e}"));
                }
            }
            self.report_written = true;
            if self.startup.exit_on_ready {
                self.diagnostic_failed.store(failed || !self.errors.is_empty(), Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}
impl eframe::App for Studio {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let frame_started = Instant::now();
        let startup_before = self.startup.exit_on_ready.then(|| self.diagnostic_pending());
        if self.startup.hidden && ui.ctx().cumulative_frame_nr() < 3 {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ui.ctx().request_repaint();
        }
        self.handle_close(ui.ctx());
        if self.closing {
            self.drain_session(ui.ctx());
            self.drain(ui.ctx());
            self.handle_close(ui.ctx());
            if !self.allow_close {
                ui.label("Saving verified recovery…");
                if let Some(error) = self.session.error.clone() {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                    if ui.button("Return to editor").clicked() {
                        self.closing = false;
                        self.close_started_at = None;
                        self.startup.close_after_ms = None;
                        self.session.error = None;
                    }
                    if ui.button("Retry context save").clicked() {
                        self.session.error = None;
                    }
                    if ui.button("Close keeping prior session").clicked() {
                        self.allow_close = true;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
            return;
        }
        if self.profile.running(self.startup.profile_frames) && self.startup.profile_scroll {
            self.gallery.profile_scroll(self.profile.frames());
        }
        let ui_was_loading = self.ui_assets.is_loading();
        self.ui_assets.poll(ui.ctx());
        if ui_was_loading && !self.ui_assets.is_loading() && self.ui_assets.provider.is_some() {
            self.mark_session_dirty();
        }
        self.drain_session(ui.ctx());
        {
            let root = self.startup.game_root.clone().or_else(|| {
                self.startup.ui_assets.as_ref().or(self.ui_assets.provider.as_ref())
                    .and_then(|path| room_view::installation_from_ui(path))
            });
            if let Some(root) = root {
                // Recovered provider pins and explicit choices win. Discover
                // the one PC asset package only when the room actually opens.
                if !self.workspace.visible && self.source_ui.is_none()
                    && !self.session.loading && !self.ui_restore_required
                    && self.startup.ui_assets.is_none() && !self.ui_discovery_attempted
                    && !self.ui_assets.is_loading() && self.ui_assets.provider.is_none()
                {
                    self.ui_discovery_attempted=true;
                    let package=root.join("Data").join("Client").join("UI.package");
                    if package.is_file() && storage::reject_linked_recovery_path(&package).is_ok() {
                        self.ui_assets.load(ui.ctx(),package);
                    }
                }
                if self
                    .room
                    .requested_root
                    .as_ref()
                    .is_none_or(|old| !same_provider_path(old, &root))
                {
                    let _ = self.viewport.set_room(Vec::new());
                    self.viewport.clear_installed_lighting();
                    let preparing_native = self.whole_sim
                        && (self.draft.is_some() || self.working_project || self.session.loading)
                        && !(self.session.restore_pending && self.restore_needs_library());
                    if preparing_native { self.room.defer_until_sources(root.clone()); }
                    else { self.room.load(root.clone(), ui.ctx()); }
                }
                if self.room.loading && !self.room.worker_started() {
                    if let Some(sources)=self.character.source_ui_scope() {
                        self.room.load_with_sources(root,sources,ui.ctx());
                    } else if !self.whole_sim
                        || (self.draft.is_none() && !self.working_project && !self.session.loading)
                        || (self.session.restore_pending && self.restore_needs_library())
                        || (self.character.requested.is_some() && !self.character.loading && self.character.receipt.is_none())
                    {
                        // Empty/failed projects and item/pose restores can never
                        // provide this early native scope. Keep the ordinary
                        // independent room loader available instead of waiting.
                        self.room.load(root,ui.ctx());
                    }
                }
            }
        }
        self.room.poll(&mut self.viewport);
        self.drain(ui.ctx());
        self.finish_restore();
        self.startup_edit();
        self.advance_switch_probe(ui.ctx());
        self.refresh_character(ui.ctx());
        self.poll_character();
        // A cached Sim can beat the room's original camera tuning. Finish
        // only the still-pending automatic camera; restored/user cameras win.
        if !self.sim_camera_initialized && !self.session.restored && self.startup.camera.is_none()
            && self.room.tuning.is_some()
        {
            if let Some(receipt)=self.character.receipt.as_ref() {
                match self.room.default_source_camera(receipt.age,receipt.species) {
                    Ok(camera)=>{self.viewport.camera=camera;self.mark_session_dirty();},
                    Err(error)=>self.room.issues.push(format!("Original camera context not applied: {error}")),
                }
                self.sim_camera_initialized=true;
            }
        }
        self.update_pose();
        if self
            .query_changed
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(150))
        {
            self.start_search();
        }
        if ui.input(|i| i.key_pressed(egui::Key::F6)) && !self.workspace.visible {
            hub::resume(self);
        }
        if self.workspace.visible {
            hub::show(self,ui);
        } else if let Some(source_ui) = &mut self.source_ui {
            let scene_identity = self.character.receipt.as_ref()
                .filter(|receipt| !self.character.loading && self.presented_character.as_ref() == Some(&receipt.identity))
                .map(|receipt| &receipt.identity);
            let globals = if self.pose_reset || self.pose_palette_sha256.is_none() {
                self.bind.as_ref().map(|bind| bind.global.as_slice()).unwrap_or(&[])
            } else { self.pose_globals.as_slice() };
            source_ui.update_scene(scene_identity, self.rig.as_ref(), globals);
            source_ui.update_sources(self.character.source_ui_scope());
            source_ui.update_editor(self.draft.as_ref(),self.workspace.room_save_roster(),self.slot,self.working_project||self.character.loading,self.character.receipt.as_ref());
            source_ui.surface(ui, &mut self.viewport);
            let actions=source_ui.take_actions();
            for request in actions {
                if self.working_project || !self.source_ui.as_ref().is_some_and(|s|s.accepts(&request)) {
                    if matches!(request.action, external_cas_source_ui::actor::EditorAction::SelectHouseholdMember { .. })
                        && let Some(source) = &self.source_ui
                    {
                        source.release_household_switch(request.request_id);
                    }
                    self.errors.push(format!("Original UI action {} is stale or unavailable; native draft preserved",request.request_id));
                    continue;
                }
                match request.action {
                    external_cas_source_ui::actor::EditorAction::CameraArea(event)=>{
                        if let Some(actor)=&mut self.source_ui {
                            if let Err(reason)=actor.observe_area(event) {
                                self.errors.push(reason);
                            }
                            ui.ctx().request_repaint();
                        }
                    },
                    external_cas_source_ui::actor::EditorAction::Undo=>self.start_draft_change(library::DraftChange::Undo),
                    external_cas_source_ui::actor::EditorAction::Redo=>self.start_draft_change(library::DraftChange::Redo),
                    external_cas_source_ui::actor::EditorAction::SelectHouseholdMember { sim_id } => {
                        let switched = (|| -> Result<(), String> {
                            if self.session.loading || self.session.restore_pending || self.character.loading {
                                return Err("Finish opening the active Sim before switching.".into());
                            }
                            if self.pending_character_color.is_some()
                                || self.character.requested.as_ref().is_some_and(|view| view.preview_color.is_some())
                            {
                                return Err("Finish the current color preview before switching Sims.".into());
                            }
                            let draft = self.draft.as_ref().ok_or("The active household draft is unavailable.")?;
                            let roster = self.workspace.room_save_roster().unwrap_or(draft);
                            let slot = household_ui::working_member_slot(roster, sim_id)?;
                            if self.workspace.in_room.is_some() {
                                hub::choose_household_member_by_id(self, sim_id)?;
                            } else {
                                self.slot = Some(slot);
                                self.selected = None;
                                self.selected_library = None;
                                self.tab = Tab::Project;
                                self.show_sim();
                            }
                            Ok(())
                        })();
                        if let Err(reason) = switched {
                            if let Some(source) = &self.source_ui {
                                source.release_household_switch(request.request_id);
                            }
                            self.status = reason;
                        } else {
                            self.refresh_character(ui.ctx());
                            ui.ctx().request_repaint();
                        }
                    },
                    _=>self.errors.push(format!("Original UI action {} has no qualified native implementation",request.original.name)),
                }
            }
        } else {
            cas_ui::show(self, ui);
        }
        if self.native_first_presented_ms.is_none()
            && self.presented_character.is_some()
            && self.first_character_frame.is_some_and(|frame| self.viewport.rendered_frames > frame)
        {
            let elapsed_ms = self.started.elapsed().as_secs_f64() * 1000.;
            self.native_first_presented_ms = Some(elapsed_ms);
            self.native_first_presented_during_browse = self.scanning;
            eprintln!("[external-cas-startup] actual Sim frame presented at {elapsed_ms:.3} ms; browsing still loading: {}", self.scanning);
        }
        hub::portraits::frame(self,ui.ctx());
        self.browse.note_rendered(self.viewport.rendered_frames);
        if !self.searching {
            if let Some(requested) = self.search_requested_at {
                self.search_first_frame_ms
                    .get_or_insert_with(|| requested.elapsed().as_secs_f64() * 1000.);
                if !self.gallery.pending {
                    self.search_thumbnails_ready_ms =
                        Some(requested.elapsed().as_secs_f64() * 1000.);
                    self.search_requested_at = None;
                }
            }
        }
        let can_profile = self.ready
            && !self.scanning
            && !self.preparing
            && !self.searching
            && !self.working_project
            && !self.session.restore_pending
            && !self.ui_assets.loading
            && !self.room.loading
            && !self.character.loading;
        if can_profile
            && !self.gallery.pending
            && !self.rig_loading
            && !self.clip_loading
            && !self.session.loading
        {
            self.initial_ready_ms
                .get_or_insert_with(|| self.started.elapsed().as_secs_f64() * 1000.);
        }
        self.profile.frame(
            self.startup.profile_frames,
            can_profile && !self.gallery.pending,
            frame_started,
        );
        if self.profile.running(self.startup.profile_frames) {
            ui.ctx().request_repaint();
        }
        let ctx = ui.ctx();
        self.save_session(false);
        if startup_before.as_ref().is_some_and(|before| *before != self.diagnostic_pending()) {
            ctx.request_repaint();
        }
        self.capture_and_report(ctx);
        self.handle_close(ctx);
        if self.scanning
            || self.preparing
            || self.searching
            || self.working_project
            || self.rig_loading
            || self.clip_loading
            || self.query_changed.is_some()
            || self.session.loading
            || self.room.loading
            || self.character.loading
            || self.session.saving
            || self.session.dirty_at.is_some()
            || self.closing
        {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
        if self.playing && !self.workspace.visible && !ctx.input(|i| i.viewport().minimized == Some(true)) {
            // Use the display's own presentation cadence while animating.
            ctx.request_repaint();
        }
    }
}
impl Drop for Studio {
    fn drop(&mut self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.search_cancel.store(true, Ordering::Relaxed);
        self.preview_cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod restored_view_tests {
    use super::{ResourceSelection, SessionState, saved_whole_sim_view};

    #[test]
    fn a_saved_mode_is_independent_of_wardrobe_selection() {
        let mut state = SessionState {
            selection: Some(ResourceSelection::new(
                "034AEECB:00000000:0000000000000123",
                "synthetic.package",
            )),
            ..Default::default()
        };
        state
            .extra
            .insert("whole_sim_view".into(), serde_json::json!(true));
        assert_eq!(saved_whole_sim_view(&state, false), Some(true));
        assert_eq!(saved_whole_sim_view(&state, true), None);
        state
            .extra
            .insert("whole_sim_view".into(), serde_json::json!(false));
        assert_eq!(saved_whole_sim_view(&state, false), Some(false));
    }

    #[test]
    fn missing_or_untyped_modes_never_override_the_live_view() {
        let mut state = SessionState::default();
        assert_eq!(saved_whole_sim_view(&state, false), None);
        state
            .extra
            .insert("whole_sim_view".into(), serde_json::json!("true"));
        assert_eq!(saved_whole_sim_view(&state, false), None);
    }
}

#[cfg(test)]
mod persistence_path_tests {
    use super::same_provider_path;
    use std::path::Path;
    #[test]
    fn saved_browser_selection_does_not_replace_whole_sim_view() {
        let mut saved = super::SessionState::default();
        saved.extra.insert("whole_sim_view".into(), serde_json::json!(true));
        saved.selection = Some(super::ResourceSelection::new("034AEECB:00000000:0000000000000001", std::path::PathBuf::from("private.package")));
        assert!(super::Startup::default().whole_sim_mode(&saved));
        assert!(!super::Startup { selection_requested: true, ..Default::default() }.whole_sim_mode(&saved));
        assert!(super::Startup { selection_requested: true, sim_view: true, ..Default::default() }.whole_sim_mode(&saved));
        saved.extra.insert("whole_sim_view".into(), serde_json::json!(false));
        assert!(!super::Startup::default().whole_sim_mode(&saved));
    }

    #[test]
    #[cfg(windows)]
    fn canonical_windows_and_user_path_spellings_restore_the_same_provider() {
        assert!(same_provider_path(
            Path::new(r"C:\private\source.package"),
            Path::new(r"\\?\C:\private\source.package")
        ));
        assert!(same_provider_path(
            Path::new(r"\\server\share\source.package"),
            Path::new(r"\\?\UNC\server\share\source.package")
        ));
    }
    #[test]
    fn duplicate_basenames_in_distinct_directories_remain_distinct_providers() {
        let root = std::env::current_dir().unwrap();
        assert!(!same_provider_path(
            &root.join("first/source.package"),
            &root.join("second/source.package")
        ));
    }
}

#[cfg(test)]
mod draft_source_pin_tests {
    use super::draft_source_pins;
    use crate::library::SourcePin;

    fn pin(key: &str) -> SourcePin {
        SourcePin {
            key: key.into(),
            provider_path: format!("{key}.package").into(),
            ordinal: 0,
            index_sha256: "fixture index".into(),
            payload_sha256: "fixture payload".into(),
        }
    }

    #[test]
    fn current_scene_rechecks_only_its_own_mode_sources() {
        let wardrobe = serde_json::json!([pin("wardrobe")]);
        let live_character = [pin("whole-sim")];
        assert_eq!(
            draft_source_pins(true, false, Some(&wardrobe), Some(&live_character))[0].key,
            "wardrobe"
        );
        assert_eq!(
            draft_source_pins(true, true, Some(&wardrobe), Some(&live_character))[0].key,
            "whole-sim"
        );
    }

    #[test]
    fn missing_or_stale_scene_never_uses_other_mode_pins() {
        let wardrobe = serde_json::json!([pin("wardrobe")]);
        let live_character = [pin("whole-sim")];
        assert!(draft_source_pins(true, true, Some(&wardrobe), None).is_empty());
        assert!(draft_source_pins(true, false, None, Some(&live_character)).is_empty());
        assert!(
            draft_source_pins(
                true,
                false,
                Some(&serde_json::json!(false)),
                Some(&live_character)
            )
            .is_empty()
        );
        for whole_sim in [false, true] {
            assert!(
                draft_source_pins(false, whole_sim, Some(&wardrobe), Some(&live_character))
                    .is_empty()
            );
        }
    }
}
