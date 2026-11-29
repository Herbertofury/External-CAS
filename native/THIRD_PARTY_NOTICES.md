# External CAS native source notices

The combined External CAS application and derived format/math implementations
are licensed GPL-3.0-or-later. The complete license is available in
`assets/LICENSE-GPL-3.0.txt`. The session component is MIT and retains that
license separately. Third-party dependency licenses continue to apply.

These are Rust ports and implementations based on the owner's recovered
External CAS work and the sources documented below. No endorsement by the
original authors is implied.

- C. Marinetti (CmarNYC) and contributors: TS4CAS Tools and TS4SimRipper,
  GPL-3.0-or-later. CASP/RIG/GEOM, textures, native skin resources, morphology
  and transformation behavior retain their applicable provenance. Exact
  revisions, source hashes and comparison boundaries appear in
  `assets/README.md`, `scene/PROVENANCE.md` and `morph/PROVENANCE.md`.
- blancodagoat and Blender Sims 4 GEOM contributors: GPL-3.0-or-later GEOM
  format research/reader behavior, with the pinned revision in `assets/README.md`.
- Sims4Tools/s4pi contributors: GPL-3.0-or-later thumbnail ALFA container
  layout research, revision `fff19365a12711879bad26481a393a6fbc62c465`.
- Recovered source-tool animation research retains the attribution and
  comparison boundaries in `animation/README.md` and `animation/VALIDATION.md`.
- Native Tray schema and wire-field references are documented in
  `tray/PROVENANCE.md`.
- Installed GFX/UI format adapter references and boundaries are documented
  in `fidelity/`. Game resources are separate local inputs, not licensed by
  this project's source license.
- Ruffle LLC and contributors: Rust AVM/display-list/SWF/GPU implementation,
  MIT OR Apache-2.0. The source UI adapter pins a source-only compatibility fork
  based on upstream `1d7cf3b68281a3b857bdac8e247d346e76aba685`.
  Full notices, exact fork revision and compatibility boundaries are retained
  in `source_ui/RUFFLE-LICENSE.md` and `source_ui/PROVENANCE.md`. Its small test
  movies are compiled from the accompanying original test source.

- The pinned `tempfile` 3.27.0 dependency (MIT OR Apache-2.0) is used
  in the viewport capture writer for same-directory, no-replace output.

- Creator Studio media uses image-rs `png` 0.18.1 and `gif` 0.14.2
  (MIT OR Apache-2.0), `imagequant` 4.4.1 (GPL-3.0-or-later),
  OxideAV `oxideav-core` 0.1.43 / `oxideav-h264` 0.1.12 /
  `oxideav-aac` 0.1.7 (MIT), and `mp4` 0.14.0 (MIT).
  The application implements its own bounded adapter for published encoder
  macroblock display cropping, integer MP4 timing, AAC presentation edits and
  explicit color metadata. Exact crate checksums are in Cargo.lock.
- Creator Studio local music uses Symphonia 0.6.1 (MPL-2.0), Rubato 5.1.0
  and audioadapter-buffers 5.1.0 (MIT), and Hound 3.5.1 (Apache-2.0).
  No music or game/creator content is bundled. The independent FFmpeg test
  oracle is not a product runtime dependency or redistributed encoder.
- Creator Studio native Windows playback uses Rodio 0.23.0
  (MIT OR Apache-2.0), with its `playback` feature and default decoder features
  disabled, and CPAL 0.18.2 (Apache-2.0) for the operating system audio device.
  Rodio's source is copyright The Rodio Project Contributors. Exact upstream
  license declarations are retained at
  <https://docs.rs/crate/rodio/0.23.0/source/Cargo.toml> and
  <https://docs.rs/crate/cpal/0.18.2/source/Cargo.toml>.
  The application supplies already edited PCM; these dependencies do not
  download music or invoke an external encoder.
- Creator console cancellation uses `ctrlc` 3.5.3 (MIT OR Apache-2.0).
  The headless renderer uses `pollster` 0.4.0 (MIT) for initialization.
- Creator household downloads use `zip` 9.9.0 (MIT), with default features
  disabled and `deflate-flate2-zlib-rs` selected. The flate2/zlib-rs Rust
  compression implementation preserves native files without an external archiver.
- Creator Windows HTTPS publication uses `windows-sys` 0.61.2
  (MIT OR Apache-2.0), Microsoft's Rust bindings to the operating system's
  WinHTTP service. No HTTP helper executable or bundled TLS/codec C library
  is introduced by this adapter. Exact transitive identities are in Cargo.lock.

Game and creator resources, private Sims, extracted fonts/atlases, textures,
meshes, portraits and reference frames are not included or sublicensed. The
application reads authorized installed content locally and retains exact source
identity and hashes. No game engine, Scaleform runtime or decompiled vendor
binary is bundled.

The full dependency license bundle and final corresponding-source audit are
release gates; this source checkpoint is not a distributable acceptance claim.
