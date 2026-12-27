// SPDX-License-Identifier: GPL-3.0-or-later
use std::{env, path::PathBuf, process::Command};

#[test]
#[ignore = "requires explicit CAS_LINK_PYTHON; tests real file exchange against a fixture game thread"]
fn native_cli_and_python_game_thread_share_review_snapshot_and_rollback() {
    let python = env::var_os("CAS_LINK_PYTHON").expect("set CAS_LINK_PYTHON to the interpreter");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let oracle = root.join("bridge/tests/live_cli_oracle.py");
    let output = Command::new(python)
        .args(["-B"])
        .arg(oracle)
        .arg(env!("CARGO_BIN_EXE_external-cas-live"))
        .current_dir(root)
        .output()
        .expect("run the Python fixture relay");
    assert!(
        output.status.success(),
        "relay fixture failed with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
