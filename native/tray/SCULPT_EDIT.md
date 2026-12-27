# Selective native appearance editing

The Rust editor operates on the existing native SimData records in a local
`ProjectDraft`. It supports isolated save copies and Tray projects. It accepts
typed selections and values, with exact Sim and form revisions attached to each
destination.

1. Read a selected Sim's bytes through the draft and call
   `inspect_sculpt_fields` with its base or exact occult selector.
2. Use `diff_sculpt_fields` to review native values and presence. Use
   `plan_sculpt_copy` with one or more paths, or with no path list to select all
   compatible differences. The source may be another Sim, another form, or a
   retained snapshot. A manually edited patch carries each reviewed old and new
   value. Missing old or new values represent addition or removal.
3. For different outfit IDs or part positions, use `plan_outfit_field_copy`
   with both exact paths. The selected fields must have the same native body
   type. To copy a color separately, select the color path alone.
4. `preview_sculpt_patch` exercises the edit and reads it back without touching
   a draft. `apply_sculpt_patches` applies reviewed changes across forms and
   Sims against one draft revision. Combine changes to one form in one patch.
   Publish through the usual isolated save or Tray copy path.

| Selection | Stored representation |
| --- | --- |
| Visible or inherited sculpt/preset | Individual repeated unsigned sculpt ID |
| Visible or inherited modifier | Native key in the face, body, aged face, or aged body list. The exact fixed32 amount bits and an absent amount are distinct. |
| Physique | Exact visible or inherited native text. `change_physique_axis` replaces one numeric term and retains surrounding whitespace, other terms, and delimiters. |
| Skin and texture | Native skin tone ID and exact fixed32 value shift. Custom texture belongs to the base Sim. |
| Inherited or growth genetic part | Exact list, part ID, and body type. Optional color, object ID, and layer are independently preserved when editing another member of the record. |
| Existing outfit part, color, or layer | Exact outfit ID, part position, and body type. Each selected value is edited independently. Use the native outfit row editor for inserting and removing outfit parts as a unit. |

Native IDs use hexadecimal strings in JSON. Floats use unsigned IEEE 754 bits
so that values such as negative zero survive the review step. New float
amounts must be finite. Native resource lookup and the installed part's
compatibility are caller responsibilities.

Occult selections carry the stored ordinal and optional native occult type,
plus both Sim and form hashes. A changed ordinal, type, identity, hash, or
reviewed value causes a conflict. Duplicate native keys and duplicate patch
paths are rejected. A record with an unknown sibling field can retain that
field during an edit. Removing the record would also remove its unknown data,
so the editor rejects that removal. Unkeyed modifiers remain in the native
message and have no individual selector.

Copy-all compares the addressable fields by native identity. It includes
additions and removals where the wire fields support them. Outfit rows with
different IDs, positions, or body types require an explicit pair. Absent
outfit color and layer arrays remain absent. The full diff also exposes paths
that require an explicit outfit mapping. A custom texture is included in a
copy-all operation only when both selected forms are base. Stored repeated
entries retain their relative order. Newly added entries are appended.

Edits splice existing native fields in place and update affected wrapper
lengths. Unchanged encoded values, unknown fields, neighboring forms and
unrelated Sim state remain byte exact. Raw outfit colors are preserved as
unsigned 64-bit values. Individual field restoration uses a retained snapshot
as the source. Undo restores the entire original byte sequence, including
original encodings and wrapper presence.

The tag layouts follow the existing native appearance readers and their
[schema provenance](PROVENANCE.md). The generated qualification fixtures check
write and independent readback, cross-Sim and cross-form copying, stale and
ambiguous selections, mixed packed and unpacked values, unknown field
preservation, whole-batch rollback, and byte-identical Tray portraits.
The opt-in `qualify_copied_save_cross_form_sculpt` test accepts an authorized
disposable save at `EXTERNAL_CAS_SCULPT_SOURCE` and checks its pinned
`EXTERNAL_CAS_SCULPT_SOURCE_SHA256`. It copied a shared native slider from one
Sim's base form to another Sim's occult form in the approved prelaunch save
copy, then verified publication, independent readback, every other Sim's bytes,
and exact undo. Installed-mod control mappings, in-game appearance parity,
and game reload behavior require separate runtime qualification.
