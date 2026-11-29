//! One native review session. Decode work is event-driven and bounded; a paused
//! or hidden player schedules no frames and releases its audio device.
use eframe::egui;
use external_cas_creator::{
    RunStore,
    preview::{PreviewFrame, PreviewInfo, PreviewLimits, PreviewReader},
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

type Result<T> = std::result::Result<T, String>;

#[derive(Default)]
struct DecodeState {
    info: Option<PreviewInfo>,
    frame: Option<PreviewFrame>,
    error: Option<String>,
}

pub struct MotionPreview {
    shared: Arc<Mutex<DecodeState>>,
    desired: Arc<Mutex<f64>>,
    cancel: Arc<AtomicBool>,
    notify: mpsc::SyncSender<()>,
}
impl MotionPreview {
    pub fn open(ctx: &egui::Context, root: PathBuf, key: String) -> Result<Self> {
        let shared = Arc::new(Mutex::new(DecodeState::default()));
        let desired = Arc::new(Mutex::new(0.0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (notify, receiver) = mpsc::sync_channel(1);
        let state = shared.clone();
        let clock = desired.clone();
        let stop = cancel.clone();
        let wake = ctx.clone();
        std::thread::Builder::new()
            .name("creator-media-review".into())
            .spawn(move || {
                let operation = || -> Result<()> {
                    let store = RunStore::open(&root)?;
                    let artifact = store
                        .manifest
                        .artifacts
                        .get(&key)
                        .ok_or("Review clip has no capture receipt")?;
                    store.verify_artifact(artifact)?;
                    let path = store.path(&key)?;
                    let mut reader = PreviewReader::open(&path, PreviewLimits::default())?;
                    drop(store);
                    let frame = reader.frame_at_with_cancel(0.0, &stop)?;
                    if let Ok(mut current) = state.lock() {
                        current.info = Some(reader.info().clone());
                        current.frame = Some(frame);
                    }
                    wake.request_repaint();
                    while receiver.recv().is_ok() {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let seconds = *clock.lock().map_err(|_| "Review clock unavailable")?;
                        let frame = reader.frame_at_with_cancel(seconds, &stop)?;
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Ok(mut current) = state.lock() {
                            current.frame = Some(frame);
                        }
                        wake.request_repaint();
                    }
                    Ok(())
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation))
                    .unwrap_or_else(|_| Err("Media preview decoder stopped unexpectedly".into()));
                if let Err(error) = result {
                    if let Ok(mut current) = state.lock() {
                        current.error = Some(error);
                    }
                    wake.request_repaint();
                }
            })
            .map_err(|e| format!("Cannot start native media review: {e}"))?;
        Ok(Self {
            shared,
            desired,
            cancel,
            notify,
        })
    }
    pub fn info(&self) -> Option<PreviewInfo> {
        self.shared.lock().ok().and_then(|s| s.info.clone())
    }
    pub fn take_frame(&mut self) -> Option<PreviewFrame> {
        self.shared.lock().ok().and_then(|mut s| s.frame.take())
    }
    pub fn take_error(&mut self) -> Option<String> {
        self.shared.lock().ok().and_then(|mut s| s.error.take())
    }
    pub fn seek(&self, seconds: f64) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        if let Ok(mut desired) = self.desired.lock() {
            *desired = seconds;
        }
        let _ = self.notify.try_send(()); // one wake represents the latest request
    }
}
impl Drop for MotionPreview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.notify.try_send(());
    }
}

#[derive(Default)]
struct AudioControl {
    paused: bool,
    stop: bool,
    seek_frame: Option<u64>,
}
struct AudioState {
    frame: AtomicU64,
    #[cfg(windows)]
    generation: AtomicU64,
    playing: AtomicBool,
    ended: AtomicBool,
    error: Mutex<Option<String>>,
}
pub struct AudioSession {
    controls: Arc<Mutex<AudioControl>>,
    shared: Arc<AudioState>,
    notify: mpsc::SyncSender<()>,
    rate: u32,
    frames: u64,
}
impl AudioSession {
    pub fn start(
        ctx: &egui::Context,
        samples: Vec<f32>,
        sample_rate: u32,
        autoplay: bool,
    ) -> Result<Self> {
        if sample_rate == 0 || samples.is_empty() || samples.len() % 2 != 0 {
            return Err(
                "Preview audio must contain finite stereo PCM at a nonzero sample rate".into(),
            );
        }
        #[cfg(not(windows))]
        {
            let _ = (ctx, samples, sample_rate, autoplay);
            Err("Native audio playback uses the supported Windows WASAPI device. Offline music editing/export remains available on this host.".into())
        }
        #[cfg(windows)]
        {
            let frames = (samples.len() / 2) as u64;
            let controls = Arc::new(Mutex::new(AudioControl {
                paused: !autoplay,
                stop: false,
                seek_frame: None,
            }));
            let shared = Arc::new(AudioState {
                frame: AtomicU64::new(0),
                generation: AtomicU64::new(0),
                playing: AtomicBool::new(false),
                ended: AtomicBool::new(false),
                error: Mutex::new(None),
            });
            let (notify, receiver) = mpsc::sync_channel(1);
            let control = controls.clone();
            let state = shared.clone();
            let callback = notify.clone();
            let wake = ctx.clone();
            std::thread::Builder::new()
                .name("creator-audio-preview".into())
                .spawn(move || {
                    let samples: Arc<[f32]> = samples.into();
                    let operation = || -> Result<()> {
                        if samples.iter().any(|s| !s.is_finite() || s.abs() > 1.0) {
                            return Err(
                                "Preview audio contains invalid or clipped PCM samples".into()
                            );
                        }
                        let mut device: Option<(rodio::MixerDeviceSink, rodio::Player)> = None;
                        loop {
                            let (paused, stop, seek) = {
                                let mut command =
                                    control.lock().map_err(|_| "Audio controls unavailable")?;
                                (command.paused, command.stop, command.seek_frame.take())
                            };
                            if stop {
                                break;
                            }
                            if let Some(frame) = seek {
                                state.generation.fetch_add(1, Ordering::Relaxed);
                                device = None;
                                state.frame.store(frame.min(frames), Ordering::Relaxed);
                                state.ended.store(false, Ordering::Relaxed);
                            }
                            if paused || state.ended.load(Ordering::Relaxed) {
                                if device.is_some() {
                                    state.generation.fetch_add(1, Ordering::Relaxed);
                                }
                                device = None;
                                state.playing.store(false, Ordering::Relaxed);
                            } else if device.is_none() {
                                let mut stream = rodio::DeviceSinkBuilder::open_default_sink()
                                    .map_err(|e| {
                                        format!("Cannot open the native audio device: {e}")
                                    })?;
                                stream.log_on_drop(false);
                                let player = rodio::Player::connect_new(stream.mixer());
                                let generation =
                                    state.generation.fetch_add(1, Ordering::Relaxed) + 1;
                                let source = PcmSource {
                                    samples: samples.clone(),
                                    position: (state.frame.load(Ordering::Relaxed) * 2) as usize,
                                    rate: sample_rate,
                                    shared: state.clone(),
                                    generation,
                                };
                                let end_state = state.clone();
                                let end_wake = wake.clone();
                                let end_notify = callback.clone();
                                state.playing.store(true, Ordering::Relaxed);
                                player.append(source);
                                player.append(rodio::source::EmptyCallback::new(Box::new(
                                    move || {
                                        if end_state.generation.load(Ordering::Relaxed)
                                            != generation
                                        {
                                            return;
                                        }
                                        end_state.ended.store(true, Ordering::Relaxed);
                                        end_state.playing.store(false, Ordering::Relaxed);
                                        let _ = end_notify.try_send(());
                                        end_wake.request_repaint();
                                    },
                                )));
                                device = Some((stream, player));
                            }
                            wake.request_repaint();
                            if receiver.recv().is_err() {
                                break;
                            }
                        }
                        state.generation.fetch_add(1, Ordering::Relaxed);
                        drop(device);
                        state.playing.store(false, Ordering::Relaxed);
                        Ok(())
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation))
                        .unwrap_or_else(
                            |_| Err("Native audio preview stopped unexpectedly".into()),
                        );
                    if let Err(error) = result {
                        if let Ok(mut result) = state.error.lock() {
                            *result = Some(error);
                        }
                        state.playing.store(false, Ordering::Relaxed);
                    }
                    wake.request_repaint();
                })
                .map_err(|e| format!("Cannot start native audio preview: {e}"))?;
            Ok(Self {
                controls,
                shared,
                notify,
                rate: sample_rate,
                frames,
            })
        }
    }
    pub fn playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }
    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Relaxed)
    }
    pub fn position(&self) -> f64 {
        self.shared.frame.load(Ordering::Relaxed).min(self.frames) as f64 / f64::from(self.rate)
    }
    pub fn duration(&self) -> f64 {
        self.frames as f64 / f64::from(self.rate)
    }
    pub fn pause(&self) {
        let changed = if let Ok(mut command) = self.controls.lock() {
            let changed = !command.paused;
            command.paused = true;
            changed
        } else {
            false
        };
        if changed {
            let _ = self.notify.try_send(());
        }
    }
    pub fn play(&self) {
        if let Ok(mut command) = self.controls.lock() {
            command.paused = false;
            if self.ended() {
                command.seek_frame = Some(0);
            }
        }
        let _ = self.notify.try_send(());
    }
    pub fn seek(&self, seconds: f64) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        if let Ok(mut command) = self.controls.lock() {
            command.seek_frame = Some(
                (seconds * f64::from(self.rate))
                    .round()
                    .clamp(0.0, self.frames as f64) as u64,
            );
        }
        let _ = self.notify.try_send(());
    }
    pub fn take_error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|mut e| e.take())
    }
}
impl Drop for AudioSession {
    fn drop(&mut self) {
        if let Ok(mut command) = self.controls.lock() {
            command.stop = true;
        }
        let _ = self.notify.try_send(());
    }
}

#[cfg(windows)]
struct PcmSource {
    samples: Arc<[f32]>,
    position: usize,
    rate: u32,
    shared: Arc<AudioState>,
    generation: u64,
}
#[cfg(windows)]
impl Iterator for PcmSource {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.shared.generation.load(Ordering::Relaxed) != self.generation {
            return None;
        }
        let sample = self.samples.get(self.position).copied()?;
        self.position += 1;
        if self.position % 256 == 0 || self.position == self.samples.len() {
            self.shared
                .frame
                .store((self.position / 2) as u64, Ordering::Relaxed);
        }
        Some(sample)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.samples.len().saturating_sub(self.position);
        (remaining, Some(remaining))
    }
}
#[cfg(windows)]
impl rodio::Source for PcmSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> std::num::NonZeroU16 {
        std::num::NonZeroU16::new(2).unwrap()
    }
    fn sample_rate(&self) -> std::num::NonZeroU32 {
        std::num::NonZeroU32::new(self.rate).unwrap()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs_f64(
            (self.samples.len() / 2) as f64 / f64::from(self.rate),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hidden windows repeatedly call pause; this must not wake an idle worker
    // and request another repaint, which would otherwise form a CPU busy loop.
    #[test]
    fn paused_audio_does_not_wake_again_and_seek_commands_coalesce() {
        let controls = Arc::new(Mutex::new(AudioControl::default()));
        let state = Arc::new(AudioState {
            frame: AtomicU64::new(0),
            #[cfg(windows)]
            generation: AtomicU64::new(0),
            playing: AtomicBool::new(true),
            ended: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        let (notify, receiver) = mpsc::sync_channel(1);
        let session = AudioSession {
            controls: controls.clone(),
            shared: state,
            notify,
            rate: 48_000,
            frames: 48_000,
        };
        session.pause();
        assert!(receiver.try_recv().is_ok());
        session.pause();
        assert_eq!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty));
        session.seek(0.25);
        session.seek(0.75);
        assert_eq!(controls.lock().unwrap().seek_frame, Some(36_000));
        assert!(receiver.try_recv().is_ok());
        assert_eq!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty));
        drop(session);
        assert!(controls.lock().unwrap().stop);
        assert!(receiver.try_recv().is_ok());
    }
}
