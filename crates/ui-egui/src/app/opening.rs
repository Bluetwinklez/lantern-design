// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Opening documents and crash recovery without stopping the UI. A file is read and parsed on a worker
//! thread ([`lantern_design_engine::cmd::read_document`]), and `file.open` opens what it read on a
//! later frame. A large file with embedded images takes seconds to read; the status line says
//! which file is opening, and Esc stops waiting for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::EngineError;
use lantern_design_engine::cmd::ReadDocument;
use lantern_design_engine::recovery::StartupRecovery;

use super::{DesignApp, Value, json};
use crate::i18n::{engine_error, tr};

/// A native file job gets the caller's file roots and wakes egui when it has an answer.
pub(crate) fn spawn_file_job<T: Send + 'static, E: Send + 'static>(
    name: &str,
    wake: Option<egui::Context>,
    panic_error: E,
    job: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> std::io::Result<Receiver<Result<T, E>>> {
    spawn_joinable_file_job(name, wake, panic_error, job).map(|(result, _worker)| result)
}

pub(super) fn spawn_joinable_file_job<T: Send + 'static, E: Send + 'static>(
    name: &str,
    wake: Option<egui::Context>,
    panic_error: E,
    job: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> std::io::Result<(Receiver<Result<T, E>>, std::thread::JoinHandle<()>)> {
    let (send, receive) = std::sync::mpsc::channel();
    let roots = lantern_design_engine::file_access::current();
    let worker = std::thread::Builder::new().name(name.into()).spawn(move || {
        use lantern_design_engine::file_access::{confine, unconfined};
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match roots.as_ref() {
            Some(roots) => confine(Some(roots), job),
            None => unconfined(job),
        }))
        .unwrap_or(Err(panic_error));
        let _ = send.send(result);
        if let Some(ctx) = wake {
            ctx.request_repaint();
        }
    })?;
    Ok((receive, worker))
}

/// A document file being read on a worker thread.
pub(crate) struct Opening {
    path: String,
    /// The file name, for the status line and the alert.
    name: String,
    cancel: Arc<AtomicBool>,
    read: Receiver<Result<(ReadDocument, Vec<Value>), OpenFailure>>,
}

pub(crate) type Recovering = Receiver<Result<Option<StartupRecovery>, String>>;

enum OpenFailure {
    Engine(EngineError),
    ReadFailed,
}

impl Drop for Opening {
    /// A read nobody waits for any more stops at its next step.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl DesignApp {
    /// Locate and read the previous session's checkpoints without delaying the first frame.
    pub fn start_recovery(&mut self, ctx: &egui::Context, locate: impl FnOnce() -> Option<std::path::PathBuf> + Send + 'static) {
        if self.startup_recovery.is_some() || self.session.recovery_dir.is_some() {
            return;
        }
        match spawn_file_job("lantern-design-recovery-open", Some(ctx.clone()), "recovery worker panicked".into(), move || {
            Ok(locate().map(StartupRecovery::read))
        }) {
            Ok(read) => self.startup_recovery = Some(read),
            Err(e) => self.recovery_open_error(&e.to_string()),
        }
    }

    pub(super) fn poll_startup_recovery(&mut self) {
        let Some(read) = self.startup_recovery.take() else { return };
        match read.try_recv() {
            Ok(result) => self.apply_startup_recovery(result),
            Err(TryRecvError::Empty) => self.startup_recovery = Some(read),
            Err(TryRecvError::Disconnected) => self.recovery_open_error("recovery worker disconnected"),
        }
    }

    /// An orderly host exit can bypass the normal quit flow. Wait at teardown if new edits need
    /// a recovery folder so the caller can preserve them.
    pub fn finish_startup_recovery_on_exit(&mut self) {
        if self.session.documents().iter().any(|doc| doc.is_dirty())
            && let Some(read) = self.startup_recovery.take()
        {
            match read.recv() {
                Ok(result) => self.apply_startup_recovery(result),
                Err(_) => self.recovery_open_error("recovery worker disconnected"),
            }
        }
    }

    fn apply_startup_recovery(&mut self, result: Result<Option<StartupRecovery>, String>) {
        let recovered = match result {
            Ok(Some(recovered)) => recovered,
            Ok(None) => return,
            Err(error) => {
                self.recovery_open_error(&error);
                return;
            }
        };
        let (count, error) = recovered.install(&mut self.session);
        if let Some(error) = error {
            self.recovery_open_error(&error.to_string());
        } else if count == 1 {
            self.status(tr(&self.ui.language, "Recovered 1 unsaved document from the last session."));
        } else if count > 1 {
            self.status(tr(&self.ui.language, "Recovered {n} unsaved documents from the last session.").replace("{n}", &count.to_string()));
        }
    }

    fn recovery_open_error(&mut self, error: &str) {
        log::warn!("could not open recovery data: {error}");
        self.status_error("Recover Documents", error);
    }

    /// Read the file at `path` on a worker thread; [`Self::poll_opening`] opens it when it is in.
    /// The same file asked for again while it is read opens once, moved to the end of the queue.
    pub(crate) fn open_in_background(&mut self, path: String, recent: bool) -> Result<Value, String> {
        if let Some(i) = self.opening.iter().position(|o| o.path == path) {
            let queued = self.opening.remove(i);
            self.opening.push(queued);
            return Ok(Value::Null);
        }
        let name = std::path::Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
        let cancel = Arc::new(AtomicBool::new(false));
        let (worker_path, worker_cancel) = (path.clone(), Arc::clone(&cancel));
        let read = spawn_file_job("lantern-design-open", self.egui_ctx.clone(), OpenFailure::ReadFailed, move || {
            if recent && !lantern_design_engine::io::is_file(&worker_path) {
                return Err(OpenFailure::Engine(EngineError::RecentFileMissing { path: worker_path }));
            }
            let document = lantern_design_engine::cmd::read_document(&worker_path, &worker_cancel).map_err(OpenFailure::Engine)?;
            let fonts = document.font_rows();
            Ok((document, fonts))
        })
        .map_err(|e| format!("{path}: {}: {e}", tr(&self.ui.language, "Could not start opening the file")))?;
        self.opening.push(Opening { path, name, cancel, read });
        self.show_opening();
        Ok(Value::Null)
    }

    /// The status line while files are read: the first one still opening.
    fn show_opening(&mut self) {
        if let Some(name) = self.opening.first().map(|o| o.name.clone()) {
            self.status(tr(&self.ui.language, "Opening {name}…").replace("{name}", &name));
        }
    }

    /// Open the files whose reads are done, in the order they were asked for, and stop waiting
    /// for all of them on Esc. Repaints at a low rate while reads run, so the status line stays.
    pub(crate) fn poll_opening(&mut self, ctx: &egui::Context) {
        if self.opening.is_empty() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            // Dropping them tells their workers to stop.
            self.opening.clear();
            self.status(tr(&self.ui.language, "Opening cancelled"));
            return;
        }
        let mut done = Vec::new();
        let mut pending = std::mem::take(&mut self.opening).into_iter();
        while let Some(o) = pending.next() {
            match o.read.try_recv() {
                Ok(read) => done.push((o, read)),
                Err(TryRecvError::Empty) => {
                    self.opening.push(o);
                    self.opening.extend(pending);
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    done.push((o, Err(OpenFailure::ReadFailed)));
                }
            }
        }
        for (o, read) in done {
            // The status line said the file was opening; what the open reports replaces it.
            self.status(String::new());
            let params = json!({"path": o.path});
            match read {
                Ok((read, fonts)) => {
                    self.session.stage_open(read);
                    let _ = self.open_named_file_with_fonts("file.open", params, o.name.clone(), Some(fonts));
                }
                Err(error) => {
                    let lang = &self.ui.language;
                    let message = match error {
                        OpenFailure::Engine(error) => engine_error(lang, &error),
                        OpenFailure::ReadFailed => tr(lang, "{path}: the file could not be read").replace("{path}", &o.path),
                    };
                    let alert = json!({"title": tr(lang, "Can't Open the File"), "file": o.name, "message": message});
                    self.status(message);
                    self.ui.dialog = Some(crate::dialogs::Dialog::new("alert", alert));
                }
            }
        }
        if self.opening.is_empty() {
            return;
        }
        if self.ui.status.is_empty() {
            self.show_opening();
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_recovery_keeps_the_live_tab_and_transfers_checkpoint_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let recovery_dir = dir.path().to_path_buf();
        let mut writer = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
        writer.session.recovery_dir = Some(recovery_dir.clone());
        writer.run("file.new", json!({"title": "From the last session"})).unwrap();
        writer.run("frame.create", json!({"rect": [36, 36, 200, 200]})).unwrap();
        writer.run("file.recovery.save", json!({})).unwrap();
        drop(writer);

        let (resume, wait) = std::sync::mpsc::channel();
        let ctx = egui::Context::default();
        let mut app = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
        app.start_recovery(&ctx, move || wait.recv().ok().map(|()| recovery_dir));
        app.run("file.new", json!({"title": "Current session"})).unwrap();
        let live_uid = app.session.active().unwrap().uid;
        app.poll_startup_recovery();
        assert!(app.startup_recovery.is_some());
        assert!(app.session.recovery_dir.is_none());
        assert_eq!(app.session.documents().len(), 1);

        resume.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.startup_recovery.is_some() {
            app.poll_startup_recovery();
            assert!(std::time::Instant::now() < deadline, "startup recovery timed out");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        assert_eq!(app.session.recovery_dir.as_deref(), Some(dir.path()));
        assert_eq!(app.session.active().unwrap().uid, live_uid);
        let recovered = &app.session.documents()[1];
        assert_eq!(recovered.doc.title, "From the last session");
        assert!(recovered.is_dirty());
        let checkpoint = dir.path().join(format!("{}.designcraft", recovered.uid));
        assert!(checkpoint.is_file());
        app.run("file.close", json!({"index": 1})).unwrap();
        assert!(!checkpoint.exists(), "closing the recovered tab removes its checkpoint");
    }

    #[test]
    fn background_open_accepts_legacy_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"title": "Legacy layout"})).unwrap();
        let result = app.run("file.serialize", json!({})).unwrap();
        let bytes = lantern_design_engine::cmd::base64_decode(result["base64"].as_str().unwrap());
        let mut reader = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        for (index, ext) in ["designcraft", "dcdoc"].into_iter().enumerate() {
            let path = dir.path().join(format!("Legacy layout.{ext}"));
            std::fs::write(&path, &bytes).unwrap();
            reader.open_in_background(path.to_string_lossy().into_owned(), false).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !reader.opening.is_empty() {
                reader.poll_opening(&ctx);
                assert!(std::time::Instant::now() < deadline, "opening {ext} timed out");
                if !reader.opening.is_empty() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            assert_eq!(reader.session.documents().len(), index + 1, "opening {ext}: {}", reader.ui.status);
            assert_eq!(reader.session.active().unwrap().doc.title, "Legacy layout");
        }
    }

    #[test]
    fn background_opens_keep_request_order_when_later_reads_finish_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
        let mut sends = Vec::new();
        for title in ["First", "Second"] {
            let path = dir.path().join(format!("{title}.ldesign")).to_string_lossy().into_owned();
            let mut writer = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
            writer.run("file.new", json!({"title": title})).unwrap();
            writer.run("file.saveAs", json!({"path": path})).unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let read_document = lantern_design_engine::cmd::read_document(&path, &cancel).unwrap();
            let (send, read) = std::sync::mpsc::channel();
            app.opening.push(Opening { path, name: title.into(), cancel, read });
            let fonts = read_document.font_rows();
            sends.push((send, (read_document, fonts)));
        }
        let (second, second_document) = sends.pop().unwrap();
        assert!(second.send(Ok(second_document)).is_ok());
        let ctx = egui::Context::default();
        app.poll_opening(&ctx);
        assert!(app.session.documents().is_empty(), "a later read waits for its predecessor");
        let (first, first_document) = sends.pop().unwrap();
        assert!(first.send(Ok(first_document)).is_ok());
        app.poll_opening(&ctx);
        let titles: Vec<_> = app.session.documents().iter().map(|document| document.doc.title.as_str()).collect();
        assert_eq!(titles, ["First", "Second"]);
        assert_eq!(app.session.active().unwrap().doc.title, "Second");
    }
}
