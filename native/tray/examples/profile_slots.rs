//! Measure the complete slot view requested by the editor, without changing a project.
use external_cas_tray::{reopen_project, ProjectDraft};
use sha2::{Digest, Sha256};
use std::{hint::black_box, path::Path, time::Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let root = arguments.next().ok_or("Provide a verified project")?;
    let frames = arguments.next().ok_or("Provide a positive sample count")?.parse::<usize>()?;
    if arguments.next().is_some() || !(1..=1_000_000).contains(&frames) {
        return Err("Expected a project and 1 to 1,000,000 samples".into());
    }
    let project = reopen_project(Path::new(&root))?;
    let draft = ProjectDraft::from_project(&project)?;
    let count = draft.slots()?.len();
    if count == 0 { return Err("No editable slots in selected project".into()); }
    let mut hash = Sha256::new();
    let start = Instant::now();
    for frame in 0..frames {
        let slots = black_box(&draft).slots()?;
        let slot = black_box(&slots)[frame % count].clone();
        hash.update(serde_json::to_vec(&slot)?);
    }
    let elapsed = start.elapsed();
    println!("{}",serde_json::json!({"frames":frames,"slots":count,"revision":draft.revision(),
        "selection_digest":format!("{:x}",hash.finalize()),"elapsed_us":elapsed.as_micros()}));
    Ok(())
}
