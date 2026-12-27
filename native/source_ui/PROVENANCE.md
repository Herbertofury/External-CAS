# Original movie runtime provenance

The Rust adapter is GPL-3.0-or-later. The interpreter and GPU backend are Ruffle
0.7.1, MIT OR Apache-2.0, based on upstream revision
`1d7cf3b68281a3b857bdac8e247d346e76aba685`. Applicable notices are retained in
[RUFFLE-LICENSE.md](RUFFLE-LICENSE.md).

All four Ruffle dependencies use the immutable compatibility fork revision
[`574df68fc54c3e4a60d15308b07a280b3447c552`](https://github.com/Herbertofury/ruffle-external-cas/commit/574df68fc54c3e4a60d15308b07a280b3447c552).
Its source-file changes cover imported AVM2 movie/domain initialization,
class-only/per-instance placement, retained native function handles, visible VM
errors and SWF writing. The workspace lockfile and dependency declarations
select this revision together. No upstream contribution or endorsement is
implied.

Own-source AS3 fixtures cover named parent construction, class-only placement,
per-instance class isolation and retained callback/cross-runtime handle behavior.
The tiny SWF fixtures are compiled from that accompanying source. They contain
no installed game art, fonts, movies, scripts, creator content or user data.

The desktop app prepares sources and owns the interpreter on a dedicated actor.
It shares the existing wgpu instance, adapter, device and queue, presenting an
RGBA8 premultiplied transparent texture without production CPU readback.
`--source-ui-root MOVIE --source-ui-locale ll_cc --ui-assets PACKAGE
--source-ui-strings STRINGS_PACKAGE` is an
explicit compatibility inspection path while original control bindings and
movie initialization remain incomplete. It records VM/unbound-service failures
and returns a failed diagnostic result rather than declaring full UI support.

The full source dependency graph, source provider priority, localization,
Scaleform extensions, widget placement/lifecycle, keyboard/IME behavior and
native service protocols remain qualification gates. Original source button
actions must retain their meanings: CAS's accept triangle is not pose playback.
Unsupported host services never fabricate Sim/catalog/account data or mutation
success. Installed original resources are read locally and are never bundled.

The source-only opt-in GFx profile adds early publication of the actual class
identity during circular initialization and Undefined for absent public reads.
Both Player switches default false. Ordinary Flash semantics remain unchanged.
Own-source fixtures retain strict errors and verify the actual reentrant method,
getter exceptions and sealed writes. Independent native GFx cinit equivalence
is not claimed. Only an explicitly selected original UIContainer inspection
profile may enable both through the trusted configure_player seam. No ABC,
original field default, source error, pack entitlement or user data is replaced.

The third source-GFx switch drops surplus arguments only for bytecode methods.
It defaults false and preserves missing required arguments, typed coercion,
native builtin arity checks and variadic collection. The own-source
ExcessArgsFixture exercises the same bytes in strict and opt-in modes. No
private diagnostic depth guard is included in the immutable dependency pin.


The fourth opt-in source-GFx switch allows only transfer of a Loader's own
exposed content out and back to its own empty Loader. Unknown children and
indexed/reorder mutations retain 2069. An optional disabled-by-default bitmap
observer reports actual renderer registration and original COMPLETE-handler
boundaries without VM reentry. Own RGBA/strict/error fixtures and a read-only
unchanged original component load/replacement are recorded in
`evidence/bitmap-lifecycle-qualification.json`. No original script is rewritten.

A separate native-host dependability setting bounds source calls at an explicit
depth. The selected UIContainer profile may set 128; default None leaves the
ordinary Flash path unchanged. Overflow raises actual VerifyError1023, unwinds
the per-Player counter, and leaves missing-service/source failures visible.
`evidence/finite-depth-qualification.json` records own caught/uncaught tests and
the actual unresolved source cycle. This is not native GFx-limit equivalence.
Neither private stack instrumentation nor proprietary assets enter the pin.
