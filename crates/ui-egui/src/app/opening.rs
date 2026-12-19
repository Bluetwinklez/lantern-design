// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Opening a document file without stopping the UI: the file is read and parsed on a worker
//! thread ([`lantern_design_engine::cmd::read_document`]), and `file.open` opens what it read on a
//! later frame. A large file with embedded images takes seconds to read; the status line says
//! which file is opening, and Esc stops waiting for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::EngineError;
use lantern_design_engine::cmd::ReadDocument;

use super::{DesignApp, Value, json};
use crate::i18n::{engine_error, tr};

/// A native file job gets the caller's file roots and wakes egui when it has an answer.
pub(crate) fn spawn_file_job<T: Send + 'static, E: Send + 'static>(
    name: &str,
    wake: Option<egui::Context>,
    panic_error: E,
    job: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> std::io::Result<Receiver<Result<T, E>>> {
    let (send, receive) = std::sync::mpsc::channel();
    let roots = lantern_design_engine::file_access::current();
    std::thread::Builder::new().name(name.into()).spawn(move || {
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
    Ok(receive)
}

/// A document file being read on a worker thread.
pub(crate) struct Opening {
    path: String,
    /// The file name, for the status line and the alert.
    name: String,
    cancel: Arc<AtomicBool>,
    read: Receiver<Result<(ReadDocument, Vec<Value>), OpenFailure>>,
}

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
