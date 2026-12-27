# Own AS3 fixtures

The adjacent AS3 source and SWFs are original tests, GPL-3.0-or-later unless
an explicit SPDX header states otherwise, with no
installed game/creator art, source, fonts or user content. The two opt-in GFx
fixtures are MissingReadFixture (same-named source) and separate-class-init,
assembled from the accompanying FixtureMain, casfixture.InitState and
casfixture.InitChild. The separate DoABC tags reproduce circular class
initialization without modifying any installed movie. The source methods
produce the actual trace results asserted in vm.rs; no test result is patched.

The committed small SWFs are compiler output for repeatable offline tests;
ordinary mode and opt-in mode execute exactly the same fixture bytes.

ExcessArgsFixture.as compiles to the same-named SWF with upstream ASC and
Ruffle's playerglobal_import.abc. It tests surplus method/event arguments,
missing required arguments, typed errors, native method arity and rest arrays.

FiniteDepthFixture uses the same compiler/import. Its finite method recurses 32
times; its caught and uncaught infinite methods exercise real error 1023 and
successful later callbacks. The default Player is tested independently.

`bitmap_lifecycle` contains an own-source root and a small own AssetLoader
protocol class, plus their combined SWF. Compile AssetLoader.as to ABC with
ASC, import that ABC when compiling BitmapNativeReadyFixture.as, then place its
DoABC tag before the root DoABC in the combined movie. No installed script is
used. The offscreen bitmap_readiness example generates its four RGBA pixels in
memory and checks strict/default Loader behavior, seven forbidden mutations,
own-content transfer, actual GPU pixels and withholding completion after a
throwing source handler. Its namespace is a test of the host callback protocol;
it does not contain the original game's AssetLoader implementation.

OwnMissingVisibilityFixture is an original MIT OR Apache-2.0 source fixture.
Compile its source with upstream ASC/playerglobal_import.abc, then place the
result in a one-frame own movie containing a new named PlaceObject3 with only
its final visibility byte absent. The test executes the same bytes in strict
and opt-in modes. The constructor, rather than the adapter, assigns visibility.
No installed symbol bytes or unobserved native padding byte are included.
