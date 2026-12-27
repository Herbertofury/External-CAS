// SPDX-License-Identifier: GPL-3.0-or-later
//! Opt-in local subscriber to Apex's game-owned preview viewport.
//! The worker only reads the authenticated preview pipe after its versioned HELLO.
use crate::{
    Digest32, LinkError, Result,
    live::{parse_hex, to_hex},
    owner::{ApexStatus, OwnerBinding, OwnerClient, OwnerState},
    protocol::new_nonce,
};
use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const HEADER_BYTES: usize = 40;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);
const FRAME_DRAIN: Duration = Duration::from_millis(250);
// The game still has a 3 s pipe HELLO once connected. In the CAS room the
// initial owner can spend >6 s independently checking the deployed image.
const OWNER_TIMEOUT: Duration = Duration::from_secs(20);

/// Caller-selected, verified private Apex binding and explicit short lease.
#[derive(Clone)]
pub struct PreviewBinding {
    pub owner: OwnerBinding,
    pub game_pid: u32,
    pub lease_ms: u32,
    pub max_fps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewFormat {
    Bgra8,
    Rgba8,
}

/// Tightly packed top-down four-byte pixels.
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PreviewFormat,
    pub sequence: u64,
    pub tick_ms: u64,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewState {
    Starting,
    WaitingForFrame,
    Streaming,
    LeaseExpired,
    Closed,
    Ended,
    Failed(String),
}

/// The marked owner, script and local configuration that authorized this view.
/// A fresh invitation never makes a different owner eligible for continuation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewOwner {
    pid: u32,
    config: Digest32,
    script: Digest32,
}

impl PreviewOwner {
    pub fn verify(binding: &OwnerBinding, timeout: Duration, stopped: &AtomicBool) -> Result<Self> {
        if stopped.load(Ordering::Acquire) {
            return Err(LinkError::Cancelled);
        }
        let mut owner = OwnerClient::start(binding, timeout).map_err(|_| {
            LinkError::Unsupported("The bound Apex owner CLI was unavailable for preview".into())
        })?;
        if stopped.load(Ordering::Acquire) {
            return Err(LinkError::Cancelled);
        }
        let identity = Self::observe(binding, &mut owner)?;
        if stopped.load(Ordering::Acquire) {
            return Err(LinkError::Cancelled);
        }
        Ok(identity)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn observe(binding: &OwnerBinding, owner: &mut OwnerClient) -> Result<Self> {
        let status = owner.apex_status().map_err(|_| LinkError::Authentication)?;
        let body = status
            .result
            .filter(|_| status.ok && status.state == OwnerState::Completed)
            .ok_or(LinkError::Authentication)?;
        Self::from_status(binding.config_sha256(), body)
    }

    fn from_status(config: Digest32, body: ApexStatus) -> Result<Self> {
        if !body.isolated || !body.script_connected || body.state != "connected" {
            return Err(LinkError::Authentication);
        }
        let pid = body
            .pid
            .filter(|pid| *pid != 0 && *pid != std::process::id())
            .ok_or(LinkError::Authentication)?;
        let script = parse_hex::<32>(
            body.script_sha256
                .as_deref()
                .ok_or(LinkError::Authentication)?,
        )
        .map_err(|_| LinkError::Authentication)?;
        if script == [0; 32] {
            return Err(LinkError::Authentication);
        }
        Ok(Self {
            pid,
            config,
            script,
        })
    }

    fn matches(&self, actual: &Self) -> Result<()> {
        if self != actual {
            return Err(LinkError::Stale(
                "The marked Apex profile, game process, or script changed".into(),
            ));
        }
        Ok(())
    }
}

struct Snapshot {
    state: PreviewState,
    frame: Option<Arc<PreviewFrame>>,
}

struct Shared {
    closed: AtomicBool,
    connected: AtomicBool,
    stop: platform::StopEvent,
    latest: Mutex<Snapshot>,
}

/// One authorized subscription with no automatic re-arm or reconnect.
/// Dropping it or calling shutdown signals its worker without blocking the UI.
pub struct PreviewSubscription {
    shared: Arc<Shared>,
    verified_owner: Option<PreviewOwner>,
}

impl PreviewSubscription {
    pub fn start(binding: PreviewBinding, repaint: impl Fn() + Send + 'static) -> Result<Self> {
        Self::begin(binding, None, false, repaint)
    }

    pub fn start_verified(
        binding: PreviewBinding,
        owner: PreviewOwner,
        repaint: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        Self::begin(binding, Some(owner), false, repaint)
    }

    /// Start the next distinct invitation only in the caller's still-visible
    /// view after the previous authenticated subscription reported LeaseExpired.
    pub fn renew(
        self,
        binding: PreviewBinding,
        repaint: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        if self.status() != PreviewState::LeaseExpired {
            return Err(LinkError::Stale(
                "Only a cleanly expired viewport lease can be renewed".into(),
            ));
        }
        let owner = self
            .verified_owner
            .clone()
            .ok_or(LinkError::Authentication)?;
        self.shutdown();
        Self::begin(binding, Some(owner), true, repaint)
    }

    fn begin(
        binding: PreviewBinding,
        expected: Option<PreviewOwner>,
        renewal: bool,
        repaint: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        validate_lease(binding.game_pid, binding.lease_ms, binding.max_fps)?;
        if expected.as_ref().is_some_and(|scope| {
            scope.pid != binding.game_pid || scope.config != binding.owner.config_sha256()
        }) {
            return Err(LinkError::Authentication);
        }
        let nonce = new_nonce()?;
        if nonce == [0; 16] {
            return Err(LinkError::Authentication);
        }
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            stop: platform::StopEvent::new()?,
            latest: Mutex::new(Snapshot {
                state: PreviewState::Starting,
                frame: None,
            }),
        });
        let worker = shared.clone();
        let verified_owner = expected.clone();
        thread::Builder::new()
            .name("apex-preview-reader".into())
            .spawn(move || {
                let outcome = run(binding, expected, renewal, &worker, nonce, &repaint);
                if !worker.closed.load(Ordering::Acquire) {
                    let state = match outcome {
                        Ok(LeaseEnd::Expired) => PreviewState::LeaseExpired,
                        Ok(LeaseEnd::Closed) => PreviewState::Ended,
                        Err(LinkError::Io(error))
                            if matches!(
                                error.kind(),
                                io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
                            ) =>
                        {
                            PreviewState::Ended
                        }
                        Err(error) => PreviewState::Failed(error.to_string()),
                    };
                    worker.publish(state, None, &repaint);
                }
            })?;
        Ok(Self {
            shared,
            verified_owner,
        })
    }

    pub fn latest_frame(&self) -> Option<Arc<PreviewFrame>> {
        self.shared
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .frame
            .clone()
    }

    pub fn status(&self) -> PreviewState {
        self.shared
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .state
            .clone()
    }

    pub fn shutdown(&self) {
        if !self.shared.closed.swap(true, Ordering::AcqRel) {
            self.shared.stop.signal();
            let mut current = self
                .shared
                .latest
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            current.state = PreviewState::Closed;
            current.frame = None;
        }
    }
}

impl Drop for PreviewSubscription {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Shared {
    fn publish(&self, state: PreviewState, frame: Option<PreviewFrame>, repaint: &impl Fn()) {
        {
            let mut current = self
                .latest
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            current.state = state;
            current.frame = frame.map(Arc::new);
        }
        repaint();
    }
}

pub(crate) fn validate_lease(pid: u32, lease_ms: u32, max_fps: u32) -> Result<()> {
    if pid == 0 || !(1_000..=120_000).contains(&lease_ms) || !(1..=8).contains(&max_fps) {
        return Err(LinkError::Invalid(
            "Game preview requires an exact PID, a 1–120 second lease, and 1–8 FPS".into(),
        ));
    }
    Ok(())
}

fn run(
    binding: PreviewBinding,
    expected: Option<PreviewOwner>,
    renewal: bool,
    shared: &Shared,
    nonce: [u8; 16],
    repaint: &impl Fn(),
) -> Result<LeaseEnd> {
    if shared.closed.load(Ordering::Acquire) {
        return Ok(LeaseEnd::Closed);
    }
    let mut owner = OwnerClient::start(&binding.owner, OWNER_TIMEOUT).map_err(|_| {
        LinkError::Unsupported("The bound Apex owner CLI was unavailable for preview".into())
    })?;
    if shared.closed.load(Ordering::Acquire) {
        return Ok(LeaseEnd::Closed);
    }
    let actual = PreviewOwner::observe(&binding.owner, &mut owner)?;
    if actual.pid != binding.game_pid {
        return Err(LinkError::Authentication);
    }
    if let Some(expected) = expected {
        expected.matches(&actual)?;
    }
    if shared.closed.load(Ordering::Acquire) {
        return Ok(LeaseEnd::Closed);
    }
    if renewal {
        // A single query after the prior pipe has dropped. A busy or foreign
        // lease is terminal, not a reason to poll, disarm it, or retry Arm.
        let status = owner
            .game_preview_status(binding.game_pid)
            .map_err(|_| LinkError::Authentication)?;
        if !status.ok
            || !status
                .result
                .is_some_and(|lease| !lease.armed && !lease.streaming)
        {
            return Err(LinkError::Stale(
                "The prior viewport lease has not been released".into(),
            ));
        }
    }
    if shared.closed.load(Ordering::Acquire) {
        return Ok(LeaseEnd::Closed);
    }
    let invitation = to_hex(&nonce);
    let expiry = Instant::now() + Duration::from_millis(u64::from(binding.lease_ms));
    let arm = owner.game_preview_arm(
        binding.game_pid,
        std::process::id(),
        &invitation,
        binding.lease_ms,
        binding.max_fps,
    );
    let outcome = match arm {
        Ok(receipt) if receipt.ok => {
            if shared.closed.load(Ordering::Acquire) {
                Ok(LeaseEnd::Closed)
            } else {
                shared.publish(PreviewState::WaitingForFrame, None, repaint);
                frames(binding.game_pid, nonce, expiry, shared, repaint)
            }
        }
        Ok(reply) => {
            return Err(LinkError::Unsupported(reply.error.unwrap_or_else(|| {
                "The current Apex session did not authorize this preview.".into()
            })));
        }
        Err(error) => {
            return Err(LinkError::Unsupported(format!(
                "Preview request failed. {error}"
            )));
        }
    };
    // Disconnect closes the native streaming lease. Only an unconnected
    // invitation needs an explicit withdrawal. This avoids issuing a new
    // write while the application is terminating.
    if !shared.connected.load(Ordering::Acquire) {
        let _ = owner.game_preview_disarm(binding.game_pid, &invitation);
    }
    outcome
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaseEnd {
    Expired,
    Closed,
}

fn reached_boundary(cancelled: bool, completed_frame: bool) -> Result<LeaseEnd> {
    if cancelled {
        Ok(LeaseEnd::Closed)
    } else if completed_frame {
        Ok(LeaseEnd::Expired)
    } else {
        Err(LinkError::Stale(
            "The game viewport expired without a complete frame".into(),
        ))
    }
}

fn hello(nonce: [u8; 16]) -> [u8; 24] {
    let mut bytes = [0; 24];
    bytes[..4].copy_from_slice(b"AXPV");
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    bytes[8..].copy_from_slice(&nonce);
    bytes
}

struct Header {
    width: u32,
    height: u32,
    stride: u32,
    bytes: usize,
    format: PreviewFormat,
    sequence: u64,
    tick_ms: u64,
}

#[cfg(test)]
fn fixture_header(
    format: u32,
    width: u32,
    height: u32,
    stride: u32,
    len: u32,
    sequence: u64,
) -> [u8; HEADER_BYTES] {
    let mut raw = [0; HEADER_BYTES];
    raw[..4].copy_from_slice(b"AXF1");
    for (index, field) in [width, height, stride, len, format].into_iter().enumerate() {
        let start = 4 + index * 4;
        raw[start..start + 4].copy_from_slice(&field.to_le_bytes());
    }
    raw[24..32].copy_from_slice(&sequence.to_le_bytes());
    raw[32..].copy_from_slice(&51u64.to_le_bytes());
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_exact_viewport_extents_formats_and_forward_sequences() {
        let raw = fixture_header(87, 1920, 1080, 7680, 8294400, 1);
        let header = Header::read(&raw, None).unwrap();
        assert_eq!(header.format, PreviewFormat::Bgra8);
        assert_eq!(header.bytes, 8294400);
        assert_eq!(
            Header::read(&fixture_header(28, 1, 1, 4, 4, 2), Some((1, 51)))
                .unwrap()
                .format,
            PreviewFormat::Rgba8
        );
        assert!(matches!(
            Header::read(&raw, Some((1, 51))),
            Err(LinkError::Replay)
        ));
        assert!(matches!(
            Header::read(&raw, Some((0, 52))),
            Err(LinkError::Replay)
        ));
        assert!(Header::read(&fixture_header(87, u32::MAX, 2, 4, 8, 1), None).is_err());
        assert!(Header::read(&fixture_header(87, 8, 4, 33, 132, 1), None).is_err());
        assert!(Header::read(&fixture_header(87, 4096, 4096, 16384, 67108864, 1), None).is_err());
        assert!(Header::read(&fixture_header(86, 1, 1, 4, 4, 1), None).is_err());
    }

    #[test]
    fn emits_exact_local_hello_without_text_credentials() {
        let nonce = [7; 16];
        let frame = hello(nonce);
        assert_eq!(&frame[..8], b"AXPV\x01\0\0\0");
        assert_eq!(&frame[8..], &nonce);
        assert!(validate_lease(9, 120_000, 8).is_ok());
        assert!(validate_lease(9, 120_001, 8).is_err());
        assert!(validate_lease(9, 999, 8).is_err());
        assert!(validate_lease(9, 20_000, 9).is_err());
    }

    #[test]
    fn only_a_completed_view_can_expire_into_a_renewable_boundary() {
        assert_eq!(reached_boundary(false, true).unwrap(), LeaseEnd::Expired);
        assert_eq!(reached_boundary(true, true).unwrap(), LeaseEnd::Closed);
        assert_eq!(reached_boundary(true, false).unwrap(), LeaseEnd::Closed);
        assert!(reached_boundary(false, false).is_err());
    }

    #[test]
    fn renewal_requires_the_same_marked_configuration_pid_and_script() {
        let status = || ApexStatus {
            isolated: true,
            script_connected: true,
            state: "connected".into(),
            pid: Some(std::process::id().wrapping_add(1)),
            script_sha256: Some("ab".repeat(32)),
            owner_ready: true,
            event_loop_ready: true,
            build: None,
        };
        let original = PreviewOwner::from_status([1; 32], status()).unwrap();
        assert!(
            original
                .matches(&PreviewOwner::from_status([1; 32], status()).unwrap())
                .is_ok()
        );
        assert!(
            original
                .matches(&PreviewOwner::from_status([2; 32], status()).unwrap())
                .is_err()
        );
        for replaced in [
            ApexStatus {
                pid: Some(original.pid().wrapping_add(1)),
                ..status()
            },
            ApexStatus {
                script_sha256: Some("ac".repeat(32)),
                ..status()
            },
        ] {
            assert!(
                original
                    .matches(&PreviewOwner::from_status([1; 32], replaced).unwrap())
                    .is_err()
            );
        }
        assert!(
            PreviewOwner::from_status(
                [1; 32],
                ApexStatus {
                    isolated: false,
                    ..status()
                }
            )
            .is_err()
        );
        assert!(
            PreviewOwner::from_status(
                [1; 32],
                ApexStatus {
                    script_connected: false,
                    ..status()
                }
            )
            .is_err()
        );
    }
}

impl Header {
    fn read(raw: &[u8; HEADER_BYTES], last: Option<(u64, u64)>) -> Result<Self> {
        if &raw[..4] != b"AXF1" {
            return Err(LinkError::Authentication);
        }
        let le32 = |offset| u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap());
        let le64 = |offset| u64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap());
        let (width, height, stride, bytes) = (le32(4), le32(8), le32(12), le32(16) as usize);
        let tight = width
            .checked_mul(4)
            .filter(|size| *size == stride && *size != 0);
        if height == 0
            || tight.and_then(|stride| (stride as usize).checked_mul(height as usize))
                != Some(bytes)
            || bytes > MAX_FRAME_BYTES
        {
            return Err(LinkError::Budget(
                "Apex viewport frame dimensions or payload".into(),
            ));
        }
        let format = match le32(20) {
            87 => PreviewFormat::Bgra8,
            28 => PreviewFormat::Rgba8,
            _ => return Err(LinkError::Unsupported("Apex viewport pixel format".into())),
        };
        let (sequence, tick_ms) = (le64(24), le64(32));
        if sequence == 0 || last.is_some_and(|(prior, tick)| sequence <= prior || tick_ms < tick) {
            return Err(LinkError::Replay);
        }
        Ok(Self {
            width,
            height,
            stride,
            bytes,
            format,
            sequence,
            tick_ms,
        })
    }
}

fn frames(
    pid: u32,
    nonce: [u8; 16],
    expiry: Instant,
    shared: &Shared,
    repaint: &impl Fn(),
) -> Result<LeaseEnd> {
    let handshake = expiry.min(Instant::now() + HANDSHAKE_TIMEOUT);
    let mut pipe = platform::Pipe::connect(pid, nonce, handshake, &shared.stop)?;
    pipe.write_all(&hello(nonce), handshake, &shared.stop)?;
    let mut previous = None;
    let mut raw = [0; HEADER_BYTES];
    // Stop starting frames shortly before the local deadline so already
    // accepted payloads get a bounded drain window before the lease closes.
    let boundary = expiry.checked_sub(FRAME_DRAIN).unwrap_or(expiry);
    while !shared.closed.load(Ordering::Acquire) && Instant::now() < boundary {
        if !pipe.read_header(&mut raw, boundary, &shared.stop)? {
            break;
        }
        let header = Header::read(&raw, previous)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(header.bytes)
            .map_err(|_| LinkError::Budget("Apex viewport frame memory".into()))?;
        pixels.resize(header.bytes, 0);
        pipe.read_exact(&mut pixels, expiry, &shared.stop)?;
        shared.connected.store(true, Ordering::Release);
        previous = Some((header.sequence, header.tick_ms));
        shared.publish(
            PreviewState::Streaming,
            Some(PreviewFrame {
                width: header.width,
                height: header.height,
                stride: header.stride,
                format: header.format,
                sequence: header.sequence,
                tick_ms: header.tick_ms,
                pixels,
            }),
            repaint,
        );
    }
    reached_boundary(shared.closed.load(Ordering::Acquire), previous.is_some())
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub(super) struct StopEvent;
    pub(super) struct Pipe;

    impl StopEvent {
        pub(super) fn new() -> Result<Self> {
            Err(unsupported())
        }
        pub(super) fn signal(&self) {}
    }
    impl Pipe {
        pub(super) fn connect(_: u32, _: [u8; 16], _: Instant, _: &StopEvent) -> Result<Self> {
            Err(unsupported())
        }
        pub(super) fn write_all(&mut self, _: &[u8], _: Instant, _: &StopEvent) -> Result<()> {
            Err(unsupported())
        }
        pub(super) fn read_exact(&mut self, _: &mut [u8], _: Instant, _: &StopEvent) -> Result<()> {
            Err(unsupported())
        }
        pub(super) fn read_header(
            &mut self,
            _: &mut [u8; HEADER_BYTES],
            _: Instant,
            _: &StopEvent,
        ) -> Result<bool> {
            Err(unsupported())
        }
    }
    fn unsupported() -> LinkError {
        LinkError::Unsupported("Apex preview requires Windows named pipes".into())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        ffi::c_void,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::{null, null_mut},
    };

    type Handle = *mut c_void;
    const ERROR_IO_PENDING: i32 = 997;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    const WAIT_TIMEOUT: u32 = 258;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: Handle,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual: i32,
            initial: i32,
            name: *const u16,
        ) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn ResetEvent(event: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn WaitForMultipleObjects(count: u32, handles: *const Handle, all: i32, millis: u32)
        -> u32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            attributes: *const c_void,
            create: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn GetNamedPipeServerProcessId(pipe: Handle, pid: *mut u32) -> i32;
        fn ReadFile(
            pipe: Handle,
            data: *mut u8,
            size: u32,
            count: *mut u32,
            operation: *mut Overlapped,
        ) -> i32;
        fn WriteFile(
            pipe: Handle,
            data: *const u8,
            size: u32,
            count: *mut u32,
            operation: *mut Overlapped,
        ) -> i32;
        fn CancelIoEx(pipe: Handle, operation: *mut Overlapped) -> i32;
        fn GetOverlappedResult(
            pipe: Handle,
            operation: *mut Overlapped,
            count: *mut u32,
            wait: i32,
        ) -> i32;
    }

    fn owned(raw: Handle) -> io::Result<OwnedHandle> {
        if raw.is_null() || raw as usize == usize::MAX {
            return Err(io::Error::last_os_error());
        }
        // The creating Windows API transfers ownership on success.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    fn event() -> io::Result<OwnedHandle> {
        owned(unsafe { CreateEventW(null(), 1, 0, null()) })
    }

    fn remaining(deadline: Instant) -> Result<u32> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timeout());
        }
        Ok(left
            .as_nanos()
            .div_ceil(1_000_000)
            .min(u32::MAX as u128 - 1) as u32)
    }

    fn timeout() -> LinkError {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Apex viewport pipe deadline elapsed",
        )
        .into()
    }

    pub(super) struct StopEvent(OwnedHandle);

    impl StopEvent {
        pub(super) fn new() -> Result<Self> {
            Ok(Self(event()?))
        }

        pub(super) fn signal(&self) {
            unsafe { SetEvent(self.0.as_raw_handle()) };
        }

        fn wait(&self, millis: u32) -> Result<()> {
            match unsafe { WaitForSingleObject(self.0.as_raw_handle(), millis) } {
                0 => Err(LinkError::Cancelled),
                WAIT_TIMEOUT => Ok(()),
                _ => Err(io::Error::last_os_error().into()),
            }
        }
    }

    pub(super) struct Pipe {
        file: OwnedHandle,
        ready: OwnedHandle,
    }

    impl Pipe {
        pub(super) fn connect(
            pid: u32,
            nonce: [u8; 16],
            deadline: Instant,
            stop: &StopEvent,
        ) -> Result<Self> {
            let path = format!(r"\\.\pipe\ApexPreview-{pid}-{}", to_hex(&nonce));
            let wide = path.encode_utf16().chain([0]).collect::<Vec<_>>();
            loop {
                stop.wait(0)?;
                let left = remaining(deadline)?;
                let file = match owned(unsafe {
                    CreateFileW(
                        wide.as_ptr(),
                        0xc000_0000,
                        0,
                        null(),
                        3,
                        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                        null_mut(),
                    )
                }) {
                    Ok(file) => file,
                    Err(error)
                        if matches!(
                            error.raw_os_error(),
                            Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
                        ) =>
                    {
                        // The lease can be acknowledged before its endpoint is created.
                        // Retry this initial open only, within the cancellation event/deadline.
                        stop.wait(left.min(50))?;
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                let mut observed = 0;
                if unsafe { GetNamedPipeServerProcessId(file.as_raw_handle(), &mut observed) } == 0
                    || observed != pid
                {
                    return Err(LinkError::Authentication);
                }
                return Ok(Self {
                    file,
                    ready: event()?,
                });
            }
        }

        fn transfer(
            &mut self,
            deadline: Instant,
            stop: &StopEvent,
            invoke: impl FnOnce(Handle, *mut Overlapped) -> i32,
        ) -> Result<usize> {
            stop.wait(0)?;
            remaining(deadline)?;
            let ready = self.ready.as_raw_handle();
            if unsafe { ResetEvent(ready) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            let mut operation = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                event: ready,
            };
            let pipe = self.file.as_raw_handle();
            // Both operation and the given buffer stay alive on this frame until
            // GetOverlappedResult confirms completion, including cancellation.
            if invoke(pipe, &mut operation) == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_IO_PENDING) {
                    return Err(error.into());
                }
                let handles = [stop.0.as_raw_handle(), ready];
                let wait = remaining(deadline)
                    .map(|left| unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, left) });
                let outcome = match wait {
                    Ok(1) => None,
                    Ok(0) => Some(LinkError::Cancelled),
                    Ok(WAIT_TIMEOUT) => Some(timeout()),
                    Ok(_) => Some(io::Error::last_os_error().into()),
                    Err(error) => Some(error),
                };
                if let Some(error) = outcome {
                    let mut transferred = 0;
                    unsafe {
                        CancelIoEx(pipe, &mut operation);
                        GetOverlappedResult(pipe, &mut operation, &mut transferred, 1);
                    }
                    return Err(error);
                }
            }
            let mut transferred = 0;
            if unsafe { GetOverlappedResult(pipe, &mut operation, &mut transferred, 0) } == 0 {
                return Err(io::Error::last_os_error().into());
            }
            if transferred == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Apex viewport pipe closed",
                )
                .into());
            }
            Ok(transferred as usize)
        }

        pub(super) fn write_all(
            &mut self,
            mut source: &[u8],
            deadline: Instant,
            stop: &StopEvent,
        ) -> Result<()> {
            while !source.is_empty() {
                let transferred = self.transfer(deadline, stop, |pipe, operation| unsafe {
                    WriteFile(
                        pipe,
                        source.as_ptr(),
                        source.len() as u32,
                        null_mut(),
                        operation,
                    )
                })?;
                source = &source[transferred..];
            }
            Ok(())
        }

        pub(super) fn read_exact(
            &mut self,
            target: &mut [u8],
            deadline: Instant,
            stop: &StopEvent,
        ) -> Result<()> {
            self.fill(target, deadline, stop, false).map(|_| ())
        }

        pub(super) fn read_header(
            &mut self,
            target: &mut [u8; HEADER_BYTES],
            deadline: Instant,
            stop: &StopEvent,
        ) -> Result<bool> {
            self.fill(target, deadline, stop, true)
        }

        fn fill(
            &mut self,
            mut target: &mut [u8],
            deadline: Instant,
            stop: &StopEvent,
            header: bool,
        ) -> Result<bool> {
            let mut untouched = true;
            while !target.is_empty() {
                let read = self.transfer(deadline, stop, |pipe, operation| unsafe {
                    ReadFile(
                        pipe,
                        target.as_mut_ptr(),
                        target.len() as u32,
                        null_mut(),
                        operation,
                    )
                });
                let transferred = match read {
                    Err(LinkError::Io(error))
                        if header && untouched && error.kind() == io::ErrorKind::TimedOut =>
                    {
                        return Ok(false);
                    }
                    result => result?,
                };
                untouched = false;
                target = &mut target[transferred..];
            }
            Ok(true)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateNamedPipeW(
                name: *const u16,
                open_mode: u32,
                pipe_mode: u32,
                instances: u32,
                out_size: u32,
                in_size: u32,
                timeout: u32,
                attributes: *const c_void,
            ) -> Handle;
            fn ConnectNamedPipe(pipe: Handle, operation: *mut Overlapped) -> i32;
            fn SetLastError(error: u32);
        }

        fn fixture(pid: u32, nonce: [u8; 16]) -> OwnedHandle {
            let name = format!(r"\\.\pipe\ApexPreview-{pid}-{}", to_hex(&nonce));
            let wide = name.encode_utf16().chain([0]).collect::<Vec<_>>();
            owned(unsafe { CreateNamedPipeW(wide.as_ptr(), 3, 0, 1, 4096, 4096, 0, null()) })
                .unwrap()
        }

        #[test]
        fn verifies_real_local_pipe_owner_before_hello() {
            let false_pid = std::process::id().checked_add(1).unwrap();
            let nonce = new_nonce().unwrap();
            let _server = fixture(false_pid, nonce);
            let stop = StopEvent::new().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            assert!(matches!(
                Pipe::connect(false_pid, nonce, deadline, &stop),
                Err(LinkError::Authentication)
            ));
        }

        #[test]
        fn streams_one_synthetic_frame_and_cancels_pending_overlapped_read() {
            let pid = std::process::id();
            let nonce = new_nonce().unwrap();
            let server = fixture(pid, nonce);
            let stop = Arc::new(StopEvent::new().unwrap());
            let (shutdown, keep_open) = mpsc::channel::<()>();
            let remote = thread::spawn(move || {
                let pipe = server.as_raw_handle();
                let connected = unsafe { ConnectNamedPipe(pipe, null_mut()) };
                assert!(connected != 0 || io::Error::last_os_error().raw_os_error() == Some(535));
                let mut received = [0; 24];
                let mut count = 0;
                assert_ne!(
                    unsafe { ReadFile(pipe, received.as_mut_ptr(), 24, &mut count, null_mut()) },
                    0
                );
                assert_eq!(count, 24);
                assert_eq!(received, hello(nonce));
                let header = fixture_header(28, 2, 1, 8, 8, 5);
                for payload in [&header[..7], &header[7..], b"abcdefgh"] {
                    assert_ne!(
                        unsafe {
                            WriteFile(
                                pipe,
                                payload.as_ptr(),
                                payload.len() as u32,
                                &mut count,
                                null_mut(),
                            )
                        },
                        0
                    );
                    assert_eq!(count as usize, payload.len());
                }
                keep_open.recv_timeout(Duration::from_secs(4)).unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut client = Pipe::connect(pid, nonce, deadline, &stop).unwrap();
            client.write_all(&hello(nonce), deadline, &stop).unwrap();
            let mut raw = [0; HEADER_BYTES];
            client.read_exact(&mut raw, deadline, &stop).unwrap();
            let frame = Header::read(&raw, None).unwrap();
            let mut pixels = vec![0; frame.bytes];
            client.read_exact(&mut pixels, deadline, &stop).unwrap();
            assert_eq!(pixels, b"abcdefgh");
            let (started, waiting) = mpsc::channel();
            let stoppable = stop.clone();
            let pending = thread::spawn(move || {
                let mut probe = [0u8; 1];
                client.transfer(deadline, &stoppable, |pipe, operation| {
                    let result =
                        unsafe { ReadFile(pipe, probe.as_mut_ptr(), 1, null_mut(), operation) };
                    assert_eq!(result, 0);
                    assert_eq!(
                        io::Error::last_os_error().raw_os_error(),
                        Some(ERROR_IO_PENDING)
                    );
                    started.send(()).unwrap();
                    unsafe { SetLastError(ERROR_IO_PENDING as u32) };
                    result
                })
            });
            waiting.recv_timeout(Duration::from_secs(1)).unwrap();
            stop.signal();
            assert!(matches!(pending.join().unwrap(), Err(LinkError::Cancelled)));
            shutdown.send(()).unwrap();
            remote.join().unwrap();
        }

        #[test]
        fn deadline_is_a_boundary_only_when_no_header_bytes_were_read() {
            let pid = std::process::id();
            let nonce = new_nonce().unwrap();
            let server = fixture(pid, nonce);
            let stop = StopEvent::new().unwrap();
            let mut pipe =
                Pipe::connect(pid, nonce, Instant::now() + Duration::from_secs(1), &stop).unwrap();
            let mut raw = [0; HEADER_BYTES];
            assert!(
                !pipe
                    .read_header(&mut raw, Instant::now() + Duration::from_millis(30), &stop)
                    .unwrap()
            );
            let mut transferred = 0;
            let prefix = b"AXF1";
            assert_ne!(
                unsafe {
                    WriteFile(
                        server.as_raw_handle(),
                        prefix.as_ptr(),
                        4,
                        &mut transferred,
                        null_mut(),
                    )
                },
                0
            );
            assert_eq!(transferred, 4);
            assert!(matches!(
                pipe.read_header(&mut raw, Instant::now() + Duration::from_millis(30), &stop),
                Err(LinkError::Io(error)) if error.kind() == io::ErrorKind::TimedOut
            ));
        }
    }
}
