// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit read-only source comparison. Output contains private names/pins.
use external_cas_source_ui::tag_definitions::TagDefinitionsSnapshot;
use std::{path::Path, sync::atomic::AtomicBool};
fn main() -> Result<(), String> {
    let provider = std::env::args()
        .nth(1)
        .ok_or("explicit selected TagDefinitions provider required")?;
    let source = TagDefinitionsSnapshot::load(Path::new(&provider), &AtomicBool::new(false))?;
    let rows = source
        .rows
        .iter()
        .map(|r| serde_json::json!({"name":r.name,"value":r.value,"name_hash":r.name_hash}))
        .collect::<Vec<_>>();
    println!("{}",serde_json::to_string_pretty(&serde_json::json!({"private":true,"pin":source.resource.pin,"rows":rows,"schemas":source.resource.document.schemas,"game_contacted":false})).map_err(|e|e.to_string())?);
    Ok(())
}
