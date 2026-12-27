//! Independent native drafts. A document is identified by its own tab key,
//! not by the currently selected Sim, an index in a list or an OS window.
use super::*;
use external_cas_tray::{sha256, quick_sync::{self,ChangeKind},};
use std::collections::{BTreeSet,BTreeMap};

#[derive(Clone)]
pub(super) struct Form {
    pub selector: SaveFormSelector,
    pub name: String,
    pub outfits: Vec<(usize,String)>,
    pub current: Option<usize>,
    pub sliders: usize,
    pub sculpts: usize,
}
pub(super) fn form_label(which: Option<u32>)->String {
    match which {None=>"Base appearance".into(),Some(1)=>"Human".into(),Some(2)=>"Alien".into(),
        Some(4)=>"Vampire".into(),Some(8)=>"Mermaid".into(),Some(16)=>"Spellcaster".into(),
        Some(32)=>"Werewolf".into(),Some(64)=>"Fairy".into(),Some(n)=>format!("Stored form {n}")}
}
fn forms(draft:&ProjectDraft,index:usize)->Result<Vec<Form>,String>{
    let sims=draft.appearance().map_err(|e|e.to_string())?;
    let member=sims.get(index).ok_or("Cannot identify that member")?;
    Ok(std::iter::once(&member.base).chain(&member.occult_forms).map(|f|{
        let selector=match f.occult_form_index {
            None=>SaveFormSelector::Base, Some(index)=>SaveFormSelector::Occult{index,occult_type:f.occult_type}};
        let name=if f.occult_form_index.is_none(){"Base appearance".to_string()}
                 else if let Some(t)=f.occult_type {form_label(Some(t))}
                 else{format!("Form {}",f.occult_form_index.unwrap()+1)};
        let outfits=f.outfits.iter().map(|o|{
            let category=match o.category{Some(0)=>"Everyday",Some(1)=>"Formal",Some(2)=>"Athletic",
                Some(3)=>"Sleep",Some(4)=>"Party",Some(9)=>"Swim",Some(10)=>"Hot weather",
                Some(11)=>"Cold weather",_=>"Outfit"};
            (o.outfit_index,format!("{} {}  ·  {} parts",category,o.category_index+1,o.parts.len()))
        }).collect();
        let (sculpts,sliders)=f.facial.as_ref().map(|c|(c.sculpts.len(),
            c.face_modifiers.len()+c.body_modifiers.len()+c.aged_face_modifiers.len()+c.aged_body_modifiers.len())).unwrap_or_default();
        // The category-relative index is independent of wire group order.
        let current=f.current_outfit_match.and_then(|i|f.outfits.get(i))
            .or_else(||f.outfits.iter().find(|o|o.category.unwrap_or(0)==0&&o.category_index==0))
            .or_else(||f.outfits.first()).map(|o|o.outfit_index);
        Form {selector,name,outfits,sculpts,sliders,current}
    }).collect())
}

pub(super) fn new_id()->String{
    use std::sync::atomic::AtomicU64;
    static NEXT:AtomicU64=AtomicU64::new(1);
    let id=(std::process::id(),std::time::SystemTime::now(),NEXT.fetch_add(1,Ordering::Relaxed));
    sha256(format!("{id:?}").as_bytes())[..32].to_owned()
}

pub(super) struct Document {
    pub key:String,
    pub member:Card,
    pub base:Arc<ProjectDraft>,
    pub draft:Arc<ProjectDraft>,
    pub generation:u64,
    pub head:u64,
    pub history:Vec<StoredHead>,
    pub kind:usize,
    pub outfit:Option<usize>,
    pub forms:Vec<Form>,
    pub dirty:bool,
    pub pinned:bool,
    pub camera:Option<(f32,f32,[f32;3])>,
    pub edited:String,
}

impl Document {
    pub fn restore(&mut self,head:StoredHead,base:Arc<ProjectDraft>,draft:ProjectDraft,history:Vec<StoredHead>)->Result<(),String>{
        self.forms=forms(&draft,self.member.index)?;
        self.dirty=draft.is_changed(); self.key=head.tab;
        self.generation=history.last().ok_or("No revisions in this history.")?.generation;
        self.head=head.generation; self.edited=head.title; self.history=history;
        self.base=base; self.draft=Arc::new(draft);
        Ok(())
    }
    pub fn open(member:Card)->Result<Self,String>{
        let draft=Arc::new(member.draft()?);
        let views=forms(&draft,member.index)?;
        let key=new_id();
        Ok(Self{key,member,base:draft.clone(),draft,generation:0,head:0,history:vec![],
            kind:0,outfit:None,forms:views,dirty:false,pinned:false,camera:None,edited:"Original".into()})
    }
    pub fn selection(&self)->Selection{
        Selection{sim_index:self.member.index,form:self.forms[self.kind].selector.clone(),outfit_index:self.outfit}
    }
    pub fn slot(&self)->Option<usize>{
        let selected=self.forms.get(self.kind)?;
        let form=match selected.selector{SaveFormSelector::Base=>None,SaveFormSelector::Occult{index,..}=>Some(index)};
        let outfit=self.outfit.or(selected.current)?;
        self.draft.slot_view().position(|s|s.sim_id==self.member.id && s.sim_index==self.member.index &&
            s.occult_form_index==form && s.outfit_index==outfit)
    }
    pub fn pin(&self)->Result<String,String>{
        let sims=self.draft.native_sims().map_err(|e|e.to_string())?;
        Ok(sha256(sims.get(self.member.index).ok_or("Selected Sim changed")?))
    }
    pub fn pin_state(&self)->Result<(String,u64,u64,Selection,String),String>{
        Ok((self.key.clone(),self.generation,self.head,self.selection(),self.pin()?))
    }
    pub fn commit(&mut self,archive:&mut Archive,draft:ProjectDraft,title:&str)->Result<(),String>{
        let new_forms=forms(&draft,self.member.index)?;
        let parent=(self.head>0).then_some(self.head);
        let receipt=archive.put(&self.key,self.generation,parent,&self.member.path,self.member.origin,
            self.member.id,&self.member.name,title,&draft)?;
        self.generation=receipt.generation;
        self.head=receipt.generation;
        self.history.push(receipt);
        self.dirty=draft.is_changed();
        self.draft=Arc::new(draft);
        self.forms=new_forms;
        self.kind=self.kind.min(self.forms.len().saturating_sub(1));
        if self.outfit.is_some_and(|i|!self.forms[self.kind].outfits.iter().any(|(j,_)|*j==i)){self.outfit=None}
        self.edited=title.to_owned();
        Ok(())
    }
    pub fn ensure_original(&mut self,archive:&mut Archive)->Result<(),String>{
        if self.head==0{self.commit(archive,(*self.draft).clone(),"Original")?}
        Ok(())
    }
    pub fn fork(&self)->Self{
        Self{key:new_id(),member:self.member.clone(),base:self.draft.clone(),draft:self.draft.clone(),generation:0,
             head:0,history:vec![],kind:self.kind,outfit:self.outfit,forms:self.forms.clone(),
             dirty:self.dirty,pinned:false,camera:self.camera,edited:"Independent draft".into()}
    }
}

type Stamp=(String,u64,u64,Selection,String);

#[derive(Clone,Copy,PartialEq,Eq)]
pub(super) enum Choice { Keep, Send }

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ReviewFilter {
    #[default]
    All,
    Conflicts,
    Selected,
}

#[derive(Default)]
pub(super) struct ReviewCounts {
    pub eligible: usize,
    pub selected: usize,
    pub conflicts: usize,
    pub unresolved: usize,
    pub protected: usize,
}

pub(super) struct Comparison {
    pub source:Stamp,
    pub recipient:Stamp,
    source_draft:Arc<ProjectDraft>,
    recipient_draft:Arc<ProjectDraft>,
    pub plan:quick_sync::Review,
    pub decisions:BTreeMap<String,Choice>,
    pub three_way:bool,
    pub query:String,
    pub filter:ReviewFilter,
}
impl Comparison {
    pub fn between(from:&Document,to:&Document,three_way:bool)->Result<Self,String>{
        if from.key==to.key{return Err("Choose two different tabs for review.".into())}
        let source=from.pin_state()?;
        let recipient=to.pin_state()?;
        let base=three_way.then_some((from.base.as_ref(),&source.3));
        let plan=quick_sync::review(base,&from.draft,&source.3,&to.draft,&recipient.3).map_err(|e|e.to_string())?;
        let mut decisions=BTreeMap::new();
        for row in &plan.rows{
            if row.blocked.is_some(){decisions.insert(row.id.clone(),Choice::Keep);}
            else if !row.conflict {
                decisions.insert(row.id.clone(), if three_way && row.kind!=ChangeKind::Remove{
                    Choice::Send
                }else{Choice::Keep});
            }
        }
        Ok(Self{source,recipient,source_draft:Arc::clone(&from.draft),
            recipient_draft:Arc::clone(&to.draft),plan,decisions,three_way,
            query:String::new(),filter:ReviewFilter::All})
    }
    pub fn has_tab(&self,key:&str)->bool{
        self.source.0==key || self.recipient.0==key
    }
    pub fn same_scope(&self,other:&Self)->bool{
        self.source==other.source && self.recipient==other.recipient && self.three_way==other.three_way
    }
    pub fn same_versions(&self,source:&Document,recipient:&Document)->bool{
        let matches=|stamp:&Stamp,draft:&Arc<ProjectDraft>,doc:&Document| {
            stamp.0==doc.key && stamp.1==doc.generation && stamp.2==doc.head
                && Arc::ptr_eq(draft,&doc.draft)
        };
        matches(&self.source,&self.source_draft,source)
            && matches(&self.recipient,&self.recipient_draft,recipient)
    }
    pub fn matches_selection(&self,source:&Document,recipient:&Document)->bool{
        self.same_versions(source,recipient)
            && self.source.3==source.selection() && self.recipient.3==recipient.selection()
    }
    pub fn counts(&self)->ReviewCounts{
        let mut counts=ReviewCounts::default();
        for row in &self.plan.rows {
            if row.blocked.is_some(){ counts.protected+=1; continue }
            counts.eligible+=1;
            let choice=self.decisions.get(&row.id);
            if choice==Some(&Choice::Send){ counts.selected+=1; }
            if row.conflict {
                counts.conflicts+=1;
                counts.unresolved+=usize::from(choice.is_none());
            }
        }
        counts
    }
    pub fn choose(&mut self,index:usize,choice:Choice){
        if let Some(row)=self.plan.rows.get(index) && row.blocked.is_none(){
            self.decisions.insert(row.id.clone(),choice);
        }
    }
    /// A group action can stage ordinary rows. Each genuine conflict keeps
    /// its current decision until the user chooses a side on that row.
    pub fn choose_compatible(&mut self,indices:impl IntoIterator<Item=usize>,choice:Choice){
        for index in indices {
            if self.plan.rows.get(index).is_some_and(|row|!row.conflict){
                self.choose(index,choice);
            }
        }
    }
    pub fn selected(&self)->BTreeSet<String>{
        self.plan.rows.iter().filter(|r|r.blocked.is_none()&&self.decisions.get(&r.id)==Some(&Choice::Send))
            .map(|r|r.id.clone()).collect()
    }
    pub fn unresolved(&self)->usize{
        self.counts().unresolved
    }
    pub fn prepare(&self,from:&Document,to:&Document)->Result<ProjectDraft,String>{
        if self.unresolved()!=0 {
            return Err("Choose Keep current or Apply new for each conflict first.".into())
        }
        if from.pin_state()?!=self.source||to.pin_state()?!=self.recipient{
            return Err("A tab changed during review. Review again to keep the newer edits.".into())
        }
        let ids=self.selected();
        if ids.is_empty(){return Err("Select a change to apply.".into())}
        let mut staged=(*to.draft).clone();
        let revision=staged.revision();
        self.plan.apply(&mut staged,revision,&ids).map_err(|e|e.to_string())?;
        if staged.revision()==revision{return Err("These changes already match.".into())}
        let before=to.draft.native_sims().map_err(|e|e.to_string())?;
        let after=staged.native_sims().map_err(|e|e.to_string())?;
        if before.len()!=after.len()||before.iter().zip(&after).enumerate()
            .any(|(i,(a,b))|i!=to.member.index && a!=b){
            return Err("Another Sim would be affected. Nothing was applied.".into())
        }
        Ok(staged)
    }
}

pub(super) fn supports_draft_apply(doc:&Document)->bool{
    match (&doc.member.source,doc.member.origin) {
        (Source::Recovered(original),Origin::Live) => doc.draft.live_source()
            .is_some_and(|source|source.sim_id.0==doc.member.id && original.live_source()==Some(source)),
        (Source::Save(_) | Source::Recovered(_),Origin::Save) | (Source::Tray(_,_),_) => true,
        _=>false,
    }
}

pub(super) fn verify_target(doc:&Document)->Result<(),String>{
    match &doc.member.source{
        Source::Recovered(original) if doc.member.origin==Origin::Live=>{
            let source=doc.draft.live_source().ok_or("The current native draft lost its original identity.")?;
            if source.sim_id.0!=doc.member.id||original.live_source()!=Some(source){
                return Err("This draft belongs to another Live revision.".into())
            }
        }
        Source::Save(_)|Source::Recovered(_) if doc.member.origin==Origin::Save=>{
            let fresh=external_cas_tray::saves::SaveDocument::open(&doc.member.path).map_err(|e|e.to_string())?;
            if fresh.summary().revision!=doc.member.revision{
                return Err("The save changed outside the editor. Open its latest version and use Quick Sync.".into())
            }
        }
        Source::Tray(p,_)=>{
            let current=external_cas_tray::reopen_project(&doc.member.path).map_err(|e|e.to_string())?;
            if current.manifest_sha256()!=p.manifest_sha256() || !current.check_source_conflicts().is_empty(){
                return Err("The original Tray files changed. Review the latest copy before applying.".into())
            }
        }
        _ =>return Err("Reopen the original source before publishing this recovered copy.".into()),
    }
    Ok(())
}
