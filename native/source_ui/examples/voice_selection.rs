// SPDX-License-Identifier: GPL-3.0-or-later
//! Synthetic compiled-domain vectors; no installed files or processes used.
use external_cas_source_ui::voices;
fn main() {
    let actors = [
        0,
        1,
        u32::MAX,
        0x617715dc,
        0x64771a14,
        0x64771a15,
        0x64771a17,
        0x65771c68,
        0x65771c6a,
        0x65771c6b,
        0x66771dfd,
        0x66771dfe,
        0x687720a3,
        0x6a772389,
        0x6a77238a,
        0x6b772518,
        0x6b77251a,
        0x6b77251f,
        0x6d7728c0,
        0x6d7728c2,
        0x6d7728c3,
        0x6d7728c4,
        0x6d7728c5,
        0x6e772a55,
        0x6e772a56,
        0x6e772a5c,
        0x70772d22,
        0x70772d32,
    ];
    let mut rows = Vec::new();
    for species in 1..=6 {
        for age in [0, 1, 2, 4, 8, 16, 32, 64, 128, 256] {
            for gender in [0, 0x1000, 0x2000, 0x3000] {
                for raw in actors {
                    let v = voices::selection(species, age | gender, raw).unwrap();
                    rows.push(serde_json::json!({"species":species,"age_gender":age|gender,"raw_actor":raw,
            "resolved_actor":v.resolved_actor,"index":v.index,"ui_actor":v.ui_actor,"index_recognized":v.index_recognized}));
                }
            }
        }
    }
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({"own_synthetic_vectors":true,"rows":rows}))
            .unwrap()
    );
}
