# Offline Sims 4 saves

`cas-save` reads The Sims 4 DBPF 2.1 saves directly. It resolves households
and Sims by their stored 64-bit identifiers, reads exact native occult forms
and outfits, and creates revision-checked save copies. The same functions
are available in the `external_cas_tray::saves` Rust module.

## Commands

| Command | Result |
| --- | --- |
| `cas-save browse DIRECTORY` | Save slots and available `.verN`, `.day.verN`, and `.week.verN` backups. Candidate failures appear on their own rows. |
| `cas-save inspect SAVE` | Slot, household and Sim index with a complete-file SHA-256 revision. |
| `cas-save search SAVE QUERY` | Case-insensitive names and exact Sim or household IDs. |
| `cas-save sim SAVE SIM_ID` | Base and stored occult forms, genetics, modifiers, outfits, layers, part IDs, color shifts, traits and native message revisions. |
| `cas-save native-sim SAVE SIM_ID` | Exact native SimData protobuf in a JSON byte array with its revision. Keep this data local unless the owner chooses to share it. |
| `cas-save draft-inspect SAVE [all \| sim SIM_ID \| household HOUSEHOLD_ID \| sims SIM_ID ...]` | Exact source and Sim scope for an editable draft, with outfit-part selections usable for copying. |
| `cas-save compare BEFORE AFTER` | Added, removed and changed household and Sim IDs and slot metadata changes. Record revisions include opaque fields, so a changed record can reflect gameplay data. |
| `cas-save validate SAVE` | Report of the selected DBPF resource and modeled native scopes. Check `result.valid` and the per-Sim `issues` list. |
| `cas-save copy SOURCE NEW_OUTPUT SAVE_REVISION` | Byte-identical verified snapshot. |
| `cas-save edit SOURCE NEW_OUTPUT SAVE_REVISION PATCH_JSON` | One appearance operation written to a new verified snapshot. |
| `cas-save edit-batch SOURCE NEW_OUTPUT SAVE_REVISION PATCH_JSON` | Apply an array of patches in order and publish one verified snapshot, with before/after revisions for each changed Sim. |
| `cas-save copy-part SOURCE NEW_OUTPUT SAVE_REVISION SLOTS_JSON` | Copy a CAS part between compatible existing outfit slots. The JSON contains `from` and `to` selections returned by `draft-inspect`. |

Use a decimal or `0x`-prefixed identifier on input. JSON returns 64-bit
identifiers and packed color shifts as hex strings. Successful commands
return `{"ok":true,"result":...}`. Command errors return
`{"ok":false,"error":"..."}` with a nonzero exit status.

## Edit one native outfit part

Read the complete source revision from `inspect`. Read the Sim revision, form
selector, outfit ID, zero-based part index, body type and original part ID
from `sim`. Use those values in the patch and provide a CAS part ID that suits
the selected body type.

```json
{
  "sim_id": "0x01e3456789abcdef",
  "expected_sim_revision": "<revision from cas-save sim>",
  "form": {"kind": "base"},
  "operation": {
    "kind": "set_outfit_part",
    "outfit_id": "0x0000000000000065",
    "part_index": 1,
    "expected_body_type": 9,
    "expected_cas_part_id": "0xabcdef0000000006",
    "cas_part_id": "0xadcd1fed89000004"
  }
}
```

For an occult form, use its actual selector, such as
`{"kind":"occult","index":0,"occult_type":2}`. Outfit IDs must be unique
within the selected form, and an edit verifies the original part and body type.
Other supported operations use these fields in `operation`.

| Operation `kind` | Fields |
| --- | --- |
| `set_skin_tone` | `expected_skin_tone` (hex string or `null` for absent), `skin_tone` (hex string). |
| `set_outfit_color_shift` | `outfit_id`, `part_index`, `expected_body_type`, `expected_cas_part_id`, `expected_color_shift`, `color_shift`. The selected outfit must already store a shift for that part. |

For `edit-batch`, put the patch objects in an array. Each
`expected_sim_revision` refers to the original input save. Each operation's
expected field values are checked in array order, so a later edit against a part
changed earlier must name the value after the earlier edit. Any failed check
prevents publication.

Target a new filename in an existing isolated output directory on a filesystem
that supports hard links, such as NTFS. The source is opened read-only. The
writer streams and verifies its exact revision, synchronizes a staging file,
reopens it with the DBPF reader, then atomically publishes it without replacing
an existing path. Semantically unchanged edits create byte-identical copies.
The input is the rollback copy. A power loss or process termination can leave
a dot-prefixed `.external-cas-save-*.pending` file alongside the intended
output. Published filenames contain a verified complete file.

## Save-backed editor tabs

Open a `SaveDocument` and call `import_draft(SaveSelection::Sim(id))` to get an
independent `ProjectDraft` for one Sim. Use `Household(id)` for its stored
member order, `Sims(ids)` for an explicit ordering, or `All` for the saved
Sim record order. Missing member records and duplicate IDs are reported.

The editor uses the same `appearance`, `slot_view`, `apply_slot`,
`apply_color_shift`, undo and redo methods as a Tray-backed draft.
`native_sims` borrows the complete current SimData messages and
`save_source` supplies the original save revision and selected identities.
`copy_outfit_part` works inside a tab and `copy_outfit_part_from` uses the
current revision of an independent source tab. Both require matching body
types and exact part selections.

Call `publish_save` with the current draft revision and a new output path.
Publication rechecks the complete source revision and writes all accumulated
changes as one transaction. Reopen the result to make it the source of a new
draft. Preset/sculpt IDs, custom slider values, genetics, physique, unrelated
forms and mod fields travel with the original SimData bytes through these edits.
The copy operation applies a single CAS part to an existing slot. Creating a
whole Sim requires dedicated identity and cross-reference handling.

## Format and verification

The wire parser retains unrecognized fields, field order and original encodings.
An edit replaces only the selected wire value and updates any enclosing length
fields, the selected DBPF payload and affected index offsets. The writer retains
the target resource's compression mode and preserves every other resource's
stored bytes. Supported storage modes are uncompressed, RefPack and zlib.
Edits require one live SaveGameData resource and an index without a hole table
or overlapping storage for that resource.

The contract follows SaveGameData, HouseholdData, SimData, OutfitData and
PersistableOccultTracker from [LlamaLogic's published schema](https://github.com/Llama-Logic/LlamaLogic/tree/3afbfd89fca82b97c65ce47dd168f99d6c5ddeaa/LlamaLogic.Protobuf/Protos).
The DBPF resource type and household/Sim navigation were cross-checked against
[Sims4Viewer's save reader](https://github.com/zsofts/Sims4Viewer/blob/3ca6d63cca4cf5b525241af8c3982236455fa0a0/ts4/saves.py).
Optional outfit part and body-type wrappers can both be absent on an empty
native outfit. Present arrays must align. Native occult trackers are read from
their stored fields, including forms that differ from the current occult mask.

Run `cargo +1.99.0 test --locked --jobs 2 -p external-cas-tray` on Windows.
The synthetic fixtures exercise DBPF position and compression variants, exact
unknown-field preservation, copy identity, concurrent source changes,
non-overwrite behavior, multi-Sim drafts and ordered batch operations.
Private offline qualification opened three authorized
copies, verified all byte-identical copies, independently decoded two base
outfit edits and one occult-form edit, and confirmed exact preservation of every
unrelated compressed resource. Game loading and persistence, desktop editing,
Sim and household creation, and live synchronization have separate acceptance gates.
