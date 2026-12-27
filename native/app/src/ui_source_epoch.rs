// SPDX-License-Identifier: GPL-3.0-or-later
//! One post-join source qualification barrier. Staged values stay opaque until
//! the preparation which produced them is consumed and its full guards pass.
use crate::character_view::Sources;
use external_cas_assets::Catalog;
use external_cas_scene::{GameInstallScope, ScopePolicy};
use sha2::{Digest,Sha256};
use std::sync::{Arc,atomic::{AtomicBool,AtomicU64,Ordering}};

static NEXT:AtomicU64=AtomicU64::new(1);
struct Origin {nonce:u64,source:[u8;32],scope:[u8;32]}
pub(crate) struct Preparation<'a> {
    catalog:&'a Catalog,scope:&'a GameInstallScope,policy:ScopePolicy<'a>,origin:Arc<Origin>,
    guard:Box<dyn Fn(&AtomicBool)->Result<(),String>+Sync+Send+'a>,
}
pub(crate) struct Candidate<T> {origin:Arc<Origin>,value:T}
pub(crate) struct Seal {origin:Arc<Origin>}
fn check(cancel:&AtomicBool)->Result<(),String>{if cancel.load(Ordering::Relaxed){Err("UI source preparation cancelled".into())}else{Ok(())}}
fn scope_identity(scope:&GameInstallScope)->[u8;32]{Sha256::digest(format!("{scope:?}").as_bytes()).into()}
impl<'a> Preparation<'a> {
    /// None retains the existing strict standalone loaders for eager catalogs
    /// or a context without its original full source-token/change epoch.
    pub(crate) fn begin(sources:&'a Sources,cancel:&AtomicBool)->Result<Option<Self>,String>{
        check(cancel)?;
        if !sources.room_context_eligible(){return Ok(None);}
        Self::from_parts(&sources.scope,&sources.catalog,cancel,move|cancel|sources.validate_ui_sources(cancel))
    }
    fn from_parts(scope:&'a GameInstallScope,catalog:&'a Catalog,cancel:&AtomicBool,
        guard:impl Fn(&AtomicBool)->Result<(),String>+Sync+Send+'a)->Result<Option<Self>,String>{
        check(cancel)?;
        let Some(source)=catalog.authenticated_source_identity_cancellable(cancel).map_err(|e|e.to_string())? else{return Ok(None);};
        let policy=scope.prepare(catalog).map_err(|e|e.to_string())?;
        let nonce=NEXT.try_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)).map_err(|_|"UI preparation nonce exhausted")?;
        Ok(Some(Self{catalog,scope,policy,origin:Arc::new(Origin{nonce,source,scope:scope_identity(scope)}),guard:Box::new(guard)}))
    }
    pub(crate) fn catalog(&self)->&'a Catalog {self.catalog}
    pub(crate) fn policy(&self)->&ScopePolicy<'a> {&self.policy}
    pub(crate) fn source_identity(&self)->[u8;32] {self.origin.source}
    pub(crate) fn scope_identity(&self)->[u8;32] {self.origin.scope}
    pub(crate) fn bind_candidate<T>(&self,value:T)->Candidate<T>{Candidate{origin:self.origin.clone(),value}}
    /// Consuming this owner ends all borrows used by scoped read jobs; another
    /// job cannot be staged under this same preparation after the barrier.
    pub(crate) fn finish(self,cancel:&AtomicBool)->Result<Seal,String>{
        check(cancel)?;
        if self.catalog.authenticated_source_identity_cancellable(cancel).map_err(|e|e.to_string())?!=Some(self.origin.source)
            || scope_identity(self.scope)!=self.origin.scope {return Err("UI source preparation origin changed".into());}
        // Game catalog roots can be explicit existing file paths. This fresh
        // configured inventory check is essential for newly added game packs;
        // directory watch delivery is never its substitute.
        self.scope.revalidate().map_err(|e|e.to_string())?;
        (self.guard)(cancel)?;
        check(cancel)?;
        if self.catalog.authenticated_source_identity_cancellable(cancel).map_err(|e|e.to_string())?!=Some(self.origin.source)
            || scope_identity(self.scope)!=self.origin.scope {return Err("UI source preparation origin changed after validation".into());}
        Ok(Seal{origin:self.origin})
    }
}
impl<T> Candidate<T> {
    pub(crate) fn qualify(self,seal:&Seal,cancel:&AtomicBool)->Result<T,String>{
        check(cancel)?;
        if !Arc::ptr_eq(&self.origin,&seal.origin) || self.origin.nonce!=seal.origin.nonce
            || self.origin.source!=seal.origin.source || self.origin.scope!=seal.origin.scope {
            return Err("UI candidate belongs to a different source preparation/seal".into());
        }
        Ok(self.value)
    }
}
