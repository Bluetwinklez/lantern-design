// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::cmd::{SaveRequest, WrittenSave};
use lantern_design_engine::io::FileStamp;
use lantern_design_engine::{EngineError, file_access};

use super::{DesignApp, Value, json};
use crate::menus::run::After;

pub(crate) struct Saving {
    completion: SaveCompletion,
    result: Receiver<Result<WrittenSave, EngineError>>,
}

struct SaveCompletion {
    uid: u64,
    identity_epoch: u64,
    source: Option<String>,
    id: &'static str,
    params: Value,
    after: After,
    roots: Option<std::sync::Arc<file_access::AutomationRoots>>,
}

impl DesignApp {
    pub(crate) fn save_with_completion(&mut self, id: &'static str, params: Value, after: After) -> Result<Value, String> {
        if self.in_control {
            let result = self.run(id, params)?;
            return if id == "file.saveACopy" { Ok(result) } else { after(self) };
        }
        // Serialize writes, including Save a Copy to a path another save may be replacing.
        self.check_file_write_idle()?;
        let doc = self.session.active().ok_or("no document")?;
        let completion = SaveCompletion {
            uid: doc.uid,
            identity_epoch: doc.identity_epoch,
            source: doc.path.clone(),
            id,
            params,
            after,
            roots: file_access::current(),
        };
        if !self.services.save_in_background {
            let result = self.session.execute(id, &completion.params);
            self.after_engine();
            return match result {
                Ok(result) if id == "file.saveACopy" => Ok(result),
                Ok(_) => (completion.after)(self),
                Err(EngineError::SaveConflict { path, stamp }) => Ok(self.confirm_save_conflict(completion, path, stamp)),
                Err(error) => {
                    let message = error.to_string();
                    self.status(message.clone());
                    Err(message)
                }
            };
        }
        let request = SaveRequest::capture(&mut self.session, &completion.params, id == "file.saveACopy").map_err(|e| e.to_string())?;
        let result = super::opening::spawn_file_job(
            "lantern-design-save",
            self.egui_ctx.clone(),
            EngineError::Other("The file could not be saved".into()),
            move || request.write(),
        )
        .map_err(|e| format!("Could not start saving the file: {e}"))?;
        self.saving = Some(Saving { completion, result });
        self.status(crate::i18n::tr(&self.ui.language, "Saving…"));
        Ok(json!({"waiting": true}))
    }

    pub(super) fn poll_saving(&mut self, ctx: &egui::Context) {
        let Some(saving) = self.saving.take() else { return };
        let result = match saving.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.saving = Some(saving);
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
                return;
            }
            Err(TryRecvError::Disconnected) => Err(EngineError::Other("The file could not be saved".into())),
        };
        let completion = saving.completion;
        let result = match result {
            Err(EngineError::SaveConflict { path, stamp }) => {
                self.confirm_save_conflict(completion, path, stamp);
                return;
            }
            other => other,
        };
        let SaveCompletion { uid, id, params, after, .. } = completion;
        let result = result.map_err(|e| e.to_string()).and_then(|written| {
            written
                .finish(&mut self.session, id, params)
                .ok_or_else(|| "The file was written, but the document changed while saving".to_string())
        });
        match result {
            Ok(_) => {
                self.status(String::new());
                self.after_engine();
                if let Err(e) = after(self) {
                    self.status(e);
                }
            }
            Err(e) => {
                if self.quitting.as_ref().and_then(|q| q.saving) == Some(uid) {
                    self.cancel_quit();
                }
                self.status(e);
            }
        }
    }

    fn confirm_save_conflict(&mut self, completion: SaveCompletion, path: String, stamp: FileStamp) -> Value {
        self.status(String::new());
        let SaveCompletion { uid, identity_epoch, source, id, mut params, after, roots } = completion;
        self.ask_save_conflict(uid, path, Box::new(move |app, _| {
            if !app.session.active().is_some_and(|doc| doc.uid == uid && doc.identity_epoch == identity_epoch && doc.path == source) {
                return Ok(Value::Null);
            }
            params["overwriteStamp"] = json!(stamp);
            let retry = || app.save_with_completion(id, params, after);
            match roots.as_ref() {
                Some(roots) => file_access::confine(Some(roots), retry),
                None => file_access::unconfined(retry),
            }
        }));
        json!({"waiting": true})
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    use lantern_dialogs::{Answer, MessageResult, Request};
    use lantern_design_engine::Session;

    use super::*;

    fn finish_save_worker(app: &mut DesignApp) {
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.saving.is_some() {
            assert!(Instant::now() < deadline, "save worker did not finish");
            app.poll_saving(&ctx);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn changed_stamp_raises_the_save_prompt() {
        for (ext, save_in_background) in [("ldesign", false), ("designcraft", true), ("dcdoc", true)] {
            let dir = tempfile::tempdir().unwrap();
            let native = dir.path().join("original.ldesign");
            let path = dir.path().join(format!("Opened.{ext}"));
            let mut writer = Session::new();
            writer.execute("file.new", &json!({})).unwrap();
            writer.execute("file.saveAs", &json!({"path": native})).unwrap();
            std::fs::rename(&native, &path).unwrap();
            let original = std::fs::read(&path).unwrap();

            let services = crate::Services { save_in_background, ..Default::default() };
            let mut app = DesignApp::new(Session::new(), services);
            app.run("file.open", json!({"path": path})).unwrap();
            app.run("frame.create", json!({"rect": [10, 10, 80, 80]})).unwrap();
            // Change only the modification time, regardless of the filesystem's clock granularity.
            std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();

            let first_path = path.clone();
            app.answer_dialogs(move |request| {
                let Request::Message(message) = request else { panic!("expected an overwrite warning") };
                assert!(message.description.contains("changed on disk"));
                assert!(message.description.contains(first_path.to_str().unwrap()));
                Answer::Cancelled
            });
            assert_eq!(app.run("app.save", json!({})).unwrap(), json!({"waiting": true}));
            finish_save_worker(&mut app);
            assert!(app.file_dialogs_pending());
            app.settle_dialogs();
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert!(app.session.active().unwrap().is_dirty());

            let prompts = Arc::new(AtomicUsize::new(0));
            let seen = prompts.clone();
            app.answer_dialogs(move |request| {
                assert!(matches!(request, Request::Message(_)));
                if seen.fetch_add(1, Ordering::Relaxed) == 0 { Answer::Message(MessageResult::Yes) } else { Answer::Cancelled }
            });
            app.run("app.save", json!({})).unwrap();
            finish_save_worker(&mut app);
            assert!(app.file_dialogs_pending());
            // A different length after the first warning needs a fresh confirmation.
            std::fs::write(&path, b"new external contents").unwrap();
            app.settle_dialogs();
            finish_save_worker(&mut app);
            app.settle_dialogs();
            assert_eq!(prompts.load(Ordering::Relaxed), 2);
            assert_eq!(std::fs::read(&path).unwrap(), b"new external contents");
            assert!(app.session.active().unwrap().is_dirty());

            app.answer_dialogs(|request| {
                assert!(matches!(request, Request::Message(_)));
                Answer::Message(MessageResult::Yes)
            });
            app.run("app.save", json!({})).unwrap();
            finish_save_worker(&mut app);
            app.settle_dialogs();
            finish_save_worker(&mut app);
            assert!(!app.file_dialogs_pending());
            let doc = app.session.active().unwrap();
            assert!(!doc.is_dirty());
            assert_eq!(doc.path.as_deref(), path.to_str());
            let mut reopened = Session::new();
            reopened.execute("file.open", &json!({"path": path})).unwrap();
            assert_eq!(reopened.active().unwrap().doc.spreads[0].items.len(), 1);
        }
    }
}

pub(crate) struct Exporting {
    uid: u64,
    revision: u64,
    journal: Option<(String, Value)>,
    result: Receiver<Result<Value, String>>,
}

impl DesignApp {
    pub(crate) fn background_exports_enabled(&self) -> bool {
        self.services.save_in_background && !self.in_control
    }

    pub(crate) fn check_file_write_idle(&self) -> Result<(), String> {
        if self.saving.is_some() || self.exporting.is_some() {
            return Err("A save or export is already in progress".into());
        }
        Ok(())
    }

    pub(crate) fn export_in_background(
        &mut self,
        journal: Option<(String, Value)>,
        task: impl FnOnce() -> Result<Value, String> + Send + 'static,
    ) -> Result<Value, String> {
        self.check_file_write_idle()?;
        let st = self.session.active().ok_or("no document")?;
        let result = super::opening::spawn_file_job("lantern-design-export", self.egui_ctx.clone(), "The export failed".into(), task)
            .map_err(|e| format!("Could not start the export: {e}"))?;
        self.exporting = Some(Exporting { uid: st.uid, revision: st.revision, journal, result });
        self.status(crate::i18n::tr(&self.ui.language, "Exporting…"));
        Ok(json!({"waiting": true}))
    }

    pub(super) fn poll_exporting(&mut self, ctx: &egui::Context) {
        let Some(job) = self.exporting.take() else { return };
        match job.result.try_recv() {
            Ok(Ok(_)) => {
                // The output file describes the requested snapshot. Only current document
                // results can update document-specific UI.
                if self.session.documents().iter().any(|st| st.uid == job.uid && st.revision == job.revision) {
                    if let Some(entry) = job.journal {
                        self.session.journal.push(entry);
                    }
                    self.status(crate::i18n::tr(&self.ui.language, "Export complete"));
                } else {
                    self.status(String::new());
                }
            }
            Ok(Err(e)) => self.status(e),
            Err(TryRecvError::Disconnected) => self.status("The export failed"),
            Err(TryRecvError::Empty) => {
                self.exporting = Some(job);
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
        }
    }
}
