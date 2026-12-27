// SPDX-License-Identifier: GPL-3.0-or-later
use super::CasProducer;
use crate::{LinkError, Result};
use std::{path::Path, time::Duration};

#[cfg(windows)]
pub(super) struct DirectoryNotice(std::os::windows::io::RawHandle);

#[cfg(windows)]
pub(super) struct ProducerSignal(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        ffi::c_void,
        io,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
    };

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FindFirstChangeNotificationW(path: *const u16, subtree: i32, filter: u32)
        -> *mut c_void;
        fn FindNextChangeNotification(handle: *mut c_void) -> i32;
        fn FindCloseChangeNotification(handle: *mut c_void) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn WaitForMultipleObjects(
            count: u32,
            handles: *const *mut c_void,
            all: i32,
            milliseconds: u32,
        ) -> u32;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    }

    // The owned kernel handle can move with its sole waiting worker.
    unsafe impl Send for DirectoryNotice {}

    impl DirectoryNotice {
        pub(in crate::cas) fn open(path: &Path) -> Result<Self> {
            let path = path
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>();
            let handle = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 0, 0x19) };
            if handle.is_null() || handle as usize == usize::MAX {
                return Err(io::Error::last_os_error().into());
            }
            Ok(Self(handle))
        }

        pub(in crate::cas) fn wait(
            &mut self,
            timeout: Duration,
            pairing: &Self,
            producer: Option<&ProducerSignal>,
        ) -> Result<bool> {
            let milliseconds = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
            let mut handles = [self.0, pairing.0, std::ptr::null_mut()];
            if let Some(producer) = producer {
                handles[2] = producer.0.as_raw_handle();
            }
            let count = if producer.is_some() { 3 } else { 2 };
            let event = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, milliseconds) };
            match event {
                0 | 1 if unsafe { FindNextChangeNotification(handles[event as usize]) } != 0 => {
                    Ok(true)
                }
                2 => Err(producer_unavailable()),
                258 => Ok(false),
                _ => Err(io::Error::last_os_error().into()),
            }
        }
    }

    impl ProducerSignal {
        pub(in crate::cas) fn open(producer: CasProducer) -> Result<Self> {
            // SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION is sufficient
            // for wait and creation time. No memory or control access.
            let handle = unsafe { OpenProcess(0x0010_1000, 0, producer.pid) };
            if handle.is_null() {
                return Err(producer_unavailable());
            }
            let process = unsafe { OwnedHandle::from_raw_handle(handle) };
            let mut creation = FileTime::default();
            let mut exit = FileTime::default();
            let mut kernel = FileTime::default();
            let mut user = FileTime::default();
            let ok = unsafe {
                GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
            };
            let start = (u64::from(creation.high) << 32) | u64::from(creation.low);
            if ok == 0
                || start != producer.started_filetime
                || unsafe { WaitForSingleObject(handle, 0) } != 258
            {
                return Err(producer_unavailable());
            }
            Ok(Self(process))
        }
    }

    fn producer_unavailable() -> LinkError {
        LinkError::Stale("The paired native CAS publisher is no longer the active process".into())
    }

    impl Drop for DirectoryNotice {
        fn drop(&mut self) {
            unsafe { FindCloseChangeNotification(self.0) };
        }
    }
}

#[cfg(not(windows))]
pub(super) struct DirectoryNotice;

#[cfg(not(windows))]
pub(super) struct ProducerSignal;

#[cfg(not(windows))]
impl ProducerSignal {
    pub(super) fn open(_: CasProducer) -> Result<Self> {
        Err(LinkError::Unsupported(
            "Native CAS producer lifetime checks require Windows".into(),
        ))
    }
}

#[cfg(not(windows))]
impl DirectoryNotice {
    pub(super) fn open(_: &Path) -> Result<Self> {
        Err(LinkError::Unsupported(
            "Windows CAS directory notifications are unavailable".into(),
        ))
    }

    pub(super) fn wait(
        &mut self,
        _: Duration,
        _: &Self,
        _: Option<&ProducerSignal>,
    ) -> Result<bool> {
        Err(LinkError::Unsupported(
            "Windows CAS directory notifications are unavailable".into(),
        ))
    }
}
