# Creator Studio implementation evidence

Recorded 28 November 2026 for the implementation on
[PR #46](https://github.com/Herbertofury/External-CAS/pull/46). This separates
executed source/media checks from installed-Sim, account and release acceptance.
The PR records the final source revision and its exact hosted Windows workflow.

## Executed source-independent checks

The frozen follow-up source passed **39 Creator service tests** on Linux with
the repository's pinned Rust 1.99.0: 17 unit, eight capture workflow, four media,
two native preview and eight recovery tests. Four integration checks are
explicitly optional in the normal invocation because they need an actual
console executable or independent decoder. Their explicit invocations are
separate evidence, not silently counted as normal-suite passes.

The Tray crate's existing source-independent suite also passed 33 tests during
this implementation. Tests use independently authored small native-format
fixtures and generated pixels/audio, never copied private Sims or game assets.

| Boundary | Observed result |
| --- | --- |
| Native inventory | Three distinct stored looks across base/alternate forms, multiple slots, an unknown category and an empty form remain identifiable; original Tray bytes remain unchanged |
| Complete capture | The three-look fixture produces 47 manifest artifacts and 36 separately verified PNG master frames; all seven still views and required motion filenames are checked |
| Resume | Completed runs render zero additional source frames; cancellation retains verified work for resume |
| Recovery | Pending publication and regeneration journals recover matching bytes; altered output, receipt and master bytes are rejected with prior evidence preserved |
| Regeneration | Old media and its decisions are archived; current approval resets; a hero invalidates its contact sheet and a cinematic cut invalidates its film |
| Music cache | Three distinct durations share exactly three WAVE masters and three edit receipts; sample counts, 44.1-to-48 kHz resampling, trim, fades, waveform, credits and original source bytes are checked |
| Partial music recovery | A WAVE published before its edit receipt is recovered without source renders; the existing WAVE stays unchanged. Valid but different retained PCM is refused before a new receipt or movie can disagree with it |
| Independent GIF geometry | Portrait GIFs alongside landscape videos and GIFs larger than their video request their own native render size. Decoded pixel gradients establish that the output was not stretched or upscaled from the smaller video |
| Approval boundary | Even an approved soundtrack WAVE or an internal receipt disguised as a valid PNG cannot enter a public media pack; rejection happens before creating the destination |
| Portable snapshot | A real fixture project reopens after its enclosing capture bundle is renamed, without rewriting the plan or original source; unsafe relative source references are refused |
| Legacy plans | Omitted default music trim-end/budget fields retain their original immutable plan fingerprint |

## Actual console and native application checks

Both the native GUI and console executable were built on the Linux diagnostic
host with `--features eframe/x11`. The supported product target remains Windows.
The actual console exercised inventory, settings, planning, inspect, verify,
platform reports and GPU diagnostics. A separate real-console sharing check
approves all artifacts in a synthetic musical capture and exports exactly ten
current MP4s, excluding private audio caches and receipts while preserving credits.

The renderer's optional GPU test exercises the actual `HeadlessRenderer`, not a
second graphics implementation. It checks an odd-width 67 × 41 target, padded
readback, exact dimensions, opaque/transparent output, deterministic repetition,
changed yaw and cancellation. The executed host uses an explicitly identified
Linux software graphics adapter; this is not Windows hardware proof.

The optional UI diagnostic instantiates the real `Studio` through eframe's
documented headless test constructors and executes `App::ui` with an actual wgpu
render target. It checks Creator title/body layer hit tests and in-process
Ctrl+Shift+C close/reopen, then captures a settled 1440 × 900 frame. This exposed
CAS foreground badges painting over the Creator window. The window-order fix
passed the layer assertions and visual review. The receipt identifies an empty
state, CPU Vulkan and `native_sim_acceptance: false`.

An attempted isolated Xvfb display was refused by the execution sandbox before
the app launched. The subsequent in-process UI check needs no display, socket
listener, active user desktop, session worker or user source. It does not claim
successful native-window launch or physical input/audio-device qualification.

## Independent media interoperability

The opt-in FFmpeg/ffprobe oracle independently decoded actual Rust-generated
H.264/AAC MP4 files. FFmpeg is a development validator only; the product does
not invoke it. The oracle checks decoded moving-image content as well as metadata.

| Fixture | Display geometry | Video count | Presentation duration | Edited audio frames/channel |
| --- | --- | ---: | ---: | ---: |
| 60/1 fps | 34 × 18 | 60 | 1.000000000 s | 48,000 |
| 60,000/1,001 fps | 34 × 18 | 6 | 0.100100000 s | 4,805 |

The input audio pulse spans samples 1,200–1,249; the decoded peak is sample 1,228,
confirming removal of AAC priming. Raw PCM extraction can return padding in the
final 1,024-sample transform frame; the MP4 presentation edit clips its endpoint.
BT.709 color metadata and full/limited range are checked independently.

A separate default-resolution check encoded and independently decoded one
nonuniform **2160 × 3840** QP 14 frame at declared 60/1 fps, Main profile, level
5.2 and BT.709. Output was 560,053 bytes; encoding took 4.796 seconds in an
unoptimized Linux test build, 5.08 seconds for the full check. This establishes
geometry and interoperability, not sustained 4K/60 throughput or real-Sim quality.

## Reproducible gates

```text
cargo test -p external-cas-creator --locked
cargo test -p external-cas-tray --locked
cargo test --workspace --locked --jobs 2
cargo build -p external-cas --locked --jobs 2
cargo test -p external-cas-creator --test media independent_media_decode_oracle --locked -- --ignored --nocapture
```

The Windows workflow additionally executes the built `external-cas-cli.exe`
for defaults, platform capabilities, codec diagnostics and help. A prior run's
success never substitutes for the changed head's result. See the PR checks for
the exact revision, test/build status and publication-boundary result.

Native optional tests are named
`actual_offscreen_gpu_readback_is_exact_and_deterministic` and
`actual_creator_ui_renders_offscreen_and_keyboard_toggle_works`.
The CLI fixture checks take the actual executable path through
`EXTERNAL_CAS_CLI`. The UI diagnostic can retain its PNG and JSON receipt through
`EXTERNAL_CAS_UI_PROOF`.

The first hosted Windows implementation run compiled the application and reached
the tests, then exposed a capture-path failure: Windows canonical paths contain
an extended-length drive prefix before a separate root separator. The component
guard inspected that incomplete prefix as a filesystem path. The repair waits
for the complete root, reports the path on inspection errors and matches the
existing project policy for Windows reparse points/junctions. Windows-only
regressions cover ordinary/verbatim roots and junction refusal before any capture
writes. The failed run is retained as evidence; the repaired revision requires
its own successful Windows check.

## Remaining work and acceptance

The automatic capture/media pipeline, native review/music controls, recovery
and CLI are implemented. These remaining boundaries are explicit:

- Actual installed Sim/CC fidelity across ages, species, physiques, hair,
  materials and occult/hybrid forms, including source room, rigs, original idle,
  unsupported animation controls, events and IK. Current captures require an
  explicit unqualified-preview choice.
- Populated Windows interaction, physical audio output and A/V latency,
  optimized end-to-end throughput, large capture memory/disk behavior and
  comparative subjective GIF/video quality.
- Authenticated posting clients and account-authorized upload/readback. Current
  sharing makes reviewed public-media packs and site handoffs for the five
  requested destinations; it does not report a remote post.
- Downloadable Sim/Tray archive preparation and reviewed CC inclusion/linking.
  Media packs do not imply redistribution of installed CC or original music.
- Advanced multitrack editing, custom shot/light/background/pose controls, text
  overlays, corrected beat editing, optional delivery codecs and licensed music
  catalog browsing.
- The project's licensing, clean-machine packaging, native/game regression and
  release gates. No qualified installer, release or merge is inferred here.

The live [Creator Studio Wiki](https://github.com/Herbertofury/External-CAS/wiki/Creator-Studio),
its Home/navigation and Development Status entries were published and independently
read back from the Wiki Git repository. Source remains in the existing project;
this task does not replace External CAS with a separate editor.
