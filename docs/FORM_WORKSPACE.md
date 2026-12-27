# Household imports and form drafts

Start the workspace with `--workspace`. Add each save copy, Tray project or
local household as a separate `--workspace-source PATH`. Use
`--workspace-sim ID` to select a single unambiguous identity. Open all
local members with `--workspace-open-all`.

## Live Mode

The local Apex test adapter takes `--apex-owner CLI SHA256 CONFIG`. These
values bind the installed CLI and its reviewed configuration. Keep the
configuration private and retain the same binding while an operation is
pending. Choose one import mode.

| Option | What opens |
| --- | --- |
| `--apex-open-active` | The Sim currently controlled by the game |
| `--apex-open-member ID` | One verified, present member of that household |
| `--apex-open-household` | All present members of that household in separate tabs |

Add `--apex-preview` to keep the game visible during a Live import. Each
draft is independent. The preview runs only while visible. A new stream
requires a fresh identity check. A changed roster, pending preview or
different appearance during a household read can prevent the import.
Existing drafts remain available.

## Offline form branches

Supply `--workspace-forms FILE SHA256` with a matching save copy. The file
is the exact canonical export of `verified_forms_export`. The export
and the save must refer to the same source. The app identifies which form
records are native to the save and which are available only from the seal.
The latter are appearance records. They cannot establish occult membership.

To edit two alternatives, create two branches of the same sealed form.
Preview the exact rows, confirm the intended edits, then compare branches.
Choices apply to individual parts, brightness, saturation, hue or opacity.
Use **Keep current** to preserve an existing value and **Apply incoming** to
take the reviewed value. Changes to independent channels can coexist.
No choice is preselected for a conflict. Restore the latest history position
before merging to retain any redo entries.

## Headless access

Build `cas-form-draft` from the `external-cas-tray` crate. Run it in a
private, detached project directory. The command accepts one JSON object
on stdin. Both source files, every archive and every new output must be
ordinary filenames in that directory. Use the Rust protocol
`external-cas/form-draft-command/1` or the ten `form_draft_*` operations of
the shared local SDK. The SDK also requires the exact choice preview hash
for a merge. If the source, archive history or selected rows differ from
the review, compare again against the current files.

Keep visual comparisons, paid packages, Sims, project drafts, screenshots,
save files and configuration outside a published source tree.
