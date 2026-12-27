//! File-backed catalog. Every edit starts from an independent native snapshot.
use super::*;
use external_cas_tray::{reopen_project,scan_library,create_project,read_document,sha256};
use external_cas_tray::saves::{SaveDocument,SaveId,SaveSelection};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) enum Source {
    Tray(Arc<TrayProject>,Arc<ProjectDraft>),
    Save(Arc<SaveDocument>),
    Recovered(Arc<ProjectDraft>),
}

#[derive(Clone)]
pub(super) struct Card {
    pub source:Source, pub origin:Origin, pub path:PathBuf,
    pub family:String, pub family_id:String, pub name:String, pub label:String,
    pub search:String, pub id:u64, pub index:usize, pub avatar:Option<egui::TextureHandle>,
    pub pixels:Option<egui::ColorImage>, pub revision:String,
    pub editor_preview:bool,
}

impl Card {
    pub fn portrait_key(&self)->Option<portrait_cache::PortraitKey>{
        let revision=match &self.source {
            Source::Save(doc)=>sha256(doc.native_sim(SaveId(self.id)).ok()?),
            Source::Tray(_,draft)|Source::Recovered(draft)=>sha256(draft.native_sims().ok()?.get(self.index)?),
        };
        portrait_cache::PortraitKey::new(self.id,&self.revision,&revision)
    }
    pub fn group(&self)->(&Path,&str){(&self.path,&self.family_id)}
    pub fn draft(&self)->Result<ProjectDraft,String>{
        match &self.source{
            Source::Tray(_,d)|Source::Recovered(d)=>Ok(d.as_ref().clone()),
            Source::Save(doc)=>doc.import_draft(SaveSelection::Sim(SaveId(self.id))).map_err(|e|e.to_string()),
        }
    }
    pub fn project(&self)->Option<Arc<TrayProject>>{
        match &self.source {Source::Tray(p,_)=>Some(p.clone()),_=>None}
    }
    pub fn upload(&mut self,ctx:&egui::Context){
        if let Some(image)=self.pixels.take(){
            self.avatar=Some(ctx.load_texture(format!("member-{}-{}",self.id,self.revision),image,egui::TextureOptions::LINEAR));
        }
    }
}

fn portrait_name(first:&str,last:&str)->String{
    let name=format!("{} {}",first.trim(),last.trim()).trim().to_owned();
    if name.is_empty(){"Unnamed Sim".to_owned()}else{name}
}

fn tray_cards(project:TrayProject) -> Result<Vec<Card>,String>{
    let project=Arc::new(project);
    let family=project.household().ok_or("This project has no native household")?;
    let mut portraits=crate::sim_portraits::project_portraits(&project).into_iter();
    let draft=Arc::new(ProjectDraft::from_project(&project).map_err(|e|e.to_string())?);
    let source=Source::Tray(project.clone(),draft);
    let mut output=vec![];
    for (index,sim) in family.sims.iter().enumerate(){
        let pixels=portraits.next().flatten();
        let id=sim.sim_id.ok_or("Missing native Sim identity")?;
        if id==0 || output.iter().any(|c:&Card|c.id==id){return Err("Duplicate or empty native Sim identifier".into())}
        let name=portrait_name(&sim.first_name,&sim.last_name);
        let revision=project.manifest_sha256().to_owned();
        let label=if project.manifest.draft.is_some(){"Project"}else{"Tray"};
        let search=format!("{name} {} {label} {} {id} {id:016x}",family.family_name,
                            project.directory.file_name().unwrap_or_default().to_string_lossy()).to_lowercase();
        output.push(Card{source:source.clone(),origin:Origin::Tray,path:project.directory.clone(),
            family:family.family_name.clone(),family_id:revision.clone(),name,label:label.to_owned(),
            search,id,index,avatar:None,pixels,revision,editor_preview:false});
    }
    Ok(output)
}

fn save_cards(path:&Path)->Result<Vec<Card>,String>{
    let doc=Arc::new(SaveDocument::open(path).map_err(|e|e.to_string())?);
    let info=doc.summary();
    let families=info.households.iter().map(|h|(h.id,h.name.clone())).collect::<BTreeMap<_,_>>();
    let active=info.slot.as_ref().and_then(|slot|slot.active_household_id);
    let mut cover=crate::sim_portraits::singleton_save_portrait(path,&doc);
    let mut out=Vec::with_capacity(info.sims.len());
    for sim in &info.sims{
        let name=portrait_name(&sim.first_name,&sim.last_name);
        let family=sim.household_id.and_then(|id|families.get(&id)).cloned().unwrap_or_else(||"Unassigned".to_owned());
        let id=sim.id.0;
        let label=info.slot.as_ref().map(|x|x.title.as_str()).filter(|s|!s.is_empty())
            .unwrap_or_else(||path.file_stem().and_then(|s|s.to_str()).unwrap_or("Save")).to_owned();
        let search=format!("{name} {family} save {label} {id} {id:016x}").to_lowercase();
        out.push(Card{source:Source::Save(doc.clone()),origin:Origin::Save,path:path.to_owned(),family,
            family_id:sim.household_id.map(|v|v.to_string()).unwrap_or_else(||format!("solo-{id}")),
            name,label,search,id,index:0,avatar:None,
            pixels:if cover.as_ref().is_some_and(|(key,_)|key.0==id) {cover.take().map(|v|v.1)}else{None},
            revision:info.revision.clone(),editor_preview:false});
    }
    out.sort_by_key(|c|(active.is_none_or(|a|a.to_string()!=c.family_id),c.family.clone(),c.name.clone(),c.id));
    Ok(out)
}

pub(super) struct LibraryResult {pub cards:Vec<Card>,pub issues:Vec<String>}
pub(super) fn read_source(path:PathBuf,recovery:Option<PathBuf>) -> Result<LibraryResult,String>{
    let mut issues=Vec::new();
    let mut cards=vec![];
    if path.is_file() && path.extension().is_some_and(|s|s.eq_ignore_ascii_case("casdraft")){
        cards.push(super::from_live::file(&path)?);
    }else if path.is_file(){
        cards=save_cards(&path)?;
    }else if path.join("ExternalCasProject.json").is_file(){
        cards=tray_cards(reopen_project(&path).map_err(|e|e.to_string())?)?;
    }else if path.is_dir() {
        let tray=scan_library(&path).map_err(|e|e.to_string())?;
        issues.extend(tray.issues.into_iter().map(|e|e.message));
        if tray.groups.is_empty() && issues.is_empty(){return Err("No native households in that folder".into())}
        let root=recovery.as_ref().ok_or("Choose a portable data folder first")?.join("Imports");
        crate::storage::reject_linked_recovery_path(&root)?;
        std::fs::create_dir_all(&root).map_err(|e|e.to_string())?;
        for group in tray.groups{
            let selection=(||->Result<_,String>{
                if !group.missing.is_empty() || group.household_path.is_none(){
                    return Err(format!("{} has missing native files",group.metadata.name))
                }
                let mut hashes=Vec::new();
                for file in group.paths(){
                    let d=read_document(&file).map_err(|e|e.to_string())?;
                    hashes.push((d.filename,d.sha256));
                }
                hashes.sort();
                let pin=sha256(&serde_json::to_vec(&(&path,&hashes)).map_err(|e|e.to_string())?);
                let folder=root.join(pin);
                let snapshot=if folder.exists(){reopen_project(&folder)}else{create_project(&group,&folder)}
                    .map_err(|e|e.to_string())?;
                let mut observed=snapshot.documents.iter().map(|d|(d.filename.clone(),d.sha256.clone())).collect::<Vec<_>>();
                observed.sort();
                if observed!=hashes{return Err("Tray changed during import. Original files are untouched.".into())}
                tray_cards(snapshot)
            })();
            match selection {Ok(rows)=>cards.extend(rows), Err(e)=>issues.push(e)}
        }
    }else{return Err("Source unavailable. Existing tabs are unchanged.".into())}
    if let Some(root)=recovery && root.join("editor-portraits-v1.sqlite3").is_file(){
        for card in &mut cards{
            if card.pixels.is_some(){continue}
            if let Some(key)=card.portrait_key(){
                match portrait_cache::load_missing(&root,&key,&mut card.pixels){
                    Ok(found)=>card.editor_preview=found,
                    Err(reason)=>{issues.push(reason);break;}
                }
            }
        }
    }
    Ok(LibraryResult{cards,issues})
}
