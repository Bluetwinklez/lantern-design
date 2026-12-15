// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Opening a document file without stopping the UI: the file is read and parsed on a worker
//! thread ([`lantern_design_engine::cmd::read_document`]), and `file.open` opens what it read on a
//! later frame. A large file with embedded images takes seconds to read; the status line says
//! which file is opening, and Esc stops waiting for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::cmd::ReadDocument;

use super::{DesignApp, Value, json};

/// A native file job gets the caller's file roots and wakes egui when it has an answer.
pub(crate) fn spawn_file_job<T: Send + 'static>(
    name: &str,
    wake: Option<egui::Context>,
    panic_message: String,
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> std::io::Result<Receiver<Result<T, String>>> {
    let (send, receive) = std::sync::mpsc::channel();
    let roots = lantern_design_engine::file_access::current();
    std::thread::Builder::new().name(name.into()).spawn(move || {
        use lantern_design_engine::file_access::{confine, unconfined};
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match roots.as_ref() {
            Some(roots) => confine(Some(roots), job),
            None => unconfined(job),
        }))
        .unwrap_or(Err(panic_message));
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
    read: Receiver<Result<(ReadDocument, Vec<Value>), String>>,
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
        let failed = format!("{path}: the file could not be read");
        let read = spawn_file_job("lantern-design-open", self.egui_ctx.clone(), failed, move || {
            if recent && !lantern_design_engine::io::is_file(&worker_path) {
                return Err(format!("{worker_path} can't be found: it was moved, renamed or deleted, or its disk isn't connected"));
            }
            let document = lantern_design_engine::cmd::read_document(&worker_path, &worker_cancel).map_err(|e| e.to_string())?;
            let fonts = document.font_rows();
            Ok((document, fonts))
        })
        .map_err(|e| format!("{path}: could not start opening the file: {e}"))?;
        self.opening.push(Opening { path, name, cancel, read });
        self.show_opening();
        Ok(Value::Null)
    }

    /// The status line while files are read: the first one still opening.
    fn show_opening(&mut self) {
        if let Some(name) = self.opening.first().map(|o| o.name.clone()) {
            self.status(crate::i18n::tr(&self.ui.language, "Opening {name}…").replace("{name}", &name));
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
            self.status(crate::i18n::tr(&self.ui.language, "Opening cancelled"));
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
                    let lost = format!("{}: the file could not be read", o.path);
                    done.push((o, Err(lost)));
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
                Err(e) => {
                    let alert = json!({"title": "Can't Open the File", "file": o.name, "message": e});
                    self.status(e);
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
    fn background_opens_keep_request_order_when_later_reads_finish_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = DesignApp::new(lantern_design_engine::Session::new(), crate::Services::default());
        let mut sends = Vec::new();
        for title in ["First", "Second"] {
            let path = dir.path().join(format!("{title}.designcraft")).to_string_lossy().into_owned();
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
