//! Review an exact Live row while independent local tabs stay editable.
#[cfg(all(test, windows))]
#[path = "live_qualification.rs"]
mod live_qualification;
use super::live_owner::*;
use super::view::*;
use super::*;
use egui::{Align, Layout, RichText, Sense, Ui, vec2};
use external_cas_link::owner::*;

#[derive(Clone)]
struct OptionRow {
    candidate: Candidate,
    origin: OwnerOrigin,
    pin: Option<SourcePin>,
    id: u64,
    label: String,
    detail: String,
}
fn kind(category: u8) -> String {
    match category {
        0 => "Everyday".into(),
        1 => "Formal".into(),
        2 => "Athletic".into(),
        3 => "Sleep".into(),
        4 => "Party".into(),
        9 => "Swim".into(),
        10 => "Hot weather".into(),
        11 => "Cold weather".into(),
        other => format!("Category {other}"),
    }
}
fn outfit(slot: &OwnerOutfit) -> String {
    format!(
        "{} {}",
        slot.category_name
            .clone()
            .unwrap_or_else(|| kind(slot.identity.category)),
        slot.identity.ordinal + 1
    )
}
fn part_name(part: &OwnerPart) -> String {
    let label = crate::library::body_label(part.body_type);
    match &part.label {
        Some(s) if !s.trim().is_empty() => format!("{label}   ·   {s}"),
        _ => format!("{label}   ·   {:016X}", part.cas_part_id),
    }
}
fn compatible(now: &Current, target: &OwnerPart) -> Vec<OptionRow> {
    let mut options = Vec::new();
    for slot in &now.studio.outfit_inventory {
        for part in &slot.parts {
            if part.layer_id == target.layer_id
                && part.body_type == target.body_type
                && part.color_hex.is_some() == target.color_hex.is_some()
                && (part.cas_part_id != target.cas_part_id || part.color_hex != target.color_hex)
            {
                let candidate = Candidate::Garment {
                    from_outfit: slot.identity.index,
                    from_part: part.index,
                    id: part.cas_part_id,
                    packed: part.color_hex.clone(),
                };
                options.push(OptionRow {
                    candidate,
                    origin: OwnerOrigin::Live,
                    pin: None,
                    id: part.cas_part_id,
                    label: outfit(slot),
                    detail: part_name(part),
                });
            }
        }
    }
    options
}

fn from_draft(now: &Current, target: &OwnerPart, doc: &Document) -> Result<Vec<OptionRow>, String> {
    let sims = doc.draft.appearance().map_err(|e| e.to_string())?;
    let sim = sims
        .get(doc.member.index)
        .filter(|s| s.sim_id == doc.member.id)
        .ok_or("The source member changed.")?;
    let form = if doc.kind == 0 {
        &sim.base
    } else {
        sim.occult_forms
            .get(doc.kind - 1)
            .ok_or("The selected form is missing.")?
    };
    let pin = Some(SourcePin {
        key: doc.key.clone(),
        hash: doc.pin()?,
        generation: doc.generation,
    });
    let origin = match doc.member.origin {
        Origin::Save => OwnerOrigin::Save,
        Origin::Live => OwnerOrigin::Live,
        Origin::Snapshot => return Err("A read-only native snapshot has no live owner or generation authority.".into()),
        Origin::Tray => OwnerOrigin::Tray,
    };
    let mut options = vec![];
    let native = compatible(now, target);
    for slot in &form.outfits {
        if doc.outfit.is_some_and(|i| i != slot.outfit_index) {
            continue;
        }
        let layers = slot.native_layer_ids().map_err(|e| e.to_string())?;
        for part in &slot.parts {
            let layer = layers
                .as_ref()
                .and_then(|v| v.values.get(part.part_index).copied());
            if part.body_type != target.body_type || layer != target.layer_id {
                continue;
            }
            let color = part.color_shift.map(|v| format!("{v:016X}"));
            let label = doc.forms[doc.kind]
                .outfits
                .iter()
                .find(|o| o.0 == slot.outfit_index)
                .map(|o| o.1.clone())
                .unwrap_or_else(|| format!("Outfit {}", slot.outfit_index + 1));
            if target.cas_part_id==part.cas_part_id{
                if color==target.color_hex||target.color_hex.is_none(){continue}
                if let Some(after)=color{
                    options.push(OptionRow{candidate:Candidate::Color(after.clone()),origin,pin:pin.clone(),
                        label,detail:format!("Color only    {after}"),id:part.cas_part_id});
                }
            }else if let Some(row)=native.iter().find(|opt|matches!(
                &opt.candidate,Candidate::Garment{id,packed,..} if *id==part.cas_part_id&&*packed==color)){
                options.push(OptionRow{candidate:row.candidate.clone(),origin,pin:pin.clone(),label,
                    detail:format!("Same item and color as {}",row.label),id:part.cas_part_id});
            }
        }
    }
    Ok(options)
}
fn paired(
    ui: &mut Ui,
    h: &mut Workspace,
    studio: &Studio,
    part: &OwnerPart,
    label: &str,
    apply: bool,
) {
    egui::Frame::new()
        .fill(if apply { MINT } else { SKY })
        .corner_radius(12)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(52., 52.), Sense::hover());
                h.thumbs.show(
                    ui,
                    studio.library.as_ref().filter(|_| !studio.scanning),
                    Some(part.cas_part_id),
                    r,
                );
                ui.vertical(|ui| {
                    text(ui, label, 14., if apply { GREEN } else { ACCENT });
                    ui.add(
                        egui::Label::new(
                            RichText::new(part_name(part)).strong().color(INK).size(15.),
                        )
                        .truncate(),
                    );
                    if let Some(color) = &part.color_hex {
                        text(ui, format!("Packed color   {color}"), 12., SOFT)
                    }
                });
            });
        });
}

#[derive(Default)]
pub(super) struct Cached {
    key: Option<(
        std::time::Instant,
        u16,
        Option<(String, u64, usize, Option<usize>)>,
    )>,
    rows: Vec<OptionRow>,
    reason: Option<String>,
}
pub(super) fn draw(h: &mut Workspace, studio: &Studio, ui: &mut Ui) {
    let mut state = std::mem::take(&mut h.owner);
    let connection = &mut state;
    let mut job = None;
    let mut reread = false;
    ui.horizontal(|ui| {
        title(ui, "Live wardrobe");
        if connection.busy() {
            ui.spinner();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if button(ui, "Refresh from game", !connection.busy(), false) {
                job = Some(Job::Read)
            }
            if let Some(active) = &connection.current
                && button(
                    ui,
                    "Open live draft",
                    !connection.busy()
                        && connection.pending.is_none()
                        && connection.unresolved.is_none(),
                    true,
                )
            {
                job = Some(Job::Open(active.clone()))
            }
            if let Some(accepted) = connection.accepted.as_ref() {
                if button(
                    ui,
                    "Undo last Live edit",
                    !connection.busy()
                        && connection.pending.is_none()
                        && connection.unresolved.is_none(),
                    false,
                ) {
                    job = Some(Job::Undo(accepted.clone()))
                }
            }
        });
    });
    text(
        ui,
        &connection.status,
        14.,
        if connection.error { ROSE } else { SOFT },
    );
    if let Some(now) = &connection.current
        && connection.pending.is_none() && connection.unresolved.is_none()
    {
        if now.members.is_empty() {
            text(ui, "Refresh to verify the household list.", 13., SOFT);
        } else {
            let count = now.members.iter().filter(|row| row.instanced).count();
            ui.horizontal_wrapped(|ui| {
                text(ui, "Household", 14., INK);
                ui.add_enabled_ui(!connection.busy(), |ui| {
                    ui.menu_button("Choose Sim…", |ui| {
                        for member in &now.members {
                            let label = if !member.instanced { format!("{} · Away", member.name) }
                                else if member.id == now.sim.id { format!("{} · Active", member.name) }
                                else { member.name.clone() };
                            if ui.add_enabled(member.instanced, egui::Button::new(label))
                                .on_hover_text(format!("Open a separate draft · {}", member.id)).clicked()
                            {
                                job = Some(Job::Household(now.clone(), Some(member.id)));
                                ui.close();
                            }
                        }
                    });
                });
                if button(ui, &format!("Open all available ({count})"), !connection.busy() && count>0, false) {
                    job = Some(Job::Household(now.clone(), None));
                }
                text(ui, "Opening a draft leaves the game selection unchanged.", 13., SOFT);
            });
        }
    }
    if let Some((pending, undo)) = connection.unresolved.as_ref() {
        let plan = &pending.review.plan;
        ui.columns(2, |cols| {
            paired(
                &mut cols[0],
                h,
                studio,
                &plan.before.part,
                "Original item",
                false,
            );
            paired(
                &mut cols[1],
                h,
                studio,
                &plan.after_part,
                "Proposed item",
                true,
            );
        });
        if !connection.busy() {
            text(
                ui,
                if *undo {
                    "Undo is awaiting verification. Your draft is safe."
                } else {
                    "Apply is awaiting verification. Your draft is safe."
                },
                14.,
                AMBER,
            );
            if button(ui, "Check original receipt", true, true) {
                job = Some(Job::Recover {
                    item: pending.clone(),
                    undo: *undo,
                })
            }
            if let Some(action) = connection.resolution {
                let (label, detail) = match action {
                    PreviewAction::Discard => (
                        "Cancel pending preview",
                        "Apex found no Apply request for this preview. Cancel it and keep the original item.",
                    ),
                    PreviewAction::Reconcile => (
                        "Verify original appearance",
                        "The game rejected the request. Check the appearance and history before closing this review.",
                    ),
                };
                text(ui, detail, 14., SOFT);
                if button(ui, label, true, false) {
                    job = Some(Job::ResolvePreview {
                        item: pending.clone(),
                        undo: *undo,
                        action,
                    });
                }
            }
        }
    } else if let Some(item) = connection.pending.as_ref() {
        let plan = &item.review.plan;
        // A pending change can predate a slider movement that has yet to
        // produce a new draft generation. Check both active and parked tabs.
        let same = item.source.as_ref().is_none_or(|s| {
            h.tabs.iter().position(|doc| doc.key == s.key)
                .is_some_and(|index| !h.staged(index) && s.valid(&h.tabs))
        });
        let title = format!(
            "{}   ·   {} {}   ·   {}",
            model::form_label(Some(plan.before.target.form)),
            kind(plan.before.target.slot.category),
            plan.before.target.slot.ordinal + 1,
            crate::library::body_label(plan.before.part.body_type)
        );
        text(ui, title, 16., INK);
        ui.columns(2, |cols| {
            paired(
                &mut cols[0],
                h,
                studio,
                &plan.before.part,
                "Reviewed live item",
                false,
            );
            paired(
                &mut cols[1],
                h,
                studio,
                &plan.after_part,
                "Proposed item",
                true,
            );
        });
        if !same {
            text(
                ui,
                "The source draft changed. Start a fresh review to choose the newer item.",
                15.,
                ROSE,
            );
        }
        if let Some(new) = &connection.conflict {
            text(
                ui,
                format!("Live changes detected in {}.", new.differences.join(", ")),
                14.,
                AMBER,
            );
            if let Some(current) = &new.current {
                paired(ui, h, studio, &current.part, "Now in the game", false);
            }
        }
        ui.add_space(13.);
        text(
            ui,
            "Only this row can change. The original is kept in Apex history.",
            14.,
            SOFT,
        );
        ui.horizontal(|ui| {
            if button(ui, "Check again", !connection.busy(), false) {
                job = Some(Job::Check(item.clone()))
            }
            if button(ui, "Keep live", !connection.busy(), false) {
                job = Some(Job::Stash(item.clone()))
            }
            if (!same || connection.conflict.is_some() || connection.error)
                && button(ui, "Fresh review", !connection.busy(), false)
            {
                reread = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(
                    ui,
                    "Apply to Live Mode",
                    same && !connection.busy() && connection.conflict.is_none(),
                    true,
                ) {
                    job = Some(Job::Apply(item.clone()))
                }
            });
        });
    } else if let Some(live) = connection.current.as_ref() {
        ui.horizontal(|ui| {
            if let Some(card) = h.cards.iter().find(|c| c.id == live.sim.id) {
                let (r, _) = ui.allocate_exact_size(vec2(48., 48.), Sense::hover());
                avatar(ui, card, r);
            }
            let display = live
                .sim
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("Sim {}", live.sim.id));
            text(ui, display, 18., INK);
            pill(
                ui,
                &model::form_label(Some(live.studio.current_form_flags)),
                SKY,
                ACCENT,
            );
            pill(ui, &outfit(&live.outfit), MINT, GREEN);
            ui.label(
                RichText::new(format!("Read {} s ago", live.captured.elapsed().as_secs()))
                    .size(12.)
                    .color(SOFT),
            )
            .on_hover_text(format!(
                "Game process {} · Save {} · Sim {}",
                live.pid, live.world.save_slot, live.sim.id
            ));
        });
        let part = live.outfit.parts.get(usize::from(connection.slot));
        ui.horizontal(|ui| {
            ui.label("Change");
            egui::ComboBox::from_id_salt("live-item")
                .width((ui.available_width() * 0.47).max(190.))
                .truncate()
                .selected_text(part.map(part_name).unwrap_or("Select item".into()))
                .show_ui(ui, |ui| {
                    for row in &live.outfit.parts {
                        ui.selectable_value(&mut connection.slot, row.index, part_name(row));
                    }
                });
            ui.label("From");
            let label = connection
                .draft_source
                .as_ref()
                .and_then(|id| {
                    h.tabs
                        .iter()
                        .position(|d| &d.key == id)
                        .map(|i| format!("{} · Tab {}", h.tabs[i].member.name, i + 1))
                })
                .unwrap_or_else(|| "Live outfits".into());
            egui::ComboBox::from_id_salt("live-source")
                .width(ui.available_width() - 6.)
                .truncate()
                .selected_text(label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut connection.draft_source, None, "Live outfits");
                    for (i, d) in h.tabs.iter().enumerate() {
                        ui.selectable_value(
                            &mut connection.draft_source,
                            Some(d.key.clone()),
                            format!(
                                "{} · {} · Tab {}",
                                d.member.name,
                                d.forms[d.kind].name,
                                i + 1
                            ),
                        );
                    }
                });
        });

        if let Some(part) = live.outfit.parts.get(usize::from(connection.slot)) {
            if live.studio.pending_preview.is_some() {
                text(
                    ui,
                    "Finish your existing Apex preview before creating another.",
                    14.,
                    AMBER,
                );
            } else {
                let donor = connection
                    .draft_source
                    .as_ref()
                    .and_then(|id| h.tabs.iter().position(|d| &d.key == id));
                let key = (
                    live.captured,
                    part.index,
                    donor.map(|i| {
                        let d = &h.tabs[i];
                        (d.key.clone(), d.generation, d.kind, d.outfit)
                    }),
                );
                if h.live_options.key.as_ref() != Some(&key) {
                    let options = match donor {
                        Some(i) => from_draft(live, part, &h.tabs[i]),
                        None if connection.draft_source.is_none() => Ok(compatible(live, part)),
                        _ => Err("Select another source. The previous draft was closed.".into()),
                    };
                    h.live_options = match options {
                        Ok(rows) => Cached {
                            key: Some(key),
                            rows,
                            reason: None,
                        },
                        Err(reason) => Cached {
                            key: Some(key),
                            rows: vec![],
                            reason: Some(reason),
                        },
                    };
                }
                let staged = donor.is_some_and(|i| h.staged(i));
                if staged {
                    text(ui, "Finish staging this draft on Edit first.", 14., AMBER);
                }
                if let Some(reason) = &h.live_options.reason {
                    text(ui, reason, 14., ROSE);
                }
                if h.live_options.rows.is_empty() {
                    text(
                        ui,
                        "No different compatible item was found for this slot. Live transfer supports equipped parts and verified colors on the current item.",
                        14.,
                        SOFT,
                    );
                } else {
                    text(
                        ui,
                        "Choose a replacement to review. The game will check the target again before applying.",
                        14.,
                        SOFT,
                    );
                    egui::ScrollArea::vertical()
                        .id_salt("live-candidates")
                        .show(ui, |ui| {
                            for (i, row) in h.live_options.rows.iter().enumerate() {
                                ui.push_id(i, |ui| {
                                    ui.horizontal(|ui| {
                                        let (r, _) =
                                            ui.allocate_exact_size(vec2(56., 56.), Sense::hover());
                                        if ui.is_rect_visible(r) {
                                            h.thumbs.show(
                                                ui,
                                                studio
                                                    .library
                                                    .as_ref()
                                                    .filter(|_| !studio.scanning),
                                                Some(row.id),
                                                r,
                                            )
                                        }
                                        ui.allocate_ui(
                                            vec2((ui.available_width() - 115.).max(150.), 53.),
                                            |ui| {
                                                text(ui, &row.label, 15., INK);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&row.detail)
                                                            .size(13.)
                                                            .color(SOFT),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if button(
                                                    ui,
                                                    "Review",
                                                    !connection.busy() && !staged,
                                                    false,
                                                ) {
                                                    job = Some(Job::Review(Proposal {
                                                        active: live.clone(),
                                                        target: part.index,
                                                        candidate: row.candidate.clone(),
                                                        origin: row.origin,
                                                        source: row.pin.clone(),
                                                    }))
                                                }
                                            },
                                        );
                                    });
                                    ui.separator();
                                });
                            }
                        });
                }
            }
        }
    } else if connection.accepted.is_some() && !connection.busy() {
        pill(ui, "Live appearance verified", MINT, GREEN);
        text(
            ui,
            "Refresh to choose another item or use Undo to return to the prior version.",
            14.,
            SOFT,
        )
    }
    if reread {
        connection.fresh_review(ui.ctx())
    } else if let Some(task) = job {
        connection.submit(ui.ctx(), task)
    }
    h.thumbs
        .finish(ui, studio.library.as_ref().filter(|_| !studio.scanning));
    h.owner = state;
}
