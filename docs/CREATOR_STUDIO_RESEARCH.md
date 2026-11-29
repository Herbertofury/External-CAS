# Creator Studio: Rust media decisions

Reviewed 2026-11-28. These are adoption decisions and reproducible checks, not a
claim that any library is universally best or that complete Sim appearance is
qualified. The application must keep the source-renderer acceptance boundary.

## What the implementation uses

The capture worker supplies deterministic, ordered sRGB RGBA frames directly to
Rust encoders. It does not record the editor screen or invoke a video converter.
PNG masters, GIF derivatives and MP4 derivatives have separate sizes chosen in
the capture settings. Export never silently lowers a requested resolution.

| Boundary | Selected implementation | Reason and remaining qualification |
| --- | --- | --- |
| Lossless RGBA stills/masters | [`png` 0.18.1](https://github.com/image-rs/image-png) | Established pure Rust encoder, exact alpha, explicit sRGB tag. High compression changes file size, not pixels. No palette reduction of masters. |
| GIF quantization | [`imagequant` 4.4.1](https://github.com/ImageOptim/libimagequant) | Version 4 is implemented in Rust. High-effort palette selection and dithering; GPL-3.0-or-later fits the application's existing license. |
| GIF container/LZW | [`gif` 0.14.2](https://github.com/image-rs/image-gif) | Rust streaming writer with local frame palettes and infinite-loop extension. Frame boundaries use cumulative rational-to-centisecond rounding, avoiding accumulating per-frame rounding error. |
| H.264 delivery encoder | [`oxideav-h264` 0.1.12](https://github.com/OxideAV/oxideav-h264) | Actual CAVLC/CABAC software encoder, configurable QP and GOP, and AVCC output. The published version requires macroblock alignment; our adapter edge-pads coded pictures and writes a validated SPS display crop, preserving every requested source pixel. The selected Main/CABAC path is frame-at-a-time, without B-frame lookahead. Candidate quality and speed still need a real-Sim corpus comparison. |
| AAC soundtrack encoder | [`oxideav-aac` 0.1.7](https://github.com/OxideAV/oxideav-aac) | Real pure Rust AAC-LC streaming encoder, used with stereo PCM. The MP4 edit removes the documented 1024-sample priming delay and clips padding to the movie duration. |
| MP4 packaging | [`mp4` 0.14.0](https://github.com/alfg/mp4-rust) | Configurable integer track/movie timescales, streaming media chunks, no codec dependency. Finalization rewrites only the terminal movie metadata for AAC edits and explicit BT.709 colour metadata. |
| Music import | [`Symphonia` 0.6.1](https://github.com/pdeljanov/Symphonia) | Pure Rust audio decode, demux and metadata. It is not an audio encoder. Source errors remain errors; no replacement with silence. |
| Resampling | [`Rubato` 5.1.0](https://github.com/HEnquist/rubato) and [`audioadapter-buffers` 5.1.0](https://github.com/HEnquist/audioadapter-rs) | Chunk-based fixed-ratio FFT resampling for offline edits. Tracks are mixed at an exact sample count. Delay is removed explicitly. |
| Audio master | [`hound` 3.5.1](https://github.com/ruuda/hound) | Pure Rust float WAV output before lossy AAC, retaining the edited PCM. |

Codec licenses are MIT, except the GIF quantizer's GPL-3.0-or-later and the
image-rs MIT/Apache alternatives; Symphonia is MPL-2.0. Corresponding upstream
notices still apply. This is a source dependency assessment, not the product's
finished distribution audit.

Published source identities inspected for the media codecs:

- `oxideav-h264` 0.1.12: `b95666e12cc205e4af6f953dc51bc3bb0814f4c0`.
- `oxideav-aac` 0.1.7: `7dcb2f4a9e6f7ccfa6b199342aeb95861dc57885`.
- `mp4` 0.14.0: `18f1718b70955e2982f81b9827aa396b533c4fbc`.

These are the published crates' `.cargo_vcs_info.json` identities. Cargo.lock
pins the actual registry checksums and transitive dependency versions.

## Concrete findings that changed the design

**Integer time is required throughout.** At 60 fps, rounding each frame to 16 ms
shortens a one-second clip to 960 ms. The inspected OxideAV MP4 0.0.11 muxer uses a
fixed 1000-tick video timescale and floors explicit durations. It also buffers
all media bytes for its `faststart` mode. We therefore kept its codec libraries
and selected a different muxer. See its [muxer source](https://github.com/OxideAV/oxideav-mp4/blob/master/src/muxer.rs)
and [options](https://github.com/OxideAV/oxideav-mp4/blob/master/src/options.rs).
The application uses `fps.numerator` as the video timescale and
`fps.denominator` as every frame duration. When music is present, the movie
timescale is the checked least common multiple of the video and audio rates.

**Codec option names must describe their actual behavior.** OxideAV's chosen
mode is constant QP. Calling it CRF would imply a different rate-control model.
Video QP 14 is an explicit high-quality starting preset, not a measured universal
optimum. The lossless frame masters remain independent of H.264's 4:2:0 chroma
subsampling.

**Level signalling must include frame rate.** The published encoder selects its
SPS level from picture area alone. That would understate the default 4K/60 fps
capture's processing rate. Finalization now chooses the level from the coded
geometry, exact frame rate, reference-picture demand and observed coded-buffer
demand. Fixed integer counters simulate each candidate level's bitrate drain
and coded-picture buffer across the actual access-unit sizes. A large IDR can
use its declared buffer without being mislabelled as a sustained bitrate. This
does not add HRD timing SEI or claim a complete conformance certification. The
SPS and AVCC level agree.
4K/60 needs at least level 5.2; 8K/60 needs at least 6.1. Requests or actual peaks
beyond level 6.2 fail explicitly; the writer never changes QP or drops frames to
fit a level. Limits follow [ITU-T H.264 Annex A, Table A-1](https://www.itu.int/rec/dologin_pub.asp?id=T-REC-H.264-202408-I!!PDF-E&lang=e&type=items).

**Published code and live repository code can disagree.** The live H.264 README
and main branch describe even-dimension input with built-in crop handling, but
the published `oxideav-h264` 0.1.12 package rejects a 34×18 input as not aligned
to 16 pixels. This was found by executing the actual published API. The adapter
now encodes a 48×32 edge-extended picture, then writes the standard progressive
4:2:0 SPS display crop back to 34×18. No source pixels are resized or removed.
The MP4 sample-entry dimensions also stay at 34×18. The patch validates the
generated SPS before and after editing and rejects unexpected profile/syntax
instead of guessing. Odd dimensions are explicitly refused for this 4:2:0
delivery path; PNG masters remain unrestricted. See the [published encoder
source](https://github.com/OxideAV/oxideav-h264/blob/b95666e12cc205e4af6f953dc51bc3bb0814f4c0/src/encoder/sps.rs).

**Colour conversion is part of fidelity.** Renderer output is sRGB. The video
path converts sRGB's transfer function to BT.709 before computing BT.709 YUV.
It explicitly writes limited/full range, primaries, transfer and matrix as an
`nclx` sample-entry colour box. PNG retains its sRGB tag. Video alpha is refused;
the renderer must produce an opaque background. GIF partial alpha is also
refused rather than silently cutting off an antialiased edge.

**Format support is not the same as production maturity.** OxideAV has substantial
published encode/decode code and conformance checks, but its package summary
still says “no decode/encode functionality yet”. We inspected actual encoder
source and published package APIs instead of relying on that stale summary or
the breadth of the main project README. Independent decode tests are required
for the precise output mode selected here.

## Challengers reviewed

| Project | Useful learning or potential adoption | Why it is not the default in this checkpoint |
| --- | --- | --- |
| [FilmCraft](https://github.com/storytold/filmcraft) | Engine-first command dispatch, rational timeline time, immutable project snapshots, headless CLI/JSON/MCP, own Rust H.264/AAC and containers. [Architecture](https://github.com/storytold/filmcraft/blob/main/docs/architecture.md). | Upstream explicitly calls it alpha and notes less testing on Windows/Linux. Importing a whole NLE would duplicate the existing native app and bring a large workspace. Reuse service-boundary ideas and compare codec behavior on the same workload. |
| [rusty_h264](https://github.com/Remade-With-Rust/rusty_h264) | Focused permissive H.264 encoder/decoder, simple frame API, CABAC/P pictures, independent-reference conformance and documented benchmarking. | Strong alternative for a codec comparison. Current/readme/published docs disagree about the old `asm` feature's implementation; live manifests must be checked. No codec-quality advantage over the selected encoder is claimed without tests. |
| [rav1e](https://github.com/xiph/rav1e) | Established AV1 software encoder; high bit depth, 4:2:0/4:2:2/4:4:4 and quality/speed controls. | Valuable optional AV1 archival/delivery output. Platform upload compatibility differs from H.264 MP4. Its default assembly support is separate from the scalar Rust path and must be explicitly configured for a strict no-assembler build. |
| [rav1r](https://ml-rust.github.io/projects/rav1r/) / [vidr](https://github.com/ml-rust/vidr) / [containr](https://ml-rust.github.io/projects/containr/) | New media stack with exact timing, GPU frame routing, container abstractions and a library-focused rav1e derivative. | Newly released candidates need evaluation. vidr's H.264 software route uses OpenH264 C++; optional GPU paths invoke driver APIs. “Written in Rust” does not establish a pure Rust codec dependency tree. |
| [gifski](https://github.com/ImageOptim/gifski) | Temporal dithering and cross-frame palette work are strong GIF quality references. Native Rust library input avoids FFmpeg entirely. | AGPL-3.0-or-later/commercial differs from the existing application licensing. Do not silently change the combined product's license. Direct imagequant+gif is implemented now; compare moving textile/hair quality before any “best GIF” claim. Optional FFmpeg decoding features must remain disabled in a pure-Rust build. |
| [image-webp](https://github.com/image-rs/image-webp) | Established independent WebP reader and lossless writer. | Its encoder is lossless-only. Do not claim lossy or animated WebP export through this crate. |
| [zenwebp](https://github.com/imazen/zenwebp) | New pure Rust lossy/lossless/animated WebP codec, explicit resource budgets and cancellation. | Promising challenger for smaller web previews; broad upstream claims require local interoperability, license and quality/performance review before adoption. |
| [OxiPNG](https://github.com/oxipng/oxipng/blob/master/Cargo.toml) | Lossless PNG optimization reference. | Current 10.2.1 manifest has an unconditional `libdeflater` dependency, a C libdeflate wrapper. Disabling defaults does not establish a pure Rust pipeline. No such dependency is added here. |
| [Rodio](https://github.com/RustAudio/rodio) / [CPAL](https://github.com/RustAudio/cpal) | Native preview/playback, OS device support and audio streaming. | Released Rodio 0.23.0 is pinned with playback-only features for Windows edited-PCM audition and movie soundtrack review. Main-branch API claims were not substituted for the published API. Physical-device and hardware A/V latency acceptance remain open; OS audio interfaces are a separate boundary from Rust codec implementation. Offline editing/export needs no audio device. |
| [ebur128](https://github.com/sdroege/ebur128) | Rust loudness/true-peak implementation, a useful optional loudness-normalization tool. | Current peak guard and gain/fades are not called EBU loudness normalization. Add true-peak/loudness controls with reference-corpus checks when the UI exposes them. |
| [RustFFT](https://github.com/ejmahler/RustFFT), [bpm-key](https://github.com/RootInit/bpm-key) | FFT primitives; newer pure Rust tempo/key/onset analysis. | Root timeline may use explicit beats; automatic beat estimates must expose uncertainty and permit correction. New tempo detection does not establish stable beat positions on all music. |
| [muxide](https://github.com/Michael-A-Kuykendall/muxide) | Focused Rust MP4 writer, several delivery codecs, faststart and fragmented MP4 APIs. | Useful challenger; inspect integer timing, priming and memory behavior rather than importing a second writer because it is newer. |

## Validation and promotion criteria

`native/creator/tests/media.rs` exercises PNG byte-exact decoded RGBA and colour
tagging, GIF loop/frame counts/cumulative time, MP4 integer timing, non-macroblock
even geometry, AAC priming/end metadata, and refusal of missing/duplicate frames
and implicit alpha loss. The independent decoder test is deliberately opt-in:

```text
cargo test -p external-cas-creator --test media --locked
cargo test -p external-cas-creator --test media independent_media_decode_oracle --locked -- --ignored --nocapture
```

The second command uses externally installed FFmpeg/ffprobe **only as test
oracles**, outside the product dependency tree. It checks emitted frames,
dimensions, colour metadata, 60 fps and fractional timings, and an AAC pulse's
alignment. A codec decoding its own packets alone is insufficient independent
interoperability evidence. Encoder/fixture tests do not establish Windows native
launch, original CAS material fidelity, real occult-form completeness, platform
upload acceptance, or subjective premium capture quality.

### Executed evidence, 2026-11-28

On Linux with Rust 1.99.0, the media fixture suite passed all four normal tests;
the opt-in independent decode oracle then passed against installed FFmpeg and
ffprobe. Both tested videos use the non-macroblock 34×18 display geometry, which
an independent decoder reports and outputs exactly. The normal suite also
checks refusal of odd video dimensions and incomplete output.

| Independent fixture | Video frames | Exact presentation duration | Edited stereo samples per channel | Decoder output samples per channel | Pulse maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| 60/1 fps | 60 | 1.000000000 s | 48,000 | 48,128 | 1,228 |
| 60,000/1,001 fps | 6 | 0.100100000 s | 4,805 | 5,120 | 1,228 |

The source pulse spans samples 1,200–1,249. The decoded maximum lies inside that
interval, independently confirming the edit removes AAC priming. AAC decoders
can return the complete last 1,024-sample transform frame, so raw PCM extraction
contains a padded tail. The MP4 movie duration, track duration, integer sample
table and audio edit specify the exact presentation end; the writer does not
pretend the raw decoder's final buffer has fewer samples. BT.709 primaries,
transfer, matrix and limited range were reported by the independent probe.

These short generated fixtures establish container/codec interoperability and
timing behavior for the selected options. They are not a throughput benchmark
or evidence of premium fidelity for hair, skin, custom content or occult forms.

The subsequent default-resolution gate also passed: one nonuniform 2160×3840
frame at QP 14, with a 60/1 fps timeline, encoded to 560,053 bytes and was decoded
independently. The probe reported Main profile, level 5.2 and BT.709. Encoding
took 4.796 seconds in this Linux **unoptimized** test build (5.08 seconds for the
complete test). This demonstrates that the actual default dimensions and
correct frame-rate level work; it is not a sustained encode-speed benchmark or
a claim of real-time 4K/60 encoding.

```text
cargo test -p external-cas-creator --test media independent_default_4k_geometry_level_and_decode --locked -- --ignored --nocapture
```

The worker retains only current uncompressed frames and codec state; mp4-rust
buffers roughly one second of encoded samples per track and retains sample-table
metadata. The caller's finite edited music buffer is explicit. Final MP4 metadata
is small relative to media payload and is rewritten in place at the end; this
checkpoint does not advertise faststart or zero-memory whole-film export.

### Native review implementation

`preview.rs` uses the same pinned pure Rust H.264 codec as a decoder and the
`gif` reader for actual encoded-output review. MP4 sample tables provide exact
timestamps; seeking starts at the preceding IDR rather than decoding an entire
movie into RAM. GIF metadata is scanned without LZW decompression to build its
centisecond timeline, with bounded sequential decode for seeking. Review keeps
codec reference pictures and a single current display frame; there is no movie
frame cache. Explicit limits cover native source pixels, metadata, frame count
and compressed packet size. The display fits within 1280×1280 while preserving
aspect ratio and never upscales. Archive files remain at their original size.

The reader requires the capture pipeline's immutable Main/Baseline progressive
4:2:0 parameters, complete GIF frames, exact sample accounting and BT.709 colour
tag. Decoder errors stop review instead of concealing them. BT.709 samples are
converted back to sRGB for the UI texture. Backward seeks recreate predictor
state, each request checks file metadata identity, and an optional cancellation
token is checked between packets. The UI verifies the SHA-256 artifact receipt
before opening. This is a bounded reviewer for Creator Studio outputs, not a
general arbitrary-media importer.

The native preview suite passed both integration tests: GIF frame timing,
backward seeks and changed-file refusal; and MP4 random-access/backward seeks,
34×18 display cropping, colour reconstruction and display-only reduction to
17×9. Source-pixel, frame-count and compressed-packet budgets were also checked.
The full Creator Studio suite and independent media oracle were rerun after
the decoder was integrated. No external codec is used by the native preview.

Before replacing any selected component, compare the same complete real Sim
captures: fine hair transparency, dark clothing gradients, patterned fabrics,
metal accessories, every turntable angle, motion loops, colour charts and music
transients. Measure output bytes, perceptual artifacts, exact duration, peak
working memory, cancellation latency and total encode time. Keep source workload
identities and settings; changing dimensions or dropping frames is not a speedup.

## Authenticated publication implementation — 2026-11-28

`native/creator/src/publish.rs` now implements service requests, in addition to
the public share packs. These are explicit Publish actions for an existing
authorized user token, not account-connection automation. No real account was
connected and no remote upload or post was performed during development.

| Service | Implemented protocol | Deliberate boundary |
| --- | --- | --- |
| Tumblr | OAuth2 bearer; authenticated blog membership check; NPF multipart `json` plus named image/GIF/video parts; create post; retain remote post ID | At most 30 image/GIF blocks and one uploaded video. The service can transcode media and delay video visibility. |
| X | OAuth2 user identity check; simple still-image upload; dedicated initialize/append/finalize endpoints for GIF/video; processing status; accessibility metadata; post creation | Up to four stills or one GIF/video. Explicit supported size/duration/dimension bounds; no silent reduction. |
| CurseForge | Author token header; multipart metadata and separately reviewed household ZIP to an explicit existing project | File acceptance is `Uploaded`, subject to moderation. This does not create a project or publish its image gallery. |
| LoversLab / Mod The Sims | Reviewed files and supported site handoff | No verified supported public upload API was established; neither service is described as automatically posted. |

### Current primary API contracts

Tumblr's [API reference](https://github.com/tumblr/docs/blob/master/api.md)
documents OAuth2 bearer tokens and the `basic` / `write` scopes. Its
`/v2/user/info` blog list describes blogs the authenticated user may post to;
the client checks the exact configured short name. NPF creation uses
`POST /v2/blog/{blog}/posts`, a JSON form part and media identifiers matching
the uploaded form parts. The successful response supplies `/response/id`.
The [NPF specification](https://github.com/tumblr/docs/blob/master/npf-spec.md)
sets block shapes, 4096-character text blocks and native-video count.
[Image/GIF guidance](https://help.tumblr.com/knowledge-base/image-gif-troubleshooting/)
and [video guidance](https://help.tumblr.com/knowledge-base/posting-video/)
inform explicit file limits and conversion notices. The implementation splits
long text paragraphs into valid NPF blocks without dropping their text.

X's current [chunked-upload guide](https://docs.x.com/x-api/media/quickstart/media-upload-chunked)
explicitly replaces the old `command=INIT/APPEND/FINALIZE` POST protocol with
`/2/media/upload/initialize`, `/{id}/append`, and `/{id}/finalize`.
The client sends 4 MiB segments, maintains acknowledged offsets, and checks
processing before attaching IDs to a post. The current
[metadata reference](https://docs.x.com/x-api/media/create-media-metadata)
uses `id` and a nested `metadata` object; stale examples with top-level
`media_id`/`alt_text` are not copied. Media IDs are retained exactly and allow
bounded URL-unreserved identifiers separately from numeric user/post IDs:
the [status reference](https://docs.x.com/x-api/media/get-media-upload-status)
shows a prefixed identifier while the guide uses numeric IDs.
Required token scopes are `users.read`, `tweet.read`, `tweet.write` and
`media.write`; account entitlements remain authoritative. See
[create post](https://docs.x.com/x-api/posts/create-post) and
[media limits](https://docs.x.com/x-api/media/quickstart/best-practices).

The [CurseForge author Upload API](https://support.curseforge.com/support/solutions/articles/9000197321)
documents the `X-Api-Token` header and `/api/projects/{projectId}/upload-file`
with `metadata` and `file` parts. This is distinct from the discovery API.
The selected fixed host is `www.curseforge.com`. On 2026-11-28 (29 November UTC), anonymous
GET-only checks with redirects disabled reached the author API directly at
`https://www.curseforge.com/api/game/versions` and
`https://www.curseforge.com/api/game/sims4/versions`: both returned JSON HTTP
401 requiring `X-Api-Token`, with no redirect. The equivalent Sims 4 subdomain
also returned that direct author-API response. These reads verify host routing,
not authenticated upload acceptance. The publisher refuses redirects.

### Review, uncertainty, credentials and bounds

Preflight verifies every packed media hash against a current `Approved` run
artifact accepted by the shared public-media predicate. CurseForge also
requires a separate current approval and full source/ZIP verification for the
explicit download attachment. A completed public share receipt alone cannot
grant approval. Upload reads use private temporary file snapshots checked
before the first upload; replacing a public pack file during HTTP cannot change
the bytes sent. The pack and original captures are never modified.

The preview fingerprint binds the exact public share receipt bytes, selected
content, attached download receipt and destination. It deliberately does not
change when an identical current approved artifact moves within the private
run. Journals remain under the private run's `publish/` directory, outside
the public pack. A durable intent precedes each mutating request. Confirmed
remote IDs and chunk progress are recorded. Interrupted, timed-out or malformed
mutation responses become `Uncertain`; another invocation cannot resend that
operation. Confirmed completed operations return their stored outcome without
HTTP. Explicitly resuming a known incomplete X operation reuses acknowledged
uploads before their expiry. Processing polling is finite and cancellable.

`complete` distinguishes confirmed Tumblr/X post creation or CurseForge file
acceptance from merely uploaded X media. An `Uploaded` state alone never means
that the requested public post exists. HTTP errors expose status and a local
explanation; raw server bodies are not copied into logs or journals.

Profiles contain only target identifiers and the service-specific
`EXTERNAL_CAS_TUMBLR_TOKEN`, `EXTERNAL_CAS_X_TOKEN` or
`EXTERNAL_CAS_CURSEFORGE_TOKEN` environment-variable name. Profile files cannot
request arbitrary unrelated environment secrets. Credentials have redacted
debug output, are not serializable and are erased on drop. A token must belong
to the configured X account or a Tumblr account authorized for the target blog.

All request construction, multipart streaming, hashing, journaling and protocol
logic is Rust. Windows HTTPS uses `windows-sys` 0.61.2 and the operating system's
WinHTTP/TLS 1.2/1.3 stack, certificate verification and proxy settings. This OS
boundary is explicit: it is not a claim that the Windows TLS implementation is
Rust. Redirects, automatic Windows authentication and cookies are disabled.
There is no external uploader process, browser runtime or bundled C TLS crate.
Other hosts can preview and test protocols with the memory transport; this
Windows product does not pretend to have a non-Windows network backend.

Requests cap responses at 1 MiB, individual files at 2 GB and the selected pack
at 2.5 GB. The service-specific preflight bounds can be stricter. File snapshots
and HTTP I/O stream through fixed buffers; whole videos are not loaded into
RAM. Each OS blocking call has a finite timeout, total requests have a
15-minute deadline, publication has a one-hour deadline, and X processing
has at most 60 polls per explicit attempt. Cancellation is checked between
hashing/upload chunks and polling waits. These bounds preserve the masters;
files outside a supported profile produce an explicit error.

`native/creator/tests/publish.rs` uses an in-memory scripted transport only.
It exercises real packet construction, exact GIF segment bytes, account
checks, approval revocation, changed hashes/fingerprints, upload snapshots,
cancel/resume, process interruption and ambiguous-create refusal, remote-ID
validation, secret redaction, and separately approved/archivally verified
CurseForge files. These fixtures establish client behavior, not live provider
acceptance, application entitlement, account permissions or public visibility.
