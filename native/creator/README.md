# Creator Studio services

Native Rust capture planning, deterministic camera timelines, PNG/GIF/H.264/AAC
encoding, local music edits, resumable capture, exact-file review, household
downloads and explicit API publishing. The GUI and `external-cas-cli` use these same services. No FFmpeg, Node,
Python, Blender, game process or network account is required by the export engine.
The app renderer still needs the selected installed game/CC resources and a
supported graphics adapter to render a real Sim.

This is development source. Passing structural/media tests does not qualify
the existing full-Sim materials, every original animation behavior, actual
Windows/game appearance, upload accounts or a distributable release.

## The complete output contract

For each selected Sim, the freshly parsed household inventory preserves every
stored base and alternate-form outfit, original category, outfit slot and
unknown form/category value. Empty stored forms remain explicit inventory
records; generated runtime forms are not invented.

Each look receives hero, front, three-quarter, side, back, portrait and
transparent PNGs; standing and full-orbit GIFs and MP4s; an independent cinematic
portrait-to-full-body pan MP4; and optional lossless PNG motion masters. Each Sim
also receives a contact sheet and a combined film with linear-light dissolves.
An imported soundtrack has exact-duration float WAVE masters and edit receipts,
and is encoded to AAC in the MP4s. GIF cannot carry music.

Defaults are explicit: 4320×7680 stills, 2160×3840 video at 60 fps, 720×1280 GIF
at 25 fps, H.264 constant QP 14, imagequant quality 100 and retained lossless
frame masters. GIF and H.264 are delivery derivatives. These defaults are not a
measured universal best-quality or real-time-performance claim. All dimensions,
rates, durations, output families and master retention can be changed before
the immutable plan is created. The app does not silently reduce quality.

The CLI reports an uncompressed frame-size estimate; the native screen shows
the same scale before generating. Large masters can require substantial disk
space. A disk error retains already published files and source snapshots.

## Console usage

The Windows build produces a genuine console executable, `external-cas-cli.exe`,
alongside `external-cas.exe`. The GUI binary also accepts `creator` commands,
but the console executable is the reliable choice for redirected output and
automation. No GUI/GPU initializes for metadata-only commands.

```powershell
# Inspect the actual household's stored outfits/forms.
external-cas-cli inventory --project 'D:\CAS\MyProject'

# Review/edit settings without a renderer.
external-cas-cli defaults > 'D:\CAS\creator-settings.json'

# Create a new immutable plan and run folder. --sim is optional and repeatable.
external-cas-cli plan --project 'D:\CAS\MyProject' `
  --game-root 'D:\Games\The Sims 4' --assets 'D:\SimsUser\Mods' `
  --run 'D:\Captures\MySim-01' --config 'D:\CAS\creator-settings.json' `
  --music 'D:\Music\SelectedTrack.flac' --music-loop `
  --music-start-ms 15000 --music-end-ms 45000 --music-memory-mib 512 `
  --music-title 'Track title' --music-artist 'Artist' --music-license 'License reference' `
  --allow-preview

# Windowless native rendering; Ctrl-C stops at the next safe step.
external-cas-cli capture --run 'D:\Captures\MySim-01' --json-progress
external-cas-cli resume --run 'D:\Captures\MySim-01'
external-cas-cli verify --run 'D:\Captures\MySim-01'
external-cas-cli inspect --run 'D:\Captures\MySim-01'

# Use the exact relative filename returned by inspect.
external-cas-cli review --run 'D:\Captures\MySim-01' `
  --artifact 'sim-0000000012345678/base/category-0-slot-0-outfit-0/hero.png' --approve

external-cas-cli share --run 'D:\Captures\MySim-01' --platform tumblr `
  --out 'D:\SharePacks\MySim-Tumblr-01' --title 'My Sim' --caption 'Creator-authored caption'

# Current platform capability reports; no remote post is sent.
external-cas-cli platforms
external-cas-cli doctor --gpu
```

`--allow-preview` is an explicit decision to capture the current unqualified
native appearance. Without it, unresolved source renderer qualification gates
block capture and remain visible in the private look receipts. It does not
turn a missing resource, invalid animation, changed source or failed export
into success. A qualified renderer can pass the same service without that flag.

The canonical planned source is unchanged on resume. Changed draft bytes,
resolved resource pins, music, settings or emitted files require attention; the
application will not silently mix old and new looks. Make a fresh plan for new
source revisions or quality/timing choices.

Options are scoped to their commands: passing a quality or timing option to
`resume` is an error, not an ignored request to change an existing plan. The
music trim end is optional; the working-memory budget is explicit and defaults
to 512 MiB. Long sources or edits that exceed it are refused without silently
truncating the selected music. Use a shorter source range or a larger budget
when making the plan. The standalone `music` command uses the same edit service.

## Native workflow

Open **Creator Studio** from the native navigation or press **Ctrl+Shift+C**.
Choose Sims, capture settings, a local music track and a new output folder.
Generation saves an isolated current draft revision, then starts the same
finite capture service as the CLI. Closing the studio hides its controls;
Cancel and app shutdown stop work at a safe boundary. Reopen a run to resume,
inspect failures, preview captures, approve/reject or regenerate selected media.

GIF and MP4 review has native play/pause/seek/loop controls. Windows music
audition plays the actual edited PCM; movie review uses the verified cached
soundtrack. Paused or hidden playback does not schedule a frame timer. A run
restores its music controls when opened; reviewing an existing run does not
discard edits being prepared for a future capture.

The GUI saves `source-project` beside `capture` inside the chosen new bundle.
Move the outer bundle to relocate that snapshot and its run together. Explicit
game/CC roots and the original selected music retain their recorded paths and
hashes. A changed source still requires a new plan.

Review decisions refer to the exact file checksum. Regeneration archives old
files and their review decisions, resets new outputs to Pending, and invalidates
dependent contact sheets/films. Current approved media alone can enter a new
share pack. Capture plans, private source snapshots, package paths and original
CC are never collected into that media pack.

Only current image, GIF and video outputs are shareable. Soundtrack masters,
edit receipts and frame indices remain private even if approved for internal
review. A new capture is required to change soundtrack masters or source
settings. Sharing prepares reviewed files and site handoffs. Tumblr, X and
existing CurseForge projects also support a separate explicit Publish action
through their documented APIs. Live account acceptance remains a separate gate;
neither making a pack nor uploading a file implies a public post.

## Household download and publication

### Platform-sized versions

Keep the premium captures as originals, then select the media and choose
**Prepare platform versions** for Tumblr or X. The shared delivery service
keeps every frame, exact timing and the edited soundtrack, while fitting the
selected platform's dimensions and byte budget. It reuses verified lossless
frames where applicable and otherwise decodes the verified export. It does not
launch a game or external converter. Unsupported frame-count, frame-rate or
duration limits are reported explicitly instead of cutting the clip.

Already compatible originals retain their current review. Newly encoded files
are separate Pending artifacts with their actual dimensions and sizes visible;
review those exact files before preparing a public pack. PNG/GIF size fitting
reduces derivative dimensions, and any padding is explicit in the receipt.
Originals remain at their requested quality. Regenerating an original archives
its dependent platform versions and their prior approvals too.

```powershell
external-cas-cli delivery --run 'D:\Captures\MySim-01' --platform x `
  --artifact '<relative filename from inspect>' --json-progress
# Review the resulting artifact paths, then use review --approve and share.
```

The profile applies to individual attachments. X still requires a post selection
of up to four still images, one GIF or one video; a complete multi-outfit gallery
cannot be silently squeezed into one post. Captions and credits are never
truncated. Platform account entitlements and final processing remain authoritative.

### Entire-household ZIP

The household download contains the **entire saved household**, including Sims
not selected for capture. Native Tray files are copied without edits; unsupported
data and existing appearance remain intact. The ZIP contains native Tray files
only. Public installation notes and member checksums accompany it in the share
pack, outside the archive. CC packages, music, source-project manifests and
capture paths are excluded. Required CC must be obtained separately. A ZIP is first Pending
and requires its own approval before attachment or upload.

```powershell
external-cas-cli download --run 'D:\Captures\MySim-01' --entire-household
external-cas-cli review --run 'D:\Captures\MySim-01' `
  --artifact 'downloads/entire-household-tray.zip' --approve
external-cas-cli share --run 'D:\Captures\MySim-01' --platform tumblr `
  --out 'D:\SharePacks\MySim-Tumblr-02' --include-household `
  --title 'My Sim' --caption 'Creator-authored caption'

# Fill the named destination in this template; the file contains a token
# environment-variable reference, never a token. Keep it outside public packs.
external-cas-cli publish-profile --platform tumblr > 'D:\CAS\tumblr-profile.json'
external-cas-cli publish-preview --run 'D:\Captures\MySim-01' `
  --pack 'D:\SharePacks\MySim-Tumblr-02' --profile 'D:\CAS\tumblr-profile.json'

# After reviewing the exact preview and configuring the authorized token,
# substitute the fingerprint emitted above. This is the live network action.
external-cas-cli publish --run 'D:\Captures\MySim-01' `
  --pack 'D:\SharePacks\MySim-Tumblr-02' --profile 'D:\CAS\tumblr-profile.json' `
  --fingerprint '<reviewed preview SHA256>' --confirm
```

Profiles contain a Tumblr short blog name, an expected numeric X account ID,
or an existing CurseForge project ID with game-version IDs and release type.
The only credential references are `EXTERNAL_CAS_TUMBLR_TOKEN`,
`EXTERNAL_CAS_X_TOKEN` and `EXTERNAL_CAS_CURSEFORGE_TOKEN`. Tokens must already be
authorized for the selected service. Account registration, OAuth consent and
automatic token renewal are not performed by this checkpoint.

Publication rechecks the current Approved files and exact preview fingerprint,
then snapshots their bytes before upload. Native Windows HTTPS uses WinHTTP
through Rust bindings; no command-line HTTP helper, browser engine or C codec
is added. Other hosts can create and review packs but have no live transport.
Finite streaming uploads support cancellation. Private journals record intent,
remote IDs and actual outcome. Confirmed operations are not sent twice;
ambiguous operations remain Uncertain and need remote reconciliation. CLI
success requires `complete: true`; partial uploads do not return success.

Tumblr and X post the reviewed media, not the ZIP. CurseForge uploads the
separately approved household ZIP to the selected existing project; approval
and public availability still depend on the service. LoversLab and Mod The Sims
retain the complete reviewed files, caption and optional household ZIP for their
guided upload workflows. No supported public posting API has been verified for
those two sites.

## Module ownership and invariants

| Module | Responsibility |
| --- | --- |
| `model` | Versioned source identity, all-look inventory, immutable settings and estimates |
| `timeline` | Rational frame time, orbit/pan cameras, still angles, scaling and linear-light dissolves |
| `run` | Finite jobs, source checks, exact per-look/film media and lossless frame reuse |
| `media` | Streaming PNG/GIF/H.264/AAC/MP4; explicit color, alpha, geometry and time |
| `audio` | Local decode, trim, resample, loop, fade, sample-peak guard and waveform/onset suggestions |
| `preview` | Bounded native GIF/H.264 playback with exact timestamps, seeking and verified source identity |
| `delivery` | Explicit platform-sized PNG/GIF/MP4 versions, original frame/time/audio preservation, new review and dependent invalidation |
| `store` | Single-writer lock, atomic publication, crash journal, hashes and review/history |
| `share` | Current approval checks, public-only packs, credits and truthful platform handoff |
| `download` | Explicit entire-household native Tray ZIP, parser/hash readback, separate approval and public attachment |
| `publish` | Token-reference profiles, exact destination/content preview, official API requests, finite transport and durable outcome journals |

The renderer adapter lives in `native/app/src/creator_render.rs` and reuses the
app's actual native character preparation, skin binding and viewport. It does
not launch a second engine or synthesize a substitute body. Its `doctor` test
geometry is explicitly labeled synthetic and cannot count as a captured Sim.

Lossless frames have individual sidecars. A completed sequence has a compact
index; the main run manifest is not rewritten with every earlier frame on each
frame boundary. Verification hashes every named master, not just its index.
Partially encoded movies remain staging files; completed media are published
only after the encoder's exact frame-count check and finalization succeed.

## Validation

```text
cargo test -p external-cas-tray --locked
cargo test -p external-cas-creator --locked
cargo test --workspace --locked --jobs 2
cargo build -p external-cas --locked --jobs 2
```

The first two commands can exercise the source-independent Rust services on
Linux; the complete workspace's supported build target is Windows. The optional
independent media decoder test uses installed FFmpeg/ffprobe **as test oracles
only**, never as product encoders or runtime dependencies:

```text
cargo test -p external-cas-creator --test media independent_media_decode_oracle --locked -- --ignored --nocapture
```

See [technology decisions](../../docs/CREATOR_STUDIO_RESEARCH.md),
[executed validation](../../docs/CREATOR_STUDIO_VALIDATION.md),
[music/sharing behavior](../../docs/CREATOR_STUDIO_SHARING.md) and
[the original goal/acceptance checklist](../../docs/CREATOR_STUDIO.md).
