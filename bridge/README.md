# External CAS Live bridge

External CAS can read the selected Sim and available appearance fields through
an optional Sims 4 script mod. The standalone editor and Tray workflows require
neither the mod nor Apex. The bridge registers only its named game commands.
It starts a Live session and subscribes to selection changes when explicitly
requested. It uses the game's real-time alarm scheduler for game-thread
operations. A separate worker exchanges bounded files under `ExternalCAS-Live`
in the active user profile.

## Pair with a disposable game session

1. Build the script with the installation-compatible Python 3.7 interpreter and
   the native CLI with the pinned Rust toolchain.

   ~~~powershell
   & $SimsPython -B bridge/build_ts4script.py .local/ExternalCASLive.ts4script
   cargo +1.99.0 build --locked --jobs 2 -p external-cas-link --bin external-cas-live
   ~~~

2. Place the `.ts4script` under the disposable profile's `Mods` directory and
   enable script mods. Load the disposable save and select a Sim in Live mode.
3. Run `externalcas.link.start` in the game cheat console. Use the printed
   session nonce and the game user-data root with the native CLI.

   ~~~powershell
   .\target\debug\external-cas-live.exe selection --profile "$Profile" --session $Session
   .\target\debug\external-cas-live.exe snapshot --profile "$Profile" --session $Session --sim-id $SimId
   ~~~

4. Use `externalcas.link.status` for pairing status and
   `externalcas.link.stop` to detach. Pair again after changing zones or
   restarting the game.

The nonce identifies one game session. The profile exchange trusts the local
user account and its profile permissions. Use the actual local profile and
ordinary directories. The CLI validates the session, exact Sim identity,
selection sequence, snapshot ticket and appearance revision. The native outfit
blob carries packed 64-bit color shifts and unknown fields. The `Partial`
coverage field identifies omitted lanes. Complete Sim and alternate-form
extraction remain open.

## Disposable skin-tone shift trial

The candidate uses one existing `skin_tone_val_shift` property and the native
physical-appearance refresh for an instantiated human-only Sim in paused Live
mode. Use a disposable standalone game session. A loaded Apex module permits
read-only interoperability. Production Live writes require exact-build
qualification.

1. Run `prepare-tone --direction increase` with the same profile and session
   options and optionally `--sim-id`. Inspect the exact Sim and before and
   expected shifts. The command prints the digest in the `review` field.
2. Run `externalcas.link.arm REVIEW disposable` in the game console to arm this
   exact review for 90 seconds. Run `apply-tone --review REVIEW` with the same
   profile and session options. Check the result state and obtain a fresh
   `snapshot` to compare `snapshot.revision` with the reviewed postimage.
3. Use `tone-status --review REVIEW` to reconcile a timed-out operation. Use
   `rollback-tone --review REVIEW` in the same paused session to restore the
   original value while the current state still matches the reviewed postimage.

An operation checks the original owner, save, selected Sim, outfit and observed
appearance before mutating. It attempts to restore the exact scalar preimage
on failure. `RecoveryRequired` means observed state could not be restored
exactly. Save/reload persistence and visible refresh require a real-game run.
The script applies in memory and leaves game saving to the player.

## Verification

`python -B -m unittest discover -s bridge/tests -v` exercises local fixtures.
With `CAS_LINK_PYTHON` set to an explicit test interpreter, run
`cargo test --locked -p external-cas-link --test live_cli --test python_protocol -- --ignored`
for the real CLI/file exchange against the fixture game thread and the original
authenticated wire conformance. These tests run outside the actual game.

The compatibility audit in `compatibility/` reads exact installed bytecode
signatures with the matching interpreter without executing game code. Use an
authorized installed archive. Evidence and the native SDK are documented in
[native/link](../native/link/README.md). All bridge source is GPL-3.0-or-later.
