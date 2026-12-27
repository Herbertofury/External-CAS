// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot conservative invalidation fence, not source/save authentication.
//! Arm before qualification. Any completion (including overflow/error) revokes
//! the epoch. Never consume and silently rearm an incomplete change inventory.
use crate::{Error,Result};
use std::{path::{Path,PathBuf},sync::atomic::{AtomicBool,Ordering}};

pub struct ChangeEpoch { inner:platform::Epoch }
impl ChangeEpoch {
    pub fn arm(roots:&[PathBuf],cancel:&AtomicBool)->Result<Self> {
        if cancel.load(Ordering::Relaxed) {return Err(Error::Cancelled);}
        Ok(Self {inner:platform::arm(roots,cancel)?})
    }
    pub fn unchanged(&self,cancel:&AtomicBool)->Result<()> {
        if cancel.load(Ordering::Relaxed) {return Err(Error::Cancelled);}
        self.inner.unchanged()
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{cell::UnsafeCell,collections::BTreeMap,ffi::c_void,fs::{File,OpenOptions},
        sync::{Arc,mpsc},time::Duration,
        os::windows::{fs::{MetadataExt,OpenOptionsExt},io::{AsRawHandle,FromRawHandle,OwnedHandle}}};
    #[repr(C)]
    struct Overlapped { internal:usize,internal_high:usize,offset:u32,offset_high:u32,event:*mut c_void }
    // DWORD alignment is required by ReadDirectoryChangesW.
    #[repr(C,align(4))]
    struct Buffer([u8;65536]);
    #[link(name="kernel32")]
    unsafe extern "system" {
        fn CreateEventW(attributes:*const c_void,manual:i32,initial:i32,name:*const u16)->*mut c_void;
        fn ReadDirectoryChangesW(file:*mut c_void,buffer:*mut c_void,size:u32,subtree:i32,filter:u32,returned:*mut u32,overlapped:*mut Overlapped,completion:*const c_void)->i32;
        fn WaitForSingleObject(event:*mut c_void,milliseconds:u32)->u32;
        fn CancelIoEx(file:*mut c_void,overlapped:*mut Overlapped)->i32;
        fn GetOverlappedResult(file:*mut c_void,overlapped:*mut Overlapped,returned:*mut u32,wait:i32)->i32;
    }
    struct Watch {
        file:File,event:OwnedHandle,
        path:PathBuf,recursive:bool,
        overlapped:Box<UnsafeCell<Overlapped>>,
        _buffer:Box<UnsafeCell<Buffer>>,
    }
    // Kernel IO owns writes to the pinned UnsafeCell allocations. Rust never
    // inspects them; callers only inspect the event. Drop cancels and awaits IO
    // completion before either allocation is freed. Handles remain owned/live.
    unsafe impl Send for Watch {}
    unsafe impl Sync for Watch {}
    impl Watch {
        fn arm(path:&Path,recursive:bool)->Result<Self> {
            let file=OpenOptions::new().access_mode(0x81).share_mode(7)
                .custom_flags(0x0200_0000|0x4000_0000|0x0020_0000).open(path)?;
            let metadata=file.metadata()?;
            if !metadata.is_dir()||metadata.file_attributes()&0x400!=0 {return Err(Error::unsupported("change fence requires plain directories"));}
            let event=unsafe {CreateEventW(std::ptr::null(),1,0,std::ptr::null())};
            if event.is_null(){return Err(std::io::Error::last_os_error().into());}
            let event=unsafe {OwnedHandle::from_raw_handle(event)};
            let overlapped=Box::new(UnsafeCell::new(Overlapped {internal:0,internal_high:0,offset:0,offset_high:0,event:event.as_raw_handle()}));
            let buffer=Box::new(UnsafeCell::new(Buffer([0;65536])));
            let filter=if recursive {0x0000_015f} else {0x0000_0107};
            let result=unsafe {ReadDirectoryChangesW(file.as_raw_handle(),buffer.get().cast(),65536,recursive as i32,filter,std::ptr::null_mut(),overlapped.get(),std::ptr::null())};
            if result==0 {return Err(std::io::Error::last_os_error().into());}
            Ok(Self {file,event,path:path.to_path_buf(),recursive,overlapped,_buffer:buffer})
        }
        fn unchanged(&self)->Result<()> {
            // Every completion is a conflict, even zero-byte overflow or error.
            match unsafe {WaitForSingleObject(self.event.as_raw_handle(),0)} {
                258=>Ok(()),0=>Err(Error::invalid(self.completed_detail())),_=>Err(Error::invalid(format!("source epoch watch failed at {} (recursive={}): {}",self.path.display(),self.recursive,std::io::Error::last_os_error()))),
            }
        }
        fn completed_detail(&self)->String {
            let prefix=format!("source epoch changed at {} (recursive={})",self.path.display(),self.recursive);
            let mut returned=0u32;
            let complete=unsafe {GetOverlappedResult(self.file.as_raw_handle(),self.overlapped.get(),&mut returned,0)};
            if complete==0{return format!("{prefix}; completed with error {}",std::io::Error::last_os_error());}
            if returned==0{return format!("{prefix}; zero-byte completion/overflow");}
            if returned>65536{return format!("{prefix}; invalid completion extent {returned}");}
            // The unique manual-reset event is signalled, GetOverlappedResult
            // confirms completion, and this watch is never rearmed. Kernel IO
            // no longer writes the pinned buffer while diagnostics inspect it.
            let bytes=unsafe {&(&(*self._buffer.get()).0)[..returned as usize]};
            let mut at=0usize;let mut entries=Vec::new();
            for _ in 0..8 {
                let Some(header)=bytes.get(at..at.saturating_add(12)) else {entries.push("invalid notification header".into());break;};
                let next=u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
                let action=u32::from_le_bytes(header[4..8].try_into().unwrap());let size=u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
                let Some(name)=bytes.get(at+12..at.saturating_add(12).saturating_add(size)) else {entries.push("invalid notification name extent".into());break;};
                if size%2!=0 {entries.push("invalid notification UTF16 extent".into());break;}
                let name=String::from_utf16_lossy(&name.chunks_exact(2).take(256).map(|pair|u16::from_le_bytes(pair.try_into().unwrap())).collect::<Vec<_>>());
                entries.push(format!("action={action} name={name:?}"));
                if next==0 {break;}if next<12||at.checked_add(next).is_none_or(|position|position>=bytes.len()){entries.push("invalid next notification offset".into());break;}at+=next;
            }
            format!("{prefix}; completion_bytes={returned}; {}",entries.join("; "))
        }
    }
    impl Drop for Watch {
        fn drop(&mut self) {
            let mut returned=0;
            unsafe {
                CancelIoEx(self.file.as_raw_handle(),self.overlapped.get());
                GetOverlappedResult(self.file.as_raw_handle(),self.overlapped.get(),&mut returned,1);
            }
        }
    }
    type SharedWatches=Arc<Vec<Watch>>;
    pub(super) struct Epoch {
        watches:Option<SharedWatches>,
        stop:Option<mpsc::Sender<()>>,
    }
    impl Epoch {
        pub(super) fn unchanged(&self)->Result<()> {
            let watches=self.watches.as_ref().ok_or(Error::Cancelled)?;
            for watch in watches.iter() {watch.unchanged()?;}Ok(())
        }
    }
    impl Drop for Epoch {
        fn drop(&mut self) {
            // Release the caller's shared ownership BEFORE waking the issuing
            // owner. Its final Arc then cancels/waits/frees on that thread.
            // No native IO cleanup or blocking join runs on the UI thread.
            drop(self.watches.take());
            drop(self.stop.take());
        }
    }
    pub(super) fn arm(roots:&[PathBuf],cancel:&AtomicBool)->Result<Epoch> {
        let mut directories=BTreeMap::<PathBuf,bool>::new();
        for root in roots {
            if cancel.load(Ordering::Relaxed){return Err(Error::Cancelled);}
            let metadata=std::fs::symlink_metadata(root)?;
            if metadata.file_attributes()&0x400!=0 {return Err(Error::unsupported("linked source epoch root"));}
            for ancestor in root.ancestors().skip(1) {
                if std::fs::symlink_metadata(ancestor)?.file_attributes()&0x400!=0 {return Err(Error::unsupported("linked source epoch ancestor"));}
            }
            let root=root.canonicalize()?;
            let directory=if metadata.is_dir(){root}else{root.parent().ok_or_else(||Error::invalid("source epoch root parent"))?.to_path_buf()};
            directories.entry(directory.clone()).and_modify(|recursive|*recursive|=metadata.is_dir()).or_insert(metadata.is_dir());
            // ReadDirectoryChangesW does not report changes to its own root.
            // Non-recursive ancestor fences catch rename/reparse substitution
            // without watching unrelated descendant content throughout C:\.
            for parent in directory.ancestors().skip(1) {
                directories.entry(parent.to_path_buf()).or_insert(false);
            }
        }
        if directories.is_empty()||directories.len()>256 {return Err(Error::unsupported("source epoch directory budget"));}
        let abort=Arc::new(AtomicBool::new(false));let owner_abort=abort.clone();
        let (ready_tx,ready_rx)=mpsc::sync_channel::<Result<SharedWatches>>(1);
        let (stop_tx,stop_rx)=mpsc::channel::<()>();
        // Windows cancels a thread's pending directory IO when that issuing
        // thread exits. A character/image preparation worker is short-lived,
        // so the persistent owner must issue AND retain all requests itself.
        std::thread::Builder::new().name("source-watch-owner".into()).spawn(move || {
            let result=(||->Result<SharedWatches>{
                let mut watches=Vec::with_capacity(directories.len());
                for (path,recursive) in directories {
                    if owner_abort.load(Ordering::Relaxed){return Err(Error::Cancelled);}
                    watches.push(Watch::arm(&path,recursive)?);
                }
                if owner_abort.load(Ordering::Relaxed){return Err(Error::Cancelled);}
                for watch in &watches {watch.unchanged()?;}
                Ok(Arc::new(watches))
            })();
            match result {
                Ok(watches)=>{
                    if ready_tx.send(Ok(watches.clone())).is_ok(){let _=stop_rx.recv();}
                    // This is deliberately the issuing thread. Its Arc is the
                    // last normal owner after Epoch::drop releases its copy.
                    drop(watches);
                }
                Err(error)=>{let _=ready_tx.send(Err(error));}
            }
        })?;
        loop {
            if cancel.load(Ordering::Relaxed){
                abort.store(true,Ordering::Relaxed);
                // A ready Arc may still be queued: discard it while the
                // issuing owner is alive, then close its stop channel.
                drop(ready_rx);drop(stop_tx);return Err(Error::Cancelled);
            }
            match ready_rx.recv_timeout(Duration::from_millis(10)) {
                Ok(Ok(watches))=>{
                    if cancel.load(Ordering::Relaxed){
                        drop(watches);drop(ready_rx);abort.store(true,Ordering::Relaxed);drop(stop_tx);return Err(Error::Cancelled);
                    }
                    let epoch=Epoch {watches:Some(watches),stop:Some(stop_tx)};epoch.unchanged()?;return Ok(epoch);
                }
                Ok(Err(error))=>return Err(error),
                Err(mpsc::RecvTimeoutError::Timeout)=>{},
                Err(mpsc::RecvTimeoutError::Disconnected)=>return Err(Error::invalid("source watch owner exited during setup")),
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub(super) struct Epoch;
    impl Epoch {pub(super) fn unchanged(&self)->Result<()>{Err(Error::unsupported("change epochs unavailable"))}}
    pub(super) fn arm(_:&[PathBuf],_:&AtomicBool)->Result<Epoch>{Err(Error::unsupported("change epochs unavailable"))}
}

#[cfg(all(test,windows))]
mod tests {
    use super::*;
    fn fixture_root()->PathBuf {
        // A quiet-source proof cannot share the OS Temp ancestor with other
        // applications. Preserve the owned fixture; production still revokes
        // every real ancestor notification without filtering or rearming.
        let workspace=PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let base=workspace.join(".local/test-fixtures/source-watch");std::fs::create_dir_all(&base).unwrap();
        let root=base.join(format!("epoch-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&root).unwrap();root
    }
    #[test]
    fn epoch_survives_arming_callers_exit_and_real_source_changes_still_revoke() {
        let root=fixture_root();let file=root.join("source.package");std::fs::write(&file,b"original").unwrap();
        let directory=root.clone();
        let epoch=std::thread::spawn(move ||ChangeEpoch::arm(&[directory],&AtomicBool::new(false))).join().unwrap().unwrap();
        // The original bug was ERROR_OPERATION_ABORTED as soon as this short
        // arming caller exited. No source mutation has happened here.
        std::thread::sleep(std::time::Duration::from_millis(20));
        epoch.unchanged(&AtomicBool::new(false)).expect("epoch must remain valid after arming caller exits");
        std::fs::write(&file,b"modified").unwrap();
        for _ in 0..100 {
            if let Err(error)=epoch.unchanged(&AtomicBool::new(false)) {
                let detail=error.to_string();assert!(!detail.contains("995"),"real mutation must not be an issuing-thread abort: {detail}");assert!(detail.contains("action="),"actual source notification required: {detail}");return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("real source mutation did not revoke persistent-owner epoch");
    }
    #[test]
    fn source_changes_and_restored_timestamps_revoke_armed_epoch() {
        let root=fixture_root();let file=root.join("source.package");
        std::fs::write(&file,b"original").unwrap();let time=std::fs::metadata(&file).unwrap().modified().unwrap();
        let cancel=AtomicBool::new(false);let epoch=ChangeEpoch::arm(&[root.clone()],&cancel).unwrap();
        std::fs::write(&file,b"modified").unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
        for _ in 0..100 {if epoch.unchanged(&cancel).is_err(){return;}std::thread::sleep(std::time::Duration::from_millis(1));}
        panic!("completed same-timestamp rewrite did not revoke source epoch");
    }
    #[test]
    fn new_nested_files_and_cancelled_epochs_are_refused() {
        let root=fixture_root();let nested=root.join("nested");std::fs::create_dir(&nested).unwrap();
        let cancel=AtomicBool::new(false);let epoch=ChangeEpoch::arm(&[root],&cancel).unwrap();
        assert!(matches!(epoch.unchanged(&AtomicBool::new(true)),Err(Error::Cancelled)));
        std::fs::write(nested.join("new.package"),b"new override").unwrap();
        for _ in 0..100 {if epoch.unchanged(&cancel).is_err(){return;}std::thread::sleep(std::time::Duration::from_millis(1));}
        panic!("new nested provider did not revoke source epoch");
    }
}
