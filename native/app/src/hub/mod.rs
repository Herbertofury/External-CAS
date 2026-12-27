//! Native Sim library, independent drafts, selective review and game connection.
//! The workspace is outside the CAS surface. Nothing here overwrites a source file.
mod source;
mod model;
mod live;
mod live_owner;
mod from_live;
mod monitor;
mod owner_view;
mod view;
mod review_view;
mod thumbs;
pub(crate) mod portrait_cache;
pub(crate) mod source_portrait;
pub(super) mod portraits;
mod edit;
mod verified_forms;
#[cfg(test)]
mod qualification;
use crate::{draft_archive::{Archive,Origin,StoredHead},Studio,Startup};
use eframe::egui;
use external_cas_tray::{ProjectDraft,TrayProject,quick_sync::{Selection,ChangeKind},
    saves::SaveFormSelector};
use std::{path::{Path,PathBuf},sync::{Arc,mpsc,atomic::{AtomicBool,Ordering}},time::Duration};
use source::{Card,Source,LibraryResult};
use model::{Document,Comparison,Choice};

#[derive(Default,Clone,Copy,Debug,Eq,PartialEq)]
pub(super) enum Page { #[default] Library, Draft, Transfer, History, Live }
impl Page {
    pub(super) fn parse(token:&str)->Result<Self,String>{
        Ok(match token {
            "library"=>Self::Library,"edit"=>Self::Draft,"transfer"=>Self::Transfer,
            "history"=>Self::History,"live"=>Self::Live,
            _=>return Err("Use library, edit, transfer, history or live".into())
        })
    }
}
#[derive(Default)]
pub(super) struct Workspace {
    pub visible:bool,
    page:Page,
    pub in_room:Option<String>,
    room_save_roster: Option<Arc<ProjectDraft>>,
    pub archive_root:Option<PathBuf>,
    archive:Option<Archive>,
    tabs:Vec<Document>,
    active:usize,
    source:Option<usize>,
    cards:Vec<Card>,
    selected_library:usize,
    query:String,
    queued:std::collections::VecDeque<PathBuf>,
    reading:Option<mpsc::Receiver<Result<LibraryResult,String>>>,
    io:Option<mpsc::Receiver<Result<String,String>>>,
    review:Option<Comparison>,
    parked_reviews:Vec<Comparison>,
    request_review:bool,
    requested_page:Option<Page>,
    requested_member:Option<u64>,
    request_all:bool,
    request_room:bool,
    room_starting:bool,
    restore:Vec<StoredHead>,
    live:live::Live,
    owner:live_owner::Connection,
    live_options:owner_view::Cached,
    live_mode:bool,
    show_monitor:bool,
    monitor:monitor::Monitor,
    hidden_probe:bool,
    open_current:bool,
    open_household:bool,
    live_member:Option<u64>,
    receipt_input:Option<(PathBuf,String)>,
    verified_forms:verified_forms::Inspector,
    issues:Vec<String>,
    status:String,
    tab_to_close:Option<String>,
    scroll_to_tab:bool,
    fields:edit::FieldView,
    staged_tabs:std::collections::HashMap<String,edit::FieldView>,
    thumbs:thumbs::Thumbs,
    portrait:Option<portraits::Loading>,
    portrait_attempt:Option<(String,u64)>,
    captured_previews:usize,
    initialized:bool,
    display_ready:bool,
}
impl Workspace{
    pub fn new(start:&Startup)->Self{
        let show=start.workspace||(!start.hidden&&!start.exit_on_ready&&start.project.is_none()
            && start.source_ui_root.is_none()&&start.roots.is_empty()&&start.rig.is_none()
            && !start.sim_view&&start.capture.is_none()&&start.tab.is_none());
        let mut this=Self{ visible:show, queued:start.workspace_sources.clone().into(),
            request_review:start.workspace_review, archive_root:start.data_paths.recovery_root.clone(),
            requested_page:start.workspace_page.or_else(||start.workspace_live.as_ref().map(|_|Page::Live)),
            requested_member:start.workspace_member.filter(|_|start.workspace_forms.is_none()),
            request_all:start.workspace_open_all,
            request_room:start.workspace_room,
            receipt_input:start.workspace_record.clone(),
            verified_forms:verified_forms::Inspector::requested(start.workspace_forms.clone(),start.workspace_member),
            hidden_probe:start.hidden&&start.exit_on_ready,
            show_monitor:start.workspace_preview,
            open_current:start.workspace_open_active || start.workspace_open_household || start.workspace_live_member.is_some(),
            open_household:start.workspace_open_household || start.workspace_live_member.is_some(),
            live_member:start.workspace_live_member,
            display_ready:!show, ..Self::default() };
        this.live.profile=start.workspace_live.clone();
        if let Some(binding)=start.workspace_owner.clone(){
            this.monitor.configure(binding.clone());
            this.owner.bind(binding);
            this.live_mode=this.live.profile.is_none();
            this.requested_page=this.requested_page.or(Some(Page::Live));
        }
        if (this.open_current||this.show_monitor)&&!this.owner.connected(){
            this.issues.push("A paired Apex owner is required for the requested operation.".into());
            this.open_current=false;this.show_monitor=false;
        }
        this
    }
    fn ensure_initialized(&mut self,ctx:&egui::Context){
        if self.initialized{return}
        self.initialized=true;
        if let Some(root)=&self.archive_root{
            match Archive::open(root){
                Ok(store)=>{
                    match store.heads(){Ok(h)=>self.restore=h,Err(e)=>self.issues.push(e)}
                    self.archive=Some(store);
                }
                Err(e)=>self.issues.push(format!("Draft recovery unavailable. {e}"))
            }
        }else{self.issues.push("Select a writable portable folder for recovery.".into());}
        if let Some(profile)=self.live.profile.clone(){
            self.page=Page::Live;
            if let Err(e)=self.live.connect(profile,false,ctx){self.live.status=e}
        }
    }
    pub fn ready(&self)->bool{!self.request_room&&!self.room_starting&&(!self.visible||self.display_ready)&&
        self.portrait.is_none()&&self.owner.ready()&&self.monitor.ready()&&!self.open_current}
    pub(super) fn report_issue(&mut self,reason:String){
        self.visible=true;
        self.issues.push(reason);
    }
    pub fn report(&self)->serde_json::Value{
        let reviewed=self.review.as_ref().map(|r|serde_json::json!({
            "revision":r.plan.revision,"rows":r.plan.rows.len(),"selected":r.selected().len(),
            "conflicts":r.plan.rows.iter().filter(|v|v.conflict).count(),
            "blocked":r.plan.rows.iter().filter(|v|v.blocked.is_some()).count(),
            "unresolved":r.unresolved(),"three_way":r.three_way
        }));
        serde_json::json!({"visible":self.visible,"page":format!("{:?}",self.page),
            "catalog":self.cards.len(),"tabs":self.tabs.len(),
            "portraits":self.cards.iter().filter(|x|x.avatar.is_some()).count(),
            "editor_previews":self.tabs.iter().filter(|d|d.member.editor_preview).count(),
            "captured_previews":self.captured_previews,
            "drafts_changed":self.tabs.iter().filter(|d|d.dirty).count(),
            "active":self.tabs.get(self.active).map(|d|d.member.id.to_string()),
            "history_available":self.archive.is_some(),"review":reviewed,
            "apex_owner_connected":self.owner.connected(),"apex_live_read":self.owner.current.is_some(),
            "game_view":{"frames":self.monitor.frames,"size":self.monitor.size,"pid":self.monitor.pid,
                "active":self.monitor.active,"issue":self.monitor.issue},
            "live_drafts":self.tabs.iter().filter(|s|s.member.origin==Origin::Live).count(),
            "apex_live_error":self.owner.error,"apex_live_status":self.owner.status,
            "apex_live_inventory":self.owner.current.as_ref().map(|s|s.outfit.parts.len()),
            "live_household_count":self.owner.current.as_ref().map(|s|s.members.len()),
            "live_tab_ids":self.tabs.iter().filter(|d|d.member.origin==Origin::Live).map(|d|d.member.id.to_string()).collect::<Vec<_>>(),
            "live_connected":self.live.selection.is_some(),"issues":self.issues,"ready":self.ready(),
            "verified_forms":self.verified_forms.report()})
    }
    fn receive(&mut self,ctx:&egui::Context){
        self.live.drain();
        if let Some((path,digest))=self.receipt_input.take(){
            match from_live::archived(&path,&digest){
                Ok(card)=>self.open_snapshot(card),
                Err(e)=>{self.issues.push(e);self.request_room=false;}
            }
        }
        if let Some(rx)=&self.io {
            let result=match rx.try_recv(){Ok(r)=>Some(r),Err(mpsc::TryRecvError::Empty)=>None,
                _=>Some(Err("Save worker stopped. Check the existing output before retrying.".into()))};
            if let Some(r)=result{
                self.io=None;
                match r{Ok(v)=>self.status=v,Err(e)=>self.issues.push(e)}
            }
        }
        if let Some(rx)=&self.reading{
            let result=match rx.try_recv(){Ok(r)=>Some(r),Err(mpsc::TryRecvError::Empty)=>None,
                _=>Some(Err("Source worker stopped. Drafts are unchanged.".into()))};
            if let Some(result)=result{
                self.reading=None;
                match result{
                    Ok(loaded)=>{
                        self.issues.extend(loaded.issues);
                        let first=self.cards.len();
                        for mut item in loaded.cards{
                            if self.cards.iter().any(|v|v.path==item.path&&v.revision==item.revision&&v.id==item.id){continue;}
                            item.upload(ctx);
                            self.cards.push(item);
                        }
                        self.status=format!("{} {} available",self.cards.len(),if self.cards.len()==1{"Sim"}else{"Sims"});
                        if first<self.cards.len()&&(self.request_review||(self.tabs.is_empty()&&self.requested_member.is_none())){
                            if let Err(error)=self.open_card(first){self.issues.push(error);}
                            if self.page!=Page::Live{self.page=Page::Library;}
                        }
                    }
                    Err(error)=>self.issues.push(error),
                }
            }
        }
        if self.reading.is_none() && let Some(path)=self.queued.pop_front(){
            let (tx,rx)=mpsc::channel();
            let recovery=self.archive_root.clone();
            let wake=ctx.clone();
            self.status="Reading native records…".into();
            match std::thread::Builder::new().name("household-source".into()).spawn(move||{
                let _=tx.send(source::read_source(path,recovery));wake.request_repaint();
            }){
                Ok(_)=>self.reading=Some(rx),Err(e)=>self.issues.push(e.to_string())
            }
        }
        if self.queued.is_empty()&&self.reading.is_none(){
            if std::mem::take(&mut self.request_all){
                self.open_batch((0..self.cards.len()).collect());
            }
            if let Some(id)=self.requested_member.take(){
                let choices=self.cards.iter().enumerate().filter_map(|(i,c)|(c.id==id).then_some(i)).collect::<Vec<_>>();
                if let [selected]=choices.as_slice(){
                    if let Err(e)=self.open_card(*selected){self.issues.push(e);}
                }else{
                    self.issues.push("Choose the source for this Sim. The ID was missing or appeared in multiple sources.".into());
                    self.requested_page=Some(Page::Library);
                    self.request_review=false;
                    self.request_room=false;
                }
            }
            if self.request_review{
                self.request_review=false;
                if self.tabs.len()>=2{
                    self.source=Some(0);
                    self.active=1;
                    self.page=Page::Transfer;
                    if let Err(e)=self.compare(false){self.issues.push(e);}
                }else{self.issues.push("Review needs two separate, readable sources.".into());}
            }
            if let Some(page)=self.requested_page.take(){self.page=page}
            verified_forms::receive(self,ctx);
            self.display_ready=!self.verified_forms.waiting();
        }else{self.display_ready=false;}
        let on_live=self.visible&&self.page==Page::Live;
        self.monitor.update(ctx,on_live&&self.show_monitor,self.hidden_probe);
        // Opening a snapshot needs one fresh owner read even while the preview
        // owns the visible pane. Streaming alone never polls Live inventory.
        self.owner.update(ctx,self.open_current || (on_live&&self.live_mode&&!self.show_monitor));
        if self.open_current&&!self.owner.busy() && self.display_ready {
            self.open_current=false;
            if let Some(now)=self.owner.current.clone(){
                let job=if std::mem::take(&mut self.open_household) {
                    live_owner::Job::Household(now,self.live_member.take())
                } else {live_owner::Job::Open(now)};
                self.owner.submit(ctx,job);
            }else{
                self.open_household=false;
                self.live_member=None;
                self.request_room=false;
                self.issues.push("A current Live Sim is required to open a new draft.".into());
            }
        }
        let mut imports=std::mem::take(&mut self.owner.opened_household);
        if let Some(card)=self.owner.imported.take(){imports.push(card);}
        if !imports.is_empty(){
            let keep_preview=on_live && self.show_monitor && !self.request_room;
            let previous_page=self.page;
            let previous_tab=self.active;
            let had_tab=previous_tab<self.tabs.len();
            let total=imports.len();
            for card in imports {self.open_snapshot(card);}
            if keep_preview {
                self.page=Page::Live;
                self.status=if total==1 {"Live draft is in Open Sims. The preview stays connected.".into()}
                    else {format!("{total} Live drafts are in Open Sims. The preview stays connected.")};
            } else if !on_live && had_tab && !self.request_room {
                // The user moved to a different tab while the read was in flight.
                self.select(previous_tab);
                self.page=previous_page;
            }
        }
        if self.reading.is_some()||self.io.is_some(){ctx.request_repaint_after(Duration::from_millis(120));}
    }

    fn open_snapshot(&mut self,card:Card){
        let key=self.cards.iter().position(|c|c.origin==Origin::Live&&c.id==card.id&&c.revision==card.revision&&c.family_id==card.family_id);
        let index=key.unwrap_or_else(||{self.cards.push(card);self.cards.len()-1});
        match self.open_card(index){
            Ok(())=>{
                self.page=Page::Draft;
                self.status="Independent Live draft. No save file is attached.".into();
                if let Some(archive)=self.archive.as_mut()&&let Err(e)=self.tabs[self.active].ensure_original(archive){
                    self.issues.push(e)
                }
            }
            Err(e)=>self.issues.push(e)
        }
    }
    fn staged(&self,index:usize)->bool{
        if index==self.active{return self.fields.has_staged_changes()}
        self.tabs.get(index).and_then(|doc|self.staged_tabs.get(&doc.key))
            .is_some_and(edit::FieldView::has_staged_changes)
    }
    fn select(&mut self,index:usize){
        if index>=self.tabs.len(){return}
        let changed=index!=self.active;
        if changed{
            self.park_review();
            if self.fields.has_staged_changes()&&let Some(doc)=self.tabs.get(self.active){
                self.staged_tabs.insert(doc.key.clone(),std::mem::take(&mut self.fields));
            }
            self.fields=self.staged_tabs.remove(&self.tabs[index].key).unwrap_or_default();
        }
        self.active=index;
        if self.source==Some(index){self.source=None;}
        if changed{self.resume_review(None,None);}
        self.scroll_to_tab=true;
        if self.page!=Page::Transfer && self.page!=Page::History {self.page=Page::Draft}
    }
    fn open_card(&mut self,index:usize)->Result<(),String>{
        let member=self.cards.get(index).ok_or("Choose a Sim")?;
        if let Some(i)=self.tabs.iter().position(|d|d.member.path==member.path&&
            d.member.id==member.id&&d.member.revision==member.revision&&d.member.origin==member.origin&&
            (member.origin!=Origin::Live||d.member.family_id==member.family_id)){
            self.select(i);return Ok(())
        }
        let doc=Document::open(member.clone())?;
        self.tabs.push(doc);
        self.select(self.tabs.len()-1);self.page=Page::Draft;
        Ok(())
    }
    fn open_batch(&mut self,indices:Vec<usize>){
        let mut count=0;
        let mut failed=0;
        let mut first=None;
        for i in indices{
            match self.open_card(i){
                Ok(())=>{count+=1; first.get_or_insert(self.active);}
                Err(e)=>{failed+=1;if !self.issues.contains(&e){self.issues.push(e);}}
            }
        }
        if let Some(i)=first{self.select(i)}
        self.status=format!("Opened {count} Sims{}",if failed>0{format!(" · {failed} need review")}else{String::new()});
    }
    fn duplicate(&mut self)->Result<(),String>{
        let old=self.active;
        let mut draft=self.tabs.get(old).ok_or("Select a Sim to duplicate")?.fork();
        draft.ensure_original(self.archive.as_mut().ok_or("Verified draft storage is unavailable")?)?;
        self.tabs.push(draft);self.select(self.tabs.len()-1);
        self.source=Some(old);
        self.page=Page::Draft;
        self.status="A new independent draft is open. The original is still available.".into();
        Ok(())
    }
    fn close_tab(&mut self,index:usize)->Result<(),String>{
        if self.staged(index){return Err("Apply or clear the staged fields before closing this tab.".into())}
        let doc=self.tabs.get(index).ok_or("Tab is no longer open")?;
        if doc.generation>0||doc.dirty{
            let heads=self.archive.as_ref().ok_or("Recovery archive unavailable")?.heads()?;
            if !heads.iter().any(|v|v.tab==doc.key&&v.generation==doc.generation){
                return Err("The retained version changed. This tab will stay open.".into())
            }
            self.restore=heads;
        }
        let retired=doc.key.clone();
        self.drop_reviews_for(&retired);
        self.tabs.remove(index);
        if self.in_room.as_ref().is_some_and(|key|!self.tabs.iter().any(|d|&d.key==key)){
            self.in_room=None;
            self.room_save_roster=None;
        }
        let closing_active=index==self.active;
        self.source=self.source.filter(|i|*i!=index).map(|i|if i>index{i-1}else{i});
        if self.active>index{self.active-=1;}
        self.active=self.active.min(self.tabs.len().saturating_sub(1));
        if closing_active{
            self.fields=self.tabs.get(self.active).and_then(|d|self.staged_tabs.remove(&d.key)).unwrap_or_default();
        }
        if self.source==Some(self.active){self.source=None;}
        if closing_active{self.resume_review(None,None);}
        self.tab_to_close=None;
        if self.tabs.is_empty(){self.page=Page::Library;}
        Ok(())
    }
    fn record(&mut self,index:usize,draft:ProjectDraft,label:&str)->Result<(),String>{
        let archive=self.archive.as_mut().ok_or("The history store is unavailable. No edit was applied.")?;
        let doc=self.tabs.get_mut(index).ok_or("Tab is no longer open")?;
        doc.ensure_original(archive)?;
        doc.commit(archive,draft,label)?;
        let changed=doc.key.clone();
        if index==self.active{self.fields=Default::default();}
        else{self.staged_tabs.remove(&changed);}
        self.drop_reviews_for(&changed);
        self.status=format!("{}  ·  Saved to history",label);
        Ok(())
    }
    fn park_review(&mut self){
        if let Some(review)=self.review.take(){
            self.parked_reviews.retain(|other|!other.same_scope(&review));
            self.parked_reviews.push(review);
        }
    }
    fn drop_reviews_for(&mut self,key:&str){
        if self.review.as_ref().is_some_and(|review|review.has_tab(key)){self.review=None;}
        self.parked_reviews.retain(|review|!review.has_tab(key));
    }
    fn resume_review(&mut self,source:Option<usize>,three_way:Option<bool>)->bool{
        if self.review.is_some(){return false}
        let Some(recipient)=self.tabs.get(self.active) else{return false};
        let find=|key:&str|self.tabs.iter().position(|doc|doc.key==key);
        let restored=self.parked_reviews.iter().enumerate().rev().find_map(|(index,review)|{
            if review.recipient.0!=recipient.key
                || three_way.is_some_and(|mode|mode!=review.three_way){return None}
            let donor=find(&review.source.0)?;
            if source.is_some_and(|selected|donor!=selected)
                || !review.matches_selection(&self.tabs[donor],recipient){return None}
            Some((index,donor))
        });
        if let Some((index,donor))=restored {
            self.source=Some(donor);
            self.review=Some(self.parked_reviews.remove(index));
            true
        }else{false}
    }
    fn select_review_source(&mut self,source:usize){
        if self.source==Some(source){return}
        self.park_review();
        self.source=Some(source);
        self.resume_review(Some(source),None);
    }
    fn review_scope_changed(&mut self){
        self.park_review();
        self.resume_review(self.source,None);
    }
    fn previous_review_scope(&self)->Option<(usize,usize)>{
        let recipient=self.tabs.get(self.active)?;
        self.parked_reviews.iter().enumerate().rev().find_map(|(index,review)|{
            if review.recipient.0!=recipient.key{return None}
            let source=self.tabs.iter().position(|doc|doc.key==review.source.0)?;
            review.same_versions(&self.tabs[source],recipient).then_some((index,source))
        })
    }
    fn resume_previous_scope(&mut self,index:usize,source:usize)->Result<(),String>{
        if self.review.is_some()||self.previous_review_scope()!=Some((index,source)){
            return Err("The previous review is no longer available.".into())
        }
        if self.staged(self.active)||self.staged(source){
            return Err("Resolve the staged fields before returning to the reviewed scope.".into())
        }
        let review=&self.parked_reviews[index];
        let scope=|doc:&Document,selection:&Selection|{
            doc.forms.iter().position(|form|{
                form.selector==selection.form
                    && selection.outfit_index.is_none_or(|index|form.outfits.iter().any(|(i,_)|*i==index))
            })
                .map(|kind|(kind,selection.outfit_index))
                .ok_or("The reviewed form is no longer available.")
        };
        let (from_kind,from_outfit)=scope(&self.tabs[source],&review.source.3)?;
        let (to_kind,to_outfit)=scope(&self.tabs[self.active],&review.recipient.3)?;
        self.tabs[source].kind=from_kind;
        self.tabs[source].outfit=from_outfit;
        self.tabs[self.active].kind=to_kind;
        self.tabs[self.active].outfit=to_outfit;
        self.source=Some(source);
        self.review=Some(self.parked_reviews.remove(index));
        Ok(())
    }
    fn compare(&mut self,three_way:bool)->Result<(),String>{
        let source=self.source.ok_or("Choose the source Sim first.")?;
        let src=self.tabs.get(source).ok_or("Choose the source Sim first.")?;
        let dst=self.tabs.get(self.active).ok_or("Choose a destination tab.")?;
        if src.outfit.is_some()!=dst.outfit.is_some(){return Err("Select an outfit on both sides.".into())}
        if self.review.as_ref().is_some_and(|r|r.three_way==three_way&&r.matches_selection(src,dst)){
            return Ok(())
        }
        self.park_review();
        if self.resume_review(Some(source),Some(three_way)){return Ok(())}
        let src=&self.tabs[source];
        let dst=&self.tabs[self.active];
        let preview=Comparison::between(src,dst,three_way)?;
        self.status=match preview.plan.rows.len(){
            0=>"The selected fields match.".into(), 1=>"1 change to review".into(),
            count=>format!("{count} changes to review")
        };
        self.review=Some(preview);
        Ok(())
    }
    fn review_apply_issue(&self)->Option<&'static str>{
        let Some(review)=&self.review else{return Some("Review the current selection first.")};
        let Some((src,dst))=self.source.and_then(|i|self.tabs.get(i)).zip(self.tabs.get(self.active))
            else{return Some("Select the original source and destination tabs.")};
        if !review.matches_selection(src,dst){return Some("The reviewed tabs changed. Compare again.")}
        if self.staged(self.active)||self.source.is_some_and(|i|self.staged(i)){
            return Some("Resolve the staged fields on Edit before applying this transfer.")
        }
        if self.archive.is_none(){return Some("Draft history storage is unavailable.")}
        if !model::supports_draft_apply(dst){return Some("Reopen the original source to apply to this draft.")}
        let counts=review.counts();
        if counts.unresolved>0{return Some("Choose Keep current or Use draft for every conflict.")}
        if counts.selected==0{return Some("Select one or more draft values to apply.")}
        None
    }
    fn apply(&mut self)->Result<(),String>{
        if let Some(reason)=self.review_apply_issue(){return Err(reason.into())}
        let preview=self.review.as_ref().ok_or("Review the current selection first.")?;
        let src=self.source.and_then(|i|self.tabs.get(i)).ok_or("Select the source tab again.")?;
        let dst=self.tabs.get(self.active).ok_or("Select the destination tab again.")?;
        model::verify_target(dst)?;
        let candidate=preview.prepare(src,dst)?;
        let n=preview.selected().len();
        let title=format!("{} {} from {}",n,if n==1{"change"}else{"changes"},src.member.name);
        self.record(self.active,candidate,&title)?;
        self.page=Page::History;
        Ok(())
    }

    fn restore_version(&mut self,head:StoredHead)->Result<(),String>{
        let archive=self.archive.as_ref().ok_or("The history store is unavailable.")?;
        let restored=archive.restore(&head)?;
        if let Some(idx)=self.tabs.iter().position(|d|d.key==head.tab){
            if self.staged(idx){return Err("Review the staged fields before restoring a version.".into())}
            if self.tabs[idx].head==head.generation{self.select(idx);return Ok(())}
            let previous=self.tabs[idx].head;
            self.tabs[idx].head=head.generation;
            let result=self.record(idx,restored,&format!("Restored version {}",head.generation));
            if result.is_err(){self.tabs[idx].head=previous;}
            result?;
            self.select(idx);
            return Ok(())
        }
        let history=archive.history(&head.tab)?;
        let first=history.first().ok_or("No initial revision retained.")?;
        let base=Arc::new(archive.restore(first)?);
        let index=base.appearance().map_err(|e|e.to_string())?.iter().position(|s|s.sim_id==head.sim_id)
            .ok_or("The retained original cannot identify this Sim.")?;
        let mut pixels=None;
        let (source,revision)=if let Some(p)=base.tray_archive_source(){
            pixels=crate::sim_portraits::project_portraits(p).into_iter().nth(index).flatten();
            (Source::Tray(Arc::new(p.clone()),base.clone()),p.manifest_sha256().to_owned())
        }else if let Some(save)=base.save_source(){
            (Source::Recovered(base.clone()),save.revision.clone())
        }else if let Some(snapshot)=base.snapshot_source(){
            (Source::Recovered(base.clone()),snapshot.receipt_sha256.clone())
        }else if let Some(live)=base.live_source(){
            (Source::Recovered(base.clone()),live.native_sha256.clone())
        }else{return Err("Unknown stored source".into())};
        let mut member=Card{source,revision,origin:head.origin,path:head.path.clone(),
            label:"Recovered".into(),name:head.label.clone(),id:head.sim_id,index,avatar:None,
            pixels,family:"History".into(),family_id:head.tab.clone(),search:head.label.to_lowercase(),editor_preview:false};
        if let Some(old)=self.cards.iter().find(|c|c.id==member.id&&c.path==member.path){
            member.avatar=old.avatar.clone();
        }
        let mut doc=Document::open(member)?;
        doc.restore(head,base,restored,history)?;
        self.tabs.push(doc);
        self.select(self.tabs.len()-1);self.page=Page::Draft;
        edit::restore_staged(self)?;
        Ok(())
    }

    pub(super) fn prepare_close(&mut self)->Result<(),String>{
        self.monitor.stop();
        edit::save_staged(self)?;
        if self.owner.busy(){return Err("Finishing the outstanding Apex request before closing.".into())}
        if self.io.is_some(){return Err("A copy is still being verified. Let the export finish before closing.".into())}
        Ok(())
    }

    fn export(&mut self,ctx:&egui::Context,path:PathBuf)->Result<(),String>{
        if self.io.is_some(){return Err("Finish the pending export first.".into())}
        let current=self.tabs.get(self.active).ok_or("Choose a Sim first")?;
        if path.exists() || path.components().any(|c|c.as_os_str().to_str().is_some_and(|s|
            matches!(s.to_ascii_lowercase().as_str(),"mods"|"tray"|"saves"|"the sims 4"))){
            return Err("Choose a new destination outside the game's data folders.".into());
        }
        crate::storage::reject_linked_recovery_path(&path)?;
        let editing=current.draft.clone();
        let revision=current.head;
        let name=current.member.name.clone();
        let origin=current.member.origin;
        let wake=ctx.clone();
        let (tx,rx)=mpsc::channel();
        std::thread::Builder::new().name("publish-sim-copy".into()).spawn(move||{
            let result=(||->Result<String,String>{
                if origin==Origin::Live{
                    if !path.extension().is_some_and(|e|e.eq_ignore_ascii_case("casdraft")){
                        return Err("Choose a new file with the .casdraft extension.".into())
                    }
                    editing.publish_live_draft(&path,editing.revision()).map_err(|e|e.to_string())?;
                }else if origin==Origin::Save{
                    if !path.extension().is_some_and(|e|e.eq_ignore_ascii_case("save")){
                        return Err("Choose a new file with the .save extension.".into())
                    }
                    editing.publish_save(&path,editing.revision()).map_err(|e|e.to_string())?;
                }else{
                    let original=editing.tray_archive_source().ok_or("Unavailable Tray snapshot")?;
                    if !original.check_source_conflicts().is_empty(){
                        return Err("Source Tray changed. Open the newer version and review first.".into())
                    }
                    let verified=editing.save_as(&path).map_err(|e|e.to_string())?;
                    if verified.documents.len()!=editing.documents().len()||!verified.documents.iter().zip(editing.documents()).all(|(a,b)|a.sha256==b.sha256&&a.bytes()==b.bytes()){
                        return Err("The new copy failed exact byte verification.".into());
                    }
                }
                Ok(format!("{name}  ·  Version {revision} saved to a separate copy"))
            })();
            let _=tx.send(result);wake.request_repaint();
        }).map_err(|e|e.to_string())?;
        self.io=Some(rx);self.status="Verifying the new copy. Your draft stays editable.".into();Ok(())
    }

    fn activate_room(&mut self,studio:&mut Studio)->Result<(),String>{
        if studio.working_project || studio.session.loading || studio.session.restore_pending{
            return Err("Finish opening the current source first.".into())
        }
        let doc=self.tabs.get_mut(self.active).ok_or("Choose an open Sim to view.")?;
        let slot=doc.slot().ok_or("No verified outfit is available for this form.")?;
        doc.ensure_original(self.archive.as_mut().ok_or("The recovery store is unavailable.")?)?;
        let d=doc.draft.as_ref().clone();
        self.room_save_roster = match &doc.member.source {
            Source::Save(save) => save.summary().sims.iter()
                .find(|sim| sim.id.0 == doc.member.id)
                .and_then(|sim| sim.household_id)
                .and_then(|id| save.import_draft(external_cas_tray::saves::SaveSelection::Household(id)).ok())
                .map(Arc::new),
            _ => None,
        };
        studio.project=doc.member.project().map(|p|p.as_ref().clone());
        studio.project_gen+=1;
        studio.native_colors=crate::library::draft_color_cache(&d);
        studio.draft=Some(d);
        studio.slot=Some(slot);
        studio.selected=None;
        studio.selected_library=None;
        studio.tab=crate::Tab::Project;
        studio.clear_scene();
        studio.show_sim();
        studio.recovery_location=None;
        studio.sim_camera_initialized=doc.camera.is_some();
        if let Some((yaw,dist,target))=doc.camera{
            studio.viewport.model_yaw=yaw;
            studio.viewport.camera.distance=dist;
            studio.viewport.camera.target=target;
        }
        self.in_room=Some(doc.key.clone());
        self.portrait_attempt=None;
        self.visible=false;
        Ok(())
    }
    pub(super) fn room_subject(&self)->Option<(usize,&str,&str,usize)>{
        let key=self.in_room.as_ref()?;
        let doc=self.tabs.iter().find(|d|d.key==*key)?;
        Some((doc.member.index,&doc.member.name,&doc.forms.get(doc.kind)?.name,doc.slot()?))
    }
    pub(super) fn room_save_roster(&self) -> Option<&ProjectDraft> {
        self.in_room.as_ref()?;
        self.room_save_roster.as_deref()
    }

    pub fn resume(&mut self,studio:&mut Studio){
        if studio.working_project {
            studio.status="Finishing the current edit first…".into();
            return;
        }
        if let Some(id)=self.in_room.as_ref()
            && let Some(doc)=self.tabs.iter_mut().find(|d|d.key==*id){
            doc.camera=Some((studio.viewport.model_yaw,studio.viewport.camera.distance,studio.viewport.camera.target));
        }
        self.in_room=None;
        self.room_save_roster=None;
        self.visible=true;
        self.page=if self.tabs.is_empty(){Page::Library}else{Page::Draft};
    }

    pub fn store_room_edit(&mut self,staged:&ProjectDraft)->Result<(),String>{
        let id=self.in_room.as_ref().ok_or("The draft tab is not active.")?;
        let index=self.tabs.iter().position(|d|&d.key==id).ok_or("The active tab was closed.")?;
        let doc=&self.tabs[index];
        let old=doc.draft.native_sims().map_err(|e|e.to_string())?;
        let new=staged.native_sims().map_err(|e|e.to_string())?;
        if old.len()!=new.len()||old.iter().zip(&new).enumerate().any(|(i,(a,b))|i!=doc.member.index&&a!=b){
            return Err("The change targeted another Sim. Select their tab first.".into());
        }
        self.record(index,staged.clone(),"CAS edit")
    }
}

pub(super) fn show(studio:&mut Studio,ui:&mut egui::Ui){
    let mut hub=std::mem::take(&mut studio.workspace);
    hub.ensure_initialized(ui.ctx());
    hub.receive(ui.ctx());
    if hub.request_room && hub.display_ready && !hub.open_current && !hub.owner.busy() && !studio.session.loading &&
       !studio.session.restore_pending && !studio.working_project && studio.startup_started {
        hub.request_room=false;
        if studio.room.requested_root.is_none(){
            hub.issues.push("A verified local game root is required to open the 3D room.".into());
        }else if let Err(error)=hub.activate_room(studio){
            hub.issues.push(error);
        }else{
            hub.room_starting=true;
            studio.refresh_character(ui.ctx());
            ui.ctx().request_repaint();
            studio.workspace=hub;
            return
        }
    }
    view::draw(&mut hub,studio,ui);
    studio.workspace=hub;
}

pub(super) fn resume(studio:&mut Studio){
    let mut hub=std::mem::take(&mut studio.workspace);
    hub.resume(studio);
    studio.workspace=hub;
}

pub(super) fn choose_household_member(studio:&mut Studio,index:usize)->Result<(),String>{
    choose_household_member_where(studio, |card| card.index == index)
}

pub(super) fn choose_household_member_by_id(studio: &mut Studio, sim_id: u64) -> Result<(), String> {
    choose_household_member_where(studio, |card| card.id == sim_id)
}

fn choose_household_member_where(studio: &mut Studio, target: impl Fn(&Card) -> bool) -> Result<(), String> {
    let mut h=std::mem::take(&mut studio.workspace);
    let result=(||{
        if studio.working_project{return Err("Finish the active edit before switching.".into())}
        let old=h.active;
        let tab=h.tabs.get(old).ok_or("The original draft tab is unavailable.")?;
        let card=h.cards.iter().position(|c|c.path==tab.member.path && c.revision==tab.member.revision
             && target(c) && c.group()==tab.member.group()).ok_or("Choose the source household again.")?;
        if tab.member.id==h.cards[card].id{return Ok(())}
        let camera=(studio.viewport.model_yaw,studio.viewport.camera.distance,studio.viewport.camera.target);
        h.tabs[old].camera=Some(camera);
        h.open_card(card)?;
        if h.staged(h.active){
            h.select(old);
            return Err("Review the staged fields in this Sim’s tab before opening 3D.".into());
        }
        if let Err(e)=h.activate_room(studio){h.select(old);return Err(e)}
        Ok(())
    })();
    studio.workspace=h;
    result
}
