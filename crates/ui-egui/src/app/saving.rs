// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::cmd::{SaveRequest, WrittenSave};

use super::{DesignApp, Value, json};
use crate::menus::run::After;

pub(crate) struct Saving {
    uid: u64,
    id: &'static str,
    params: Value,
    result: Receiver<Result<WrittenSave, String>>,
    after: After,
}

impl DesignApp {
    pub(crate) fn save_with_completion(&mut self, id: &'static str, params: Value, after: After) -> Result<Value, String> {
        if !self.services.save_in_background || self.in_control {
            let result = self.run(id, params)?;
            return if id == "file.saveACopy" { Ok(result) } else { after(self) };
        }
        // Serialize writes, including Save a Copy to a path another save may be replacing.
        self.check_file_write_idle()?;
        let uid = self.session.active().ok_or("no document")?.uid;
        let request = SaveRequest::capture(&mut self.session, &params, id == "file.saveACopy").map_err(|e| e.to_string())?;
        let result = super::opening::spawn_file_job("lantern-design-save", self.egui_ctx.clone(), "The file could not be saved".into(), move || {
            request.write().map_err(|e| e.to_string())
        })
        .map_err(|e| format!("Could not start saving the file: {e}"))?;
        self.saving = Some(Saving { uid, id, params, result, after });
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
            Err(TryRecvError::Disconnected) => Err("The file could not be saved".into()),
        };
        let result = result.and_then(|written| {
            written
                .finish(&mut self.session, saving.id, saving.params)
                .ok_or_else(|| "The file was written, but the document changed while saving".to_string())
        });
        match result {
            Ok(_) => {
                self.status(String::new());
                self.after_engine();
                if let Err(e) = (saving.after)(self) {
                    self.status(e);
                }
            }
            Err(e) => {
                if self.quitting.as_ref().and_then(|q| q.saving) == Some(saving.uid) {
                    self.cancel_quit();
                }
                self.status(e);
            }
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
