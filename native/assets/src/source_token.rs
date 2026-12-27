// SPDX-License-Identifier: GPL-3.0-or-later
//! A change token for app-owned index caches, never a substitute for selected
//! resource/index hashes. Unsupported filesystems deliberately have no token.
use crate::{Error, Result};
use std::{path::{Path,PathBuf}, sync::atomic::{AtomicBool,AtomicUsize,Ordering}, time::Instant};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceToken {
    pub volume_serial: u64,
    pub file_id: [u8; 16],
    pub usn: i64,
    pub change_time: i64,
    pub size: u64,
    pub modified: u64,
    pub created: u64,
}

#[derive(Clone,Debug,Default)]
pub struct ObservationTimings {
    pub open_ms:f64, pub metadata_ms:f64, pub identity_ms:f64,
    pub basic_ms:f64, pub usn_ms:f64, pub close_ms:f64,
}
impl ObservationTimings {
    fn add(&mut self,other:&Self) {
        self.open_ms+=other.open_ms;self.metadata_ms+=other.metadata_ms;self.identity_ms+=other.identity_ms;
        self.basic_ms+=other.basic_ms;self.usn_ms+=other.usn_ms;self.close_ms+=other.close_ms;
    }
}
#[derive(Clone,Debug,Default)]
pub struct ValidationTimings {
    pub wall_ms:f64, pub workers:usize, pub observed:usize, pub sum:ObservationTimings,
}
pub fn observe(path:&Path,cancel:&AtomicBool)->Result<SourceToken> {
    observe_profiled(path,cancel).map(|(token,_)|token)
}
pub fn observe_profiled(path:&Path,cancel:&AtomicBool)->Result<(SourceToken,ObservationTimings)> {
    if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
    let mut timings=ObservationTimings::default();
    let token=platform::observe(path,&mut timings)?;Ok((token,timings))
}
/// Independent, short-lived read leases. No source handles survive the batch.
/// Every expected token is checked; any denied/changed source refuses reuse.
pub fn validate_all(sources:&[(PathBuf,SourceToken)],cancel:&AtomicBool,mut report:impl FnMut(usize,usize))->Result<ValidationTimings> {
    let start=Instant::now();
    if cancel.load(Ordering::Relaxed) { return Err(Error::Cancelled); }
    let workers=std::thread::available_parallelism().map_or(1,usize::from).min(8).min(sources.len().max(1));
    let next=AtomicUsize::new(0);let abort=AtomicBool::new(false);
    let mut stats=ValidationTimings {workers,..Default::default()};
    let mut failure=None;
    std::thread::scope(|scope| {
        let (tx,rx)=std::sync::mpsc::channel();let mut handles=Vec::new();
        for worker in 0..workers {
            let sender=tx.clone();let next=&next;let abort=&abort;
            match std::thread::Builder::new().name(format!("source-token-{worker}")).spawn_scoped(scope,move || {
                loop {
                    if abort.load(Ordering::Relaxed)||cancel.load(Ordering::Relaxed) {break;}
                    let index=next.fetch_add(1,Ordering::Relaxed);let Some((path,expected))=sources.get(index) else {break;};
                    let result=observe_profiled(path,cancel).and_then(|(actual,timing)|if actual==*expected {Ok(timing)}else{Err(Error::Changed)});
                    if result.is_err() {abort.store(true,Ordering::Relaxed);}
                    if sender.send(result).is_err() {break;}
                }
            }) {
                Ok(handle)=>handles.push(handle),
                Err(error)=>{abort.store(true,Ordering::Relaxed);failure=Some(Error::Io(error));break;}
            }
        }
        drop(tx);
        for result in rx {
            match result {Ok(timing)=>{stats.observed+=1;stats.sum.add(&timing);report(stats.observed,sources.len());},Err(error)=>{failure.get_or_insert(error);}}
        }
        for handle in handles {if handle.join().is_err(){failure.get_or_insert_with(||Error::invalid("source token worker failed"));}}
    });
    if cancel.load(Ordering::Relaxed) {return Err(Error::Cancelled);}
    if let Some(error)=failure {return Err(error);}
    if stats.observed!=sources.len(){return Err(Error::invalid("source token validation was incomplete"));}
    stats.wall_ms=start.elapsed().as_secs_f64()*1000.;Ok(stats)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{fs::OpenOptions, os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle}};
    use std::ffi::c_void;

    #[repr(C)]
    struct FileId { volume: u64, id: [u8; 16] }
    #[repr(C)]
    struct Basic { created: i64, accessed: i64, modified: i64, changed: i64, attributes: u32 }
    #[link(name="kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(handle: *mut c_void, code: u32, input: *const c_void, input_size: u32,
            output: *mut c_void, output_size: u32, returned: *mut u32, overlapped: *mut c_void) -> i32;
        fn GetFileInformationByHandleEx(handle: *mut c_void, class: i32, output: *mut c_void, size: u32) -> i32;
    }
    pub(super) fn observe(path: &Path,timings:&mut ObservationTimings) -> Result<SourceToken> {
        // A short read lease excludes existing writers/deleters. Merely
        // FILE_READ_ATTRIBUTES does not participate in Windows sharing checks.
        // Otherwise multiple writes during one open writer can share a USN.
        // Never hold this handle across editing, and never retry a denied call.
        let start=Instant::now();
        let file = OpenOptions::new().access_mode(0x0000_0081).share_mode(1)
            .custom_flags(0x0020_0000).open(path)?;
        timings.open_ms=start.elapsed().as_secs_f64()*1000.;
        let start=Instant::now();
        let metadata = file.metadata()?;
        timings.metadata_ms=start.elapsed().as_secs_f64()*1000.;
        if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
            return Err(Error::unsupported("source token requires a regular non-reparse file"));
        }
        let handle = file.as_raw_handle();
        let mut id = FileId { volume: 0, id: [0; 16] };
        let mut basic = Basic { created: 0, accessed: 0, modified: 0, changed: 0, attributes: 0 };
        let mut output = [0u8; 4096];
        let input = [2u16, 3u16];
        let mut returned = 0u32;
        // All buffers remain live and correctly sized for these synchronous
        // Win32 calls; the handle is owned by `file` throughout.
        unsafe {
            let start=Instant::now();
            if GetFileInformationByHandleEx(handle,18,(&mut id as *mut FileId).cast(),std::mem::size_of::<FileId>() as u32)==0 {return Err(std::io::Error::last_os_error().into());}
            timings.identity_ms=start.elapsed().as_secs_f64()*1000.;
            let start=Instant::now();
            if GetFileInformationByHandleEx(handle,0,(&mut basic as *mut Basic).cast(),std::mem::size_of::<Basic>() as u32)==0 {return Err(std::io::Error::last_os_error().into());}
            timings.basic_ms=start.elapsed().as_secs_f64()*1000.;
            let start=Instant::now();
            if DeviceIoControl(handle,0x0009_00eb,input.as_ptr().cast(),4,output.as_mut_ptr().cast(),output.len() as u32,&mut returned,std::ptr::null_mut())==0 {
                let error=std::io::Error::last_os_error();
                if matches!(error.raw_os_error(),Some(1|50)) {return Err(Error::unsupported(format!("source filesystem has no file USN query: {error}")));}
                return Err(error.into());
            }
            timings.usn_ms=start.elapsed().as_secs_f64()*1000.;
        }
        let bytes = &output[..returned as usize];
        if bytes.len() < 8 { return Err(Error::invalid("truncated file USN record")); }
        let declared = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        let version = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
        let (id_size, usn_at, minimum) = match version {
            2 => (8, 24, 60), 3 => (16, 40, 76),
            _ => return Err(Error::unsupported(format!("file USN version {version}"))),
        };
        if declared < minimum || declared > bytes.len() { return Err(Error::invalid("file USN extent")); }
        if bytes[8..8+id_size] != id.id[..id_size] {
            return Err(Error::Changed);
        }
        let usn = i64::from_le_bytes(bytes[usn_at..usn_at+8].try_into().unwrap());
        if usn <= 0 { return Err(Error::unsupported("source has no positive journal change token")); }
        let start=Instant::now();drop(file);timings.close_ms=start.elapsed().as_secs_f64()*1000.;
        Ok(SourceToken { volume_serial: id.volume, file_id: id.id, usn,
            change_time: basic.changed, size: metadata.file_size(),
            modified: metadata.last_write_time(), created: metadata.creation_time() })
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub(super) fn observe(_: &Path,_:&mut ObservationTimings) -> Result<SourceToken> {
        Err(Error::unsupported("persistent source change tokens are unavailable on this platform"))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{fs, fs::FileTimes};
    #[test]
    fn detects_same_size_same_timestamp_rewrite_and_replace() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source.package");
        fs::write(&path, b"original bytes").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let cancel = AtomicBool::new(false);
        let before = observe(&path, &cancel).unwrap();
        fs::write(&path, b"modified bytes").unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
        let after = observe(&path, &cancel).unwrap();
        assert_eq!(before.file_id, after.file_id);
        assert_eq!(before.size, after.size);
        assert_eq!(before.modified, after.modified);
        assert_ne!(before, after);
        let replacement = temp.path().join("replacement");
        fs::write(&replacement, b"modified bytes").unwrap();
        fs::rename(&path, temp.path().join("preserved")).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_ne!(after.file_id, observe(&path, &cancel).unwrap().file_id);
    }
    #[test]
    fn token_lease_refuses_existing_writer_and_cancellation() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        let writer = fs::File::options().write(true).open(temp.path()).unwrap();
        assert!(observe(temp.path(), &AtomicBool::new(false)).is_err());
        drop(writer);
        assert!(matches!(observe(temp.path(), &AtomicBool::new(true)), Err(Error::Cancelled)));
    }
    #[test]
    fn bounded_parallel_validation_preserves_every_token_failure_and_cancellation() {
        let dir=tempfile::tempdir().unwrap();let cancel=AtomicBool::new(false);
        let sources=(0..128).map(|i|{
            let path=dir.path().join(format!("{i}.package"));fs::write(&path,b"fixture data").unwrap();
            path
        }).collect::<Vec<_>>();
        // Observe only after the complete fixture is written. Interleaving file
        // creation with validation can sample pending file-system bookkeeping.
        let sources=sources.into_iter().map(|path| {
            let token=observe(&path,&cancel).unwrap(); (path,token)
        }).collect::<Vec<_>>();
        let mut progress=0;
        let stats=validate_all(&sources,&cancel,|done,total|{assert_eq!(total,128);assert_eq!(done,progress+1);progress=done;}).unwrap();
        assert_eq!(stats.observed,128);assert!(stats.workers<=8);
        let writer=fs::File::options().write(true).open(&sources[50].0).unwrap();
        assert!(validate_all(&sources,&cancel,|_,_|{}).is_err());drop(writer);
        validate_all(&sources,&cancel,|_,_|{}).unwrap();
        assert!(matches!(validate_all(&sources,&cancel,|done,_|{if done==1{cancel.store(true,Ordering::Relaxed);}}),Err(Error::Cancelled)));
        cancel.store(false,Ordering::Relaxed);validate_all(&sources,&cancel,|_,_|{}).unwrap();
        let time=fs::metadata(&sources[70].0).unwrap().modified().unwrap();
        fs::write(&sources[70].0,b"changed data").unwrap();
        fs::File::options().write(true).open(&sources[70].0).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
        assert!(matches!(validate_all(&sources,&cancel,|_,_|{}),Err(Error::Changed)));
    }
}
