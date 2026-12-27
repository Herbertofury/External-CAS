//! An inspector for sealed appearances, independent of the working draft.
use super::{Document, Page, Source, Workspace, model, view::*};
use crate::{draft_archive::AppearanceHead, library::Library};
use eframe::egui::{self, RichText};
use external_cas_material::color::{PackedColorShift, shift_reference_rgb};
use external_cas_tray::verified_forms::{
    NativePresence, PinnedFormsExport, VerifiedForm, VerifiedForms,
};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

#[path = "verified_forms_editor.rs"]
mod editor;
#[path = "verified_forms_rebase.rs"]
mod rebase;
#[path = "verified_forms_slots.rs"]
mod slots;

type Reply = Result<(usize, VerifiedForms), String>;

#[derive(Default)]
pub(super) struct Inspector {
    request: Option<(PathBuf, String, Option<u64>)>,
    worker: Option<mpsc::Receiver<Reply>>,
    verified: Option<VerifiedForms>,
    visible: bool,
    form: usize,
    outfit: usize,
    branch: Option<editor::Editor>,
    heads: Option<Vec<AppearanceHead>>,
    issue: String,
    thumbnails: super::thumbs::Thumbs,
}

impl Inspector {
    pub(super) fn requested(input: Option<(PathBuf, String)>, member: Option<u64>) -> Self {
        Self {
            request: input.map(|(path, pin)| (path, pin, member)),
            ..Self::default()
        }
    }

    pub(super) fn waiting(&self) -> bool {
        self.request.is_some() || self.worker.is_some()
    }

    pub(super) fn report(&self) -> Option<serde_json::Value> {
        let verified = self.verified.as_ref()?;
        Some(serde_json::json!({
            "forms": verified.forms().len(),
            "save_sha256": verified.identity().save_sha256,
            "export_sha256": verified.export_sha256(),
            "seal_only": verified.forms().iter().filter(|f| f.native_presence == NativePresence::SealedOnly)
                .map(|f| f.flag).collect::<Vec<_>>(),
            "read_only": true,
        }))
    }
}

pub(super) fn receive(workspace: &mut Workspace, ctx: &egui::Context) {
    if let Some((path, digest, requested_member)) = workspace.verified_forms.request.take() {
        let saves = workspace
            .cards
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                let Source::Save(native) = &card.source else {
                    return None;
                };
                Some((index, card.id, native.clone()))
            })
            .collect::<Vec<_>>();
        let (send, receive) = mpsc::channel();
        let wake = ctx.clone();
        let spawned = std::thread::Builder::new().name("verified-forms-read".into()).spawn(move || {
            let result = (|| {
                let export = PinnedFormsExport::open(&path, &digest).map_err(|error| error.to_string())?;
                let identity = export.identity();
                if requested_member.is_some_and(|member| member != identity.sim_id.0) {
                    return Err("The requested Sim differs from the verified forms seal.".into());
                }
                let mut matches = saves.into_iter().filter(|(_, id, native)|
                    *id == identity.sim_id.0 && native.summary().revision == identity.save_sha256);
                let (index, _, native) = matches.next()
                    .ok_or("Open the native save whose exact SHA-256 and Sim match the verified forms export.")?;
                if matches.next().is_some() {
                    return Err("Open only one copy of the sealed native save for this inspection.".into());
                }
                let id = identity.sim_id;
                let verified = export.bind(&native, id).map_err(|error| error.to_string())?;
                Ok((index, verified))
            })();
            let _ = send.send(result);
            wake.request_repaint();
        });
        match spawned {
            Ok(_) => workspace.verified_forms.worker = Some(receive),
            Err(error) => workspace.issues.push(format!(
                "Could not start verified forms inspection: {error}"
            )),
        }
    }
    if let Some(worker) = &workspace.verified_forms.worker {
        let result = match worker.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Verified forms inspection stopped.".into())
            }
        };
        workspace.verified_forms.worker = None;
        match result {
            Ok((index, verified)) => match workspace.open_card(index) {
                Ok(()) => {
                    workspace.verified_forms.form = verified
                        .forms()
                        .iter()
                        .position(|form| form.flag == verified.active_form())
                        .unwrap_or(0);
                    workspace.verified_forms.verified = Some(verified);
                    workspace.verified_forms.visible = true;
                    workspace.page = Page::Draft;
                    workspace.status = "Verified forms available for inspection.".into();
                }
                Err(error) => workspace.issues.push(error),
            },
            Err(error) => workspace.issues.push(error),
        }
    }
}

fn presence(form: &VerifiedForm) -> String {
    match form.native_presence {
        NativePresence::Stored { occurrences: 1 } => "Stored native form".into(),
        NativePresence::Stored { occurrences } => format!("{occurrences} stored native records"),
        NativePresence::Primary => "Primary native appearance".into(),
        NativePresence::SealedOnly => "Available from seal".into(),
    }
}

fn category_name(category: Option<u32>) -> String {
    match category {
        Some(0) => "Everyday".into(),
        Some(1) => "Formal".into(),
        Some(2) => "Athletic".into(),
        Some(3) => "Sleep".into(),
        Some(4) => "Party".into(),
        Some(9) => "Swim".into(),
        Some(10) => "Hot weather".into(),
        Some(11) => "Cold weather".into(),
        Some(value) => format!("Category {value}"),
        None => "Unclassified outfit".into(),
    }
}

fn compact_part(ui: &mut egui::Ui, id: u64) {
    ui.monospace(format!("…{:08X}", id as u32))
        .on_hover_text(format!("Native CAS part ID: 0x{id:016X}"));
}

fn color_label(ui: &mut egui::Ui, value: Option<u64>) {
    let Some(packed) = value else {
        ui.label("None");
        return;
    };
    let shift = PackedColorShift(packed);
    let exact = format!(
        "Native packed color 0x{packed:016X}\nBrightness {:04X} · Saturation {:04X} · Hue {:04X} · Opacity {:04X}",
        packed as u16,
        (packed >> 16) as u16,
        (packed >> 32) as u16,
        (packed >> 48) as u16
    );
    if let Ok(rgb) = shift_reference_rgb([91, 133, 160], shift) {
        let [h, s, v, a] = shift.hue_saturation_value_opacity();
        let summary = format!(
            "H {:.0}° · S {:+.0}% · V {:+.0}% · A {:.0}%",
            h * 360.,
            s * 100.,
            v * 100.,
            a * 100.
        );
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(13., 13.), egui::Sense::hover());
            ui.painter()
                .rect_filled(rect, 3, egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
            ui.label(summary);
        })
        .response
        .on_hover_text(format!(
            "{exact}\nReference swatch. The installed thumbnail shows the source part."
        ));
    } else {
        ui.monospace(format!("…{:08X}", packed as u32))
            .on_hover_text(exact);
    }
}

fn associated(doc: &Document, verified: &VerifiedForms) -> bool {
    matches!(&doc.member.source, Source::Save(save)
        if save.summary().revision == verified.identity().save_sha256 && doc.member.id == verified.identity().sim_id.0)
}

pub(super) fn draw_in_editor(
    workspace: &mut Workspace,
    library: Option<&Arc<Library>>,
    ui: &mut egui::Ui,
) {
    let Inspector {
        verified,
        visible,
        form,
        outfit,
        branch,
        heads,
        issue,
        thumbnails,
        ..
    } = &mut workspace.verified_forms;
    let Some(doc) = workspace.tabs.get(workspace.active) else {
        return;
    };
    let Some(verified) = verified.as_ref().filter(|data| associated(doc, data)) else {
        return;
    };
    ui.horizontal(|ui| {
        if button(ui, "Inspect verified forms", true, false) {
            *visible = true;
        }
        let sealed_only = verified
            .forms()
            .iter()
            .filter(|form| form.native_presence == NativePresence::SealedOnly)
            .count();
        if sealed_only != 0 {
            text(
                ui,
                format!("{sealed_only} available from the seal"),
                13.,
                AMBER,
            );
        }
    });
    if !*visible {
        return;
    }
    let width = (ui.ctx().content_rect().width() - 64.).clamp(320., 890.);
    let modal = egui::Id::new("workspace-verified-forms");
    let response = egui::Modal::new(modal)
        .area(egui::Modal::default_area(modal).fade_in(false))
        .frame(egui::Frame::popup(ui.style()).fill(WHITE))
        .show(ui.ctx(), |ui| {
            style(ui);
            ui.set_width(width);
            if let Some(edit) = branch.as_mut() {
                let mut back = false;
                ui.horizontal_wrapped(|ui| {
                    if doc.member.avatar.is_some() {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(36., 36.), egui::Sense::hover());
                        avatar(ui, &doc.member, rect);
                        response.on_hover_text("Source Sim shared by this seal's local branches");
                    }
                    title(ui, model::form_label(Some(edit.draft.source().form_flag)));
                    pill(ui, "Local appearance branch", MINT, GREEN);
                    back = button(ui, "Return to seal", true, false);
                });
                if back {
                    *branch = None;
                    *heads = None;
                    issue.clear();
                } else {
                    edit.draw(
                        ui,
                        workspace.archive.as_mut(),
                        verified,
                        library,
                        thumbnails,
                    );
                }
            } else {
                inspect(ui, verified, form, outfit, library, thumbnails);
                if let Some(archive) = workspace.archive.as_mut() {
                    if button(ui, "Branch appearance", true, true)
                        && let Some(selected) = verified.forms().get(*form)
                    {
                        let created = (|| {
                            let draft = verified
                                .branch_appearance(selected.flag, &model::new_id())
                                .map_err(|error| error.to_string())?;
                            let edit = editor::Editor::new(draft)?;
                            archive.put_appearance_branch(&edit.draft, None)?;
                            Ok::<_, String>(edit)
                        })();
                        match created {
                            Ok(edit) => {
                                *branch = Some(edit);
                                *heads = None;
                                issue.clear();
                            }
                            Err(error) => *issue = error,
                        }
                    }
                    egui::CollapsingHeader::new("Archived appearance branches").show(ui, |ui| {
                        if heads.is_none() {
                            match archive.appearance_heads(verified) {
                                Ok(saved) => *heads = Some(saved),
                                Err(error) => {
                                    *issue = error;
                                    *heads = Some(Vec::new());
                                }
                            }
                        }
                        let Some(saved) = heads.as_ref() else { return };
                        if saved.is_empty() {
                            text(ui, "No local branches for this seal.", 13., SOFT);
                        }
                        for head in saved {
                            let label = format!(
                                "{} · {}",
                                model::form_label(Some(head.form_flag)),
                                head.id.get(..8).unwrap_or(head.id.as_str())
                            );
                            if button(ui, &label, true, false) {
                                match archive
                                    .restore_appearance_branch(verified, head)
                                    .and_then(editor::Editor::new)
                                {
                                    Ok(edit) => {
                                        *branch = Some(edit);
                                        issue.clear();
                                    }
                                    Err(error) => *issue = error,
                                }
                            }
                        }
                    });
                } else {
                    text(
                        ui,
                        "A local archive is required to branch an appearance.",
                        13.,
                        SOFT,
                    );
                }
                if !issue.is_empty() {
                    text(ui, issue.as_str(), 13., ROSE);
                }
            }
            ui.separator();
            button(ui, "Close inspector", true, false)
        });
    if response.inner || response.should_close() {
        *visible = false;
        *heads = None;
    }
}

fn inspect(
    ui: &mut egui::Ui,
    verified: &VerifiedForms,
    selection: &mut usize,
    outfit: &mut usize,
    library: Option<&Arc<Library>>,
    thumbnails: &mut super::thumbs::Thumbs,
) {
    let forms = verified.forms();
    ui.horizontal(|ui| {
        title(ui, "Sealed appearances");
        pill(ui, "Read-only", CANVAS, ACCENT);
        text(
            ui,
            format!("Save slot {}", verified.identity().slot_id),
            14.,
            SOFT,
        );
    });
    ui.horizontal_wrapped(|ui| {
        for (i, form) in forms.iter().enumerate() {
            let label = model::form_label(Some(form.flag));
            if ui
                .selectable_value(selection, i, label)
                .on_hover_text(presence(form))
                .changed()
            {
                *outfit = 0;
            }
        }
    });
    let Some(form) = forms.get(*selection) else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        text(ui, model::form_label(Some(form.flag)), 17., INK);
        let sealed = form.native_presence == NativePresence::SealedOnly;
        pill(
            ui,
            &presence(form),
            if sealed { GOLD } else { MINT },
            if sealed { AMBER } else { GREEN },
        );
        text(ui, format!("{} outfits", form.outfits.len()), 14., SOFT);
        if form.flag == verified.active_form() {
            pill(ui, "Active when sealed", SKY, ACCENT);
        }
    });
    if form.native_presence == NativePresence::SealedOnly {
        text(
            ui,
            "This appearance is available in the seal. The matching save has no native record for this kind.",
            13.,
            SOFT,
        );
    }
    if let Some(item) = form.outfits.get(*outfit) {
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("sealed-outfit")
                .selected_text(format!(
                    "{} {}",
                    category_name(item.category),
                    item.category_index + 1
                ))
                .show_ui(ui, |ui| {
                    for (i, item) in form.outfits.iter().enumerate() {
                        ui.selectable_value(
                            outfit,
                            i,
                            format!(
                                "{} {}",
                                category_name(item.category),
                                item.category_index + 1
                            ),
                        );
                    }
                });
            ui.monospace(format!("Outfit …{:08X}", item.outfit_id as u32))
                .on_hover_text(format!("Native outfit ID: 0x{:016X}", item.outfit_id));
        });
    }
    if let Some(item) = form.outfits.get(*outfit) {
        let layers = item.native_layer_ids();
        if let Err(error) = &layers {
            text(ui, error.to_string(), 12., AMBER);
        }
        let layers = layers.ok().flatten();
        egui::ScrollArea::vertical()
            .id_salt((form.flag, item.outfit_index, "parts"))
            .max_height(315.)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                egui::Grid::new(("sealed-parts", form.flag))
                    .striped(true)
                    .min_col_width(40.)
                    .show(ui, |ui| {
                        if library.is_some() {
                            ui.strong("Preview");
                        }
                        for label in ["Slot", "Layer", "Part", "Color"] {
                            ui.label(RichText::new(label).strong());
                        }
                        ui.end_row();
                        for part in &item.parts {
                            if library.is_some() {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(32., 32.),
                                    egui::Sense::hover(),
                                );
                                thumbnails.show(ui, library, Some(part.cas_part_id), rect);
                            }
                            ui.label(slots::label(part.body_type))
                                .on_hover_text(format!(
                                    "Native row {} · body type {}",
                                    part.part_index + 1,
                                    part.body_type
                                ));
                            ui.monospace(
                                layers
                                    .as_ref()
                                    .and_then(|layer| layer.values.get(part.part_index))
                                    .map_or_else(|| "—".to_owned(), |layer| layer.to_string()),
                            );
                            compact_part(ui, part.cas_part_id);
                            color_label(ui, part.color_shift);
                            ui.end_row();
                        }
                    });
            });
    } else {
        text(
            ui,
            "No native outfits in this sealed appearance.",
            13.,
            SOFT,
        );
    }
    thumbnails.finish(ui, library);
    ui.separator();
    egui::CollapsingHeader::new("Integrity and provenance").show(ui, |ui| {
        let identity = verified.identity();
        for (label, digest) in [
            ("Save SHA-256", identity.save_sha256.as_str()),
            ("Export SHA-256", verified.export_sha256()),
            ("Seal SHA-256", verified.seal_sha256()),
            ("Form SHA-256", form.appearance_sha256.as_str()),
        ] {
            text(ui, label, 12., SOFT);
            ui.label(RichText::new(digest).monospace().size(12.))
                .on_hover_text(digest);
        }
        text(
            ui,
            format!(
                "Household {} · Sim {}",
                identity.household_id.0, identity.sim_id.0
            ),
            13.,
            SOFT,
        );
        text(
            ui,
            format!(
                "Save GUID {} · Matched to native save",
                identity.save_guid.0
            ),
            13.,
            SOFT,
        );
        text(
            ui,
            format!(
                "Captured wrapper kind {} · Availability mask 0x{:X}",
                form.wrapper_current_kind, form.wrapper_available_mask
            ),
            13.,
            SOFT,
        );
        text(
            ui,
            format!(
                "{} outfit bytes · {} genetics bytes",
                form.raw_outfits().len(),
                form.raw_genetics().len()
            ),
            13.,
            SOFT,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, thread, time::Instant};

    #[test]
    #[ignore = "requires the approved private QA28 save copy and verified forms file"]
    fn qa28_inspector_opens_only_the_matched_sim_without_editing_draft() {
        let save = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap());
        let file = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap());
        let pin = env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
        let mut workspace = Workspace {
            visible: true,
            queued: [save.clone()].into(),
            verified_forms: Inspector::requested(Some((file, pin)), None),
            ..Workspace::default()
        };
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(25);
        while !workspace.display_ready && Instant::now() < deadline {
            workspace.receive(&ctx);
            thread::sleep(Duration::from_millis(15));
        }
        assert!(workspace.display_ready, "{:?}", workspace.issues);
        assert!(workspace.issues.is_empty(), "{:?}", workspace.issues);
        assert_eq!(workspace.tabs.len(), 1);
        let doc = &workspace.tabs[0];
        let visible = workspace.verified_forms.verified.as_ref().unwrap();
        let verified = &visible.forms()[4];
        assert_eq!(verified.flag, 16);
        assert_eq!(verified.native_presence, NativePresence::SealedOnly);
        assert!(associated(doc, visible));
        assert!(doc.forms.iter().all(|form| !matches!(
            form.selector,
            external_cas_tray::saves::SaveFormSelector::Occult {
                occult_type: Some(16),
                ..
            }
        )));
        let revision = doc.draft.revision();
        let original = doc.draft.native_sims().unwrap()[0].to_vec();
        workspace.verified_forms.form = 4;
        fn contains(shape: &egui::Shape, phrase: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text.contains(phrase),
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, phrase)),
                _ => false,
            }
        }
        let mut shapes = Vec::new();
        for step in 0..4 {
            let mut rendered = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200., 850.),
                    )),
                    time: Some(f64::from(step) / 30.),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default()
                        .show(root, |ui| draw_in_editor(&mut workspace, None, ui));
                },
            );
            rendered.textures_delta.clear();
            shapes = rendered.shapes;
        }
        for label in [
            "Inspect verified forms",
            "Spellcaster",
            "Available from seal",
            "Color",
        ] {
            assert!(
                shapes.iter().any(|shape| contains(&shape.shape, label)),
                "{label}"
            );
        }
        assert_eq!(workspace.tabs[0].draft.revision(), revision);
        assert_eq!(
            workspace.tabs[0].draft.native_sims().unwrap(),
            [original.as_slice()]
        );
        assert!(!workspace.tabs[0].dirty);
    }
}
