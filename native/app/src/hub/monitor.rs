//! Read-only view of the paired game's viewport.
use super::view::{ACCENT, CANVAS, INK, MINT, ROSE, SOFT, WHITE, button, pill, text, title};
use eframe::egui::{
    self, Align2, Color32, ColorImage, FontId, Rect, Sense, TextureHandle, TextureOptions, pos2,
    vec2,
};
use external_cas_link::{
    owner::OwnerBinding,
    preview::{
        PreviewBinding, PreviewFormat, PreviewFrame, PreviewOwner, PreviewState,
        PreviewSubscription,
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

const OWNER_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_TIMEOUT: Duration = Duration::from_secs(34);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(46);
const RENEWAL_TIMEOUT: Duration = Duration::from_secs(66);
const LEASE_MS: u32 = 60_000;
const PREVIEW_FPS: u32 = 6;

struct Verification {
    stopped: Arc<AtomicBool>,
    reply: Receiver<Result<PreviewOwner, String>>,
}

impl Drop for Verification {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    pub(super) frames: u64,
    pub(super) size: [usize; 2],
    pub(super) pid: Option<u32>,
    pub(super) issue: Option<String>,
    pub(super) active: bool,
    binding: Option<OwnerBinding>,
    verifying: Option<Verification>,
    owner: Option<PreviewOwner>,
    subscription: Option<PreviewSubscription>,
    texture: Option<TextureHandle>,
    seen_sequence: Option<u64>,
    lease_frames: u8,
    startup_deadline: Option<Instant>,
    showing: bool,
    first_view_started: bool,
}

impl Monitor {
    pub(super) fn configure(&mut self, binding: OwnerBinding) {
        self.stop();
        self.binding = Some(binding);
        self.issue = None;
        self.first_view_started = false;
    }

    pub(super) fn update(&mut self, ctx: &egui::Context, show: bool, hidden_test: bool) {
        self.showing =
            show && (hidden_test || ctx.input(|input| input.viewport().minimized != Some(true)));
        if !self.showing {
            self.suspend();
            return;
        }
        if !self.first_view_started && !self.active && self.issue.is_none() {
            self.start(ctx);
        }
        if !self.active {
            return;
        }
        if let Some(verification) = &self.verifying {
            let checked = match verification.reply.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("The Apex verification worker stopped.".into()))
                }
            };
            if let Some(checked) = checked {
                self.verifying = None;
                match checked {
                    Ok(owner) => self.subscribe(ctx, owner, false),
                    Err(error) => self.fail(error),
                }
            }
        }
        if let Some(subscription) = &self.subscription {
            match subscription.status() {
                PreviewState::Starting | PreviewState::WaitingForFrame => {}
                PreviewState::Streaming => {
                    if let Some(frame) = subscription.latest_frame()
                        && self.seen_sequence != Some(frame.sequence)
                        && let Err(error) = self.upload(ctx, &frame)
                    {
                        self.fail(error);
                    }
                }
                PreviewState::Closed | PreviewState::Ended => {
                    self.fail("The game preview ended. Select Start preview to open a new stream.");
                }
                PreviewState::LeaseExpired => {
                    if self.may_renew(hidden_test) {
                        if let Some(owner) = self.owner.clone() {
                            self.subscribe(ctx, owner, true);
                        } else {
                            self.fail(
                                "The prior preview owner is unavailable. Select Start preview.",
                            );
                        }
                    } else {
                        self.fail("The game preview lease ended. Select Start preview to open a new stream.");
                    }
                }
                PreviewState::Failed(error) => self.fail(error),
            }
        }
        if let Some(deadline) = self.startup_deadline {
            if self.lease_frames >= 2 {
                self.startup_deadline = None;
            } else if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                ctx.request_repaint_after(wait);
            } else {
                self.fail("The verified game did not deliver viewport frames in time.");
            }
        }
    }

    fn suspend(&mut self) {
        // A hidden tab gives up its lease and authenticates again when shown.
        // Preserve a deliberate Stop and never retry a failed source.
        if self.active && self.issue.is_none() {
            self.first_view_started = false;
        }
        self.stop();
    }

    pub(super) fn stop(&mut self) {
        self.active = false;
        self.verifying = None;
        self.owner = None;
        self.subscription = None;
        self.texture = None;
        self.seen_sequence = None;
        self.lease_frames = 0;
        self.startup_deadline = None;
    }

    pub(super) fn ready(&self) -> bool {
        self.frames >= 2 || self.issue.is_some() || !self.active
    }

    fn may_renew(&self, hidden_test: bool) -> bool {
        self.active
            && self.showing
            && !hidden_test
            && self.issue.is_none()
            && self.lease_frames >= 2
    }

    pub(super) fn draw(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            title(ui, "Game preview");
            if self.texture.is_some() {
                pill(ui, "Streaming", MINT, ACCENT);
            }
            if self.active {
                if button(ui, "Stop preview", true, false) {
                    self.stop();
                }
            } else if button(
                ui,
                "Start preview",
                self.showing && self.binding.is_some(),
                true,
            ) {
                self.start(ui.ctx());
            }
        });
        if let Some(message) = &self.issue {
            text(ui, message, 14., ROSE);
        }
        let available = ui.available_size();
        let width = available.x.max(1.);
        let height = if available.y.is_finite() {
            available.y.max(1.)
        } else {
            width * (9. / 16.)
        };
        let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
        painter.rect_filled(area, 8, CANVAS);
        if let Some(texture) = &self.texture {
            let pixels = texture.size_vec2();
            let scale = (area.width() / pixels.x).min(area.height() / pixels.y);
            painter.image(
                texture.id(),
                Rect::from_center_size(area.center(), pixels * scale),
                Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                WHITE,
            );
        } else {
            let label = if self.binding.is_none() {
                "Configure the local Apex owner to use game preview."
            } else if self.verifying.is_some() {
                "Verifying the paired game…"
            } else if self.active && self.frames > 0 {
                "Renewing the game preview…"
            } else if self.active {
                "Waiting for the game viewport…"
            } else {
                "Start the preview to see the game viewport."
            };
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(15.),
                if self.active { INK } else { SOFT },
            );
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        if self.active || !self.showing {
            return;
        }
        self.first_view_started = true;
        let Some(binding) = self.binding.clone() else {
            self.fail("Configure the local Apex owner to use game preview.");
            return;
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let repaint = ctx.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stop = stopped.clone();
        if thread::Builder::new()
            .name("apex-preview-owner-check".into())
            .spawn(move || {
                let result = PreviewOwner::verify(&binding, OWNER_TIMEOUT, &worker_stop)
                    .map_err(|_| "The configured Apex owner did not verify a paired game.".into());
                if !worker_stop.load(Ordering::Acquire) && tx.send(result).is_ok() {
                    repaint.request_repaint();
                }
            })
            .is_err()
        {
            self.fail("Could not start the Apex verification worker.");
            return;
        }
        self.frames = 0;
        self.size = [0; 2];
        self.pid = None;
        self.issue = None;
        self.active = true;
        self.verifying = Some(Verification { stopped, reply: rx });
        self.startup_deadline = Some(Instant::now() + CHECK_TIMEOUT);
        ctx.request_repaint();
    }

    fn subscribe(&mut self, ctx: &egui::Context, source: PreviewOwner, renewal: bool) {
        let Some(owner) = self.binding.clone() else {
            self.fail("The local Apex owner binding was removed.");
            return;
        };
        // Frames and sequence numbers belong to one invitation. Explicitly
        // remove the old texture before the next verified lease can paint.
        let previous = self.subscription.take();
        self.texture = None;
        self.seen_sequence = None;
        self.lease_frames = 0;
        self.size = [0; 2];
        let repaint = ctx.clone();
        let game_pid = source.pid();
        let binding = PreviewBinding {
            owner,
            game_pid,
            lease_ms: LEASE_MS,
            max_fps: PREVIEW_FPS,
        };
        let wake = move || repaint.request_repaint();
        let result = if renewal {
            previous
                .ok_or_else(|| {
                    external_cas_link::LinkError::Stale(
                        "The previous viewport lease was lost".into(),
                    )
                })
                .and_then(|lease| lease.renew(binding, wake))
        } else {
            PreviewSubscription::start_verified(binding, source.clone(), wake)
        };
        match result {
            Ok(subscriber) => {
                self.pid = Some(game_pid);
                self.owner = Some(source);
                self.subscription = Some(subscriber);
                let timeout = if renewal {
                    RENEWAL_TIMEOUT
                } else {
                    STARTUP_TIMEOUT
                };
                self.startup_deadline = Some(Instant::now() + timeout);
            }
            Err(error) => self.fail(error.to_string()),
        }
    }

    fn upload(&mut self, ctx: &egui::Context, frame: &PreviewFrame) -> Result<(), String> {
        let size = [frame.width as usize, frame.height as usize];
        let max_side = ctx.input(|input| input.max_texture_side);
        let count = size[0]
            .checked_mul(size[1])
            .filter(|count| *count != 0 && count.checked_mul(4) == Some(frame.pixels.len()))
            .ok_or("The game viewport frame has an invalid size.")?;
        if size.into_iter().any(|axis| axis > max_side) {
            return Err("The game viewport exceeds the current graphics texture limit.".into());
        }
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(count)
            .map_err(|_| "Could not allocate the game preview texture.")?;
        pixels.extend(frame.pixels.chunks_exact(4).map(|pixel| {
            let (red, blue) = match frame.format {
                PreviewFormat::Rgba8 => (pixel[0], pixel[2]),
                PreviewFormat::Bgra8 => (pixel[2], pixel[0]),
            };
            // The window presents the game backbuffer as opaque. Its alpha
            // channel is retained by the transport but is not a UI mask.
            Color32::from_rgb(red, pixel[1], blue)
        }));
        let image = ColorImage::new(size, pixels);
        match &mut self.texture {
            Some(texture) => texture.set(image, TextureOptions::LINEAR),
            None => {
                self.texture =
                    Some(ctx.load_texture("apex-game-preview", image, TextureOptions::LINEAR))
            }
        }
        self.frames = self.frames.saturating_add(1);
        self.lease_frames = self.lease_frames.saturating_add(1);
        self.size = size;
        self.seen_sequence = Some(frame.sequence);
        Ok(())
    }

    fn fail(&mut self, message: impl Into<String>) {
        self.stop();
        self.issue = Some(message.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspend_and_manual_stop_are_distinct() {
        let mut monitor = Monitor {
            active: true, showing: true, first_view_started: true,
            ..Monitor::default()
        };
        monitor.suspend();
        monitor.suspend();
        assert!(!monitor.active && !monitor.first_view_started);
        monitor.first_view_started = true;
        monitor.active = true;
        monitor.stop();
        monitor.suspend();
        assert!(!monitor.active && monitor.first_view_started);
        monitor.active = true;
        monitor.fail("lost binding");
        monitor.suspend();
        assert!(monitor.first_view_started);
        assert_eq!(monitor.issue.as_deref(), Some("lost binding"));
    }

    #[test]
    fn continuation_is_limited_to_visible_authenticated_leases() {
        let mut monitor = Monitor {
            active: true,
            showing: true,
            lease_frames: 2,
            first_view_started: true,
            ..Monitor::default()
        };
        assert!(monitor.may_renew(false));
        assert!(!monitor.may_renew(true));
        monitor.showing = false;
        assert!(!monitor.may_renew(false));
        monitor.showing = true;
        monitor.lease_frames = 1;
        assert!(!monitor.may_renew(false));
        monitor.lease_frames = 2;
        monitor.issue = Some("The previous source was lost.".into());
        assert!(!monitor.may_renew(false));
        monitor.issue = None;
        let (tx, reply) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        monitor.verifying = Some(Verification {
            stopped: stopped.clone(),
            reply,
        });
        monitor.stop();
        assert!(stopped.load(Ordering::Acquire));
        assert!(tx.send(Err("stopped".into())).is_err());
        assert!(!monitor.may_renew(false));
        assert!(monitor.first_view_started);
    }
}
