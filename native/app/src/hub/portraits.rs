//! Attach only a verified, dedicated editor portrait to the exact draft revision.
use super::*;
use portrait_cache::{PortraitKey,load_missing};
pub(super) struct Loading{
    key:PortraitKey, sim:u64, source:String, native:String,
    rx:mpsc::Receiver<Result<Option<super::source_portrait::Portrait>,String>>,
}

fn resolve(h:&mut Workspace,ctx:&egui::Context,pending:Loading)->Result<(),String>{
    let root=h.archive_root.as_ref().ok_or("Portrait storage unavailable")?;
    let mut pixels=None;
    if !load_missing(root,&pending.key,&mut pixels)?{return Err("The editor preview was not retained.".into())}
    let texture=ctx.load_texture(format!("preview-{}-{}",pending.sim,pending.native),
        pixels.ok_or("Missing editor preview")?,egui::TextureOptions::LINEAR);
    for card in h.cards.iter_mut().filter(|c|c.id==pending.sim&&c.revision==pending.source&&c.avatar.is_none()){
        if card.portrait_key().as_ref()==Some(&pending.key){
            card.avatar=Some(texture.clone());
            card.editor_preview=true;
        }
    }
    for tab in h.tabs.iter_mut().filter(|d|d.member.id==pending.sim&&d.member.revision==pending.source){
        if (tab.member.avatar.is_none()||tab.member.editor_preview) &&
            tab.pin().is_ok_and(|pin|pin==pending.native){
            tab.member.avatar=Some(texture.clone());
            tab.member.editor_preview=true;
        }
    }
    h.captured_previews+=1;
    Ok(())
}

pub(in crate) fn frame(studio:&mut Studio,ctx:&egui::Context){
    let h=&mut studio.workspace;
    if h.room_starting{
        h.room_starting=false;
        ctx.request_repaint();
        return
    }
    if let Some(pending)=h.portrait.take(){
        let result=match pending.rx.try_recv(){
            Ok(Ok(portrait))=> {
                if let (Some(portrait),Some(ui))=(portrait,studio.source_ui.as_mut()) {
                    if studio.presented_character.as_ref()==Some(&portrait.identity) && !studio.character.loading {
                        ui.accept_portrait(portrait);
                    }
                }
                resolve(h,ctx,pending)
            }
            Ok(Err(e))=>Err(e),
            Err(mpsc::TryRecvError::Empty)=>{
                h.portrait=Some(pending);
                ctx.request_repaint_after(Duration::from_millis(35));
                return
            }
            Err(_)=>Err("The editor preview worker stopped.".into()),
        };
        if let Err(error)=result{h.issues.push(error)}
    }
    if h.visible || !studio.whole_sim || studio.working_project || studio.rig_loading || studio.scanning
        || h.portrait.is_some(){return}
    let (Some(receipt),Some(current),Some(rig),Some(draft),Some(root))=(
        studio.character.receipt.as_ref(),studio.presented_character.as_ref(),
        studio.rig.as_ref(),studio.draft.as_ref(),h.archive_root.as_ref()) else{return};
    if h.portrait_attempt.as_ref().is_some_and(|(hash,id)|hash==&current.native_sha256&&*id==current.sim_id){
        return
    }
    if &receipt.identity!=current || current.form.is_some() || current.preview_color.is_some()
        || current.revision!=draft.revision(){return}
    if let Some(i)=current.outfit_index{
        let Some(slot)=studio.slot.and_then(|s|draft.slot_at(s)) else{return};
        let first=draft.slot_view().find(|s|s.sim_id==current.sim_id&&s.occult_form_index.is_none()&&s.category==0);
        if first.is_none_or(|v|v.outfit_id!=slot.outfit_id)||slot.outfit_index!=i || slot.category!=0 || slot.occult_form_index.is_some()
            || slot.sim_id!=current.sim_id{return}
    }
    let source=if let Some(save)=draft.save_source(){save.revision.clone()}
        else if let Some(live)=draft.live_source(){live.native_sha256.clone()}
        else if let Some(snapshot)=draft.snapshot_source(){snapshot.native_sha256.clone()}
        else if let Some(tray)=draft.tray_archive_source(){tray.manifest_sha256().to_owned()}
        else{return};
    let Some(key)=PortraitKey::new(current.sim_id,&source,&current.native_sha256)else{return};
    let capture_key=key.clone().everyday(current.outfit_index.unwrap_or(0));
    let result=studio.viewport.queue_editor_portrait(root.clone(),capture_key,receipt,current,rig,studio.source_ui.is_some());
    if matches!(&result,Ok(None)){return}
    h.portrait_attempt=Some((current.native_sha256.clone(),current.sim_id));
    match result{
        Ok(Some(rx))=>{
            h.portrait=Some(Loading{key,sim:current.sim_id,source,native:current.native_sha256.clone(),rx});
            ctx.request_repaint_after(Duration::from_millis(35));
        }
        Err(reason)=>h.issues.push(reason),
        Ok(None)=>{}
    }
}
