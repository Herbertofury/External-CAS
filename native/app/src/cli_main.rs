// A real Windows console executable, sharing every service with the GUI.
// No GPU/window is initialized for inventory, planning, inspection or sharing.
const CLI_ONLY: bool = true;
include!("main.rs");
