# External CAS

A Rust-native Windows application for the complete Sims 4 Create-a-Sim
experience outside the game. The app owns the room, rendering, editing, posing
and animation; the game is a separate synchronization and verification boundary.

**Development build.** Everyday use and full fidelity remain under test.
The Windows launcher opens the native workspace after a release build.
See [launch options](docs/LAUNCHER.md) and the [delivery checklist](docs/DELIVERY_CHECKLIST.md).

## Editing and recovery

Open **Open-External-CAS.cmd** to start in the offline Library. Open individual
members or the whole household. Each draft has its own history, including
staged changes. **Copy fields** can move a single part, tattoo hue, preset
or body axis between compatible selections. **Quick Sync** compares both
versions with their shared baseline. Resolve conflicting rows before applying.

With a paired test installation, **Live → Game preview** shows the game and
can open the active Sim or the available household beside existing drafts.
Use **Live Mode → Choose Sim** for an individual household member. Opening a
draft leaves the game's selection alone. Leaving the preview releases the
stream. Returning verifies the game again unless you deliberately stopped it.

Live wardrobe writes are limited to verified equipped replacements and
supported color changes. The app checks the target before sending and
verifies the result before offering Undo. An older draft remains available
for review if the game has changed. Use the normal in-game save to keep an
accepted change.

When a verified appearance export accompanies a matching save copy, use
**Inspect verified forms → Branch appearance** to edit a separate copy of
one form. **Compare archived branch** reviews part and individual color
channel choices against their common base. Resolve each conflict before
applying. A branch never replaces the native save or live household.

See [household imports and form drafts](docs/FORM_WORKSPACE.md) for the
verified source requirements and command-line options.

The target is the actual installed CAS interface, assets, room, appearance and
behavior, with responsive large-library editing. Game fonts and resources are
read locally from an authorized installation; proprietary assets and creator
content are never bundled here. Source UI execution, complete material construction
and native behavior have separate acceptance gates. Improvements require actual
application measurements.

See the [wiki](https://github.com/Herbertofury/External-CAS/wiki),
[milestone](https://github.com/Herbertofury/External-CAS/milestone/1) and
[acceptance checklist](docs/ACCEPTANCE.md).

## Current implementation

- Native egui/wgpu app, Rust resource loading, original GEOM/textures and GPU
  skinning; actual installed CLIP previews with explicit unsupported controls.
- Persistent metadata/scoped indexed search, virtualized real thumbnails,
  source swatches, background cancellation and bounded thumbnail caching.
- Installed CAS fonts/atlases decoded in Rust and kept in memory; source
  symbol/display-list behavior remains under construction.
- Lossless native Tray project copies, revision-checked existing outfit-slot
  edits, undo/redo, verified recovery and pinned session restoration.
- Actual Sim appearance, installed resource priority, native outfit/rig/TONE
  assembly with source-reference deformation and explicit compatibility gates.
- Actual installed CAS room geometry/textures and decoded camera/light tuning.
  Whole-Sim viewing now applies the selected original orbital/FOV equations.
  Native Sim/world anchoring, clipping policy and full appearance remain open.
- Whole imported-Sim viewing, actual current CLIP18 CAS idle, native packed color
  editing, verified save/reopen and retained source receipts. Original files stay
  untouched. Reference materials are still an incomplete renderer boundary.
- Original shader loading in Rust and a native D3D11On12/wgpu sharing boundary;
  controlled original CAS shader execution independently checks the recovered math.
- Original-movie execution on a Rust worker sharing the app GPU, with installed
  fonts, source font remaps and literal locale strings. The explicit inspection
  path exposes remaining initialization and native-service failures.
- Monotonic real-draft UI snapshots, stale input/action refusal and actual
  Undo/Redo routing; source host libraries and static menu metadata are decoded
  with explicit source and context checks. Complete UI initialization remains open.
- Source-native vertex packing, sampler descriptors, compressed image operators,
  physique texture weights and light math have independent original-instruction
  comparisons. Complete source planes and actual frame selection remain open.
- Shared native/wgpu depth and exact prepared/unprepared clothing BC3 export,
  including real private texture samples. Full material assembly is still in progress.

Wardrobe selection still has a separate item inspection. Project → View full
Sim displays the assembled imported draft when an installed game source is
configured. Complete shader planes, direct manipulation, creation/genetics,
all CAS controls, room mirrors/transparency/shadows, Tray/game acceptance,
qualified synchronization and release packaging remain open. No end-to-end
or indistinguishable-appearance acceptance is claimed.

Original UI inspection additionally requires explicit `--source-ui-root MOVIE`,
`--source-ui-locale ll_cc` and `--source-ui-strings STRINGS_PACKAGE`, alongside
`--ui-assets`. It is a development compatibility path. It reports source VM,
host-service and lifecycle errors; complete original widget placement and
behavior are not yet qualified. Native game/creator resources stay local.

The source-linked [engine implementation map](docs/engine/ENGINE_CAS_IMPLEMENTATION_MAP.md)
and [shader contract](docs/engine/SIMSKIN_DX11_20261112.md) identify the concrete
remaining work and distinguish actual source evidence from unresolved behavior.

## Build and run

Windows, Rust 1.99.0, Cargo and the MSVC build toolchain are required.
The pinned interpreter dependency includes long upstream test paths. Windows
builds need Git long-path support and a short Cargo cache directory (for example
`C:\ec-cargo`); CI configures both explicitly. This cache is build data and is
not included in the portable application.

```powershell
pwsh -File scripts/build-native.ps1
.\target\debug\external-cas.exe
```

Choose installed packages/folders in Wardrobe, or read a Tray household into a
separate project in Sims. Original packages and Tray files are read-only.
Existing-slot edits create verified external recovery revisions before being
published in the editor. The app currently makes no changes to a running game.

To keep automatic editor data in a folder you choose, launch with
`--portable-root` and a dedicated app-owned folder (not the game's Mods, Tray or
Saves folder):

```powershell
.\target\debug\external-cas.exe --portable-root ".\ExternalCAS-data"
```

That folder holds `Session`, `Recovery`, and `Catalog` instead of using Windows
app data for those stores. Relative paths are resolved from the launch folder.
Repeat the option on subsequent launches. This mode does not move or import
existing data, and it does not turn original package, project or Tray references
into relocatable paths. Explicit imports, output files and source packages keep
the locations you select. Without this option, existing defaults and the
session-only `--session-root` remain unchanged. Do not combine the two options;
portable mode also takes precedence over the catalog-path environment override.

New recovery revisions created in portable mode reopen from that same
portable data folder even after you copy or move it. The editor verifies the
specific saved revision instead of opening a copy from the old location. Keep
`Session` and `Recovery` together. This does not retarget original package or
Tray paths. Older sessions with absolute recovery paths are unchanged: after
a move, use **Open a recovery revision** and select the revision in the new
`Recovery` folder. Use a build that supports portable recovery to reopen
new portable sessions automatically.

For double-click use, create an empty file named `ExternalCAS.portable` beside
`external-cas.exe` in its writable folder. A normal launch then uses the sibling
`ExternalCAS-data` folder regardless of where it was launched from. For the debug
build, for example:

```powershell
New-Item -ItemType File -Path .\target\debug\ExternalCAS.portable
```

The marker does not copy any existing state. Opening without that marker
returns to the previous default location without removing either data folder.
An explicit root option takes priority; unattended `--exit-on-ready` launches
do not use the marker. If using the marker, it must be an empty regular file,
not a folder or link.

Optional `--ui-assets "<game>\Data\Client\UI.package"` loads the installed CAS
fonts/atlases locally. No extracted resources are written or redistributed.
See [native component details](native/README.md) and
[profiling instructions](docs/PROFILING.md).

```powershell
cargo test --workspace --locked --jobs 2
```

Tests that require private installed inputs are opt-in and say so in their
component documentation. Default fixture tests are not real-game acceptance.

## Source and content boundaries

External CAS is separate from TD1/Apex, CAS-Helper and Sims4Foundry. The native
source was recovered and ported in an isolated checkout; this repository omits
unrelated Apex history, private evidence, Sim data and game/CC resources.

The combined application is GPL-3.0-or-later; individual component licenses and
upstream provenance remain applicable. See [LICENSE](LICENSE) and
[native notices](native/THIRD_PARTY_NOTICES.md). Do not publish private captures,
catalogs, extracted resources or source packages in issues or pull requests.

## Planned photo-to-Sim creation

Owner-requested 2026-11-19: select a face photo, full-body photo or both to propose an editable Sims 4 likeness, with optional extra views and manual correction. See the [source-backed technology shortlist, milestones and acceptance backlog](docs/PHOTO_TO_SIM_GOAL.md). Start with fitting verified Sims morph controls and suitable presets/sliders, skins, hair and outfits. Compare installed CC and optional mod-database recommendations with exact provenance, dependencies and compatibility uncertainty; ask for missing CC rather than downloading it automatically. Generic generated meshes are not game-ready Sims. Local-first portable data, consent, licensing, uncertainty and preservation are required. **Goal only, not implemented or game-accepted; existing full-CAS gates remain open.**
