//! Run only on the disposable, explicitly selected QA household.
//! The same Connection, option builder and review methods serve the Live tab.
use super::*;
use external_cas_tray::{
    saves::SaveId,
    sculpt_edit::{SculptChange, SculptPatch, SculptPath, SculptValue, inspect_sculpt_fields},
    sha256,
};
use std::{env, fs, time::Instant};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    cli: PathBuf,
    cli_sha256: String,
    config: PathBuf,
    config_sha256: String,
    pid: u32,
    script_sha256: String,
    expected: OwnerObservation,
    color_a: String,
    color_b: String,
    mode: String,
}

fn step(conn: &mut Connection, ctx: &egui::Context, job: Job) {
    assert!(!conn.busy());
    conn.submit(ctx, job);
    assert!(conn.busy(), "{}", conn.status);
    let deadline = Instant::now() + Duration::from_secs(250);
    loop {
        conn.update(ctx, true);
        if !conn.busy() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Timed out. Inspect retained Apex receipts before taking any further action."
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!("{}", conn.status);
    assert!(
        conn.unresolved.is_none(),
        "Submission needs verification. Do not repeat it."
    );
}

fn selected(binding: &OwnerBinding, plan: &Plan) -> OwnerObservation {
    let mut client = OwnerClient::start(binding, Duration::from_secs(50)).unwrap();
    let apex = client.apex_status().unwrap().result.unwrap();
    assert!(apex.isolated && apex.owner_ready && apex.script_connected && apex.event_loop_ready);
    assert_eq!(apex.pid, Some(plan.pid));
    assert_eq!(
        apex.script_sha256.as_deref(),
        Some(plan.script_sha256.as_str())
    );
    let world = client.world_status().unwrap().result.unwrap();
    let target = &plan.expected.target;
    assert_eq!(world.clock_speed, 0);
    assert_eq!(world.selection, target.world);
    let receipt = client
        .owner_live_target(OwnerSlot {
            sim_id: target.world.active_sim_id.unwrap(),
            form: target.form,
            outfit_index: target.slot.index,
            part_index: target.part_index,
        })
        .unwrap();
    assert!(receipt.ok);
    receipt.result.unwrap()
}

fn proposal(
    doc: &mut Document,
    archive: &mut Archive,
    current: &Current,
    plan: &Plan,
    color: &str,
) -> Proposal {
    let target = &plan.expected.part;
    let appearance = doc.draft.appearance().unwrap();
    let outfit = appearance[doc.member.index]
        .base
        .outfits
        .iter()
        .find(|o| o.outfit_id == plan.expected.target.slot.outfit_id)
        .unwrap();
    let part = &outfit.parts[target.index as usize];
    assert_eq!(part.cas_part_id, target.cas_part_id);
    assert_eq!(part.body_type, target.body_type);
    let before = part.color_shift.unwrap();
    assert_eq!(
        format!("{before:016X}"),
        *target.color_hex.as_ref().unwrap()
    );
    let after = u64::from_str_radix(color, 16).unwrap();
    assert_eq!(format!("{after:016X}"), color);
    assert_ne!(before, after);
    // Alter only the native hue lane. Other material channels are immutable.
    assert_eq!((after ^ before) & !0x0000_ffff_0000_0000, 0);
    doc.outfit = Some(outfit.outfit_index);
    let mut draft = doc.draft.as_ref().clone();
    let native = draft.native_sims().unwrap();
    let snapshot = inspect_sculpt_fields(native[doc.member.index], SaveFormSelector::Base).unwrap();
    let path = SculptPath::OutfitColor {
        outfit_id: SaveId(outfit.outfit_id),
        part_index: part.part_index,
        body_type: part.body_type,
    };
    let edit = SculptChange {
        path,
        before: Some(SculptValue::Id {
            value: SaveId(before),
        }),
        after: Some(SculptValue::Id {
            value: SaveId(after),
        }),
    };
    draft
        .apply_sculpt_patches(
            draft.revision(),
            &[SculptPatch {
                target: snapshot.target,
                changes: vec![edit],
            }],
        )
        .unwrap();
    doc.commit(archive, draft, "Edit a single hue").unwrap();
    let options = from_draft(current, target, doc).unwrap();
    let mut matching = options.into_iter().filter(|row| {
        row.id == target.cas_part_id && matches!(&row.candidate,Candidate::Color(v) if v==color)
    });
    let row = matching
        .next()
        .expect("The Live tab did not offer the edited item");
    assert!(matching.next().is_none(), "Ambiguous draft selection");
    Proposal {
        active: current.clone(),
        target: target.index,
        candidate: row.candidate,
        origin: row.origin,
        source: row.pin,
    }
}

#[test]
#[ignore = "requires an active isolated QA household and an explicit preimage plan"]
fn two_live_drafts_with_reversible_hue() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join(".local");
    let path = PathBuf::from(
        env::var_os("EXTERNAL_CAS_OWNER_PROOF").expect("Supply an isolated verification plan"),
    );
    crate::storage::reject_linked_recovery_path(&path).unwrap();
    let path = path.canonicalize().unwrap();
    assert!(path.starts_with(root.canonicalize().unwrap()));
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.len() < 64 * 1024);
    assert_eq!(
        sha256(&bytes),
        env::var("EXTERNAL_CAS_OWNER_PROOF_SHA256").unwrap()
    );
    let plan: Plan = serde_json::from_slice(&bytes).unwrap();
    assert!(matches!(
        plan.mode.as_str(),
        "review" | "apply-check-undo" | "apply-check-retain-for-save"
    ));
    assert_eq!(plan.expected.target.form, 1);
    assert!(plan.expected.target.world.save_slot > 0);
    assert!(plan.expected.pending_preview.is_none());
    assert_ne!(plan.color_a, plan.color_b);
    let binding = OwnerBinding::new(
        &plan.cli,
        external_cas_link::live::parse_hex::<32>(&plan.cli_sha256).unwrap(),
        &plan.config,
    )
    .unwrap();
    assert_eq!(
        binding.config_sha256(),
        external_cas_link::live::parse_hex::<32>(&plan.config_sha256).unwrap()
    );
    assert_eq!(selected(&binding, &plan), plan.expected);
    let folder = path.with_extension("run");
    fs::create_dir(&folder).expect("This verification plan was already used");
    let mut archive = Archive::open(&folder.join("history")).unwrap();
    let ctx = egui::Context::default();
    let mut first = Connection::default();
    first.bind(binding.clone());
    step(&mut first, &ctx, Job::Read);
    let snapshot = first
        .current
        .as_ref()
        .expect("No verified active Sim")
        .clone();
    assert_eq!(
        snapshot.studio.appearance_sha256,
        plan.expected.appearance_sha256
    );
    assert_eq!(snapshot.pid, plan.pid);
    assert_eq!(snapshot.world, plan.expected.target.world);
    step(&mut first, &ctx, Job::Open(snapshot.clone()));
    let card = first.imported.take().unwrap();
    let mut docs = [
        Document::open(card.clone()).unwrap(),
        Document::open(card).unwrap(),
    ];
    for doc in &mut docs {
        doc.ensure_original(&mut archive).unwrap();
    }
    assert_ne!(docs[0].key, docs[1].key);
    let first_change = proposal(&mut docs[0], &mut archive, &snapshot, &plan, &plan.color_a);
    let second_change = proposal(&mut docs[1], &mut archive, &snapshot, &plan, &plan.color_b);
    let mut second = Connection::default();
    second.bind(binding.clone());
    step(&mut first, &ctx, Job::Review(first_change));
    step(&mut second, &ctx, Job::Review(second_change));
    let a = first.pending.clone().expect("Missing first review");
    let b = second.pending.clone().expect("Missing second review");
    assert_ne!(a.review.review, b.review.review);
    eprintln!(
        "First review {} second review {}",
        a.review.review, b.review.review
    );
    for p in [&a, &b] {
        assert!(p.source.as_ref().unwrap().valid(&docs));
        assert_eq!(p.review.plan.before, plan.expected);
    }
    assert_eq!(
        a.review.plan.after_part.color_hex.as_ref(),
        Some(&plan.color_a)
    );
    assert_eq!(
        b.review.plan.after_part.color_hex.as_ref(),
        Some(&plan.color_b)
    );
    assert_eq!(selected(&binding, &plan), plan.expected);
    if plan.mode == "review" {
        step(&mut first, &ctx, Job::Stash(a));
        step(&mut second, &ctx, Job::Stash(b));
        assert!(
            !first.error && !second.error && first.pending.is_none() && second.pending.is_none()
        );
        assert_eq!(selected(&binding, &plan), plan.expected);
        return;
    }
    step(&mut first, &ctx, Job::Apply(a.clone()));
    let edit = first
        .accepted
        .as_ref()
        .expect("Apply did not complete")
        .clone();
    let observed = selected(&binding, &plan);
    assert_eq!(observed, edit.after);
    assert_eq!(observed.part, a.review.plan.after_part);
    assert_ne!(observed.history_node, plan.expected.history_node);
    assert_ne!(observed.appearance_sha256, plan.expected.appearance_sha256);
    eprintln!(
        "Read back appearance {} wardrobe {}",
        observed.appearance_sha256, observed.wardrobe_sha256
    );
    // Check the second tab only. Never send a stale mutation to test a refusal.
    step(&mut second, &ctx, Job::Check(b.clone()));
    let conflict = second.conflict.as_ref().is_some_and(|c| {
        !c.appearance_written && !c.differences.is_empty() && c.current.as_ref() == Some(&observed)
    });
    assert_eq!(selected(&binding, &plan), observed);
    let retain = plan.mode == "apply-check-retain-for-save";
    if !retain {
        step(&mut first, &ctx, Job::Undo(edit));
        assert!(!first.error && first.accepted.is_none());
        assert_eq!(selected(&binding, &plan), plan.expected);
        eprintln!("Verified original appearance, wardrobe, history and no pending preview");
    }
    assert!(
        conflict,
        "Conflict was not presented against the exact accepted recipient"
    );
    assert!(second.pending.is_some());
    for p in [&a, &b] {
        assert!(p.source.as_ref().unwrap().valid(&docs));
    }
    step(&mut second, &ctx, Job::Stash(b.clone()));
    assert!(!second.error && second.pending.is_none());
    let final_state = if retain { &observed } else { &plan.expected };
    assert_eq!(&selected(&binding, &plan), final_state);
    assert!(final_state.pending_preview.is_none());
    for doc in &docs {
        assert_eq!(
            archive
                .heads()
                .unwrap()
                .iter()
                .find(|h| h.tab == doc.key)
                .unwrap()
                .generation,
            doc.generation
        );
    }
    eprintln!(
        "Second draft retained independently, changed target identified and stashed without replay"
    );
    let evidence = serde_json::json!({
        "schema": "external-cas/two-live-drafts-1",
        "mode": plan.mode,
        "plan_sha256": sha256(&bytes),
        "applied_review": a.review.review, "stashed_review": b.review.review,
        "original_history": plan.expected.history_node,
        "applied_history": observed.history_node,
        "final_history": final_state.history_node,
        "final_appearance_sha256": final_state.appearance_sha256,
        "final_wardrobe_sha256": final_state.wardrobe_sha256,
        "final_color_hex": final_state.part.color_hex, "pending_preview": false,
        "draft_heads": docs.iter().map(|d| serde_json::json!({"tab":d.key, "generation":d.generation}))
            .collect::<Vec<_>>(),
        "conflict_detected": conflict, "second_applied": false, "save_requested": false,
        "reload_verified": false,
    });
    use std::io::Write;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(folder.join("verified-outcome.json"))
        .unwrap();
    output
        .write_all(&serde_json::to_vec(&evidence).unwrap())
        .unwrap();
    output.sync_all().unwrap();
}
