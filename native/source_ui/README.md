# Original source CAS UI host (experimental)

Rust-owned AVM/display-list/GPU adapter against Ruffle commit
`1d7cf3b68281a3b857bdac8e247d346e76aba685` (0.7.1, MIT OR Apache-2.0).
This adapter is GPL-3.0-or-later. It contains no installed game/creator movie,
font, atlas, script, package or user data. The small test SWFs are compiled from
the accompanying original test source and contain no game assets.

This is an integration seam, not complete Scaleform compatibility. Full original
CAS UI initialization still has explicit VM/native-service capability gates.
Do not replace generated data classes, suppress errors, invent valid Sim data,
or substitute authored panels to make the source application appear complete.

## App integration

On a read-only worker, prepare the explicit source package:

```rust,ignore
let aliases = locale_aliases("en_us")?; // caller-selected installed locale
let bundle = prepare_movie_bundle_with_aliases(
    &index, "CASNavigation", false, &aliases, expected_pins, &cancel,
)?;
// UIContainer + true includes all original PC CAS-state widget dependencies.
```

Missing sources, duplicate provider rows, stale expected pins, invalid hashes,
unknown font suffixes and unqualified atlas encodings fail explicitly. This
single-provider helper does not guess game-wide or Mods precedence. Use the
actual configured provider resolver when assembling a multi-provider bundle.

The runtime takes cloned handles from the existing eframe/wgpu 30 RenderState:

```rust,ignore
let runtime = SourceUiRuntime::new(
    SharedGpu { instance, adapter, device, queue,
                target_format: wgpu::TextureFormat::Rgba8Unorm },
    bundle, Arc::new(verified_snapshot_host), [physical_width, physical_height],
    pixels_per_point,
)?;
```

It creates no second device, window, OS-file fetcher or network transport.
`render()` returns `UiFrame { texture, view, dimensions, format,
premultiplied_alpha: true }`, a transparent non-sRGB RGBA8/BGRA8 intermediate.
Composite it once using premultiplied-alpha blending. An sRGB intermediate is
rejected instead of applying another transfer curve. No CPU readback occurs in
the runtime render path; only the diagnostic example explicitly reads pixels.

`tick(Duration)`, `input(UiInput)`, `resize([w,h], dpi)` and `needs_render()` own
source timing/input. UiInput is the pinned Ruffle PlayerEvent type. Pointer
coordinates are physical texture pixels; map eframe points through the same
pixels-per-point factor. The original movie owns its logical stage and layout.

The VM is thread-local. Preparation is separate from interpreter initialization.
Do not let large first-load interpretation block an interactive UI: keep that
phase visibly loading or own the runtime on a dedicated actor thread. Initial
script limits are configurable with `new_with_limits`; the default is two
seconds per script execution, 10,000 preload operations and a 4ms preload slice.
These are execution bounds, not a claim that every initial import is streamed.

## Real host boundary

`UiHost::call(&HostRequest) -> HostReply` is synchronous. Read only an immutable,
verified editor snapshot or execute an already-qualified bounded host service.
Never wait for, re-enter or call this VM from that callback. Queue longer work
and publish its verified completion through the original incoming messages.

HostRequest retains a host correlation ID, the original bridge kind, name,
arguments and asynchronous flag. `HostReply::Unavailable(reason)` records the
capability and returns Undefined, never fabricated valid user content or mutation
success. `status()` and `drain_events()` expose unbound services, VM failures,
denied resource fetches and any bounded diagnostic event overflow. Full GFx
support remains false.

`send_message`, `call_service` and `call_source` invoke only actually registered
original callbacks and return their real value. A missing callback is an error.
Original function/native-object arguments remain rooted VM `HostValue::Avm2Handle`
values rather than becoming Null. `call_retained_function` accepts only a valid
function handle from that runtime; cross-runtime handles fail.

Proven host contract facts: GetGameState is a uint (CAS = 983016380), and
CasGetCASEditMode is an int (ordinary full edit = 0). The original IsGameClient
reply is a platform capability Object that selects native-host-driven behavior;
without it UIManager explicitly switches to PLAY. Its graphicsAPI is a String,
not an integer. Legacy source identifiers include D3D, DX11, OGL, METAL and GNM.
The distribution platform is an int with known values 0/1/3/4; no source Unknown
entry has been established. Do not silently identify this app as an EA/Steam
account. The diagnostic example reports its actual DX12 backend and unsupported
standalone commerce context, and contains no simulated Sims/catalog responses.

`bootstrap::original_pc_client_context()` retains the eight proven static PC
fields, leaving the dynamic distribution identity absent. Bind it explicitly
as IsGameClient for the selected original PC host profile. Omitting that fact
causes original UIManager to switch itself to PLAY despite GetGameState(CAS),
and enters unrelated Gameplay/native-service paths. It is not a label for the
shared GPU backend or an EA account claim.

## Qualification

- Actual original CASNavigation alone renders original artwork/font resources
  on a single shared RTX 4090/DX12 device with transparent pixels. It avoids the
  GameplayStateData initialization path. The original LocKey Function is now
  bound before first frame to exact installed STBL literal resolution; original
  CommunicationManager construction supplies the GalleryInfo context.
- The complete explicit English CAS dependency graph prepares 71 original
  movies, nine fonts and 2,038 source sub-images. This does not mean every widget
  initializes or every source control has a native backend.
- Own-source AS3 fixtures verify class-only placements, named-parent construction
  order, per-instance class overrides without shared-symbol contamination, and
  native callback retention/42 roundtrip/cross-runtime rejection.
- Generated class reentrancy, optional sealed-field behavior and collection
  callback argument semantics have concrete remaining failures. Retained
  minimal fixtures/source receipts isolate them; do not mark them solved by a
  source-specific default or broad error suppression.
- Native Scaleform Extensions/TextFieldEx behavior, localization/STBL token
  binding, original UI state/message contracts and 3D-bound controls remain
  release gates. Original AS stub bodies are not working implementations.

The private capture example writes source pins and optional screenshots only
to the caller's explicit diagnostic destination. Keep those assets/evidence
outside Git. Build with debug info and incremental compilation disabled to keep
the private runtime build bounded; cleanup requires the user's current approval
workflow and is not part of this adapter.

## Verified editor actor

`actor::Actor::spawn(gpu, config, initial_snapshot, wake)` owns package reads,
original VM, and GPU overlay on its worker. Keep the production Ruffle core pin
unchanged unless a separately qualified compatibility patch is accepted.
`HostConfig.configure_runtime` is a trusted qualification seam. Only the
explicitly selected original UIContainer inspection profile may enable the
fork's four opt-in source-GFx switches through `configure_player`; ordinary
Flash and other roots keep all four switches false. The immutable fork revision
and the precise qualification limit are recorded in PROVENANCE.md. No original
ABC, class defaults, unavailable user data or exceptions are replaced.

The app calls `publish(EditorSnapshot)` after an observed native context change.
A snapshot has `revision`, `ready`, optional `ObservedSimInfo`, exact
`service_replies`, and explicitly available `action_services`. Changed contents
require a newer revision. Sim IDs remain decimal strings with all 64 bits; absent
appearance/household fields stay absent. A CASGetSimInfo request for another Sim
is refused. No placeholder household or default pregnancy/species data is added.
Snapshots reject VM identities, nonfinite numeric values, conflicting read/action
names, excessive nesting, and payloads above 64 MiB. They contain no path-count
limit. The app remains responsible for the validity of its observed values.

`try_send(Command::Frame(FrameRequest {size,dpi,input}))` drives the original
movie. `ActorEvent::Frame` returns its transparent texture, source pins, source
status, lifecycle status, and exact latched snapshot revision. A single VM
command sees one immutable snapshot even if the app publishes concurrently.
`WaitingForEditor` acknowledges the frame and lists missing required source
packets; the app must clear its in-flight flag, hide stale interactive source
content, and show that waiting state. This gate also applies after startup when
the native editor becomes unavailable. `Failed` terminates the worker.

`Action(ActionRequest)` retains original request arguments, correlation ID and
snapshot revision. The app rejects stale actions, executes its real operation,
waits for verified recovery acceptance, and publishes a fresh snapshot. Undefined
is returned only as queue admission, never a fabricated mutation result.
`SetSimView` is strictly Boolean `{left,button_down}`; expose it only after the
source heading/motion contract is available. Original `CasNavigationUndo` and
`CasNavigationRedo` require `Null,true`. After accepted native operations, send
`Command::SendMessage` with `CasUndoEnabled` / `CasRedoEnabled` and bare Boolean
payloads. The original Navigation initializes both buttons disabled. A refreshed
observed Sim packet uses original message `CASSetSimInfo`; source listeners
construct their actual SimInfo type. No invented per-request success callback is
required. Other actions remain raw original requests and must be explicitly
advertised by an actual backend implementation.

`required_before_first_frame` is caller-selected and must include any editor
packets needed by the chosen original root. Static replies and editor replies
cannot claim the same service. `static_data::TropesSnapshot` projects original
GetTropesTuning metadata from explicit, ambiguity-checked provider choices and
retains every original byte and parsed unknown field. It is qualified against
the independent decoder and original native marshaller; provider precedence and
active pack eligibility remain caller-owned. The source menu/filter projection
is qualified separately below; unresolved capabilities remain visible.


`menus::CasMenuSnapshot` supplies the three source menu/filter packets from one
explicitly resolved SimData provider. `HostConfig.menu_provider` loads it on the
worker; `EditorSnapshot.menu_context` supplies current observed eligibility facts.
Missing facts remain unavailable. The native packets match both independent
S4TK and original native marshalling/filter instructions in 12 contexts; see
`evidence/static-menu-qualification.json` and the source menu host-data document.
This replaces the previous open menu-data projection gate; provider precedence,
pack capabilities and complete original UI behavior remain separate gates.


`HostConfig.static_images` optionally supplies `Arc<dyn StaticImageResolver>`.
The source Navigator accepts only the qualified GET `img://0x<instance>?rid=<id>`
shape. `rid` is correlation, not an alternate resource identity. Each resolver
call runs on a separate bounded background worker, with shared cancellation;
there is no VM re-entry or default filesystem/network transport. The resolver
must choose one supported full TGI/provider within the caller's explicit scope,
return bounded PNG bytes and actual source pins, and maintain its own bounded
cache. Missing/ambiguous/unsupported resources fail visibly. The adapter checks
PNG extents, pin hashes, cancellation and consistency with the already loaded
source provider index. `RuntimeEvent::ImageResolved` reports the accepted pins
and encoded PNG digest. Accepted image pins join subsequent actor frames for
session persistence. Generated Sim portraits and other URI schemes are not
covered by this static original-resource contract.


`HostConfig.static_data_providers` maps explicit `StaticDataKind::GenderStrings`
and `StaticDataKind::Ages` winners to their provider paths. These original static
metadata packets retain source icons/localization keys and observed ordering;
no labels, ages, or trait limits are authored. Gender strings and all 24 age
selection cases match unchanged S4TK and original native marshalling methods;
see `evidence/static-display-metadata-qualification.json`. Age queries are
parameter-sensitive; a missing species or age stays unavailable.

`StaticDataKind::ALL` also includes GenderTags, OutfitTags and TagMetadata.
The actor answers the original parameter-sensitive filter-tag services from
these independently selected sources and the actual StringBank. Native source
handlers and unchanged S4TK agree; see
`evidence/filter-tags-forms-qualification.json` and the linked source fidelity
document. `menus::active_occult_form` maps verified editor base/alternate choice
to the source criterion's zero/active-type domain, never a persistence index.

For a full UIContainer, `BootstrapStatus.game_state_loading` is the real
registered LayoutManager IsUILoading Boolean after the original CAS state is
observed. None means unavailable/not initialized. The diagnostic does not force
source visibility or synthesize GameStateLoadComplete.


## Original image completion and stack bounds

`ImageResolved` means the explicit off-thread provider returned pinned PNG
bytes. It does not mean decoding, upload or source initialization completed.
An observed native image is completed only after real renderer registration
and the unchanged original COMPLETE handlers return without new VM errors.
The runtime then invokes the actual original AssetLoader.FinishLoad outside
the VM callback. ImageDecodedAndUploaded records that boundary; ImageCompletion
records only that the original FinishLoad call returned normally or failed.
The source may legitimately cancel a request and make that callback a no-op;
this event does not fabricate a target COMPLETE event or accepted user action.

The selected original UIContainer profile explicitly enables
`set_source_gfx_loader_content_detach(true)`. All unknown/other Loader mutations
remain strict. `cargo run -p external-cas-source-ui --example bitmap_readiness`
runs four offscreen own-source GPU cases, including retained strict 2069,
seven forbidden mutations, original content return and withheld completion after
a throwing source handler. The fourth case starts with a hidden parent, performs
real decode/upload and clean source completion before any rendering, and lets
the source FinishLoad callback reveal the parent. This rules out a visibility
dependency in this image-completion path. It reads no installed game files. The separate
sanitized evidence records the actual installed original component comparison.

Pending completion identities use a conservative 128-byte metadata charge and
a 1 MiB runtime budget; completed/failed requests retire it. Cancelled source
callbacks can remain pending, so exhaustion refuses further correlations
explicitly rather than evicting or signalling another request. Retained image
provenance is bounded at 8 MiB and never silently discarded. A fresh runtime is
required after provenance exhaustion. There is no arbitrary source-count limit.
Image bursts wait asynchronously behind eight active resolver workers; a ninth
legitimate request is queued. Queue metadata has its own 1 MiB byte budget and
is released on completion, failure or dropped future. Cancellation is checked
before admission and again before a queued request starts a resolver.

The selected source host may additionally set
`set_source_gfx_max_call_depth(Some(128))?`. This independent dependability
policy raises actual VerifyError 1023 before native stack exhaustion. It keeps
the existing instruction/time limits, ordinary default None, missing host data
and source failure states. It does not make an uninitialized UI ready. Own
tests exercise caught/uncaught recursion and successful later calls; private
measurements and sanitized results are in finite-depth-qualification.json.

The original trait native Function is bound before the first accepted container
frame. `bootstrap::TRAIT_DATA_RECORDS_KEY` is an internal immutable snapshot
table of canonical 64-bit decimal ID to qualified original DTO or explicitly
observed Null. The original one-Array batch preserves order and duplicates;
unprepared IDs remain unavailable. Immutable frame snapshots are Arc-shared,
while only requested DTOs are cloned for the callback.

## Native hash and tag Functions

`GenerateHash32/64` are parameter-sensitive source services, including the
native ASCII folding, signed-byte XOR and first-NUL behavior. Hash64 returns a
full decimal String. Fixed reply collisions are refused. The actual source
tag definitions and category enum are selected separately through
`StaticDataKind::ALL`; the caller must resolve each full key through its
configured provider scope. Original TuningTagsUtils native Function slots bind
before the first accepted source frame, with retained raw resources and pins.

Category membership comes from explicit source pairs. The current actor uses
the actual gender mapping; the additive CASP observation API can retain other
qualified pairs. Outfit selectors and tag-name prefixes do not imply a
category. Native missing membership is 65535, distinct from a real 0. Conflicting
source memberships are refused rather than guessing first-loaded order. The
sanitized [qualification receipt](evidence/tag-registry-qualification.json)
records independent readers and isolated original-instruction comparisons.

The selected UIContainer may opt into
`set_source_gfx_missing_label_no_scene(true)`. Isolated native instructions
prove that its nested SpriteDef helper accepts a missing String label without
an explicit scene. They leave the target-frame output unchanged, so the native
caller target is unqualified. The adapter retains the current frame and honors
Play/Stop. Every use emits a policy warning and increments the sticky
`RuntimeStatus.unqualified_frame_policies` counter; draining events does not
erase it. This enables source continuation without claiming a matching frame
or UI parity. Ordinary Flash, explicit scenes, non-String coercions, dynamic
clips and valid/numeric targets retain their existing behavior. See the
[qualification receipt](evidence/missing-label-continuation-qualification.json).

The container's bounded loading probe uses the original IsWidgetLoaded,
IsWidgetLoading and IsWidgetVisible getters for names from its exact prepared
widgetlist. It records completed registration, queued/loading candidates and
original visibility. No Initialize, completion message or visibility setter is
called by the probe. A zero-error early frame does not establish completion;
later widget initialization can still encounter an unavailable host packet.

The [current outfit receipt](evidence/current-outfit-qualification.json)
records the original current-slot Object ABI and primitive source update
message. Selected category/index must come from the accepted editor context.
Native planned-outfit limits and missing-category creation remain separately
qualified policies.

`CASGetDefaultPronounStrings` reads the five original keys from the selected
StringBank and preserves the native masculine/feminine/neutral order and final
separator. Only the observed complete M0/F0/N0 alternative grammar is supported;
other grammar is explicitly unavailable. The original name widget now completes
initialization in the private full-container replay. Defaults never set or infer
a Sim's selected pronouns. See the [qualification receipt](evidence/default-pronouns-qualification.json).

`GetVoicesDataForAgeSpecies` reuses the exact loaded menu source and preserves
its icon/tooltip order. Exact-age/adult-row selection and compiled voice-count,
actor-domain and float32 pitch tables match the isolated original callback in
60 actual-source cases. It supplies button metadata, without choosing a Sim's
voice. See the [qualification receipt](evidence/voice-metadata-qualification.json).

`HostConfig.sourced_replies` accepts qualified immutable static packets with
their exact observed source pin. Before creating the VM, the actor compares
each pin with its own loaded source, checks serialized-value budgets and
rejects conflicting bindings. A changed provider/index/ordinal/payload cannot
silently pair a projected packet with a different menu source.

The pending display-binding adapter converts app-projected physical viewport
fractions through the actual source stage matrix and the object's original
parent transform. Own retained-object tests cover DPI1/2, nonuniform and rotated
parents, clamps, locked axes, hidden objects, foreign handles and singular
transforms. This coordinate seam leaves visibility unchanged. Actual scene-ID,
bone-anchor and actor-frame placement integration remain separate gates.


The selected original container may opt into
`set_source_gfx_missing_initial_visibility(true)`. The source native parser
accepts an observed new placement whose final visibility byte is missing, and
reads its initial byte beyond the authored tag. The adapter preserves the child,
name and flags while leaving that field unobserved. It does not synthesize a
Boolean. Queued replay remains bounded to the original tag length. A sticky
`RuntimeStatus.unqualified_initial_visibility_policies` counter survives event
draining; complete visual equivalence is withheld. Own constructor tests show
that source code can subsequently assign visibility. Actual original display
state convergence remains a separate gate. See the
[qualification receipt](evidence/missing-initial-visibility-qualification.json).


`equipped_traits::project` projects the complete caller-observed selected working
vector for `CasGetEquippedTraits`. Full-width IDs, order, duplicates and observed
empty lists are preserved; an unobserved vector is unavailable. Original UI
performs trait classification after this service returns. The native current/
override vector selector and whole-vector callback were executed independently
in eight cases. An imported-editor working vector is an explicit external-host
policy, without claiming construction of a live game tracker. See the
[qualification receipt](evidence/equipped-traits-qualification.json).


`trait_records` implements the original available-trait list DTO separately
from the broader static trait DTO. It preserves native current-vector ordering
and conflict direction, and filters appearance overrides only as the native
writer does. Real source packets, including nonempty override conditions, match
the isolated original writers. Registry coverage, eligibility and per-request
selection stay with the caller. The optional private test requires an explicit
source-hashed native-reference manifest; no installed assets are distributed.

Current `GetSimGender` and `GetSimSpecies` replies come directly from observed
Sim fields with original Signed32/Unsigned32 semantics. They never substitute a
gender or human species when absent. Original noargs callers and strict current
selectors are tested; the native callbacks and outgoing value writers were run
in 14 boundary cases. See the
[qualification receipt](evidence/trait-records-getters-qualification.json).


Available-trait replies are parameter dependent. The editor supplies
`ExternalCAS.AvailableTraitRecordsByGroup` with an exact selected Sim ID and
qualified group arrays. The actor routes each `GetAllSimTraitsInfo` query to
that group, preserving the raw signed/unsigned 32-bit group identity, and refuses
foreign Sims, unsupported selectors and missing groups. A direct shared Array
cannot replace this table. The internal key can gate the first VM frame until
real data is ready; it is not a callable game service.


The current-trait helper does not add selected traits to the eligible
`GetAllSimTraitsInfo` candidates. The native Type0 caller sorts/deduplicates its
eligibility result alone. Its separate current vector is used for equipped and
conflict state; the E6100 candidate-insertion branch is gated on another trait
type. This distinction keeps a current trait out of unrelated requested groups.
