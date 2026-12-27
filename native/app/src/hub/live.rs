//! Follow the game-owned CAS publisher. Observations never become an edit target by accident.
use super::*;
use external_cas_link::cas::{CasObservation,CasObservationState,ProfileCasClient,PROFILE_CAS_FOLDER};
use external_cas_link::live::parse_hex;

struct Watch{
    stop:Arc<AtomicBool>,
    worker:Option<std::thread::JoinHandle<()>>,
    rx:mpsc::Receiver<Result<CasObservation,String>>,
}
impl Drop for Watch{
    fn drop(&mut self){
        self.stop.store(true,Ordering::Release);
        if let Some(worker)=self.worker.take(){let _=worker.join();}
    }
}

#[derive(Default)]
pub(super) struct Live {
    pub profile:Option<PathBuf>,
    pub selection:Option<CasObservation>,
    pub status:String,
    watch:Option<Watch>,
}
impl Live{
    pub fn active(&self)->bool{self.watch.is_some()}
    pub fn disconnect(&mut self){
        self.watch=None;
        self.selection=None;
        self.status="Disconnected. Drafts are unchanged.".into();
    }
    pub fn connect(&mut self,profile:PathBuf,invite:bool,ctx:&egui::Context)->Result<(),String>{
        self.disconnect();
        let token=if invite{
            ProfileCasClient::invite(&profile).map_err(|e|e.to_string())?
        }else{
            let path=profile.join(PROFILE_CAS_FOLDER).join("pairing");
            crate::storage::reject_linked_recovery_path(&path)?;
            if std::fs::metadata(&path).map_err(|_|"Choose a profile with an active Apex CAS link.")?.len()!=32{
                return Err("Pairing record changed. Connect again.".into());
            }
            parse_hex::<16>(&std::fs::read_to_string(path).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?
        };
        let peer=ProfileCasClient::open(&profile,token).map_err(|e|e.to_string())?;
        self.profile=Some(profile);
        let stop=Arc::new(AtomicBool::new(false));
        let flag=stop.clone();
        let ctx=ctx.clone();
        let (tx,rx)=mpsc::channel();
        let worker=std::thread::Builder::new().name("cas-observation".into()).spawn(move||{
            let publish=|state:&CasObservation|{
                if tx.send(Ok(state.clone())).is_err(){return false}
                ctx.request_repaint();
                state.state!=CasObservationState::Closed
            };
            let run=||->external_cas_link::Result<()>{
                let mut stream=peer.watch()?;
                if let Some(obs)=stream.current() && !publish(obs){return Ok(())}
                while !flag.load(Ordering::Acquire){
                    if let Some(obs)=stream.wait_next(Duration::from_millis(330))? && !publish(obs){break}
                }
                Ok(())
            };
            if let Err(error)=run(){let _=tx.send(Err(error.to_string()));ctx.request_repaint()}
        }).map_err(|e|e.to_string())?;
        self.status="Waiting for a verified CAS selection".into();
        self.watch=Some(Watch{stop,rx,worker:Some(worker)});
        Ok(())
    }
    pub fn drain(&mut self){
        let Some(watch)=&self.watch else{return};
        let mut finished=false;
        while let Ok(update)=watch.rx.try_recv(){
            match update{
                Ok(obs) if obs.state==CasObservationState::Active=>{
                    self.status=format!("CAS connected  ·  revision {}",obs.sequence);
                    self.selection=Some(obs);
                }
                Ok(obs)=>{
                    self.selection=None;
                    if obs.state==CasObservationState::Closed{
                        self.status="CAS closed. All drafts are retained.".into(); finished=true;
                    }else{self.status="Selection is changing. Waiting for a verified form.".into();}
                }
                Err(e)=>{self.selection=None; self.status=format!("Link stopped. {e}");finished=true}
            }
        }
        if finished{self.watch=None;}
    }
}
