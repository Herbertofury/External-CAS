//! Read source thumbnails for the visible transfer rows only.

use crate::{
    gallery::{Key, Request, ThumbnailWorker, paint_thumbnail},
    library::Library,
};
use eframe::egui;
use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::TryRecvError,
    },
};

const BATCH_LIMIT: usize = 16;
const CACHE_LIMIT: usize = 128;

struct Thumbnail {
    texture: Option<egui::TextureHandle>,
    note: String,
    used: u64,
}

struct Flight {
    instances: Vec<u64>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct Thumbs {
    source: Option<Weak<Library>>,
    generation: u64,
    frame: Option<u64>,
    visible: Vec<u64>,
    cache: HashMap<u64, Thumbnail>,
    worker: Option<Result<ThumbnailWorker, String>>,
    flight: Option<Flight>,
}

impl Thumbs {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: Option<&Arc<Library>>,
        id: Option<u64>,
        rect: egui::Rect,
    ) {
        if !rect.is_positive() || !ui.is_rect_visible(rect) {
            return;
        }
        self.begin(ui, library);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4, ui.visuals().faint_bg_color);
        let mut texture = None;
        let note = match (library, id) {
            (_, None) => "Empty slot",
            (None, _) => "No reviewed source catalog is open",
            (Some(_), Some(instance)) => {
                if !self.visible.contains(&instance) && self.visible.len() < CACHE_LIMIT {
                    self.visible.push(instance);
                }
                if let Some(thumbnail) = self.cache.get_mut(&instance) {
                    thumbnail.used = self.frame.unwrap_or_default();
                    texture = thumbnail.texture.as_ref();
                    &thumbnail.note
                } else if let Some(Err(error)) = &self.worker {
                    error
                } else {
                    if self.flight.is_none() {
                        ui.ctx().request_repaint();
                    }
                    "Reading the installed source image…"
                }
            }
        };
        if let Some(texture) = texture {
            paint_thumbnail(&painter, texture, rect);
        } else {
            fallback(&painter, ui.visuals().weak_text_color(), rect);
        }
        let hover_id = ui.id().with((
            "review-thumbnail",
            rect.min.x.to_bits(),
            rect.min.y.to_bits(),
        ));
        ui.interact(rect, hover_id, egui::Sense::hover())
            .on_hover_text(note);
    }

    /// Run once after the visible review rows have been laid out.
    pub(super) fn finish(&mut self, ui: &egui::Ui, library: Option<&Arc<Library>>) {
        self.begin(ui, library);
        if let Some(flight) = &self.flight
            && !flight
                .instances
                .iter()
                .any(|instance| self.visible.contains(instance))
        {
            flight.cancel.store(true, Ordering::Relaxed);
        }
        self.submit(ui.ctx(), library);
    }

    fn begin(&mut self, ui: &egui::Ui, library: Option<&Arc<Library>>) {
        let same_source = match (&self.source, library) {
            (None, None) => true,
            (Some(current), Some(next)) => current.as_ptr() == Arc::as_ptr(next),
            _ => false,
        };
        if !same_source {
            if let Some(flight) = &self.flight {
                flight.cancel.store(true, Ordering::Relaxed);
            }
            self.generation = self.generation.wrapping_add(1);
            self.source = library.map(Arc::downgrade);
            self.visible.clear();
            self.cache.clear();
        }
        let frame = ui.ctx().cumulative_frame_nr();
        if self.frame != Some(frame) {
            self.receive(ui.ctx(), frame);
            // Keep the single-row show API useful without an explicit finish
            // call. Normal review pages submit on the same frame in finish.
            self.submit(ui.ctx(), library);
            self.visible.clear();
            self.frame = Some(frame);
        }
    }

    fn receive(&mut self, ctx: &egui::Context, frame: u64) {
        let Some(Ok(worker)) = &self.worker else {
            return;
        };
        let batch = match worker.rx.try_recv() {
            Ok(batch) => batch,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.flight = None;
                self.worker = Some(Err("The source thumbnail worker stopped.".into()));
                return;
            }
        };
        let flight = self.flight.take();
        if batch.epoch != self.generation || flight.is_none_or(|f| f.cancel.load(Ordering::Relaxed))
        {
            return;
        }
        for row in batch.rows {
            let Key::Review(instance) = row.key else {
                continue;
            };
            let (texture, note) = match row.result {
                Ok((image, _, note)) => (
                    Some(ctx.load_texture(
                        format!("review-thumbnail-{}-{instance:016X}", self.generation),
                        image,
                        egui::TextureOptions::LINEAR,
                    )),
                    note,
                ),
                Err(note) => (None, note),
            };
            self.cache.insert(
                instance,
                Thumbnail {
                    texture,
                    note,
                    used: frame,
                },
            );
        }
        if self.cache.len() > CACHE_LIMIT {
            let mut oldest = self
                .cache
                .iter()
                .map(|(id, item)| (*id, item.used))
                .collect::<Vec<_>>();
            oldest.sort_unstable_by_key(|(id, used)| (self.visible.contains(id), *used));
            for (id, _) in oldest.into_iter().take(self.cache.len() - CACHE_LIMIT) {
                self.cache.remove(&id);
            }
        }
    }

    fn submit(&mut self, ctx: &egui::Context, library: Option<&Arc<Library>>) {
        let Some(library) = library else { return };
        if self.flight.is_some() {
            return;
        }
        let instances = self
            .visible
            .iter()
            .copied()
            .filter(|id| !self.cache.contains_key(id))
            .take(BATCH_LIMIT)
            .collect::<Vec<_>>();
        if instances.is_empty() {
            return;
        }
        let worker = self.worker.get_or_insert_with(|| {
            ThumbnailWorker::start("external-cas-review-thumbnails")
                .map_err(|error| format!("Unable to read source thumbnails: {error}"))
        });
        let Ok(worker) = worker else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        if worker
            .tx
            .send(Request {
                epoch: self.generation,
                serial: 0,
                library: Arc::clone(library),
                keys: instances.iter().copied().map(Key::Review).collect(),
                cancel: Arc::clone(&cancel),
                ctx: ctx.clone(),
            })
            .is_ok()
        {
            self.flight = Some(Flight { instances, cancel });
        } else {
            self.worker = Some(Err("The source thumbnail worker stopped.".into()));
        }
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        if let Some(flight) = &self.flight {
            flight.cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn fallback(painter: &egui::Painter, color: egui::Color32, rect: egui::Rect) {
    let side = (rect.width().min(rect.height()) * 0.42).min(19.0);
    let icon = egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(side));
    let stroke = egui::Stroke::new(1.0, color);
    painter.rect_stroke(icon, 2, stroke, egui::StrokeKind::Inside);
    let p = |x, y| egui::pos2(icon.left() + side * x, icon.top() + side * y);
    painter.line(
        vec![p(0.16, 0.77), p(0.40, 0.51), p(0.57, 0.66), p(0.80, 0.44)],
        stroke,
    );
    painter.circle_filled(p(0.35, 0.28), (side * 0.065).max(0.6), color);
}
