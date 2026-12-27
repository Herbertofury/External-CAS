//! Each reviewed decision belongs to one immutable native diff row.
//! An image for a different swatch must never stand in for an unavailable CASP.
use super::*;
use super::model::ReviewFilter;
use super::view::*;
use egui::{Color32 as C, Align, Align2, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use external_cas_material::color::{Axis, PackedColorShift, shift_reference_rgb};
use external_cas_tray::quick_sync::ReviewRow;
use std::collections::BTreeMap;
use crate::library::Library;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Color(Axis),
    Colors,
    Part,
    Layer,
    Scalar,
}

#[derive(Debug, PartialEq, Eq)]
struct RowLabel {
    title: String,
    scope: String,
    field: Field,
}

fn channel_label(axis: Axis) -> &'static str {
    match axis {
        Axis::Brightness => "Brightness",
        Axis::Saturation => "Saturation",
        Axis::Hue => "Hue",
        Axis::Opacity => "Opacity",
    }
}

fn row_label(row: &ReviewRow, outfits: &[(usize, String)]) -> RowLabel {
    let suffix = row.id.rsplit(':').next().unwrap_or_default();
    let outfit = row.outfit_index.map(|index| {
        outfits.iter().find(|(slot, _)| *slot == index)
            .map(|(_, name)| name.split_once("  ·  ").map_or(name.as_str(), |(name, _)| name).to_owned())
            .unwrap_or_else(|| format!("Outfit {}", index + 1))
    });
    let field = if outfit.is_some() {
        match suffix {
            "Brightness" => Field::Color(Axis::Brightness),
            "Saturation" => Field::Color(Axis::Saturation),
            "Hue" => Field::Color(Axis::Hue),
            "Opacity" => Field::Color(Axis::Opacity),
            "color_lane" => Field::Colors,
            "layer" => Field::Layer,
            _ => Field::Part,
        }
    } else if row.group == "Genetics" && row.id.contains(":color:") {
        match suffix {
            "0" => Field::Color(Axis::Brightness),
            "1" => Field::Color(Axis::Saturation),
            "2" => Field::Color(Axis::Hue),
            "3" => Field::Color(Axis::Opacity),
            _ => Field::Scalar,
        }
    } else if row.group == "Genetics" && suffix == "color" {
        Field::Colors
    } else if row.group == "Genetics" && suffix == "layer" {
        Field::Layer
    } else {
        Field::Scalar
    };
    let inherited = row.label.split_once(", body type ").and_then(|(prefix, tail)| {
        let (list, _) = prefix.split_once(" part ")?;
        let scope = match list { "Inherited" => "Inherited appearance", "Growth" => "Growth appearance", _ => return None };
        let slot = tail.split_whitespace().next()?.parse::<u32>().ok()?;
        Some((slot, scope))
    });
    if let Some(slot) = row.body_type.or(inherited.map(|(slot, _)| slot)) {
        let slot = crate::library::body_label(slot);
        let title = match field {
            Field::Color(axis) => format!("{slot} · {}", channel_label(axis)),
            Field::Colors => format!("{slot} · Color settings"),
            Field::Layer => format!("{slot} · Layer"),
            Field::Part | Field::Scalar => slot,
        };
        let mut scope = outfit.or(inherited.map(|(_, scope)| scope.to_owned())).unwrap_or_default();
        if let Some(layer) = row.layer_id {
            if !scope.is_empty() { scope.push_str(" · "); }
            scope.push_str(&format!("Layer {layer}"));
        }
        return RowLabel { title, scope, field };
    }
    // Unknown modifier and preset IDs distinguish native records, but cannot
    // establish which feature they drive. Keep the exact identifier in details.
    let (title, scope) = if let Some((name, id)) = row.label.rsplit_once(" 0x") {
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()) {
            let short = &id[id.len().saturating_sub(6)..];
            let name = match name { "Sculpt" => "Sculpt preset", "Inherited sculpt" => "Inherited sculpt preset",
                "AgedFace modifier" => "Age-related face modifier", _ => name };
            (name.to_owned(), format!("ID ending {short}"))
        } else { (row.label.clone(), String::new()) }
    } else if row.label == "Skin tone value shift" {
        ("Skin tone adjustment".into(), String::new())
    } else { (row.label.clone(), String::new()) };
    RowLabel { title, scope, field }
}

fn channel_value(raw: &str, axis: Axis) -> Option<(f32, PackedColorShift)> {
    let shift = PackedColorShift::NEUTRAL.replace_lane(axis, raw.parse::<u16>().ok()? as i16);
    Some((shift.value(axis), shift))
}

fn value_label(row: &ReviewRow, field: Field, current: bool) -> String {
    let raw = if current { &row.current } else { &row.proposed };
    if raw == "Absent" { return "Not set".into(); }
    if let Field::Color(axis) = field
        && let Some((value, _)) = channel_value(raw, axis)
    {
        return match axis {
            Axis::Hue if value != 0. => format!("{:+.2}°", value * 360.),
            Axis::Hue => "0°".into(),
            Axis::Opacity => format!("{:.2}%", value * 100.),
            _ if value != 0. => format!("{:+.2}%", value * 100.),
            _ => "0%".into(),
        };
    }
    match field {
        Field::Part if raw.starts_with("0x") => {
            let id = raw.trim_start_matches("0x");
            if id.is_ascii() {
                format!("Part …{}", &id[id.len().saturating_sub(6)..])
            } else {
                raw.clone()
            }
        }
        Field::Colors if raw.starts_with("0x") => "Color settings recorded".into(),
        Field::Layer if raw.parse::<u32>().is_ok() => format!("Layer {raw}"),
        _ if raw.starts_with("Color ") => "Part metadata recorded".into(),
        _ if raw == "Present" => "Set".into(),
        _ => raw.clone(),
    }
}

fn name(doc:&Document, index:usize)->String{
    format!("{}   ·   Tab {}",doc.member.name,index+1)
}

fn endpoint(h:&mut Workspace,ui:&mut Ui,src:bool,r:Rect){
    let selected=if src{h.source}else{Some(h.active)};
    let mut next=selected;
    let available=h.tabs.len();
    let mut area=child(ui,("endpoint",src),r);
    let w=r.width();
    let thumb=Rect::from_min_size(r.min+vec2(0.,7.),vec2(54.,54.));
    let offset=if w>345.{65.}else{0.};
    if offset>0. && let Some(doc)=selected.and_then(|i|h.tabs.get(i)){
        avatar(&area,&doc.member,thumb)
    }
    area.horizontal(|ui|{
        ui.add_space(offset);
        ui.vertical(|ui|{
            let width=(w-offset-13.).max(130.);
            let ready=selected.and_then(|i|h.tabs.get(i));
            let summary=ready.map(|d|format!("{}   ·   {}",if src{"From"}else{"To"},d.member.label))
                .unwrap_or_else(||"From".into());
            ui.add(egui::Label::new(RichText::new(summary).size(12.).color(SOFT)).truncate());
            egui::ComboBox::from_id_salt(("tab",src)).width(width).truncate()
                .selected_text(selected.and_then(|i|h.tabs.get(i).map(|d|name(d,i))).unwrap_or("Choose source".into()))
                .show_ui(ui,|ui|{
                    for (i,doc) in h.tabs.iter().enumerate(){
                        if src&&i==h.active{continue}
                        ui.selectable_value(&mut next,Some(i),name(doc,i));
                    }
                });
        });
    });
    if next!=selected&&let Some(i)=next.filter(|i|*i<available){
        if src{h.select_review_source(i)}else{h.select(i)}
        return
    }
    let Some(i)=selected else{return};
    let staged=h.staged(i);
    let Some(doc)=h.tabs.get_mut(i) else{return};
    let old=(doc.kind,doc.outfit);
    let mut pick=child(ui,("scope",src),Rect::from_min_max(r.left_top()+vec2(0.,71.),r.max));
    pick.add_enabled_ui(!staged,|ui|{
        ui.horizontal(|ui|{
            let width=w-13.;
            egui::ComboBox::from_id_salt(("form",src)).width(width*0.43).truncate()
              .selected_text(&doc.forms[doc.kind].name).show_ui(ui,|ui|{
                for (n,f) in doc.forms.iter().enumerate(){
                    if ui.selectable_value(&mut doc.kind,n,&f.name).changed(){doc.outfit=None;}
                }
              });
            let form=&doc.forms[doc.kind];
            let label=doc.outfit.and_then(|n|form.outfits.iter().find(|(idx,_)|*idx==n).map(|o|o.1.as_str())).unwrap_or("Entire form");
            egui::ComboBox::from_id_salt(("outfit",src)).width(width*0.57).truncate().selected_text(label)
              .show_ui(ui,|ui|{
                ui.selectable_value(&mut doc.outfit,None,"Entire form");
                for (n,label) in &form.outfits{ui.selectable_value(&mut doc.outfit,Some(*n),label);}
              });
        });
    });
    if old!=(doc.kind,doc.outfit){h.review_scope_changed();}
}

fn endpoints(h:&mut Workspace,ui:&mut Ui){
    if h.source.is_none(){h.source=(0..h.tabs.len()).find(|&i|i!=h.active)}
    let (row,_)=ui.allocate_exact_size(vec2(ui.available_width(),111.),Sense::hover());
    let mid=row.center().x;
    endpoint(h,ui,true,Rect::from_min_max(row.min,pos2(mid-28.,row.bottom())));
    if let Some(source)=h.source{
        let r=Rect::from_center_size(row.center()-vec2(0.,14.),vec2(36.,36.));
        let link=ui.interact(r,ui.id().with("swap-ends"),Sense::click());
        let bg=if link.hovered()||link.has_focus(){MINT}else{SKY};
        ui.painter().circle_filled(r.center(),18.,bg);
        for d in [-1.,1.]{
            let stroke=Stroke::new(1.8,ACCENT);
            let a=r.center()+vec2(8.*d,-3.*d);
            ui.painter().line_segment([a,a-vec2(16.*d,0.)],stroke);
            ui.painter().line_segment([a,a-vec2(4.*d,4.*d)],stroke);
        }
        if link.on_hover_text("Swap source and destination").clicked(){
            let recipient=h.active;
            h.select(source);
            h.select_review_source(recipient);
        }
    }
    endpoint(h,ui,false,Rect::from_min_max(pos2(mid+28.,row.top()),row.max));
    if let Some(review)=&h.review
        && !h.source.and_then(|index|h.tabs.get(index)).zip(h.tabs.get(h.active))
            .is_some_and(|(source,recipient)|review.matches_selection(source,recipient))
    {
        h.review_scope_changed();
    }
    let from=h.source.and_then(|i|h.tabs.get(i));
    let to=h.tabs.get(h.active);
    let paired=from.zip(to);
    let same=paired.is_some_and(|(a,b)|a.member.id==b.member.id&&a.forms[a.kind].selector==b.forms[b.kind].selector);
    let staged=h.staged(h.active)||h.source.is_some_and(|i|h.staged(i));
    let matched_scope=paired.is_some_and(|(a,b)|a.outfit.is_some()==b.outfit.is_some());
    let ok=matched_scope&&!staged;
    let mut mode=None;
    ui.horizontal(|ui|{
        if button(ui,"Quick Sync",ok&&same,same){mode=Some(true)}
        if button(ui,"Compare & copy",ok,!same){mode=Some(false)}
        let msg=if staged{"Review the staged edits on the Edit tab first."}
          else if paired.is_some_and(|(a,b)|a.outfit.is_some()!=b.outfit.is_some()){"Select an outfit on both sides."}
          else if same{"Quick Sync sends only edits since this draft began."}
          else{"Review selected changes before copying."};
        ui.add(egui::Label::new(RichText::new(msg).size(13.).color(if staged{AMBER}else{SOFT})).truncate()).on_hover_text(msg);
    });
    if let Some(three)=mode && let Err(e)=h.compare(three){h.issues.push(e);}
}

fn mark(kind:ChangeKind)->(&'static str,C,C){
    match kind{
        ChangeKind::Add=>("Add",GREEN,MINT),ChangeKind::Replace=>("Replace",ACCENT,SKY),
        ChangeKind::Remove=>("Remove",ROSE,PINK)
    }
}

fn paint_channel(ui: &Ui, rect: Rect, axis: Axis, value: f32, shift: PackedColorShift) {
    let painter = ui.painter().with_clip_rect(rect.expand(3.).intersect(ui.clip_rect()));
    let y = rect.center().y;
    let (neutral, position) = if axis == Axis::Opacity { (1., value) } else { (0.5, (value + 1.) * 0.5) };
    let x = |fraction: f32| rect.left() + rect.width() * fraction;
    painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(2., LINE));
    painter.line_segment([pos2(x(neutral), y-4.), pos2(x(neutral), y+4.)], Stroke::new(1., SOFT));
    let Ok(rgb) = shift_reference_rgb([91,133,160], shift) else { return };
    let alpha = if axis == Axis::Opacity { (value * 255.).round() as u8 } else { 255 };
    let point = pos2(x(position), y);
    painter.circle_filled(point, 5., WHITE);
    painter.circle(point, 5., C::from_rgba_unmultiplied(rgb[0],rgb[1],rgb[2],alpha), Stroke::new(1., INK));
}

fn row_columns(rect: Rect) -> (Rect, Rect, Rect) {
    let gutter=(rect.width()*0.295).clamp(152.,290.);
    let x=rect.left()+gutter;
    let split=(x+rect.right())*0.5;
    let label=Rect::from_min_max(rect.min,pos2(x-7.,rect.bottom()));
    let current=Rect::from_min_max(pos2(x,rect.top()),pos2(split-4.,rect.bottom()));
    let new=Rect::from_min_max(pos2(split+4.,rect.top()),rect.max);
    (label,current,new)
}

fn choose(ui:&mut Ui,thumbs:&mut thumbs::Thumbs,library:Option<&Arc<Library>>,rect:Rect,row:&ReviewRow,
          label:&RowLabel,selection:Option<Choice>,choice:Choice)->bool{
    let current=choice==Choice::Keep;
    let raw=if current{&row.current}else{&row.proposed};
    let value=value_label(row,label.field,current);
    let part=if current{row.current_part}else{row.proposed_part};
    let selected=selection==Some(choice);
    let enabled=row.blocked.is_none();
    let response=ui.interact(rect,ui.id().with((&row.id,current)),if enabled{Sense::click()}else{Sense::hover()});
    let action=if current{"Keep current"}else{"Use draft"};
    response.widget_info(|| {
        let scope=if label.scope.is_empty(){String::new()}else{format!(" · {}",label.scope)};
        egui::WidgetInfo::selected(egui::WidgetType::RadioButton,enabled,selected,
            format!("{action} · {}{scope} · {value}",label.title))
    });
    let hot=enabled&&(response.hovered()||response.has_focus());
    let stroke=if selected{if current{ACCENT}else{GREEN}}else if hot{ACCENT}else{LINE};
    let bg=if selected{if current{SKY}else{MINT}}else if hot{CANVAS}else{WHITE};
    let p=ui.painter();
    p.rect_filled(rect,10,bg);
    p.rect_stroke(rect,10,Stroke::new(if selected||hot{1.5}else{1.},stroke),StrokeKind::Inside);
    let badge=rect.left_center()+vec2(17.,0.);
    p.circle(badge,8.,if selected{stroke}else{WHITE},Stroke::new(1.25,if selected{stroke}else{SOFT}));
    if selected{
        p.line_segment([badge-vec2(4.,0.),badge+vec2(-1.,3.)],Stroke::new(1.7,WHITE));
        p.line_segment([badge+vec2(-1.,3.),badge+vec2(4.,-3.)],Stroke::new(1.7,WHITE));
    }
    let thumb_size=if rect.width()>=184.{40.}else{32.};
    let has_preview=part.is_some()&&rect.width()>=150.;
    let left=rect.left()+if has_preview{40.+thumb_size}else{34.};
    let right=rect.right()-7.;
    let top=rect.top();
    let fg=if enabled{INK}else{SOFT};
    let channel_mark=if let Field::Color(axis)=label.field {
        channel_value(raw,axis).filter(|(_,shift)| shift.preview_supported()&&right-left>=96.)
            .map(|(value,shift)|(axis,value,shift))
    } else {None};
    let value_end=if channel_mark.is_some(){right-54.}else{right};
    clipped(ui,Rect::from_min_max(pos2(left,top+7.),pos2(right,top+26.)),action,13.,fg);
    clipped(ui,Rect::from_min_max(pos2(left,top+27.),pos2(value_end,rect.bottom()-4.)),&value,13.,SOFT);
    if let Some((axis,value,shift))=channel_mark{
        paint_channel(ui,Rect::from_min_max(pos2(right-46.,top+33.),pos2(right-7.,top+47.)),axis,value,shift);
    }
    if has_preview{
        thumbs.show(ui,library,part,
               Rect::from_center_size(rect.left_center()+vec2(31.+thumb_size*0.5,0.),vec2(thumb_size,thumb_size)));
    }
    let mut tip=format!("{}\nNative value: {raw}",label.title);
    if let Some(part)=part{tip.push_str(&format!("\nCASP instance: 0x{part:016X}"));}
    if has_preview&&matches!(label.field,Field::Color(_)|Field::Colors){
        tip.push_str("\nThe installed part thumbnail identifies the part. The value shows the color adjustment.");
    }
    if channel_mark.is_some(){tip.push_str("\nMarker shows this channel adjustment. Its color uses a reference swatch.");}
    if let Some(reason)=&row.blocked{tip.push_str(&format!("\n{reason}"));}
    response.on_hover_text(tip).clicked()&&enabled
}

fn filtered(plan:&Comparison,outfits:&[(usize,String)])->BTreeMap<String,Vec<usize>>{
    let mut groups=BTreeMap::<String,Vec<usize>>::new();
    let q=plan.query.to_lowercase();
    let terms:Vec<_>=q.split_whitespace().collect();
    for (index,row) in plan.plan.rows.iter().enumerate(){
        let visible=match plan.filter {
            ReviewFilter::All=>true,
            ReviewFilter::Conflicts=>row.conflict&&row.blocked.is_none(),
            ReviewFilter::Selected=>row.blocked.is_none()&&plan.decisions.get(&row.id)==Some(&Choice::Send),
        };
        if !visible{continue}
        if !terms.is_empty(){
            let label=row_label(row,outfits);
            let text=format!("{} {} {} {} {} {} {} {} {}",row.group,row.label,mark(row.kind).0,
                label.title,label.scope,row.current,row.proposed,value_label(row,label.field,true),
                value_label(row,label.field,false)).to_lowercase();
            if !terms.iter().all(|t|text.contains(t)){continue}
        }
        groups.entry(row.group.clone()).or_default().push(index);
    }
    groups
}

fn review_button(ui:&mut Ui,label:&str,enabled:bool,help:&str)->bool{
    ui.add_enabled(enabled,egui::Button::new(label).min_size(vec2(0.,28.)))
        .on_hover_text(help).on_disabled_hover_text(help).clicked()
}

fn controls(ui:&mut Ui,plan:&mut Comparison,outfits:&[(usize,String)])->BTreeMap<String,Vec<usize>>{
    let summary=plan.counts();
    ui.horizontal_wrapped(|ui|{
        for (mode,label,count) in [
            (ReviewFilter::All,"All changes",plan.plan.rows.len()),
            (ReviewFilter::Conflicts,"Conflicts",summary.conflicts),
            (ReviewFilter::Selected,"Selected",summary.selected),
        ]{
            ui.selectable_value(&mut plan.filter,mode,format!("{label} ({count})"));
        }
        let width=(ui.available_width()-8.).clamp(145.,320.);
        ui.add_sized([width,34.],egui::TextEdit::singleline(&mut plan.query)
            .margin(egui::Margin::symmetric(10,8)).hint_text("Search fields, outfits or values"));
    });
    let mut visible=filtered(plan,outfits);
    let ordinary=|index:usize|{
        let row=&plan.plan.rows[index];
        row.blocked.is_none()&&!row.conflict
    };
    let can_use=visible.values().flatten().copied().any(|index|{
        ordinary(index)&&plan.decisions.get(&plan.plan.rows[index].id)!=Some(&Choice::Send)
    });
    let can_keep=visible.values().flatten().copied().any(|index|{
        ordinary(index)&&plan.decisions.get(&plan.plan.rows[index].id)==Some(&Choice::Send)
    });
    let bulk=ui.horizontal_wrapped(|ui|{
        if review_button(ui,"Select compatible shown",can_use,
            "Select compatible changes matching the current filter, including rows below the scroll. Conflicts need a choice on each row.") {
            Some(Choice::Send)
        } else if review_button(ui,"Deselect compatible shown",can_keep,
            "Keep the current values for compatible changes matching the filter. Conflict choices stay as reviewed.") {
            Some(Choice::Keep)
        } else { None }
    }).inner;
    if let Some(choice)=bulk{
        plan.choose_compatible(visible.values().flatten().copied(),choice);
        visible=filtered(plan,outfits);
    }
    visible
}

fn column_headings(ui:&mut Ui){
    let (rect,_)=ui.allocate_exact_size(vec2(ui.available_width(),28.),Sense::hover());
    let (field,current,source)=row_columns(rect);
    for (column,label) in [(field,"Field"),(current,"Current draft"),(source,"Source draft")]{
        clipped(ui,column.translate(vec2(3.,0.)),label,13.,BRAND);
        ui.interact(column,ui.id().with(("review-column",label)),Sense::hover())
            .widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Label,true,label));
    }
}

fn group_decisions(ui:&mut Ui,plan:&mut Comparison,indices:&[usize]){
    let compatible=|index:usize|{
        let row=&plan.plan.rows[index];
        row.blocked.is_none()&&!row.conflict
    };
    let send=indices.iter().copied().any(|i|{
        compatible(i)&&plan.decisions.get(&plan.plan.rows[i].id)!=Some(&Choice::Send)
    });
    let keep=indices.iter().copied().any(|i|{
        compatible(i)&&plan.decisions.get(&plan.plan.rows[i].id)==Some(&Choice::Send)
    });
    let choice=ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
        if review_button(ui,"Select group",send,"Select the group's compatible changes shown by this filter. Each conflict still needs a decision.") {
            Some(Choice::Send)
        }else if review_button(ui,"Clear group",keep,"Keep this group's current values for compatible changes shown by this filter. Conflict choices stay unchanged."){
            Some(Choice::Keep)
        }else{None}
    }).inner;
    if let Some(choice)=choice{
        plan.choose_compatible(indices.iter().copied(),choice);
        ui.ctx().request_repaint();
    }
}

fn rows(ui:&mut Ui,library:Option<&Arc<Library>>,thumbs:&mut thumbs::Thumbs,plan:&mut Comparison,
        outfits:&[(usize,String)],groups:BTreeMap<String,Vec<usize>>){
    if groups.is_empty(){
        ui.add_space(24.);
        title(ui,if plan.plan.rows.is_empty(){"Everything matches"}else{"No changes match your filter"});
        if plan.plan.rows.is_empty(){text(ui,"No transferable differences in this selection.",15.,SOFT)}
        if button(ui,"Show all changes",plan.filter!=ReviewFilter::All||!plan.query.is_empty(),false){
            plan.filter=ReviewFilter::All;plan.query.clear();
        }
        return
    }
    for (group,indices) in groups{
        let (r,_)=ui.allocate_exact_size(vec2(ui.available_width(),39.),Sense::hover());
        if ui.is_rect_visible(r){
            ui.painter().rect_filled(r,8,CANVAS);
            let unresolved=indices.iter().filter(|&&i|{
                let row=&plan.plan.rows[i];
                row.conflict&&row.blocked.is_none()&&!plan.decisions.contains_key(&row.id)
            }).count();
            let total=indices.len();
            let mut label=format!("{group} · {total} {}",if total==1{"change"}else{"changes"});
            if unresolved>0{label.push_str(&format!(" · {unresolved} unresolved"));}
            let action_width=(r.width()*0.45).clamp(233.,278.).min(r.width());
            let heading=Rect::from_min_max(r.min+vec2(10.,0.),r.max-vec2(action_width,0.));
            clipped(ui,heading,&label,14.,BRAND);
            ui.interact(heading,ui.id().with(("group",group.as_str(),"heading")),Sense::hover())
                .widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Label,true,&label));
            let mut bar=child(ui,("group",&group),Rect::from_min_max(r.right_top()-vec2(action_width,0.),r.max-vec2(7.,0.)));
            group_decisions(&mut bar,plan,&indices);
        }
        for i in indices {
            let row=&plan.plan.rows[i];
            let (rect,_)=ui.allocate_exact_size(vec2(ui.available_width(),65.),Sense::hover());
            if !ui.is_rect_visible(rect){continue}
            let (label_area,current,new)=row_columns(rect);
            let label=row_label(row,outfits);
            let name_rect=Rect::from_min_max(label_area.min+vec2(3.,0.),pos2(label_area.right(),rect.top()+24.));
            clipped(ui,name_rect,&label.title,14.,INK);
            if !label.scope.is_empty(){
                let scope_rect=Rect::from_min_max(pos2(name_rect.left(),rect.top()+23.),pos2(name_rect.right(),rect.top()+41.));
                clipped(ui,scope_rect,&label.scope,12.,SOFT);
            }
            let (action,ink,bg)=mark(row.kind);
            let chip_y=if label.scope.is_empty(){30.}else{42.};
            let chip=Rect::from_min_size(rect.min+vec2(3.,chip_y),vec2(if action=="Add"{44.}else{60.},19.));
            let p=ui.painter();
            p.rect_filled(chip,10,bg);
            p.text(chip.center(),Align2::CENTER_CENTER,action,FontId::proportional(12.),ink);
            let chosen=plan.decisions.get(&row.id).copied();
            let hint=if row.blocked.is_some(){"Protected"}else if row.conflict&&chosen.is_none(){"Needs decision"}
                     else if row.conflict{"Conflict reviewed"}else{""};
            if !hint.is_empty(){
                clipped(ui,Rect::from_min_max(pos2(chip.right()+7.,chip.top()),pos2(name_rect.right(),chip.bottom())),
                        hint,12.,if row.conflict&&chosen.is_some(){SOFT}else{AMBER});
            }
            let mut detail=vec![row.label.clone(),format!("Native row: {}",row.id)];
            if let Some(n)=row.outfit_index{detail.push(format!("Outfit index {n}"))}
            if let Some(n)=row.body_type{detail.push(format!("Body type {n}"))}
            if let Some(n)=row.layer_id{detail.push(format!("Layer {n}"))}
            if let Some(reason)=&row.blocked{detail.push(reason.clone());}
            let summary=ui.interact(label_area,ui.id().with((&row.id,"label")),Sense::hover());
            summary.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Label,true,
                format!("{} {} {action} {hint}",label.title,label.scope)));
            summary.on_hover_text(detail.join("\n"));
            let keep=choose(ui,thumbs,library,current,row,&label,chosen,Choice::Keep);
            let send=choose(ui,thumbs,library,new,row,&label,chosen,Choice::Send);
            if let Some(choice)=keep.then_some(Choice::Keep).or(send.then_some(Choice::Send)){
                plan.choose(i,choice);
                ui.ctx().request_repaint();
            }
        }
        ui.add_space(4.);
    }
}

pub(super) fn draw(h:&mut Workspace,studio:&mut Studio,ui:&mut Ui){
    draw_review(h,studio.library.as_ref().filter(|_|!studio.scanning),ui)
}

pub(super) fn draw_review(h:&mut Workspace,library:Option<&Arc<Library>>,ui:&mut Ui){
    ui.horizontal(|ui|{
        title(ui,"Review changes");
        if let Some(plan)=&h.review{
            pill(ui,if plan.three_way{"Quick Sync"}else{"Copy"},SKY,ACCENT);
            let total=plan.plan.rows.len();
            pill(ui,&format!("{total} {}",if total==1{"change"}else{"changes"}),CANVAS,SOFT);
        }
        ui.with_layout(Layout::right_to_left(Align::Center),|ui|{pill(ui,"Draft only",MINT,GREEN);});
    });
    if h.tabs.len()<2{
        text(ui,"Open another Sim, or make a separate draft to compare two versions.",16.,SOFT);
        ui.horizontal(|ui|{
            if button(ui,"Choose a Sim",true,true){h.page=Page::Library;}
            if button(ui,"Duplicate draft",!h.tabs.is_empty()&&!h.staged(h.active),false){
                if let Err(e)=h.duplicate(){h.issues.push(e);}
            }
        });
        return
    }
    endpoints(h,ui);
    ui.separator();
    if h.review.is_none(){
        ui.add_space(14.);
        title(ui,"Compare two drafts");
        text(ui,"Choose the source and destination above to review their field changes.",15.,SOFT);
        if let Some((index,source))=h.previous_review_scope(){
            let enabled=!h.staged(h.active)&&!h.staged(source);
            if review_button(ui,"Resume previous review",enabled,
                "Restore the previously reviewed source, form and outfit selection with your decisions.")
                && let Err(error)=h.resume_previous_scope(index,source)
            {h.issues.push(error);}
        }
        return
    }
    let outfits=h.tabs.get(h.active).and_then(|doc|doc.forms.get(doc.kind))
        .map_or(&[][..],|form|form.outfits.as_slice());
    let Some(plan)=&mut h.review else{return};
    if let Some(msg)=plan.plan.warnings.first(){
        let extra=plan.plan.warnings.len()-1;
        let notice=if extra==0{msg.clone()}else{format!("{msg}   ·   {extra} more")};
        ui.add(egui::Label::new(RichText::new(notice).color(AMBER).size(14.)).truncate())
           .on_hover_text(plan.plan.warnings.join("\n"));
    }
    let visible=controls(ui,plan,outfits);
    if !visible.is_empty(){column_headings(ui);}
    let area=ui.available_rect_before_wrap();
    let bottom=area.bottom()-67.;
    let mut list=child(ui,"change-list",Rect::from_min_max(area.min,pos2(area.right(),bottom.max(area.top()))));
    egui::ScrollArea::vertical().id_salt((&plan.plan.revision,"items")).auto_shrink([false,false])
        .show(&mut list,|ui|rows(ui,library,&mut h.thumbs,plan,outfits,visible));
    h.thumbs.finish(ui,library);
    let counts=plan.counts();
    let issue=h.review_apply_issue();
    let mut footer=child(ui,"decision",Rect::from_min_max(pos2(area.left(),bottom+10.),area.max));
    let n=counts.selected;
    let mut apply=false;
    let mut clear=false;
    footer.horizontal(|ui|{
        text(ui,format!("{n} of {} selected",counts.eligible),15.,INK);
        if counts.unresolved>0{pill(ui,&format!("{} unresolved",counts.unresolved),GOLD,AMBER);}
        if counts.protected>0{pill(ui,&format!("{} protected",counts.protected),CANVAS,SOFT);}
        ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
            let action=if n==1{"Apply 1 change to draft".to_owned()}else{format!("Apply {n} changes to draft")};
            apply=button(ui,&action,issue.is_none(),true);
            clear=button(ui,"Cancel review",true,false);
        });
    });
    if let Some(issue)=issue{
        footer.add(egui::Label::new(RichText::new(issue).size(12.).color(if counts.unresolved>0{AMBER}else{SOFT})).truncate())
            .on_hover_text(issue);
    }
    if clear{h.review=None;h.status="Review closed. No changes were applied.".into();}
    else if apply&&let Err(e)=h.apply(){h.issues.push(e);}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outfit_row(suffix: &str) -> ReviewRow {
        ReviewRow {
            id: format!("outfit:4:body:6:layer:Some(2):row:Some(0):{suffix}"),
            group: "Outfits".into(),
            label: format!("Outfit category 11, position 1, body type 6, layer 2 {suffix}"),
            kind: ChangeKind::Replace,
            current: "256".into(),
            proposed: "0".into(),
            current_part: Some(0x1234),
            proposed_part: Some(0x1234),
            conflict: false,
            blocked: None,
            outfit_index: Some(4),
            part_index: Some(0),
            body_type: Some(6),
            layer_id: Some(2),
        }
    }

    #[test]
    fn row_label_uses_destination_category_and_native_channel() {
        let row = outfit_row("Brightness");
        let outfits = [(4, "Cold weather 1  ·  8 parts".into())];
        assert_eq!(row_label(&row, &outfits), RowLabel {
            title: "Tops · Brightness".into(),
            scope: "Cold weather 1 · Layer 2".into(),
            field: Field::Color(Axis::Brightness),
        });
        assert_eq!(value_label(&row, Field::Color(Axis::Brightness), true), "+1.56%");
        assert_eq!(value_label(&row, Field::Color(Axis::Brightness), false), "0%");
    }

    #[test]
    fn channel_marks_only_use_qualified_native_values() {
        let (value, shift) = channel_value("49152", Axis::Hue).unwrap();
        assert_eq!(value, -1.);
        assert!(shift.preview_supported());
        assert_eq!(channel_value("16384", Axis::Opacity).unwrap().0, 1.);
        assert!(!channel_value("49152", Axis::Opacity).unwrap().1.preview_supported());
        assert!(channel_value("Absent", Axis::Hue).is_none());
        assert!(channel_value("65536", Axis::Hue).is_none());
    }

    #[test]
    fn unknown_parts_and_modifier_ids_remain_distinguishable() {
        let mut row = outfit_row("part");
        row.body_type = Some(900);
        row.current = "0x0000000000abcdef".into();
        let label = row_label(&row,&[]);
        assert_eq!(label.title, "Body slot 900");
        assert_eq!(label.scope, "Outfit 5 · Layer 2");
        assert_eq!(value_label(&row,label.field,true), "Part …abcdef");
        row.body_type = None;
        row.outfit_index = None;
        row.label = "Body modifier 0x2558a6862bc0ca17".into();
        assert_eq!(row_label(&row,&[]).scope, "ID ending c0ca17");
    }

    #[test]
    fn review_columns_keep_both_choices_and_their_media_in_the_panel() {
        for (width,pad) in [(1440_f32,20.),(1100_f32,12.)] {
            let rail=(width*0.202).clamp(205.,285.);
            let area=Rect::from_min_size(pos2(rail+3.*pad,360.),vec2(width-rail-5.*pad,65.));
            let (label,current,new)=row_columns(area);
            assert!(area.contains_rect(label)&&area.contains_rect(current)&&area.contains_rect(new));
            assert!(label.right()<current.left()&&current.right()<new.left());
            assert!((current.width()-new.width()).abs()<0.01);
            assert!(current.width()>230.);
        }
    }
}
