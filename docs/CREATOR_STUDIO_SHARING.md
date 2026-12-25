# Creator Studio music and sharing

Source checkpoint, researched 2026-11-28. These services operate on explicitly
selected local media. Publishing requires a separate reviewed action and an
already-authorized account; no live posts were sent during development. They do
not connect to a running game or download a music catalog. Full appearance and
release acceptance remain separate.

## Implemented music preparation

`native/creator/src/audio.rs` is shared Rust code for the CLI and native host.
`render_edit` reads a local track, validates its optional expected SHA-256,
decodes the selected interval, and checks the source again before accepting it.
Symphonia 0.6.1 provides decoding; Rubato 5.1.0 performs FFT resampling with
anti-alias filtering and explicit startup-delay removal. Every resampling block
checks cancellation. Both dependencies implement this processing in Rust.

The supported decoder build enables Symphonia's published `all` feature:
MP1/MP2/MP3, AAC, ADPCM, ALAC, FLAC, PCM and Vorbis in its supported containers.
This does **not** add an Opus decoder or an AAC encoder. Mono is duplicated to
stereo; stereo channel order is retained. Multichannel/ambisonic input receives
an explicit unsupported-mix error rather than having channels discarded.
Decode errors are reported, not replaced by missing packets or silent output.

An `AudioEdit` records source selection, trim start/end in milliseconds,
optional looping and loop crossfade, gain, fades, a sample-peak ceiling, output
rate and exact output frame count. The default rate is 48 kHz. The duration helper
computes frames from the rational video duration with integer arithmetic; it
does not sum rounded per-frame sample counts. `RenderedAudio` supplies stereo
floating-point PCM to the video encoder and `write_wave` can preserve it as a
32-bit float WAVE master without overwriting an existing file.

Gain protection is a documented whole-track scale to the chosen sample-peak
ceiling, default -1 dBFS. Its receipt records the pre/post peaks and applied
scale. It is not a true-peak limiter or a LUFS normalization claim. A shorter
nonlooping source is padded to the requested film length and the padding count
is reported. Looping crossfades are explicit settings, not a tempo/pitch change.

Waveform bins cover every output sample. Energy-onset suggestions are labeled
as suggestions, and the creator can provide exact manual beat markers. They
are not a claimed musicological beat tracker. Track title, artist, source URL,
license text and attribution are creator-authored fields, independent of the
private local path. Metadata or a download URL never decides reuse permission.

The default working-memory policy is 512 MiB, configurable in `AudioEdit`,
the native music controls, and the CLI's `--music-memory-mib` option. The native
optional trim end and CLI `--music-end-ms` select the same explicit source
interval recorded in `MusicChoice` and the capture plan.
Oversize selected audio, output or resampling buffers produce a clear error
with a request to trim the interval or raise that budget. No source, output,
waveform coverage or duration is silently capped. Long source files can use an
explicit trim end; decoding skips preceding samples and retains only the
selected interval. Source hashing remains complete.

Fixture checks exercise stereo 44.1→48 kHz resampling, trimming, exact output
length, final fade-to-silence, sample-peak guarding, loop timing, manual markers,
WAVE sample readback, changed-source refusal, cancellation and resource-budget
errors. These generated tones are not music-catalog or audio-device acceptance.

### Music discovery candidates

[Jamendo's tracks API](https://developer.jamendo.com/v3.0/tracks) is a useful
candidate because it documents search, genre/mood tags, track/artist data,
license links, and per-track download eligibility. Its `audiodownload_allowed`
field must be observed; it is separate from permission to synchronize a track
with video. [Freesound's API](https://freesound.org/docs/api/) is useful for sound
effects and descriptive metadata. Neither catalog is connected by this change;
no account credentials or unverified catalog downloads are bundled.

Primary implementation sources:

- [Symphonia 0.6.1 support and feature matrix](https://docs.rs/crate/symphonia/0.6.1)
- [Symphonia source and examples](https://github.com/pdeljanov/Symphonia)
- [Rubato 5.1.0 documentation](https://docs.rs/crate/rubato/5.1.0)
- [Rubato resampling implementation](https://github.com/HEnquist/rubato)
- [Hound WAVE implementation](https://github.com/ruuda/hound)

## Implemented share packs

`native/creator/src/share.rs` takes an explicit approved selection and produces a
new platform-specific directory. It creates numbered public filenames, verifies
each file against its approval checksum while copying, checks its media
signature, and writes `caption.txt`, an escaped `caption.html`, `SHARE.txt` and a
machine-readable `share.json`. The JSON records `prepared_not_published`.

Private relative lookup paths, source-package paths, native Sim/project
receipts, account IDs and credentials are not in the public manifest. Source
projects, CC packages and other arbitrary files cannot enter a media pack.
The shared service admits only current image/GIF/video artifacts. Edited WAVE
soundtrack masters and internal receipts remain local even if marked approved;
the native review list can still audition WAVE without selecting it for sharing.
The selected title, caption, tags, credits, look labels and alt text are
explicitly public fields and remain reviewable by the creator.

Destinations are created exclusively. Failed or canceled operations retain an
`INCOMPLETE` marker and do not produce a completed receipt. Existing packs are
never overwritten. File traversal, symlink escapes, unapproved items, duplicate
selections, stale media and mismatched signatures fail explicitly. Source media
is preserved at its existing quality; no resize or shortening is hidden in
sharing. A Sim download/Tray archive is a separate reviewable deliverable; the
media pack does not silently collect creator or game package files.

| Platform | Current documented capability | Implemented behavior |
| --- | --- | --- |
| Tumblr | OAuth-authenticated Neue Post Format content/media creation | Native NPF multipart publication, explicit blog/profile and current approved-content preview; photo-compose handoff also retained |
| X | Authenticated image/GIF upload, chunked video upload and post creation | Native v2 initialize/append/finalize/status and post creation, verified expected user identity and explicit preview; compose handoff retained |
| CurseForge | Separate author API for uploading files to an **existing** project | Native reviewed-household ZIP upload with project/version/release selection; returned file acceptance does not imply public approval or gallery creation |
| LoversLab | Supported public upload API not established in this research | Prepared files/caption and site file-submission handoff |
| Mod The Sims | Creator-guideline and upload-wizard workflow; public upload API not established | Prepared files/caption and wizard handoff, with unsupported media types called out |

Local API preflight checks supported media combinations and bounded request
sizes. Account-specific limits may still reject an upload; masters are retained.
Opening a URL or making a pack is never reported as uploading or publishing.
The creator chooses the account/project, previews the exact text and attachments,
and invokes Publish explicitly. Production account authorization and live
upload/readback acceptance remain separate from protocol tests.

### Explicit household download

`download.rs` packages the native Tray snapshot pinned by the capture plan.
This is an **entire-household** export: unselected household members remain
included, and the UI/CLI make that scope explicit. It is not a selected-Sim
extraction. Unknown native fields remain untouched. Native files are parsed
again from the ZIP and checked against member hashes before commit.

The fixed managed archive `downloads/entire-household-tray.zip` starts Pending.
Its private companion receipt records source identity inside the run only.
Once separately approved, explicit attachment adds `download/household.zip` and
a public `download.json` and `download/README.txt` to the chosen pack. The ZIP
itself contains only native Tray files; installation text and checksums stay
outside it for native file installation and site compatibility. A `DOWNLOAD_INCOMPLETE` marker
survives any incomplete attachment. The public receipt records counts, native
member filenames and checksums without source paths or selection identities.
Originals remain unchanged. ZIP compression uses pinned zip 9.9.0 with only
the pure Rust flate2/zlib-rs DEFLATE feature.

CC packages, music and game data are never collected into this archive. The
native household can still reference required creator content; creators supply
those links separately. Real-game import and appearance acceptance remain open.

### Publication, identity and interruption

`publish.rs` owns the shared API workflow. A profile contains only destination
identifiers and one service-specific environment-variable name. It cannot
select arbitrary environment variables or serialize a token. The creator
supplies an already-authorized access token; this checkpoint does not perform
account signup, OAuth consent or token renewal. Tumblr checks that the token
can post to the named blog; X checks the expected numeric user ID before upload.

Preflight binds the exact reviewed public receipt bytes, content and destination
to one fingerprint. CurseForge additionally binds the separately approved
household-download receipt. Current Approved run
artifacts are independently verified before every attempt; moving identical
private bytes cannot create a new key that evades an uncertain operation.
Publication rechecks this while holding the run lock, then snapshots the exact
bytes before any mutation. CLI publication requires both that fingerprint and
`--confirm`. In the native UI, a separate final button follows the concrete
preview. Changing the selection, caption, profile or attachment invalidates it.

The Rust client streams through the Windows WinHTTP OS interface with official
hosts, bounded responses, timeouts and cancellation. It does not invoke a shell,
HTTP utility or browser. The transport is abstracted for memory-only protocol
tests; no local test server or live account is required. Pack preparation and
local preview work on other hosts; live transport is Windows-only.

Durable private journals precede mutations and distinguish Prepared, Uploaded,
Published and Uncertain. `complete` is true only for confirmed Tumblr/X post
creation or CurseForge file acceptance. Uploaded X media without a created post
is incomplete. Confirmed operations return their prior receipt without sending
again. Ambiguous mutations never retry automatically; they require checking the
service before another attempt. No account or private Sim was uploaded during
development.

The CurseForge author upload API is specifically **not** the public discovery
API. Its official documentation describes multipart `metadata` and `file`
fields, an existing project ID, token authentication and a returned file ID.
That evidence does not establish a media-gallery or new-project creation API.
The [Sims 4 moderation requirements](https://support.curseforge.com/support/solutions/articles/9000197279-moderation-policies)
require household binary and trayitem files plus at least one SGI or HHI file
for a Sims/Households submission. CurseForge preflight checks this native-file
shape; a minimal structural parser fixture is not enough. Source preservation
and local structural checks do not establish moderation or game acceptance.

The Mod The Sims upload-format guidance does not list MP4, WebM, WebP or WAVE
among its supported image/archive inputs. A selected unsupported media item is
preserved in the local pack with a notice, so the creator can choose a supported
image or a separately hosted video link. The application does not silently
remove the item or pretend the site's upload form will accept it.

Primary platform references:

- [Tumblr official API source](https://github.com/tumblr/docs/blob/master/api.md)
- [Tumblr NPF specification](https://github.com/tumblr/docs/blob/master/npf-spec.md)
- [X media upload](https://docs.x.com/x-api/media/upload-media)
- [CurseForge author upload API](https://support.curseforge.com/support/solutions/articles/9000197321-curseforge-upload-api)
- [CurseForge discovery API](https://docs.curseforge.com/rest-api/)
- [Mod The Sims Sims 4 Sim guidelines](https://modthesims.info/wiki.php?title=MTS2:Creator_Guidelines/Sims_4_Sims)
- [Mod The Sims upload-format errors](https://guidelines.modthesims.info/rubrics/4149/ts4/)
- [LoversLab files surface](https://www.loverslab.com/files/) — site retrieval was
  unavailable in the research tool; the public upload API remains unverified.

Fixture tests cover exact copy/hash readback, omission of private lookup paths,
HTML escaping, overwrite refusal, unapproved/traversal/stale inputs and truthful
capabilities. No posts or private Sims were uploaded during development.

## Native review interface

The native `Creator Studio` window connects the same capture/review/share
services as the CLI. Its source implementation selects Sims, includes every
stored outfit/form, exposes master and GIF dimensions, exact frame rates,
durations, motion/animation choices and lossless-frame retention. Music
selection exposes trim start/end, memory budget, loop, gain, fades and credits, with a bounded
edited-waveform preview and native Windows playback of the edited PCM. The explicit current-renderer preview option keeps
unresolved appearance gates visible.

Generation saves the current draft to a new isolated source revision before
capturing. Workers report finite progress and support cancellation/resume.
Review supports filtering, batch approval/rejection, notes and selective
regeneration while keeping previous outputs. One bounded display frame is
cached; its cache is discarded when the source checksum changes. GIF and H.264
MP4 review uses a native decoder worker with play, pause, seek and loop controls.
Windows soundtrack playback uses Rodio 0.23/CPAL and the verified lossless edited
soundtrack master; its sample progress drives video frame selection. Music
audition uses the same edited PCM as the waveform. Audio hardware latency and
real device behavior still require Windows acceptance. The explicit optional
system-player action opens the original music source or selected exported
capture, as labeled. Other hosts can review motion silently and export music
without an audio device.

Paused or hidden playback schedules no frame timer; the audio worker closes its
device and blocks on commands. Only the latest requested seek and decoded frame
are retained, so scrubbing cannot build an unbounded work queue. Closing or
minimizing Creator Studio pauses playback. Source snapshots use a relative
`../source-project` path so the outer capture bundle can be moved. Private review
notes and native Sim IDs are excluded from automatically generated public labels.
Opening a run restores its saved music edit. Review-only revisions preserve any
new-capture settings currently being edited. Soundtrack masters are regenerated
by making a new capture from the music controls; selective regeneration applies
to images and motion outputs, not private edit receipts or soundtrack caches.

Sharing checks approval against the locked run manifest, not an `approved`
boolean in imported request JSON. The native interface prepares a new selected
platform pack, copies its caption/credits on request, and opens the platform
handoff only after the creator clicks. It also exposes explicit household
download review, token-reference profile load/save and a separate exact-content
publication preview/action for the three documented APIs. Actual Windows
UI/keyboard, audio-device, game-appearance and live platform-upload acceptance
remain separate from source/fixture checks.
