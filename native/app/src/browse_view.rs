// SPDX-License-Identifier: GPL-3.0-or-later
//! A bounded, independently loading wardrobe page. Complete-library readiness
//! and selection identity remain owned by the application, never by this page.
use crate::library::{self, GalleryGroup, Library};
use eframe::egui;
use external_cas_assets::Catalog;
use external_cas_catalog_cache::{BrowseCoverage, BrowseCursor, BrowseQuery, CatalogCache};
use std::{path::PathBuf, sync::{Arc, atomic::{AtomicBool,Ordering}, mpsc}, time::Instant};

struct Request { generation:u64, page_number:usize, query:BrowseQuery, cancel:Arc<AtomicBool> }
struct Page {
    library:Arc<Library>, groups:Vec<GalleryGroup>, coverage:BrowseCoverage,
    next:Option<BrowseCursor>, elapsed_ms:f64, decoded_rows:usize, decoded_bytes:usize,
}
struct Reply { generation:u64, page_number:usize, result:Result<Page,String> }
pub(crate) struct State {
    sender:Option<mpsc::SyncSender<Request>>, receiver:Option<mpsc::Receiver<Reply>>,
    queued:Option<Request>, cancel:Arc<AtomicBool>, generation:u64, query_generation:u64,
    pub library:Option<Arc<Library>>, pub groups:Vec<GalleryGroup>,
    pub coverage:Option<BrowseCoverage>, next:Option<BrowseCursor>,
    pub loading:bool, pub issue:Option<String>,
    query:String, body:Option<u32>, page_number:usize,
    source_started:Option<Instant>, first_page_ms:Option<f64>, request_ms:Option<f64>,
    decoded_rows:usize, decoded_bytes:usize,
    first_cards_presented_ms:Option<f64>, pending_presented_frame:Option<u64>,
}
impl Default for State {
    fn default()->Self {Self{sender:None,receiver:None,queued:None,cancel:Arc::new(AtomicBool::new(false)),generation:0,query_generation:0,
        library:None,groups:vec![],coverage:None,next:None,loading:false,issue:None,query:String::new(),body:None,page_number:0,
        source_started:None,first_page_ms:None,request_ms:None,decoded_rows:0,decoded_bytes:0,first_cards_presented_ms:None,pending_presented_frame:None}}
}
fn groups(library:&Library,cancel:&AtomicBool)->Option<Vec<GalleryGroup>> {
    library::group_rows(library,&(0..library.items.len()).collect::<Vec<_>>(),cancel)
}
impl State {
    pub fn clear(&mut self){self.cancel.store(true,Ordering::Relaxed);self.sender=None;self.receiver=None;self.queued=None;
        self.library=None;self.groups.clear();self.coverage=None;self.next=None;self.loading=false;self.issue=None;
        self.source_started=None;self.first_page_ms=None;self.request_ms=None;self.page_number=0;self.decoded_rows=0;self.decoded_bytes=0;
        self.first_cards_presented_ms=None;self.pending_presented_frame=None;}
    pub fn start(&mut self,catalog:Arc<Catalog>,path:PathBuf,ctx:egui::Context,query:String,body:Option<u32>){
        self.clear();self.source_started=Some(Instant::now());
        let (tx,requests)=mpsc::sync_channel::<Request>(1);let (replies,rx)=mpsc::channel();
        let result=std::thread::Builder::new().name("external-cas-browse-page".into()).spawn(move||{
            let mut cache=None;
            while let Ok(request)=requests.recv(){
                let generation=request.generation;let page_number=request.page_number;let cancel=&request.cancel;
                if cancel.load(Ordering::Relaxed){continue;}
                let start=Instant::now();
                let result=(||->Result<Page,String>{
                    let cache=cache.get_or_insert_with(|| CatalogCache::open(&path).map_err(|error|error.to_string())).as_ref().map_err(Clone::clone)?;
                    let session=cache.begin_browse(&catalog,cancel).map_err(|error|error.to_string())?
                        .ok_or("This source needs the ordinary background discovery path")?;
                    let page=session.page(cache,&catalog,&request.query,cancel).map_err(|error|error.to_string())?;
                    let coverage=page.coverage.clone();let next=page.next.clone();
                    let decoded_rows=page.decoded_json_rows;let decoded_bytes=page.decoded_json_bytes;
                    let library=library::page_library(catalog.clone(),page)?;
                    if cancel.load(Ordering::Relaxed){return Err("Obsolete wardrobe page cancelled".into());}
                    let groups=groups(&library,cancel).ok_or("Obsolete wardrobe page cancelled")?;
                    Ok(Page{library,groups,coverage,next,elapsed_ms:start.elapsed().as_secs_f64()*1000.,decoded_rows,decoded_bytes})
                })();
                if !cancel.load(Ordering::Relaxed){if replies.send(Reply{generation,page_number,result}).is_err(){break;}ctx.request_repaint();}
            }
        });
        match result {Ok(_)=>{self.sender=Some(tx);self.receiver=Some(rx);self.request(query,body,false);},Err(error)=>self.issue=Some(format!("Wardrobe page worker could not start: {error}"))}
    }
    pub fn available(&self)->bool{self.sender.is_some()}
    pub fn request(&mut self,query:String,body:Option<u32>,next:bool){
        if self.sender.is_none(){return;}
        let next=next&&query==self.query&&body==self.body;
        let after=if next {self.next.clone()}else{None};
        if next&&after.is_none(){return;}
        self.cancel.store(true,Ordering::Relaxed);self.cancel=Arc::new(AtomicBool::new(false));
        self.generation=self.generation.wrapping_add(1);self.query=query.clone();self.body=body;
        if !next{self.query_generation=self.query_generation.wrapping_add(1);}
        let page_number=if next{self.page_number.saturating_add(1)}else{0};
        self.queued=Some(Request{generation:self.generation,page_number,query:BrowseQuery{generation:self.query_generation,text:query,body_type:body,limit:128,after},cancel:self.cancel.clone()});
        self.loading=true;self.issue=None;self.flush();
    }
    fn flush(&mut self){if let (Some(sender),Some(request))=(&self.sender,self.queued.take()){
        match sender.try_send(request){Ok(())=>{},Err(mpsc::TrySendError::Full(request))=>self.queued=Some(request),
            Err(mpsc::TrySendError::Disconnected(_))=>{self.loading=false;self.issue=Some("Wardrobe page worker stopped".into());}}
    }}
    /// Returns true only when a new qualified page replaces the displayed page.
    pub fn poll(&mut self)->bool{
        self.flush();let mut changed=false;
        while let Some(Ok(reply))=self.receiver.as_ref().map(|receiver|receiver.try_recv()){
            if reply.generation!=self.generation{continue;}
            self.loading=false;
            match reply.result {Ok(page)=>{
                self.page_number=reply.page_number;
                self.library=Some(page.library);self.groups=page.groups;self.coverage=Some(page.coverage);self.next=page.next;
                self.request_ms=Some(page.elapsed_ms);self.decoded_rows=page.decoded_rows;self.decoded_bytes=page.decoded_bytes;
                if self.first_page_ms.is_none(){self.first_page_ms=self.source_started.map(|start|start.elapsed().as_secs_f64()*1000.);}
                self.issue=None;changed=true;
            },Err(error)=>self.issue=Some(error)}
        }
        changed
    }
    pub fn latest_ms(&self)->Option<f64>{self.request_ms}
    pub fn note_drawn(&mut self,frame:u64){if self.first_cards_presented_ms.is_none()&&self.library.is_some(){self.pending_presented_frame.get_or_insert(frame);}}
    pub fn note_rendered(&mut self,frame:u64){if self.first_cards_presented_ms.is_none()&&self.pending_presented_frame.is_some_and(|previous|frame>previous){self.first_cards_presented_ms=self.source_started.map(|start|start.elapsed().as_secs_f64()*1000.);}}
    pub fn controls(&mut self,ui:&mut egui::Ui,query:&str,body:Option<u32>){
        if let Some(coverage)=&self.coverage {
            ui.label(format!("{} / {} content packages indexed · page {}",coverage.indexed_packages,coverage.source_packages,self.page_number+1));
        }
        ui.horizontal(|ui|{
            if ui.add_enabled(!self.loading,egui::Button::new("Refresh / first page")).clicked(){self.request(query.into(),body,false);}
            if ui.add_enabled(!self.loading&&self.next.is_some(),egui::Button::new("Next page")).clicked(){self.request(query.into(),body,true);}
            if self.loading{ui.spinner();}
        });
        if let Some(issue)=&self.issue{ui.label(issue);}
    }
    pub fn report(&self)->serde_json::Value {serde_json::json!({"active":self.available(),"loading":self.loading,"issue":self.issue,
        "rows":self.library.as_ref().map(|library|library.items.len()),"page":self.page_number+1,"coverage":self.coverage,
        "first_page_prepared_ms":self.first_page_ms,"first_cards_presented_ms":self.first_cards_presented_ms,"latest_request_ms":self.request_ms,"decoded_json_rows":self.decoded_rows,
        "decoded_json_bytes":self.decoded_bytes,"whole_library_ready":false})}
}
impl Drop for State {fn drop(&mut self){self.cancel.store(true,Ordering::Relaxed);}}
