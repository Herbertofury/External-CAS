# Native portrait sources

The portrait module reads existing images on a worker and returns an egui
image whose longest side is at most 256 pixels. It reuses the native
thumbnail decoder for plain PNG, JPEG and JPEG with an embedded ALFA PNG.
Resampling respects transparency. Source files and their thumbnails are
read-only.

- `project_portraits` returns one entry per native household Sim, in
  native order. `inspect_project_portraits` reports missing, ambiguous,
  unlinked or unsupported images individually. It joins the household Sim
  to a single Tray metadata Sim by exact name and stored demographics, then
  reads the `.sgi` whose instance matches that metadata Sim ID. The metadata
  and native Sim ID namespaces are independent. Unrecognized containers and
  malformed supported image payloads produce distinct results.
- `project_household_portrait` reads a plain `.hhi` associated with the
  exact Tray household instance. Multiple verifiable sizes can supply the
  same household row. The function chooses the largest decodable image and
  reports an ambiguity through an absent result when distinct images tie.
  A household portrait can serve as a fallback when the verified Tray
  household has exactly one member and that member's `.sgi` is unavailable.
- `save_cover` reads DBPF resource `00000014:00000000:0000000000000000`.
  The type is the saved last-played household cover. `save_portrait` binds
  it to a Sim only when the active household's roster and its linked Sim
  records both identify that Sim as its sole member. It also verifies the
  save revision on the handle used to read the cover. List builders can call
  `singleton_save_portrait` once with their existing save document.

The two approved Tray snapshots each have an exact Sim association, one
`.sgi`, two `.hhi` files and an empty embedded-image section. All six
portrait files are opaque containers. LlamaLogic's documented translucent
JPEG API accepts an existing JPEG containing an alpha plane. The copied
Tray containers supply no supported plaintext image to that API or to
External CAS. The approved save copies contain three readable JPEG-alpha
household covers and two verified singleton Sim associations.

## Attach an existing local portrait

When the native sources have no usable image, the app can read a supplied
PNG or JPEG from the same copied project. Keep attachments in the
project's `portraits` folder next to `ExternalCasProject.json`. Name the
image with the native Sim ID as lowercase, 16-digit hexadecimal with a
`0x` prefix, for example `0x000000000000002a.png` or
`0x000000000000002a.jpg`. Add the corresponding entry to
`portraits/index.json`.

```json
{
  "schema": 1,
  "project_revision": "<lowercase SHA-256 of ExternalCasProject.json>",
  "portraits": [
    {
      "sim_id": "0x000000000000002a",
      "sim_revision": "<lowercase SHA-256 of the native SimData>",
      "image_sha256": "<lowercase SHA-256 of the attached image>",
      "format": "png"
    }
  ]
}
```

The Rust project API returns the required pins from a verified local
snapshot. Call `reopen_project` on the copied directory and use
`manifest_sha256()` for `project_revision`. Find the selected household
member in `household().sims` and use its `sim_id` and `native_sha256`.
The `format` field accepts `png` or `jpeg`. The reader checks the image
digest, signature and project and Sim revisions. It rejects duplicate
bindings, linked paths and files outside the project's portrait directory.
The attachment is an explicit association made by its provider.

The default tests cover alpha extraction, bounded scaling, independent ID
namespaces, a verified plaintext household fallback, and attachment
identity, digest and stale revision checks. The opt-in
`approved_native_portrait_sources` test takes explicit path lists through
`EXTERNAL_CAS_PORTRAIT_TRAY_PROJECTS` and `EXTERNAL_CAS_PORTRAIT_SAVES`.
Use the host path separator and approved copied inputs. The test checks
three save covers, two singleton associations, unsupported Tray payloads,
and unchanged source revisions.

Format references include the [LlamaLogic translucent JPEG API](https://llama-logic.github.io/LlamaLogic/packages/LlamaLogic.Packages.Formats.Ts4TranslucentJointPhotographicExpertsGroupImage.html),
the [LlamaLogic resource type list](https://llama-logic.github.io/LlamaLogic/packages/LlamaLogic.Packages.ResourceType.html),
the [save cover description](https://thesims4moddersreference.org/reference/file-types/#save-game-household-thumbnail),
and [Sims4Viewer's pinned save reader](https://github.com/zsofts/Sims4Viewer/blob/3ca6d63cca4cf5b525241af8c3982236455fa0a0/ts4/saves.py).
