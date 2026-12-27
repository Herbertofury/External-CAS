//! Native desktop navigation. The CAS room keeps its independent viewport.
use super::*;
use egui::{Align,Align2,Button,Color32 as C,FontId,Layout,Rect,RichText,Sense,Stroke,StrokeKind,Ui,UiBuilder,pos2,vec2};

pub(super) const INK:C=C::from_rgb(24,49,81);
pub(super) const SOFT:C=C::from_rgb(74,100,130);
pub(super) const CANVAS:C=C::from_rgb(235,243,249);
pub(super) const ACCENT:C=C::from_rgb(0,104,148);
pub(super) const SKY:C=C::from_rgb(221,243,252);
pub(super) const LINE:C=C::from_rgb(207,222,233);
pub(super) const WHITE:C=C::WHITE;
pub(super) const MINT:C=C::from_rgb(214,246,232);
pub(super) const GREEN:C=C::from_rgb(9,106,83);
pub(super) const AMBER:C=C::from_rgb(151,78,12);
pub(super) const GOLD:C=C::from_rgb(255,239,209);
pub(super) const ROSE:C=C::from_rgb(165,57,71);
pub(super) const PINK:C=C::from_rgb(253,232,235);
pub(super) const BRAND:C=C::from_rgb(16,54,91);

pub(super) fn style(ui:&mut Ui){
    *ui.visuals_mut()=egui::Visuals::light();
    let v=ui.visuals_mut();
    v.override_text_color=Some(INK);
    v.panel_fill=CANVAS;v.window_fill=WHITE;
    v.extreme_bg_color=WHITE;
    v.selection.bg_fill=SKY;v.selection.stroke=Stroke::new(1.5,ACCENT);
    v.widgets.inactive.weak_bg_fill=WHITE;
    v.widgets.inactive.bg_stroke=Stroke::new(1.,LINE);
    v.widgets.hovered.weak_bg_fill=SKY;
    v.widgets.hovered.bg_stroke=Stroke::new(1.5,ACCENT);
    v.widgets.active.weak_bg_fill=MINT;
    v.widgets.noninteractive.fg_stroke=Stroke::new(1.,SOFT);
    v.widgets.inactive.fg_stroke=Stroke::new(1.5,INK);
    ui.spacing_mut().item_spacing=vec2(8.,8.);
    ui.spacing_mut().button_padding=vec2(14.,8.);
    ui.style_mut().text_styles.insert(egui::TextStyle::Body,FontId::proportional(14.));
    ui.style_mut().text_styles.insert(egui::TextStyle::Button,FontId::proportional(14.));
}
pub(super) fn text(ui:&mut Ui,s:impl Into<String>,size:f32,color:C){
    ui.label(RichText::new(s.into()).size(size).color(color));
}
pub(super) fn title(ui:&mut Ui,s:impl Into<String>){
    ui.label(RichText::new(s.into()).strong().size(24.).color(INK));
}
pub(super) fn pill(ui:&mut Ui,label:&str,fill:C,ink:C) {
    egui::Frame::new().fill(fill).corner_radius(12).inner_margin(egui::Margin::symmetric(9,4))
        .show(ui,|ui|{ui.label(RichText::new(label).size(12.).color(ink).strong());});
}
pub(super) fn button(ui:&mut Ui,label:&str,enabled:bool,primary:bool)->bool{
    let fill=if primary{ACCENT}else{WHITE};
    let fg=if primary{WHITE}else{INK};
    ui.add_enabled(enabled,Button::new(RichText::new(label).color(fg).size(14.).strong())
        .min_size(vec2(0.,35.)).fill(fill).stroke(Stroke::new(1.,if primary{fill}else{LINE}))
        .corner_radius(9)).clicked()
}
pub(super) fn child(ui:&mut Ui,id:impl std::hash::Hash+std::fmt::Debug,rect:Rect)->Ui{
    let mut c=ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect).layout(Layout::top_down(Align::Min)));
    c.set_clip_rect(rect.intersect(ui.clip_rect()));c
}
pub(super) fn card_panel(ui:&mut Ui,id:impl std::hash::Hash+std::fmt::Debug,rect:Rect,padding:f32)->Ui{
    ui.painter().rect_filled(rect,16,WHITE);
    ui.painter().rect_stroke(rect,16,Stroke::new(1.,LINE),StrokeKind::Inside);
    child(ui,id,rect.shrink(padding))
}
pub(super) fn avatar(ui:&Ui,card:&Card,rect:Rect){
    let colors=[(SKY,ACCENT),(MINT,GREEN),(C::from_rgb(235,229,255),C::from_rgb(96,65,165)),(GOLD,AMBER)];
    let (bg,fg)=colors[card.id as usize%colors.len()];
    let p=ui.painter();
    p.rect_filled(rect,rect.width()*0.25,bg);
    if let Some(pic)=&card.avatar {
        let sz=pic.size_vec2();
        let ratio=(rect.width()/sz.x).min(rect.height()/sz.y);
        p.image(pic.id(),Rect::from_center_size(rect.center(),sz*ratio),
             Rect::from_min_max(pos2(0.,0.),pos2(1.,1.)),C::WHITE);
    }else{
        let initials=card.name.split_whitespace().filter_map(|w|w.chars().next()).take(2).collect::<String>().to_uppercase();
        p.text(rect.center(),Align2::CENTER_CENTER,initials,FontId::proportional((rect.width()*0.33).min(36.)),fg);
    }
}

pub(super) fn clipped(ui:&Ui,rect:Rect,value:&str,size:f32,color:C){
    let painter=ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let font=FontId::proportional(size);
    let mut s=value.to_owned();
    if painter.layout_no_wrap(s.clone(),font.clone(),color).size().x>rect.width(){
        while !s.is_empty()&&painter.layout_no_wrap(format!("{s}…"),font.clone(),color).size().x>rect.width(){s.pop();}
        s.push('…');
    }
    painter.text(rect.left_center(),Align2::LEFT_CENTER,s,font,color);
}


fn top(h:&mut Workspace,ui:&mut Ui,rect:Rect){
    let p=ui.painter();
    p.rect_filled(rect,0,BRAND);
    let logo=rect.left_center()+vec2(37.,0.);
    let pts=vec![logo+vec2(-15.,-5.),logo+vec2(-1.,-17.),logo+vec2(13.,-5.),logo+vec2(-1.,5.)];
    p.add(egui::Shape::convex_polygon(pts,C::from_rgb(143,242,197),Stroke::NONE));
    p.line_segment([logo+vec2(-15.,3.),logo+vec2(-1.,15.)],Stroke::new(3.,C::from_rgb(61,185,224)));
    p.line_segment([logo+vec2(-1.,15.),logo+vec2(14.,3.)],Stroke::new(3.,C::from_rgb(61,185,224)));
    p.text(logo+vec2(26.,0.),Align2::LEFT_CENTER,"External CAS",FontId::proportional(22.),WHITE);
    let mut bar=child(ui,"main-nav",Rect::from_min_max(pos2(rect.left()+231.,rect.top()),rect.right_bottom()-vec2(175.,0.)));
    bar.with_layout(Layout::left_to_right(Align::Center),|ui|{
        for (page,name) in [(Page::Library,"Library"),(Page::Draft,"Edit"),(Page::Transfer,"Transfer"),
                            (Page::History,"History"),(Page::Live,"Live")]{
            let selected=page==h.page;
            let response=ui.add(Button::new(RichText::new(name).strong().size(15.).color(
                if selected{WHITE}else{C::from_rgb(198,221,243)})).min_size(vec2(80.,38.))
                .corner_radius(10).stroke(Stroke::NONE)
                .fill(if selected{C::from_rgb(40,91,134)}else{BRAND}));
            if selected{ui.painter().rect_filled(Rect::from_center_size(pos2(response.rect.center().x,rect.bottom()-2.),
                vec2(response.rect.width()-18.,4.)),2,C::from_rgb(116,234,186));}
            if response.clicked(){h.page=page}
        }
    });
    let ready=h.live.selection.is_some()||h.owner.current.is_some();
    ui.painter().circle_filled(rect.right_center()-vec2(150.,0.),4.5,if ready{C::from_rgb(129,239,183)}else{C::from_rgb(155,185,208)});
    ui.painter().text(rect.right_center()-vec2(136.,0.),Align2::LEFT_CENTER,
         if h.live.selection.is_some(){"CAS connected"}else if h.owner.current.is_some(){"Live snapshot"}else if h.live.active(){"Waiting for CAS"}else if h.owner.connected(){"Apex available"}else{"Offline editing"},FontId::proportional(14.),WHITE);
}

fn sidebar(h:&mut Workspace,ui:&mut Ui,rect:Rect){
    let mut list=card_panel(ui,"open-sims",rect,15.);
    list.horizontal(|ui|{
        ui.label(RichText::new("Open Sims").size(18.).strong().color(INK));
        pill(ui,&h.tabs.len().to_string(),SKY,ACCENT);
    });
    list.add_space(2.);
    let mut pick=None;
    let mut pin=None;
    let mut close=None;
    let mut order=(0..h.tabs.len()).collect::<Vec<_>>();
    order.sort_by_key(|&i|!h.tabs[i].pinned);
    egui::ScrollArea::vertical().id_salt("tab-buttons").max_height(rect.height()-125.).auto_shrink([false,false]).show(&mut list,|ui|{
        if order.is_empty(){
            ui.add_space(16.);
            text(ui,"Choose a Sim to start a draft.",15.,INK);
            text(ui,"Open more than one to transfer changes between them.",13.,SOFT);
        }
        for i in order{
            let tab=&h.tabs[i];
            let active=i==h.active;
            let (r,_)=ui.allocate_exact_size(vec2(ui.available_width(),70.),Sense::hover());
            let response=ui.interact(Rect::from_min_max(r.min,r.max-vec2(24.,0.)),ui.id().with((&tab.key,"pick")),Sense::click());
            let hover=response.hovered()||response.has_focus();
            let p=ui.painter();
            p.rect_filled(r,11,if active{SKY}else if hover{CANVAS}else{WHITE});
            if active||response.has_focus(){p.rect_stroke(r,11,Stroke::new(1.4,ACCENT),StrokeKind::Inside);}
            let pic=Rect::from_min_size(r.min+vec2(10.,12.),vec2(46.,46.));avatar(ui,&tab.member,pic);
            if tab.dirty{p.circle_filled(pic.right_bottom()-vec2(2.,3.),6.,WHITE);p.circle_filled(pic.right_bottom()-vec2(2.,3.),4.4,C::from_rgb(229,125,31));}
            let labels=Rect::from_min_max(r.min+vec2(65.,6.),r.max-vec2(24.,6.));
            clipped(ui,Rect::from_min_size(labels.min,vec2(labels.width(),20.)),&tab.member.name,15.,INK);
            clipped(ui,Rect::from_min_size(labels.min+vec2(0.,21.),vec2(labels.width(),17.)),&tab.forms[tab.kind].name,12.,SOFT);
            let source=if h.staged(i){"Staged edits"}else if h.source==Some(i){"Source"}else if tab.dirty{"Edited"}else{&tab.member.label};
            clipped(ui,Rect::from_min_size(labels.min+vec2(0.,39.),vec2(labels.width(),16.)),source,11.5,if tab.dirty{AMBER}else{ACCENT});
            if response.clicked(){pick=Some(i);}
            if h.scroll_to_tab&&active{response.scroll_to_me(Some(Align::Center));}
            response.on_hover_text(format!("{} · {}\n{}",tab.member.name,tab.member.label,tab.edited));
            for (n,sym,help) in [(0,if tab.pinned{"★"}else{"☆"},"Pin or unpin"),(1,"×","Close this tab")]{
                let area=Rect::from_center_size(pos2(r.right()-13.,r.top()+18.+n as f32*30.),vec2(22.,25.));
                let resp=ui.interact(area,ui.id().with((&tab.key,n)),Sense::click());
                p.text(area.center(),Align2::CENTER_CENTER,sym,FontId::proportional(16.),
                       if resp.hovered(){ACCENT}else{SOFT});
                if resp.on_hover_text(help).clicked(){if n==0{pin=Some(i)}else{close=Some(i)}}
            }
        }
    });
    h.scroll_to_tab=false;
    if let Some(i)=pick{h.select(i)}
    if let Some(i)=pin{h.tabs[i].pinned=!h.tabs[i].pinned;}
    if let Some(i)=close{
        if h.tabs[i].dirty{h.tab_to_close=Some(h.tabs[i].key.clone());}
        else if let Err(e)=h.close_tab(i){h.issues.push(e)}
    }
    let mut foot=child(ui,"sidebar-footer",Rect::from_min_max(rect.left_bottom()+vec2(15.,-68.),rect.right_bottom()-vec2(15.,10.)));
    if foot.add_sized([foot.available_width(),39.],Button::new(RichText::new("+  Open another Sim").size(14.).color(ACCENT)).fill(SKY).corner_radius(11)).clicked(){h.page=Page::Library;}
}


fn library(h:&mut Workspace,ui:&mut Ui){
    ui.horizontal(|ui|{
        title(ui,"My Sims");
        pill(ui,&h.cards.len().to_string(),CANVAS,SOFT);
        ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
            if button(ui,"Open save",true,true){
                if let Some(p)=rfd::FileDialog::new().set_title("Open a Sims 4 save read-only").add_filter("Sims 4 save",&["save","ver0","ver1","ver2","ver3","ver4"]).pick_file(){h.queued.push_back(p);}
            }
            if button(ui,"Live draft",true,false){
                if let Some(p)=rfd::FileDialog::new().add_filter("External CAS draft",&["casdraft"]).pick_file(){h.queued.push_back(p);}
            }
            if button(ui,"Tray folder",true,false){
                if let Some(p)=rfd::FileDialog::new().set_title("Choose the native Tray folder").pick_folder(){h.queued.push_back(p);}
            }
            if button(ui,"Project",true,false){
                if let Some(p)=rfd::FileDialog::new().set_title("Choose an External CAS project folder").pick_folder(){h.queued.push_back(p);}
            }
        });
    });
    ui.add_space(5.);
    ui.horizontal(|ui|{
        let width=(ui.available_width()-285.).max(150.);
        ui.add_sized([width,36.],egui::TextEdit::singleline(&mut h.query)
            .hint_text("Search Sims, households or sources").margin(egui::Margin::symmetric(13,9)));
        if button(ui,"Clear",!h.query.is_empty(),false){h.query.clear()}
        if h.reading.is_some(){ui.spinner();}
    });
    let terms=h.query.to_lowercase();
    let matches=h.cards.iter().enumerate().filter(|(_,c)|terms.split_whitespace().all(|s|c.search.contains(s)))
        .map(|(i,_)|i).collect::<Vec<_>>();
    let mut picked=None;
    let mut open_visible=false;
    let mut open_group=None;
    if matches.is_empty(){
        if h.cards.is_empty() && h.reading.is_none(){
            ui.add_space(16.);
            egui::Frame::new().fill(SKY).corner_radius(15).inner_margin(24).show(ui,|ui|{
                ui.set_min_width(ui.available_width());
                text(ui,"Start with a household",22.,BRAND);
                text(ui,"Choose a save, a Tray folder or a project above. Each Sim opens in a separate draft.",15.,INK);
                text(ui,"Your original files stay untouched.",14.,GREEN);
            });
        }else if h.reading.is_none(){text(ui,"No matches. Try a different name or file.",15.,SOFT);}
    }else{
        let idx=if matches.contains(&h.selected_library){h.selected_library}else{matches[0]};
        let family=h.cards[idx].group();
        ui.horizontal(|ui|{
            text(ui,format!("{} matches",matches.len()),14.,SOFT);
            ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                if button(ui,"Open all",true,false){open_visible=true}
                if button(ui,"Open household",true,false){open_group=Some(idx)}
                text(ui,format!("{} household",h.cards[idx].family),13.,SOFT);
            });
        });
        let cols=((ui.available_width()+10.)/206.).floor().max(2.) as usize;
        let cell=(ui.available_width()-10.*cols.saturating_sub(1) as f32)/cols as f32;
        let rows=matches.len().div_ceil(cols);
        let mut selected=None;
        egui::ScrollArea::vertical().id_salt("member-catalog").auto_shrink([false,false]).show_rows(ui,157.,rows,|ui,range|{
            for row in range{
                ui.horizontal(|ui|{
                    ui.spacing_mut().item_spacing.x=10.;
                    for &i in matches.iter().skip(row*cols).take(cols){
                        let card=&h.cards[i];
                        let same_house=family==card.group();
                        let opened=h.tabs.iter().any(|v|v.member.id==card.id&&v.member.path==card.path);
                        let (r,response)=ui.allocate_exact_size(vec2(cell-2.,156.),Sense::click());
                        if !ui.is_rect_visible(r){continue}
                        let p=ui.painter();
                        let hovered=response.hovered()||response.has_focus();
                        p.rect_filled(r,12,if hovered||idx==i{SKY}else{C::from_rgb(247,250,253)});
                        p.rect_stroke(r,12,Stroke::new(if idx==i{1.5}else{1.},if hovered||idx==i{ACCENT}else if same_house{C::from_rgb(171,211,229)}else{LINE}),StrokeKind::Inside);
                        let pic=Rect::from_min_size(r.min+vec2(14.,12.),vec2(68.,68.));
                        avatar(ui,card,pic);
                        let tag=Rect::from_min_size(r.min+vec2(92.,14.),vec2(r.width()-102.,20.));
                        clipped(ui,tag,match card.origin{Origin::Save=>"SAVE",Origin::Tray=>"TRAY",Origin::Live=>"LIVE DRAFT",Origin::Snapshot=>"READ-ONLY SNAPSHOT"},11.5,ACCENT);
                        if opened{clipped(ui,tag.translate(vec2(0.,22.)),"Open",13.,GREEN);}
                        if card.editor_preview{clipped(ui,tag.translate(vec2(0.,43.)),portrait_cache::EDITOR_PREVIEW_LABEL,11.,SOFT);}
                        let line=Rect::from_min_size(r.min+vec2(14.,87.),vec2(r.width()-24.,21.));
                        clipped(ui,line,&card.name,16.,INK);
                        clipped(ui,line.translate(vec2(0.,21.)),&card.family,13.,SOFT);
                        clipped(ui,line.translate(vec2(0.,40.)),&card.label,11.,SOFT);
                        if response.clicked(){selected=Some(i);picked=Some(i);}
                        response.context_menu(|ui|{
                            if ui.button("Open this Sim").clicked(){picked=Some(i);ui.close();}
                            if ui.button("Open household").clicked(){open_group=Some(i);ui.close();}
                        });
                        response.on_hover_text(format!("{}  ·  {}\n{}",card.name,card.family,card.path.display()));
                    }
                });
            }
        });
        if let Some(i)=selected{h.selected_library=i}
    }
    if open_visible{h.open_batch(matches)}
    else if let Some(i)=open_group{
        let key=h.cards[i].group();
        let indices=h.cards.iter().enumerate().filter(|(_,v)|v.group()==key).map(|(i,_)|i).collect();
        h.open_batch(indices);
    }else if let Some(i)=picked && let Err(e)=h.open_card(i){h.issues.push(e)}
}


#[path = "history_view.rs"]
mod history_view;

fn history(h:&mut Workspace,ui:&mut Ui){
    history_view::draw(h,ui);
}

fn live(h:&mut Workspace,ui:&mut Ui){
    ui.horizontal(|ui|{
        title(ui,"Live");
        pill(ui,if h.live.selection.is_some(){"Following CAS"}else if h.live.active(){"Waiting"}else{"Disconnected"},
             if h.live.selection.is_some(){MINT}else{CANVAS},SOFT);
        ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
            if h.live.active(){
                if button(ui,"Disconnect",true,false){h.live.disconnect()}
            }else if button(ui,"Connect to Apex",true,true) &&
                let Some(path)=rfd::FileDialog::new().set_title("Choose the Sims 4 user folder for the Apex CAS link").pick_folder(){
                if let Err(e)=h.live.connect(path,true,ui.ctx()){h.live.status=e;}
            }
        });
    });
    ui.add_space(8.);
    if !h.live.status.is_empty(){text(ui,&h.live.status,15.,SOFT);}
    let Some(observation)=&h.live.selection else {
        egui::Frame::new().corner_radius(15).fill(SKY).inner_margin(20).show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            text(ui,"Follow a Sim in Create-a-Sim",20.,BRAND);
            text(ui,"Connect the game profile, then select a Sim in CAS. The published form and outfit update here while your drafts stay separate.",15.,INK);
            text(ui,"A connection creates a private pairing inside the selected profile. It never replaces a save.",13.,SOFT);
        });
        return
    };
    let Some(target)=observation.target.as_ref() else {return};
    let matching=h.cards.iter().position(|c|c.id==target.sim_id);
    let mut switch=false;
    ui.horizontal(|ui|{
        if let Some(i)=matching{
            let card=&h.cards[i];
            let (rect,_)=ui.allocate_exact_size(vec2(62.,62.),Sense::hover());
            avatar(ui,card,rect);
            text(ui,&card.name,21.,INK);
            switch=button(ui,"Open separate source draft",true,false);
        }else{text(ui,format!("Sim {}",target.sim_id),20.,INK);}
        pill(ui,&model::form_label(Some(target.form_flags)),SKY,ACCENT);
    });
    text(ui,format!("Outfit {}   ·   {} equipped items",target.outfit_index+1,observation.parts.len()),15.,INK);
    if !observation.coverage.missing.is_empty(){
        ui.collapsing("Partial observation · live writes unavailable",|ui|{
            for missing in &observation.coverage.missing{text(ui,missing,13.,SOFT);}
        });
    }
    egui::ScrollArea::vertical().id_salt("live-appearance").show(ui,|ui|{
        for item in &observation.parts{
            ui.horizontal(|ui|{
                pill(ui,&format!("Layer {}",item.layer),CANVAS,SOFT);
                text(ui,format!("Type {}   ·   {:016X}",item.body_type,item.part_key),14.,INK);
                ui.with_layout(Layout::right_to_left(Align::Center),|ui|{text(ui,format!("{:016X}",item.color),13.,SOFT);});
            });
        }
    });
    if switch&&let Some(i)=matching&&let Err(error)=h.open_card(i){h.issues.push(error);}
}


pub(super) fn draw(h:&mut Workspace,studio:&mut Studio,root_ui:&mut Ui){
    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(CANVAS)).show(root_ui,|ui|{
        style(ui);
        if h.tab_to_close.is_none() && !h.tabs.is_empty() && ui.input_mut(|i|i.consume_key(egui::Modifiers::CTRL,egui::Key::Tab)){
            h.select((h.active+1)%h.tabs.len());
        }
        let r=ui.max_rect();
        let pad=if r.width()>=1220.{20.}else{12.};
        let rail=(r.width()*0.202).clamp(205.,285.);
        let bottom=r.bottom()-50.;
        top(h,ui,Rect::from_min_size(r.min,vec2(r.width(),68.)));
        let left=Rect::from_min_max(r.min+vec2(pad,68.+pad),pos2(r.left()+rail+pad,bottom));
        sidebar(h,ui,left);
        let rect=Rect::from_min_max(left.right_top()+vec2(pad,0.),pos2(r.right()-pad,bottom));
        let mut main=card_panel(ui,"workspace",rect,pad);
        let main=&mut main;
        match h.page{
            Page::Library=>library(h,main),
            Page::Draft=>edit::draw(h,studio,main),
            Page::History=>history(h,main),
            Page::Live=>{
                if h.owner.connected(){
                    main.horizontal(|ui|{
                        if ui.selectable_label(!h.show_monitor&&!h.live_mode,"Create-a-Sim").clicked(){
                            h.live_mode=false;h.show_monitor=false;
                        }
                        if ui.selectable_label(!h.show_monitor&&h.live_mode,"Live Mode").clicked(){
                            h.live_mode=true;h.show_monitor=false;
                        }
                        if ui.selectable_label(h.show_monitor,"Game preview").clicked(){
                            h.show_monitor=true;
                        }
                        if h.show_monitor {
                            let busy=h.open_current || h.owner.busy();
                            let can_open=!busy && h.owner.pending.is_none() && h.owner.unresolved.is_none();
                            if button(ui,if busy {"Reading Sim…"}else{"Open active Sim"},can_open,true) {
                                h.open_current=true;
                                h.owner.submit(ui.ctx(),super::live_owner::Job::Read);
                            }
                            if button(ui,"Open household",can_open,false) {
                                h.open_current=true;
                                h.open_household=true;
                                h.live_member=None;
                                h.owner.submit(ui.ctx(),super::live_owner::Job::Read);
                            }
                        }
                    });
                    if h.show_monitor && h.owner.error {
                        text(main,&h.owner.status,13.,ROSE);
                    }
                    main.separator();
                }
                if h.show_monitor {h.monitor.draw(main)}
                else if h.live_mode {owner_view::draw(h,studio,main)}else{live(h,main)}
            },
            Page::Transfer=>review_view::draw(h,studio,main),
        }
        let footer=Rect::from_min_max(pos2(r.left()+pad,bottom+3.),r.right_bottom()-vec2(pad,3.));
        let error=h.issues.last();
        let msg=error.map(String::as_str).unwrap_or_else(||if h.status.is_empty(){
            "Choose a Sim to begin. Original files stay untouched."
        }else{&h.status});
        let color=if error.is_some(){ROSE}else{SOFT};
        let area=Rect::from_min_max(footer.min,footer.max-vec2(180.,0.));
        clipped(ui,area,msg,14.,color);
        ui.interact(area,ui.id().with("workspace-message"),Sense::hover()).on_hover_text(msg);
        if error.is_some(){
            let mut foot=child(ui,"messages",Rect::from_min_size(footer.right_top()-vec2(160.,-5.),vec2(160.,39.)));
            if button(&mut foot,&format!("Dismiss  ({})",h.issues.len()),true,false){h.issues.pop();}
        }else{
            ui.painter().text(footer.right_center(),Align2::RIGHT_CENTER,"Ctrl + Tab    Switch Sim",FontId::proportional(13.),SOFT);
        }
        if let Some(key)=h.tab_to_close.clone(){
            let selected=h.tabs.iter().position(|d|d.key==key);
            let Some(i)=selected else {h.tab_to_close=None;return};
            egui::Modal::new(ui.id().with("close-draft")).show(ui.ctx(),|ui|{
                style(ui);ui.set_width(360.);
                title(ui,"Close this tab?");
                text(ui,format!("{} and every edit will stay in History. You can reopen this draft there.",h.tabs[i].member.name),15.,SOFT);
                ui.horizontal(|ui|{
                    if button(ui,"Keep editing",true,false){h.tab_to_close=None;}
                    if button(ui,"Keep in History and close",true,true)&&let Err(e)=h.close_tab(i){h.issues.push(e);h.tab_to_close=None;}
                });
            });
        }
    });
}
