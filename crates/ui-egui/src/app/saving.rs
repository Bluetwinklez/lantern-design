// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::cmd::{SaveRequest, WrittenSave};
use lantern_design_engine::io::FileStamp;
use lantern_design_engine::{EngineError, file_access};

use super::{DesignApp, FileOutput, Value, dialogs::Dialog, json};
use crate::i18n::{engine_error, tr};
use crate::menus::run::After;

pub(crate) struct Saving {
    completion: SaveCompletion,
    result: Receiver<Result<WrittenSave, EngineError>>,
    worker: std::thread::JoinHandle<()>,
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
        let doc = self.session.active().ok_or_else(|| engine_error(&self.ui.language, &EngineError::NoDocument))?;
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
                Ok(result) => {
                    self.offer_legacy_recent_removal(id, completion.source, &result);
                    (completion.after)(self)
                }
                Err(EngineError::SaveConflict { path, stamp }) => Ok(self.confirm_save_conflict(completion, path, stamp)),
                Err(error) => {
                    let message = engine_error(&self.ui.language, &error);
                    self.status(message.clone());
                    Err(message)
                }
            };
        }
        let request = SaveRequest::capture(&mut self.session, &completion.params, id == "file.saveACopy")
            .map_err(|error| engine_error(&self.ui.language, &error))?;
        let (result, worker) = super::opening::spawn_joinable_file_job(
            "lantern-design-save",
            self.egui_ctx.clone(),
            EngineError::Other("The file could not be saved".into()),
            move || request.write(),
        )
        .map_err(|e| format!("{}: {e}", tr(&self.ui.language, "Could not start saving the file")))?;
        self.saving = Some(Saving { completion, result, worker });
        self.status(tr(&self.ui.language, "Saving…"));
        Ok(json!({"waiting": true}))
    }

    /// Let the writer finish before the host inspects the live documents for recovery.
    pub fn finish_save_on_exit(&mut self) {
        let Some(Saving { completion, result, worker }) = self.saving.take() else { return };
        let _ = worker.join();
        match result.recv() {
            Ok(Ok(written)) => {
                let _ = written.finish(&mut self.session, completion.id, completion.params);
            }
            Ok(Err(error)) => log::warn!("Could not finish saving on exit: {error}"),
            Err(error) => log::warn!("Save worker disconnected on exit: {error}"),
        }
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
        let SaveCompletion { uid, id, params, after, source, .. } = completion;
        let result = result.map_err(|error| engine_error(&self.ui.language, &error)).and_then(|written| {
            written
                .finish(&mut self.session, id, params)
                .ok_or_else(|| tr(&self.ui.language, "The file was written, but the document changed while saving").to_string())
        });
        match result {
            Ok(result) => {
                self.offer_legacy_recent_removal(id, source, &result);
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

    fn offer_legacy_recent_removal(&mut self, id: &str, source: Option<String>, result: &Value) {
        let extension = |path: &str| {
            std::path::Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(lantern_design_engine::SaveFormat::LanternDesign.extension()))
        };
        if id == "file.saveAs"
            && result["path"].as_str().is_some_and(extension)
            && let Some(source) = source
            && !extension(&source)
            && std::path::Path::new(&source).extension().and_then(|ext| ext.to_str()).is_some_and(lantern_design_engine::cmd::is_native_extension)
            && self.session.prefs.recent_files.contains(&source)
        {
            self.legacy_recent_to_remove = Some(source);
        }
    }

    pub(crate) fn remove_legacy_recent(&mut self) {
        if let Some(path) = self.legacy_recent_to_remove.take() {
            self.session.prefs.recent_files.retain(|recent| recent != &path);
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

    #[test]
    fn save_as_offers_to_remove_only_the_original_legacy_recent_entry() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("Layout.designcraft");
        let current = dir.path().join("Layout.ldesign");
        let mut app = DesignApp::new(Session::new(), crate::Services::default());
        app.run("file.new", json!({})).unwrap();
        let serialized = app.run("file.serialize", json!({})).unwrap();
        std::fs::write(&legacy, lantern_design_engine::cmd::base64_decode(serialized["base64"].as_str().unwrap())).unwrap();
        app.run("file.open", json!({"path": legacy})).unwrap();
        app.run("app.saveDialog", json!({"path": current})).unwrap();
        assert_eq!(app.legacy_recent_to_remove.as_deref(), legacy.to_str());
        assert!(app.session.prefs.recent_files.iter().any(|path| Some(path.as_str()) == legacy.to_str()));

        app.remove_legacy_recent();
        assert_eq!(app.session.prefs.recent_files.iter().map(String::as_str).collect::<Vec<_>>(), [current.to_str().unwrap()]);
        assert!(legacy.is_file());
    }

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
    fn swatch_export_uses_a_worker_with_background_saves_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Swatches.ase");
        let services = crate::Services { export_in_background: true, ..Default::default() };
        let mut app = DesignApp::new(Session::new(), services);
        app.run("file.new", json!({})).unwrap();
        let synchronous = app.run("swatch.save", json!({})).unwrap();
        let expected = lantern_design_engine::cmd::base64_decode(synchronous["base64"].as_str().unwrap());
        assert_eq!(app.run("app.saveSwatches", json!({"path": path})).unwrap()["waiting"], true);
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.exporting.is_some() {
            app.poll_exporting(&ctx);
            assert!(Instant::now() < deadline, "swatch export worker did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(std::fs::read(path).unwrap(), expected);
    }

    #[test]
    fn control_saves_reject_an_in_flight_background_save() {
        use crate::control::{ControlRequest, Outcome, handle};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("document.ldesign");
        let blocked = dir.path().join("blocked.ldesign");
        let services = crate::Services { save_in_background: true, ..Default::default() };
        let mut app = DesignApp::new(Session::new(), services);
        app.run("file.new", json!({})).unwrap();
        app.run("file.saveAs", json!({"path": path})).unwrap();
        app.run("frame.create", json!({"rect": [10, 10, 80, 80]})).unwrap();
        assert_eq!(app.run("app.save", json!({})).unwrap()["waiting"], true);

        let ctx = egui::Context::default();
        let busy = app.check_file_write_idle().unwrap_err();
        for (method, params) in [
            ("app.save", json!({"path": path})),
            ("engine.execute", json!({"command": "file.save", "params": {}})),
            ("engine.execute", json!({"command": "file.saveAs", "params": {"path": blocked}})),
            ("engine.execute", json!({"command": "file.saveACopy", "params": {"path": blocked}})),
        ] {
            let (request, _) = ControlRequest::new(method, params);
            assert!(matches!(handle(&mut app, &ctx, &request), Outcome::Done(reply) if reply == json!({"ok": false, "error": busy})));
        }
        assert!(!blocked.exists());
        finish_save_worker(&mut app);
        let (request, _) = ControlRequest::new("app.save", json!({}));
        assert!(matches!(handle(&mut app, &ctx, &request), Outcome::Done(reply) if reply["ok"] == true));
    }

    #[test]
    fn batch_package_and_print_yield_pending_file_jobs_and_honour_check_file_write_idle() {
        use crate::app::file_dialogs::testing::answer_with;

        for (output, package_with_path) in [
            (FileOutput::Batch, false),
            (FileOutput::Package, false),
            (FileOutput::Package, true),
            (FileOutput::Print, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("output");
            std::fs::create_dir(&target).unwrap();
            let services = crate::Services { save_in_background: true, ..Default::default() };
            let mut app = DesignApp::new(Session::new(), services);
            app.run("file.new", json!({"title": "Proof", "pages": 1})).unwrap();
            let request = |app: &mut DesignApp| {
                app.answer_dialogs(answer_with(Some(target.to_string_lossy().into_owned())));
                match output {
                    FileOutput::Batch => {
                        app.ui.dialog = Some(Dialog::new(crate::export_batch_dialog::ID, json!({
                            "job": {"fileName": "{document}", "folders": false, "versions": [{"name": "PDF", "format": "pdf"}]}
                        })));
                    }
                    FileOutput::Package if package_with_path => {
                        return app.run("app.packageDialog", json!({"dir": target}));
                    }
                    FileOutput::Package => {
                        // The Package dialog's final step after the options and instructions.
                        let asking = Dialog::new(crate::package_dialog::INSTRUCTIONS, json!({}));
                        crate::package_dialog::package_to_folder(app, false, json!(false), None, asking).unwrap();
                        app.settle_dialogs();
                        return Ok(Value::Null);
                    }
                    FileOutput::Print => {
                        // A range rejected by the worker before it can submit to a printer.
                        app.ui.dialog = Some(Dialog::new("print", json!({"range": "range", "pages": "999"})));
                    }
                }
                let result = crate::dialogs::confirm(app);
                app.settle_dialogs();
                result
            };

            let first = request(&mut app).unwrap();
            if matches!(output, FileOutput::Print) || package_with_path {
                assert_eq!(first, json!({"waiting": true}));
            }
            assert!(app.export_progress().is_some(), "{}", output.id());
            let busy = app.check_file_write_idle().unwrap_err();
            let second = request(&mut app);
            if matches!(output, FileOutput::Print) || package_with_path {
                assert_eq!(second.unwrap_err(), busy);
            }
            assert_eq!(app.ui.status, busy);
            assert_eq!(
                app.run("app.packageDialog", json!({"dir": target})).unwrap_err(),
                busy,
            );
            assert_eq!(
                app.save_with_completion("file.saveAs", json!({"path": dir.path().join("busy.ldesign")}), Box::new(|_| Ok(Value::Null))).unwrap_err(),
                busy,
            );
            // Dismiss the dialog reopened by the refused second request.
            app.ui.dialog = None;
            let deadline = Instant::now() + Duration::from_secs(10);
            let ctx = egui::Context::default();
            while app.exporting.is_some() {
                assert!(Instant::now() < deadline, "{} worker did not finish", output.id());
                app.poll_exporting(&ctx);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(app.check_file_write_idle().is_ok());
            assert!(app.export_progress().is_none());
            match output {
                FileOutput::Batch => assert!(target.join("Proof.pdf").is_file()),
                FileOutput::Package => assert!(target.join("Instructions.txt").is_file()),
                FileOutput::Print => {
                    let retry = app.ui.dialog.as_ref().unwrap();
                    assert_eq!(retry.id, "print");
                    assert_eq!(retry.s("pages"), "999");
                    assert!(!retry.s("status").is_empty());
                }
            }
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
    identity_epoch: u64,
    journal: Option<(String, Value)>,
    result: Receiver<Result<Value, EngineError>>,
    output: Option<(FileOutput, Option<Dialog>)>,
}

impl DesignApp {
    pub(crate) fn background_exports_enabled(&self) -> bool {
        (self.services.export_in_background || self.services.save_in_background) && !self.in_control
    }

    pub(crate) fn check_file_write_idle(&self) -> Result<(), String> {
        if self.saving.is_some() || self.exporting.is_some() {
            return Err(tr(&self.ui.language, "A save or export is already in progress").into());
        }
        Ok(())
    }

    pub(super) fn start_file_output(
        &mut self, output: FileOutput, params: Value, retry: &mut Option<Dialog>,
    ) -> Result<Value, String> {
        use lantern_design_engine::cmd::{ExportSnapshot, find_command};

        let id = output.id();
        let snapshot = ExportSnapshot::capture(&mut self.session, id, &params).map_err(|error| engine_error(&self.ui.language, &error))?;
        let journal = find_command(id).filter(|spec| spec.journal).map(|_| (id.to_string(), params.clone()));
        let waiting = self.export_in_background(journal, move || snapshot.write(id, &params))?;
        if let Some(job) = &mut self.exporting {
            job.output = Some((output, retry.take()));
        }
        Ok(waiting)
    }

    pub(crate) fn export_progress(&self) -> Option<&'static str> {
        let job = self.exporting.as_ref()?;
        Some(
            job.output.as_ref()
                .and_then(|(output, _)| lantern_design_engine::cmd::find_command(output.id()))
                .map_or("Exporting…", |spec| spec.label),
        )
    }

    pub(crate) fn export_in_background(
        &mut self,
        journal: Option<(String, Value)>,
        task: impl FnOnce() -> Result<Value, EngineError> + Send + 'static,
    ) -> Result<Value, String> {
        self.check_file_write_idle()?;
        let st = self.session.active().ok_or_else(|| engine_error(&self.ui.language, &EngineError::NoDocument))?;
        let result = super::opening::spawn_file_job(
            "lantern-design-export",
            self.egui_ctx.clone(),
            EngineError::Other("The export failed".into()),
            task,
        )
        .map_err(|e| format!("{}: {e}", tr(&self.ui.language, "Could not start the export")))?;
        self.exporting = Some(Exporting {
            uid: st.uid, revision: st.revision, identity_epoch: st.identity_epoch, journal, result, output: None,
        });
        self.status(tr(&self.ui.language, "Exporting…"));
        if let Some(ctx) = &self.egui_ctx {
            ctx.request_repaint();
        }
        Ok(json!({"waiting": true}))
    }

    pub(super) fn poll_exporting(&mut self, ctx: &egui::Context) {
        let Some(job) = self.exporting.take() else { return };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(EngineError::Other("The export failed".into())),
            Err(TryRecvError::Empty) => {
                self.exporting = Some(job);
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
                return;
            }
        };
        let matches_snapshot = |st: &lantern_design_engine::DocState| {
            st.uid == job.uid && st.revision == job.revision && st.identity_epoch == job.identity_epoch
        };
        let current = self.session.documents().iter().any(matches_snapshot);
        let active = self.session.active().is_some_and(matches_snapshot);
        if current && result.is_ok()
            && let Some(entry) = job.journal
        {
            self.session.journal.push(entry);
        }
        let result = result.map_err(|error| engine_error(&self.ui.language, &error));
        if let Some((output, retry)) = job.output {
            let _ = self.finish_file_output(output, result, retry.filter(|_| active));
        } else {
            match result {
                Ok(_) if current => self.status(tr(&self.ui.language, "Export complete")),
                Ok(_) => self.status(String::new()),
                Err(error) => self.status(error),
            }
        }
    }
}
