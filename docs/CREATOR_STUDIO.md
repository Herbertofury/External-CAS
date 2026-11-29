# Creator Studio — owner requirement and implementation checkpoint
Recorded and advanced 2026-11-28. Canonical scope for External CAS. Native capture, media, music, review, household download, share-pack and explicit API publishing services are implemented in this development branch. Source-independent tests and an offscreen graphics probe do not close real installed-Sim fidelity, live account acceptance or release gates.

Use the [working CLI/native workflow](../native/creator/README.md), [verified technology review](CREATOR_STUDIO_RESEARCH.md), and [music/platform behavior](CREATOR_STUDIO_SHARING.md). The original scope below remains the acceptance target; optional targets are not advertised as shipped features.

## Product promise
Select one or more real Sims, choose a style and optionally music, click Generate Share Pack, then review and publish. Automatically cover **every stored outfit in every base and occult/alternate form**, including multiple slots in the same category, unknown category IDs, hybrids, disguises and unusual/custom looks. Never invent a form or silently skip one. Expose unavailable/generated/transformation-only forms as unresolved until independently qualified. Allow creator selection, but default to all. No game launch required for qualified external rendering. Preserve original Tray, CC, saves and existing draft/undo state.

### Deliverables for every look
- Clean full-body hero, front, three-quarter, profile, back, face portrait and transparent PNG cutout; optional details, contact sheets, creator cards and outfit/CC labels.
- Standing showcase: locked camera, selected pose or subtle verified looping idle; separate GIF and video.
- Full 360-degree turntable: entire Sim in frame, smooth complete revolution; separate GIF and video, configurable turntable direction/duration and background.
- Independent cinematic 3D pan from start to finish, with optional orbit/dolly/closeups, outfit cut markers, camera keyframes, lighting and tasteful transitions.
- Assemble a full Sim film with all outfit/form cuts in native order or creator order; include optional side-by-side normal/alternate comparisons and actual qualified transitions (never fabricate native occult transformations).
- All outputs independently selectable and regenerable; deliver per-look originals and share derivatives, plus a combined film, gallery cover, ordered collage, caption/tags and CC/requirements manifest.
- Still masters: lossless PNG (transparent when requested), default 3840x2160 or portrait equivalent with 4K/8K custom options, color-managed and consistent framing; higher resolution does not make low-resolution source textures more detailed.
- Video masters: 4K 60 fps configurable 24/30/60 fps, 10-bit archival candidate, lossless frame sequence or verified lossless master; social SDR MP4/H.264/AAC candidate, AV1/Opus WebM optional; GIFs separately quantized to best quality within selected platform budget; optional animated WebP/APNG. Never silently reduce master quality to satisfy upload limits. Exact aspect presets 16:9, 9:16, 1:1, 4:5; safe crops and manually editable framing. GIF has no audio.
- No viewport UI, artifacts, dropped frames, watermark unless opted in, or generated replacement appearance. Match native mesh, texture, rig, materials, skin, alpha, accessories, tattoos and occult differences. Unknowns and clipping/fidelity failures remain reviewable.

## Native integration and work graph
1. Use ProjectDraft::appearance and its exact native Sim/form/outfit indexes, category/slot, outfit ID and hashes. The read-only creator_capture planner added here emits the initial per-look job list, including unsupported/empty stored forms as warnings. Do not conflate this with a render engine. Add revision, source provider and renderer settings pins before executing; reparse and revalidate against current authoritative draft, never modify live game.
2. Reuse native/character, native/animation, native/room, native/material, native/render and native/app viewport. Build a separate offscreen target with the existing wgpu device/backend; don't migrate the pinned egui/wgpu stack or launch a second engine merely for media. Resolve a full CharacterPlan per look, keep source materials and native bones. Flag existing unqualified appearance, IK/events and material paths; no premium-ready badge until actual look fidelity is demonstrated.
3. Deterministic render clock: rational/integer frame and sample time; sample poses at absolute times, not wall clock; turntable frame i uses angle 2*pi*i/N for i=0..N-1 (no duplicated endpoint); verify seam and loop pose; use camera bounding boxes over animation, bounds margin, clipping checks, consistent light/exposure, shadows, alpha, antialiasing and color transforms. Use explicit alpha association and correct linear/sRGB conversions. Benchmark temporal accumulation/SSAA/MSAA against reference, preserve originals.
4. Render each standing/orbit/pan source once per quality/framing, fan out to GIF/video/animated image derivatives. Bounded staging-ring GPU readback, padded row removal, backpressure, no UI-thread work; cache immutable content-addressed frames with explicit size/eviction budgets and source/settings pins. Cancellation, crash recovery, resumable per-look graph and atomic exclusive writes; validate decoded results and checksum manifests before publishing. No background polling; event-driven completion.
5. Gallery and timeline: compact dark native egui, per-Sim/form/outfit filters, image comparison, video scrub with thumbnails, keyboard actions, batch approve/reject/regenerate, selective crop/framing, background/light/pose presets, editable sequence and audio tracks, beat markers, text overlay, trims/transitions/fades, undo and portable project storage. One click starts the job; review all outputs with real progress; user can edit generated captions, credits and cover. No duplicate app or hidden browser runtime for editing.
6. Audio: user-owned/local files plus licensed catalog search (Jamendo API, Freesound API, Free Music Archive, ccMixter, Incompetech; YouTube Audio Library/Pixabay/Mixkit as assisted discovery only until permitted API/access and track-specific license are verified). Preview, mood/genre/BPM filters, waveform, onset/beat grid, manual sync override, crossfades, gain, loudness and clipping guard, precise sample trim, audio/video duration checks. Track title, artist, source URL, license, attribution, permitted platforms and monetization/synchronization scope saved locally; do not treat free downloads as reusable or copy entire streaming catalogs. Silent export and platform-native licensed track handoff available.
7. Share Pack: machine-readable local manifest with look/output identities, checksums, render/codec settings, source revision, selected CC provenance, missing requirements and license/attribution. Include user-approved Tray download package and only redistributable CC; otherwise creator links and dependencies, not proprietary files. Separate safe per-platform export directories. Redact local paths, account IDs, private Sim data not needed for post; never upload private capture by default.
8. Publisher adapter: local export always works without accounts. Preview exact media/caption/tags/credits/platform account and obtain explicit publish action; supported OAuth/API where available, otherwise open platform compose/upload page and provide ready files/clipboard, never claim auto-upload when unsupported. Idempotent receipts, safe retry, rate limits, error states and actual remote post URL/readback. Per-platform live capability/limit detection or dated verified configuration (no invented universal limits). Support Tumblr, X, CurseForge, LoversLab, Mod The Sims first; Patreon, Boosty, Ko-fi, Discord, Reddit, Instagram, TikTok, YouTube Shorts, Bluesky, Mastodon as subsequent adapters. Respect each site's content rules and creator account permissions. No unattended posting; supported API publication requires a separate explicit action, and no live-account publication was performed in this checkpoint.

## Current source implementation and technology decisions

The refreshed [primary-source challenger review](CREATOR_STUDIO_RESEARCH.md)
records actual published crate APIs, dependencies and source identities, including
FilmCraft, OxideAV, rusty_h264, rav1e, gifski/imagequant, image-rs, zenwebp,
OxiPNG, vidr/containr/rav1r, Symphonia, Rubato, Rodio/CPAL and MP4 challengers.
Newest is a candidate, not proof of quality or interoperability. The actual
Cargo.lock and independent decode results decide this checkpoint's adoption.

| Boundary | Implemented source | Evidence / remaining gate |
| --- | --- | --- |
| Inventory | Every freshly parsed stored Sim/form/outfit; empty forms and unknown categories preserved; complete draft identity | Real parser fixtures; actual installed household matrix still required |
| Render | Existing native character preparation, skinning and wgpu viewport; windowless target, exact size, padded readback, transparent pixels and deterministic time | Actual offscreen software-driver probe; current full native material/room/animation gates remain open |
| Stills and motion | Seven PNG angles/cutouts; standing/orbit GIF and H.264/AAC MP4; cinematic cuts; combined per-Sim film; contact sheet; lossless PNG frames | Streaming format tests and independent FFmpeg decode oracle; real-Sim visual quality/Windows throughput not measured |
| Music | Local decode, trim, resample, loop, fade, sample-peak guard, waveform/onset suggestions, float WAVE masters and exact-duration AAC | Generated audio/readback tests; onset suggestions are not a qualified automatic beat grid |
| Recovery | Single-writer run, source/settings pins, verified resume, pending-write journal, per-frame receipts, selected regeneration and dependent-output invalidation | Interrupted publication/archive, corruption, cancellation and stale-review regression tests |
| Platform versions | Explicit Tumblr/X derivatives retain all frames, timing, edited audio and original masters; newly encoded versions receive their own review | Source-independent format/size/recovery tests; account-specific acceptance remains separate |
| Native controls | Shared-service GUI/CLI; Sim selection, settings, music, progress, native GIF/MP4 playback, review/reject/regenerate and share preparation | Actual offscreen app UI/layer/keyboard checks; populated Windows UI and physical audio-device acceptance still separate |
| Household download | Explicit entire-household native Tray ZIP with checksums and separate approval; optional public pack attachment | Independent structural fixtures and native parser readback; real-game import acceptance and reviewed CC packaging remain separate |
| Sharing | Approved media packs for all five sites; explicit Tumblr NPF/X v2 publishing and existing CurseForge project upload; token-reference profiles and durable operation receipts | Protocol/transport fixtures and CLI integration; authorized live account upload/readback remains required |

The software encoding/processing path is Rust. The existing native graphics and
optional audio and Windows HTTPS interfaces still call operating-system/driver services. No product
FFmpeg/Node/Python/Blender/browser runtime is introduced. External reference tools
are permitted only as independent development validators.

Lossless source frames stay separate from reduced-palette GIF and 4:2:0 H.264.
The default studio uses 8K portrait stills and 4K60 portrait video; all dimensions
and formats are explicit settings. The current renderer is RGBA8/sRGB; this is
not a 10-bit/HDR renderer or a guarantee that source textures contain 8K detail.
AV1, animated WebP/APNG, configurable lights/backgrounds, arbitrary camera
keyframes, timeline rearrangement, side-by-side form layouts, automatic beat-cut
alignment, licensed catalog browsing and redistributable CC packaging remain
additional work. They are not implied by the implemented automatic capture set.

## Implementation acceptance backlog (do not check off based on source only)
- Required Windows source gate: locked workspace fixture tests, native build, actual console workflows and publication-boundary check on each exact revision. The complete capture/media baseline `77b03bc30fe687d0ca494b06f9d5fae1c4dfb018` passed run `46219271980`; final publication/download/delivery results are recorded by the PR checks and durable validation receipt, not inherited from that baseline.
- [x] Implement the shared revision-checked capture service and native/CLI command surface. Source/fixture and offscreen tests are documented separately from real-Sim acceptance. Working commands: inventory, defaults, plan, capture, resume, inspect, verify, review, regenerate, delivery, download, share, publish-profile, publish-preview, publish, platforms, music and doctor.
- [ ] Test actual installed Sims: all stored outfits across categories/slots, multiple occult forms and hybrid/unknown/missing form cases; compare exact native identity and whole-Sim appearance to installed game/reference. Include different ages/species/body shapes and CC/accessories. Do not touch reserved Apex sessions.
- [ ] Qualify deterministic standing, orbit and cinematic master render; full silhouette throughout, no seam duplicate, no clipped outfits, independent frame/decode checks; transparent PNG/alpha and color/lighting tests.
- [ ] Benchmark real clips on Windows GPU/CPU, compare candidate implementations at matched dimensions/fps/bit depth/palette/quality and independently decode; measure end-to-end throughput, p95 UI response, VRAM/RAM, bytes, flicker, PSNR/SSIM or perceptual scores, A/V drift, startup and interruption recovery. No quality downgrade disguised as speed.
- [x] Implement shared gallery/playback, music editing, automatic combined films, cancellation/resume, selective media regeneration, crash recovery and portable source snapshots; exercise source-independent workflow tests and actual offscreen empty-state UI.
- [ ] Qualify populated real-Sim review, downloaded-household game import and Windows audio playback; complete editable multitrack timelines, beat-aligned editing, custom shot/light/pose controls and reviewed redistributable CC packaging.
- [ ] Verify platform presets with real approved accounts and documented upload/readback where authorized; fallback assistant export for unsupported targets. Do not claim upload from link opening. No automatic publication tests with private Sims.
- [ ] Record actual Windows/native/game evidence separately, license/provenance and portable package, release audit and live Wiki parity before accepted release.

## Continuity

Canonical branch: `creator-studio-foundation-20261128`, pull request
[#46](https://github.com/Herbertofury/External-CAS/pull/46). Base main is
`dab9256664aa6158350cf3ff7139d359d6323c9e`; the initial planner commit was
`8fc4cf0cfafee8a2b7450344150a707410fba56f`. Its Windows workflow run
`46211367880` succeeded. That historical result does not validate later changes.

The current pass recovered the actual branch, installed the pinned Rust 1.99
compiler in its isolated execution environment, and implemented the services
rather than leaving a research-only checkpoint. The source-independent suite,
independent media decoder test and offscreen software-driver probe have been
exercised; exact final counts/CI lineage belong in the checkpoint receipt.

The live [Creator Studio Wiki](https://github.com/Herbertofury/External-CAS/wiki/Creator-Studio)
now records implementation, commands, research and open gates. Its Home,
navigation and Development Status links were published and read back on this pass.

No original Sims, game packages, creator CC, account credentials, private source
receipts or generated private captures belong in the public repository. The
available environment is Linux and has no authorized installed game/CC/Sim
fixture for this task. Windows CI, actual Windows native operation, real selected
Sim/occult appearance comparisons, account upload/readback and packaged-release
acceptance must remain distinct. The Foundry runbook was read from its actual
wiki checkout; the active Apex session remains untouched.
