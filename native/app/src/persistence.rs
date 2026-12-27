//! Serialized background ownership of private session reads/writes.
use external_cas_session::{LoadReport, SessionState, SessionStore, SnapshotReceipt};
use std::{path::PathBuf, sync::{mpsc, Arc, atomic::{AtomicUsize, Ordering}}, thread::JoinHandle, time::Instant};

pub enum Reply {
    Loaded(Result<LoadReport, String>),
    Saved {
        state: SessionState,
        result: Result<SnapshotReceipt, String>,
        elapsed_ms: f64,
    },
}
enum Command {
    Load,
    Save(SessionState),
    Stop,
}
pub struct Persistence {
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Reply>,
    worker: Option<JoinHandle<()>>,
    pending_writes: Arc<AtomicUsize>,
}
impl Persistence {
    pub fn start(explicit_root: Option<PathBuf>) -> Result<Self, String> {
        let store = match explicit_root {
            Some(root) => SessionStore::at(root),
            None => SessionStore::open_default(),
        }
        .map_err(|e| e.to_string())?;
        let (tx, commands) = mpsc::channel();
        let (replies, rx) = mpsc::channel();
        let pending_writes = Arc::new(AtomicUsize::new(0));
        let worker_pending = pending_writes.clone();
        let worker = std::thread::spawn(move || {
            while let Ok(command) = commands.recv() {
                match command {
                    Command::Load => {
                        let _ =
                            replies.send(Reply::Loaded(store.load().map_err(|e| e.to_string())));
                    }
                    Command::Save(state) => {
                        let started = Instant::now();
                        let result = store.save(&state).map_err(|e| e.to_string());
                        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.;
                        // SessionStore has finished flushing and readback before
                        // exit may treat this worker as read-only/idle.
                        worker_pending.fetch_sub(1, Ordering::AcqRel);
                        let _ = replies.send(Reply::Saved {
                            state,
                            result,
                            elapsed_ms,
                        });
                    }
                    Command::Stop => break,
                }
            }
        });
        tx.send(Command::Load).map_err(|e| e.to_string())?;
        Ok(Self {
            tx,
            rx,
            worker: Some(worker),
            pending_writes,
        })
    }
    pub fn poll(&self) -> Option<Reply> {
        self.rx.try_recv().ok()
    }
    pub fn save(&self, state: SessionState) -> Result<(), String> {
        self.pending_writes.fetch_add(1, Ordering::AcqRel);
        if let Err(error) = self.tx.send(Command::Save(state)) {
            self.pending_writes.fetch_sub(1, Ordering::AcqRel);
            return Err(error.to_string());
        }
        Ok(())
    }
}
impl Drop for Persistence {
    fn drop(&mut self) {
        // Stop follows every queued save. A write must finish its durability
        // checks before exit. An initial recovery read or idle receiver owns
        // no pending mutation and must not hold the window/process open.
        let _ = self.tx.send(Command::Stop);
        if let Some(worker) = self.worker.take() {
            if self.pending_writes.load(Ordering::Acquire) != 0 || worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_writes_finish_even_if_window_drops_before_polling() {
        let root = std::env::temp_dir().join(format!("external-cas-exit-save-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let writer = Persistence::start(Some(root.clone())).unwrap();
        let mut expected = SessionState::default();
        for value in ["sims", "poses", "project"] {
            expected.ui_tab = value.into();
            writer.save(expected.clone()).unwrap();
        }
        drop(writer);
        assert_eq!(SessionStore::at(&root).unwrap().load().unwrap().state, Some(expected));
        // Only flat files created in this exclusive owned test directory.
        for entry in std::fs::read_dir(&root).unwrap() {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            std::fs::remove_file(entry.path()).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }
}
