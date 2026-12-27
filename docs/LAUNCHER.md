# Open External CAS on Windows

Double-click **Open-External-CAS.cmd** to open the native workspace on the
Library page. You can launch with the game closed and import a save, a Tray
household, or an existing project from the app. The launcher uses
`external-cas.exe` beside the script when present, or the checkout's
`target\release\external-cas.exe`. It uses the current Windows execution
policy and runs with your ordinary user permissions.

## Open selected sources

From PowerShell, pass any mix of Sims save files, Tray folders, External CAS
project folders, and `.casdraft` files. Repeat entries are ignored.

~~~powershell
.\Open-External-CAS.ps1 -Source @('D:\Work\Slot_00000001.save', 'D:\Work\Tray Copy') -Page library
~~~

You can also pass source paths as positional arguments to the command
launcher. Quote paths containing spaces.

~~~powershell
.\Open-External-CAS.cmd "D:\Work\First Tray" "D:\Work\Second Tray"
~~~

`-Page` accepts `library`, `edit`, `transfer`, `history`, and `live`.
`-SimId` accepts the exact positive decimal Sim ID. `-OpenAll` opens all
imported Sims. Use `-GameRoot` for the installed Sims 4 folder and
`-AssetRoot` for package files or directories you select. `-PortableRoot`
keeps application working data in a separate app-owned directory.

## Open the native room

`-Room` opens the 3D room for one Sim. Pair the source with its exact
`-SimId`, or give the launcher one `.casdraft` file, which represents a
single Sim. The workspace checks the ID against its indexed sources and
reports a missing or ambiguous match.

~~~powershell
.\Open-External-CAS.cmd -Offline -Room -GameRoot "D:\The Sims 4" -SimId 12345 "D:\Work\Slot_00000001.save"
.\Open-External-CAS.cmd -Offline -Room -UseConfiguredGameRoot "D:\Work\One Sim.casdraft"
~~~

`-UseConfiguredGameRoot` reads the installation path from the existing
validated Apex configuration. It works with `-Offline` and does not start
the game. Choose it or `-GameRoot`.

## Opt in to Apex

~~~powershell
.\Open-External-CAS.cmd -Apex -Page live
.\Open-External-CAS.cmd -Apex -Preview
~~~

`-Apex` binds the owner CLI. `-Preview` opens the Game preview tab,
where **Start preview** requests the paired game's viewport. The default
launch and `-Offline` start without an Apex binding.

The default Apex binding uses the sibling Apex checkout's
`.local\agent-runtime\sims4.local.json` and
`.local\agent-runtime\Scripts\cli-anything-sims4.exe`. The launcher
checks the reviewed CLI SHA-256, configured native pins, and disposable
runtime journal. To use another reviewed local binding, pass
`-ApexConfig` and, if selecting another CLI executable, both `-ApexCli`
and its approved `-ApexCliSha256`. Apex checks the running game identity
before handling requests.

### Open the active Live Sim

~~~powershell
.\Open-External-CAS.cmd -Apex -OpenActive
.\Open-External-CAS.cmd -Apex -OpenActive -Room -UseConfiguredGameRoot
~~~

`-OpenActive` starts on Live and creates a separate draft from the current
Sim after Apex verifies the session. The second command also requests the
native 3D room. Use the matching registered game installation for that room.
Choose a separate launch for imported source selection or Game preview.

## Inspect the original UI

`-OriginalUI` opens the native room with the original movie inspection
enabled. This is diagnostic and incomplete. Some host bindings remain
unresolved. The currently qualified locale is `en_us`. The launcher checks
the selected game's `Data\Client\UI.package` and
`Data\Client\Strings_ENG_US.package` as DBPF packages. If the English
strings package is elsewhere, select it explicitly with `-LocaleStrings`.
The original movie defaults to `UIContainer`.

~~~powershell
.\Open-External-CAS.cmd -Offline -OriginalUI -GameRoot "D:\The Sims 4" "D:\Work\One Sim.casdraft"
~~~

An optional reviewed `-MovieSelection` JSON array requires its approved
`-MovieSelectionSha256`. The launcher validates the array and its exact
local GFX provider pins before forwarding it to the native runtime. When
using movie overrides from the checkout without a colocated executable, the
launcher prefers the available debug diagnostic build because the override
flag is new. Use `-Binary` to select another build that supports it.

~~~powershell
.\Open-External-CAS.ps1 -Offline -OriginalUI -GameRoot "D:\The Sims 4" -Source "D:\Work\One Sim.casdraft" -MovieSelection "D:\Work\reviewed-movies.json" -MovieSelectionSha256 $approvedDigest -PlanOnly -Json
~~~

## Validate a launch or collect a diagnostic

Use `-PlanOnly -Json` to inspect the chosen release and the launch plan
without starting the app. `-Binary` selects an explicit release executable.
`-BinarySha256` requires the corresponding approved digest.

For an isolated offline readiness check, give the app a fresh portable data
directory and a new report filename in a private scratch directory.

~~~powershell
New-Item -ItemType Directory ".local\launcher-check"
.\Open-External-CAS.cmd -Offline -Hidden -ExitOnReady -PortableRoot ".local\launcher-check\Portable data" -Report ".local\launcher-check\workspace.json" -Json
~~~

The launcher waits for the native app to exit and reports its exact executable
hash and exit status. It refuses an existing report file.

The repository test exercises the command launcher, path quoting, rejected
options, and an actual hidden offline launch. It accepts an optional
`-CheckApexPins` to validate the sibling binding without requesting a game
session.

~~~powershell
pwsh -NoProfile -File .\tools\test_launcher.ps1 -OutputDirectory ".local\launcher-proof" -CheckApexPins
~~~
