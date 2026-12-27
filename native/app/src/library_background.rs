// SPDX-License-Identifier: GPL-3.0-or-later
//! Current-thread background scheduling for optional whole-library indexing.
//! Sim preparation, source UI and user input workers never enter this mode.
use std::{marker::PhantomData, rc::Rc};

pub(super) struct BackgroundWork {
    active: bool,
    // Windows background mode belongs to the issuing thread. A guard must
    // never migrate to another worker and restore that worker's priorities.
    _same_thread: PhantomData<Rc<()>>,
}
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> *mut std::ffi::c_void;
    fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
}
impl BackgroundWork {
    pub(super) fn begin() -> Result<Self, String> {
        #[cfg(windows)]
        {
            // THREAD_MODE_BACKGROUND_BEGIN lowers CPU, I/O and memory
            // scheduling together; lowering CPU priority alone is inadequate.
            // https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-setthreadpriority
            if unsafe { SetThreadPriority(GetCurrentThread(), 0x10000) } == 0 {
                return Err(format!("Browse background scheduling unavailable: {}", std::io::Error::last_os_error()));
            }
        }
        Ok(Self { active: cfg!(windows), _same_thread: PhantomData })
    }
    pub(super) fn active(&self) -> bool { self.active }
}
impl Drop for BackgroundWork {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            // THREAD_MODE_BACKGROUND_END restores the issuing worker only.
            // The worker then exits; a failure cannot affect another thread.
            unsafe { SetThreadPriority(GetCurrentThread(), 0x20000); }
        }
    }
}
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn browse_background_mode_is_scoped_to_its_issuing_worker() {
        std::thread::spawn(|| {
            let guard = BackgroundWork::begin().unwrap();
            assert!(guard.active());
            assert!(BackgroundWork::begin().is_err(), "nested entry is refused, not owned by another guard");
            drop(guard);
            let restored = BackgroundWork::begin().unwrap();
            assert!(restored.active(), "dropping the owner restored this worker's original mode");
        }).join().unwrap();
    }
}
