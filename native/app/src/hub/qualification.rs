//! Headless qualification of the Workspace against authorized native copies.

use super::*;
use external_cas_tray::{
    NativeMessage, ProjectManifest, SimAppearance, reopen_project,
    saves::{SaveDocument, SaveId},
    sculpt_edit::{SculptChange, SculptPatch, SculptPath, SculptValue, inspect_sculpt_fields},
    sha256,
};
use std::{collections::BTreeMap, env, fs, time::Instant};

fn path(key: &str) -> PathBuf {
    let value = PathBuf::from(
        env::var_os(key).unwrap_or_else(|| panic!("Set {key} to an authorized fixture")),
    );
    assert!(value.is_absolute(), "{key} must be absolute");
    crate::storage::reject_linked_recovery_path(&value).unwrap();
    value
}

fn scratch() -> PathBuf {
    let root = path("EXTERNAL_CAS_WORKSPACE_QA");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    assert!(root.starts_with(repo.join(".local")));
    let directory = root.join(model::new_id());
    fs::create_dir_all(&root).unwrap();
    fs::create_dir(&directory).unwrap();
    directory
}

fn new_workspace(root: &Path, sources: &[PathBuf]) -> (Workspace, egui::Context) {
    let ctx = egui::Context::default();
    let mut workspace = Workspace {
        visible: true,
        archive_root: Some(root.to_owned()),
        queued: sources.iter().cloned().collect(),
        ..Workspace::default()
    };
    workspace.ensure_initialized(&ctx);
    wait_for_idle(&mut workspace, &ctx);
    assert!(workspace.archive.is_some());
    (workspace, ctx)
}

fn wait_for_idle(workspace: &mut Workspace, ctx: &egui::Context) {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        workspace.receive(ctx);
        if workspace.queued.is_empty() && workspace.reading.is_none() && workspace.io.is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "Workspace I/O did not complete");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(workspace.issues.is_empty(), "{:?}", workspace.issues);
}

fn sim(document: &Document) -> SimAppearance {
    document
        .draft
        .appearance()
        .unwrap()
        .swap_remove(document.member.index)
}

fn wire(document: &Document) -> Vec<Vec<u8>> {
    document
        .draft
        .native_sims()
        .unwrap()
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect()
}

fn file_hash(path: &Path) -> String {
    sha256(&fs::read(path).unwrap())
}

fn review_frame(workspace: &mut Workspace) -> Vec<String> {
    fn painted_text(shape: &egui::Shape, output: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => output.push(text.galley.job.text.clone()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    painted_text(shape, output);
                }
            }
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1080., 790.))),
            ..Default::default()
        },
        |root_ui| {
            egui::CentralPanel::default().show(root_ui, |ui| review_view::draw_review(workspace, None, ui));
        },
    );
    output.textures_delta.clear();
    let mut labels = Vec::new();
    for shape in output.shapes {
        painted_text(&shape.shape, &mut labels);
    }
    labels
}

fn documents(document: &Document) -> BTreeMap<String, String> {
    document
        .draft
        .documents()
        .iter()
        .map(|doc| (doc.filename.clone(), sha256(doc.bytes())))
        .collect()
}

fn fields_except<'a>(message: &'a NativeMessage, edited: &[u32]) -> Vec<&'a [u8]> {
    message
        .fields
        .iter()
        .filter(|field| !edited.contains(&field.number))
        .map(|field| message.encoded(field).unwrap())
        .collect()
}

fn assert_unrelated_appearance(before: &SimAppearance, after: &SimAppearance, outfit: usize) {
    let preserved = fields_except(&before.base.native, &[10, 21]);
    assert!(!preserved.is_empty());
    // The native projection has no editable mapping for all remaining tags.
    assert!(before.base.native.fields.iter().any(|field| {
        ![1, 7, 8, 10, 12, 18, 21, 28, 30, 38, 39, 60, 62, 63, 67].contains(&field.number)
    }));
    assert_eq!(preserved, fields_except(&after.base.native, &[10, 21]));
    assert_eq!(before.base.outfits.len(), after.base.outfits.len());
    for (index, (before, after)) in before
        .base
        .outfits
        .iter()
        .zip(&after.base.outfits)
        .enumerate()
    {
        if index == outfit {
            assert_eq!(
                fields_except(&before.native, &[12]),
                fields_except(&after.native, &[12])
            );
        } else {
            assert_eq!(before.native.bytes, after.native.bytes);
        }
    }
}

fn apply_fields(workspace: &mut Workspace, index: usize, changes: &[(SculptPath, SculptValue)]) {
    workspace.select(index);
    let document = &workspace.tabs[index];
    let mut draft = document.draft.as_ref().clone();
    let native = draft.native_sims().unwrap();
    let snapshot =
        inspect_sculpt_fields(native[document.member.index], SaveFormSelector::Base).unwrap();
    let changes = changes
        .iter()
        .map(|(path, after)| SculptChange {
            path: path.clone(),
            before: Some(
                snapshot
                    .fields
                    .iter()
                    .find(|field| &field.path == path)
                    .unwrap()
                    .value
                    .clone(),
            ),
            after: Some(after.clone()),
        })
        .collect();
    let revision = draft.revision();
    draft
        .apply_sculpt_patches(
            revision,
            &[SculptPatch {
                target: snapshot.target,
                changes,
            }],
        )
        .unwrap();
    assert_eq!(draft.revision(), revision + 1);
    workspace
        .record(index, draft, "Qualified independent field edit")
        .unwrap();
}

fn undo_redo(workspace: &mut Workspace, index: usize, redo: bool) {
    let mut draft = workspace.tabs[index].draft.as_ref().clone();
    let revision = draft.revision();
    if redo {
        draft.redo(revision).unwrap();
    } else {
        draft.undo(revision).unwrap();
    }
    workspace
        .record(
            index,
            draft,
            if redo {
                "Redid field edit"
            } else {
                "Undid field edit"
            },
        )
        .unwrap();
}

fn head(workspace: &Workspace, tab: &str) -> StoredHead {
    workspace
        .archive
        .as_ref()
        .unwrap()
        .heads()
        .unwrap()
        .into_iter()
        .find(|head| head.tab == tab)
        .unwrap()
}

fn pack(tone: u64, color: u64, color_path: &SculptPath) -> [(SculptPath, SculptValue); 2] {
    [
        (
            SculptPath::SkinTone,
            SculptValue::Id {
                value: SaveId(tone),
            },
        ),
        (
            color_path.clone(),
            SculptValue::Id {
                value: SaveId(color),
            },
        ),
    ]
}

fn tone_and_color(document: &Document, outfit: usize, part: usize) -> (u64, u64) {
    let sim = sim(document);
    (
        sim.base.skin_tone.unwrap(),
        sim.base.outfits[outfit].parts[part].color_shift.unwrap(),
    )
}

#[test]
#[ignore = "requires an authorized private save copy and an isolated workspace"]
fn workspace_save_independent_tabs_three_way_and_archived_reopen() {
    let directory = scratch();
    let source = path("EXTERNAL_CAS_WORKSPACE_SAVE");
    let source_hash = env::var("EXTERNAL_CAS_WORKSPACE_SAVE_SHA256").unwrap();
    assert_eq!(file_hash(&source), source_hash);
    let staged = directory.join("input.save");
    fs::copy(&source, &staged).unwrap();
    let artifact = SaveDocument::open(&staged).unwrap();
    let archive = directory.join("archive");
    let (mut workspace, ctx) = new_workspace(&archive, std::slice::from_ref(&staged));

    let (member, outfit, part, body, original_color) = workspace
        .cards
        .iter()
        .enumerate()
        .find_map(|(card_index, card)| {
            let sim = artifact.appearance(SaveId(card.id)).ok()?;
            sim.base.skin_tone?;
            inspect_sculpt_fields(&sim.base.native.bytes, SaveFormSelector::Base).ok()?;
            sim.base.outfits.iter().find_map(|outfit| {
                outfit
                    .parts
                    .iter()
                    .find(|part| {
                        (0x2d..=0x36).contains(&part.body_type) && part.color_shift.is_some()
                    })
                    .map(|part| {
                        (
                            card_index,
                            outfit.outfit_index,
                            part.part_index,
                            part.body_type,
                            part.color_shift.unwrap(),
                        )
                    })
            })
        })
        .expect("The private copy must have a qualifying native tattoo and tone");
    let member_id = workspace.cards[member].id;
    let peer = workspace
        .cards
        .iter()
        .position(|card| {
            card.id != member_id
                && card.family_id == workspace.cards[member].family_id
                && artifact.appearance(SaveId(card.id)).is_ok()
        })
        .or_else(|| {
            workspace.cards.iter().position(|card| {
                card.id != member_id && artifact.appearance(SaveId(card.id)).is_ok()
            })
        })
        .expect("The private copy must contain a second native Sim");
    workspace.open_batch(vec![member, peer]);
    let recipient = workspace.active;
    assert_eq!(workspace.tabs[recipient].member.id, member_id);
    let peer = workspace
        .tabs
        .iter()
        .position(|doc| doc.member.id == workspace.cards[peer].id)
        .unwrap();
    let peer_wire = wire(&workspace.tabs[peer]);
    let peer_pin = workspace.tabs[peer].pin_state().unwrap();
    let starting = sim(&workspace.tabs[recipient]);
    let target_outfit = &starting.base.outfits[outfit];
    let color_path = SculptPath::OutfitColor {
        outfit_id: SaveId(target_outfit.outfit_id),
        part_index: part,
        body_type: body,
    };
    let initial = wire(&workspace.tabs[recipient]);
    let tone = starting.base.skin_tone.unwrap();
    let alternatives = artifact
        .summary()
        .sims
        .iter()
        .filter_map(|sim| {
            artifact
                .appearance(sim.id)
                .ok()?
                .base
                .skin_tone
                .filter(|id| *id != 0 && *id != tone)
        })
        .collect::<std::collections::BTreeSet<_>>();
    let mut alternatives = alternatives.into_iter();
    let local_tone = alternatives
        .next()
        .expect("The save must contain another stored tone");
    let donor_tone = alternatives
        .next()
        .expect("The save must contain a third stored tone");
    const SATURATION: u64 = 1 << 16;
    const LOCAL_HUE: u64 = 1 << 32;
    const DONOR_HUE: u64 = 2 << 32;
    const OPACITY: u64 = 1 << 48;
    const BRIGHTNESS: u64 = 1;
    let local_color = original_color ^ SATURATION ^ LOCAL_HUE;
    let donor_color = original_color ^ DONOR_HUE ^ OPACITY ^ BRIGHTNESS;

    workspace.duplicate().unwrap();
    let donor = workspace.active;
    assert_ne!(workspace.tabs[recipient].key, workspace.tabs[donor].key);
    assert_eq!(
        wire(&workspace.tabs[recipient]),
        wire(&workspace.tabs[donor])
    );
    assert_eq!(
        workspace.tabs[recipient].member.id,
        workspace.tabs[donor].member.id
    );
    apply_fields(
        &mut workspace,
        recipient,
        &pack(local_tone, local_color, &color_path),
    );
    assert_eq!(wire(&workspace.tabs[donor]), initial);
    let local = wire(&workspace.tabs[recipient]);
    let local_head = head(&workspace, &workspace.tabs[recipient].key);
    apply_fields(
        &mut workspace,
        donor,
        &pack(donor_tone, donor_color, &color_path),
    );
    let donor_wire = wire(&workspace.tabs[donor]);
    let donor_pin = workspace.tabs[donor].pin_state().unwrap();
    assert_eq!(wire(&workspace.tabs[recipient]), local);
    assert_eq!(wire(&workspace.tabs[peer]), peer_wire);

    workspace.select(recipient);
    workspace.source = Some(donor);
    workspace.compare(true).unwrap();
    let preview = workspace.review.as_ref().unwrap();
    assert_eq!(preview.unresolved(), 2);
    assert_eq!(preview.selected().len(), 2);
    assert!(workspace.apply().is_err());
    assert_eq!(wire(&workspace.tabs[recipient]), local);
    assert_eq!(workspace.tabs[recipient].head, local_head.generation);

    // Ordinary group changes can be staged or deselected without choosing
    // a side for any conflict, including conflicts outside the current view.
    let preview = workspace.review.as_mut().unwrap();
    let all = 0..preview.plan.rows.len();
    preview.choose_compatible(all.clone(), Choice::Keep);
    assert!(preview.selected().is_empty());
    assert_eq!(preview.unresolved(), 2);
    let tone_conflict = preview.plan.rows.iter().position(|row|row.conflict&&row.label=="Skin tone").unwrap();
    let tone_id = preview.plan.rows[tone_conflict].id.clone();
    preview.choose(tone_conflict, Choice::Keep);
    preview.choose_compatible(all, Choice::Send);
    assert_eq!(preview.unresolved(), 1);
    assert!(preview.decisions.get(&tone_id)==Some(&Choice::Keep));
    preview.filter = model::ReviewFilter::Conflicts;
    preview.query = "skin tone".into();
    let review_pin = preview.plan.revision.clone();
    workspace.page = Page::Transfer;
    workspace.select(peer);
    assert!(workspace.review.is_none());
    workspace.select(donor);
    workspace.select(recipient);
    assert_eq!(workspace.source, Some(donor));
    let resumed = workspace.review.as_ref().unwrap();
    assert_eq!(resumed.plan.revision, review_pin);
    assert!(resumed.filter==model::ReviewFilter::Conflicts);
    assert_eq!(resumed.query,"skin tone");
    assert!(resumed.decisions.get(&tone_id)==Some(&Choice::Keep));
    assert_eq!(resumed.unresolved(),1);
    assert!(workspace.review_apply_issue().unwrap().contains("every conflict"));
    // A different outfit scope parks this review without applying or
    // moving any choices. Returning to the exact scope reopens it.
    workspace.tabs[recipient].outfit=Some(outfit);
    workspace.review_scope_changed();
    assert!(workspace.review.is_none());
    let (previous,review_source)=workspace.previous_review_scope().unwrap();
    assert_eq!(review_source,donor);
    workspace.resume_previous_scope(previous,review_source).unwrap();
    assert_eq!(workspace.tabs[recipient].outfit,None);
    assert_eq!(workspace.review.as_ref().unwrap().plan.revision,review_pin);
    let labels=review_frame(&mut workspace);
    for expected in ["All changes", "Conflicts", "Selected", "Current draft", "Source draft",
                     "Keep current", "Use draft", "Apply 2 changes to draft", "every conflict"] {
        assert!(labels.iter().any(|label|label.contains(expected)), "Missing review text: {expected}");
    }
    assert!(labels.iter().any(|label|label=="Skin tone"));
    assert!(!labels.iter().any(|label|label.contains("· Hue")));
    assert_eq!(wire(&workspace.tabs[recipient]),local);
    assert_eq!(wire(&workspace.tabs[peer]),peer_wire);

    let preview = workspace.review.as_mut().unwrap();
    for row in &preview.plan.rows {
        let choice = if row.conflict && row.label.ends_with(" Hue") {
            Choice::Send
        } else {
            Choice::Keep
        };
        preview.decisions.insert(row.id.clone(), choice);
    }
    assert_eq!(preview.unresolved(), 0);
    assert_eq!(preview.selected().len(), 1);
    workspace.apply().unwrap();
    let one = wire(&workspace.tabs[recipient]);
    assert_eq!(
        tone_and_color(&workspace.tabs[recipient], outfit, part),
        (local_tone, original_color ^ SATURATION ^ DONOR_HUE)
    );
    assert_unrelated_appearance(&starting, &sim(&workspace.tabs[recipient]), outfit);

    undo_redo(&mut workspace, recipient, false);
    assert_eq!(wire(&workspace.tabs[recipient]), local);
    undo_redo(&mut workspace, recipient, true);
    assert_eq!(wire(&workspace.tabs[recipient]), one);
    workspace.restore_version(local_head).unwrap();
    assert_eq!(wire(&workspace.tabs[recipient]), local);
    workspace.source = Some(donor);
    workspace.compare(true).unwrap();
    let preview = workspace.review.as_mut().unwrap();
    for row in &preview.plan.rows {
        if row.conflict {
            preview.decisions.insert(
                row.id.clone(),
                if row.label == "Skin tone" {
                    Choice::Send
                } else {
                    Choice::Keep
                },
            );
        }
    }
    assert_eq!(preview.unresolved(), 0);
    assert_eq!(preview.selected().len(), 3);
    workspace.apply().unwrap();
    let merged = wire(&workspace.tabs[recipient]);
    assert_eq!(
        tone_and_color(&workspace.tabs[recipient], outfit, part),
        (donor_tone, local_color ^ OPACITY ^ BRIGHTNESS)
    );
    assert_unrelated_appearance(&starting, &sim(&workspace.tabs[recipient]), outfit);
    assert_eq!(workspace.tabs[donor].pin_state().unwrap(), donor_pin);
    assert_eq!(wire(&workspace.tabs[donor]), donor_wire);
    assert_eq!(workspace.tabs[peer].pin_state().unwrap(), peer_pin);
    assert_eq!(wire(&workspace.tabs[peer]), peer_wire);

    let output = directory.join("published.save");
    workspace.export(&ctx, output.clone()).unwrap();
    wait_for_idle(&mut workspace, &ctx);
    let readback = SaveDocument::open(&output).unwrap();
    for other in &artifact.summary().sims {
        assert_eq!(
            readback.native_sim(other.id).unwrap(),
            if other.id == SaveId(member_id) {
                merged[0].as_slice()
            } else {
                artifact.native_sim(other.id).unwrap()
            }
        );
    }
    let kept = head(&workspace, &workspace.tabs[recipient].key);
    let kept_donor = head(&workspace, &workspace.tabs[donor].key);
    workspace.close_tab(recipient).unwrap();
    drop(workspace);
    let (mut reopened, _) = new_workspace(&archive, &[]);
    reopened.restore_version(kept).unwrap();
    assert_eq!(wire(&reopened.tabs[reopened.active]), merged);
    reopened.restore_version(kept_donor).unwrap();
    assert_eq!(wire(&reopened.tabs[reopened.active]), donor_wire);
    assert_eq!(file_hash(&staged), source_hash);
    assert_eq!(file_hash(&source), source_hash);
}

const MANIFEST: &str = "ExternalCasProject.json";

fn manifest(path: &Path) -> ProjectManifest {
    serde_json::from_slice(&fs::read(path.join(MANIFEST)).unwrap()).unwrap()
}

fn project_pin(path: &Path) -> BTreeMap<String, String> {
    let mut pin = BTreeMap::from([(MANIFEST.to_owned(), file_hash(&path.join(MANIFEST)))]);
    for file in manifest(path).files {
        external_cas_tray::TrayName::parse(&file.filename).unwrap();
        let observed = file_hash(&path.join("native").join(&file.filename));
        assert_eq!(observed, file.sha256);
        pin.insert(file.filename, observed);
    }
    pin
}

fn stage_project(source: &Path, output: &Path, originals: &Path, populate_originals: bool) {
    let mut project = manifest(source);
    let native = output.join("native");
    fs::create_dir_all(&native).unwrap();
    for file in &mut project.files {
        external_cas_tray::TrayName::parse(&file.filename).unwrap();
        let path = source.join("native").join(&file.filename);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(sha256(&bytes), file.sha256);
        let baseline = originals.join(&file.filename);
        if populate_originals {
            fs::write(&baseline, &bytes).unwrap();
        }
        assert_eq!(
            &file_hash(&baseline),
            file.original_sha256.as_ref().unwrap_or(&file.sha256)
        );
        // These are fixture copies. The source manifest's external original
        // paths are never opened, even when verifying a later workspace write.
        file.original_path = baseline;
        fs::write(native.join(&file.filename), bytes).unwrap();
    }
    fs::write(output.join(MANIFEST), serde_json::to_vec(&project).unwrap()).unwrap();
}

#[test]
#[ignore = "requires the authorized private Tray project copies and isolated workspace"]
fn workspace_tray_review_preserves_native_files_and_reopens_from_archive() {
    let directory = scratch();
    let recipient_input = path("EXTERNAL_CAS_WORKSPACE_TRAY_BASE");
    let donor_input = path("EXTERNAL_CAS_WORKSPACE_TRAY_EDIT");
    let original_recipient = project_pin(&recipient_input);
    let original_donor = project_pin(&donor_input);
    let originals = directory.join("tray-baseline");
    fs::create_dir(&originals).unwrap();
    let target_path = directory.join("current-project");
    let donor_path = directory.join("donor-project");
    stage_project(&recipient_input, &target_path, &originals, true);
    stage_project(&donor_input, &donor_path, &originals, false);
    let target_pin = project_pin(&target_path);
    let donor_pin = project_pin(&donor_path);

    let archive = directory.join("archive");
    let (mut workspace, ctx) = new_workspace(&archive, &[target_path.clone(), donor_path.clone()]);
    let target_canonical = fs::canonicalize(&target_path).unwrap();
    let donor_canonical = fs::canonicalize(&donor_path).unwrap();
    let current_card = workspace
        .cards
        .iter()
        .position(|card| card.path == target_canonical)
        .unwrap();
    let member = workspace.cards[current_card].id;
    let donor_card = workspace
        .cards
        .iter()
        .position(|card| card.id == member && card.path == donor_canonical)
        .unwrap();
    workspace.open_batch(vec![current_card, donor_card]);
    let current = workspace.active;
    let donor = workspace
        .tabs
        .iter()
        .position(|tab| tab.member.path == donor_canonical)
        .unwrap();
    assert_ne!(current, donor);
    let previous = wire(&workspace.tabs[current]);
    let previous_files = documents(&workspace.tabs[current]);
    let donor_wire = wire(&workspace.tabs[donor]);
    let donor_stamp = workspace.tabs[donor].pin_state().unwrap();
    let selected_member = workspace.tabs[current].member.index;
    workspace.source = Some(donor);
    workspace.compare(false).unwrap();
    let preview = workspace.review.as_mut().unwrap();
    let color = preview
        .plan
        .rows
        .iter()
        .find(|row| row.label.ends_with(" Brightness") && row.blocked.is_none())
        .expect("The approved Tray edit must expose its changed brightness");
    let outfit = color.outfit_index.unwrap();
    let part = color.part_index.unwrap();
    assert!(preview.selected().is_empty());
    preview.decisions.insert(color.id.clone(), Choice::Send);
    assert_eq!(preview.selected().len(), 1);
    let before = sim(&workspace.tabs[current]);
    let donor_sim = sim(&workspace.tabs[donor]);
    let start_outfit = &before.base.outfits[outfit];
    let donor_outfit = donor_sim
        .base
        .outfits
        .iter()
        .find(|candidate| candidate.outfit_id == start_outfit.outfit_id)
        .unwrap();
    let old_color = start_outfit.parts[part].color_shift.unwrap();
    let donor_color = donor_outfit.parts[part].color_shift.unwrap();
    assert_ne!(old_color as u16, donor_color as u16);
    workspace.apply().unwrap();
    let changed = sim(&workspace.tabs[current]);
    assert_eq!(changed.base.skin_tone, before.base.skin_tone);
    assert_eq!(
        changed.base.outfits[outfit].parts[part].color_shift,
        Some((old_color & !0xffff) | u64::from(donor_color as u16))
    );
    assert_unrelated_appearance(&before, &changed, outfit);
    let after = wire(&workspace.tabs[current]);
    assert_ne!(after[selected_member], previous[selected_member]);
    assert!(
        previous
            .iter()
            .zip(&after)
            .enumerate()
            .all(|(index, (a, b))| index == selected_member || a == b)
    );
    let after_files = documents(&workspace.tabs[current]);
    let changed_files: Vec<_> = after_files
        .iter()
        .filter(|(name, sha)| previous_files[*name] != **sha)
        .collect();
    assert_eq!(changed_files.len(), 1);
    assert!(changed_files[0].0.ends_with(".householdbinary"));
    assert_eq!(workspace.tabs[donor].pin_state().unwrap(), donor_stamp);
    assert_eq!(wire(&workspace.tabs[donor]), donor_wire);
    undo_redo(&mut workspace, current, false);
    assert_eq!(wire(&workspace.tabs[current]), previous);
    assert_eq!(documents(&workspace.tabs[current]), previous_files);
    undo_redo(&mut workspace, current, true);
    assert_eq!(wire(&workspace.tabs[current]), after);
    assert_eq!(documents(&workspace.tabs[current]), after_files);

    let output = directory.join("published-project");
    workspace.export(&ctx, output.clone()).unwrap();
    wait_for_idle(&mut workspace, &ctx);
    let independently_reopened =
        ProjectDraft::from_project(&reopen_project(&output).unwrap()).unwrap();
    assert_eq!(
        independently_reopened.native_sims().unwrap(),
        after.iter().map(Vec::as_slice).collect::<Vec<_>>()
    );
    assert!(
        independently_reopened
            .documents()
            .iter()
            .all(|file| sha256(file.bytes()) == after_files[&file.filename])
    );
    let saved = head(&workspace, &workspace.tabs[current].key);
    workspace.close_tab(current).unwrap();
    drop(workspace);
    let (mut reopened, _) = new_workspace(&archive, &[]);
    reopened.restore_version(saved).unwrap();
    assert_eq!(wire(&reopened.tabs[reopened.active]), after);
    assert_eq!(documents(&reopened.tabs[reopened.active]), after_files);
    assert_eq!(project_pin(&recipient_input), original_recipient);
    assert_eq!(project_pin(&donor_input), original_donor);
    assert_eq!(project_pin(&target_path), target_pin);
    assert_eq!(project_pin(&donor_path), donor_pin);
}
