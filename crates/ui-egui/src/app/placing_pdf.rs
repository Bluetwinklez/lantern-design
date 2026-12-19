// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::sync::mpsc::{Receiver, TryRecvError};

use lantern_design_engine::EngineError;
use lantern_design_engine::cmd::PreparedPdf;

use super::{DesignApp, Value, dialogs, json};
use crate::i18n::{engine_error, tr};

struct Placement {
    path: String,
    uid: u64,
    revision: u64,
    append: bool,
    rest: Vec<String>,
}

impl Placement {
    fn target(&self, app: &DesignApp) -> Option<usize> {
        app.session.documents().iter().position(|st| st.uid == self.uid && st.revision == self.revision)
    }
}

pub(crate) struct InspectingPdf {
    placement: Placement,
    choice: Option<(u64, String)>,
    read: Receiver<Result<PreparedPdf, EngineError>>,
}

pub(crate) struct NativePdf {
    placement: Placement,
    pdf: PreparedPdf,
}

impl DesignApp {
    pub(super) fn inspect_pdf(&mut self, path: String, append: bool, rest: Vec<String>) -> Result<Value, String> {
        if self.inspecting_pdf.is_some() || self.prepared_pdf.is_some() {
            return Err(tr(&self.ui.language, "A PDF import is already in progress").into());
        }
        let st = self.session.active().ok_or_else(|| engine_error(&self.ui.language, &EngineError::NoDocument))?;
        let worker_path = path.clone();
        let failed = EngineError::Other("The PDF could not be read".into());
        let read = super::opening::spawn_file_job("lantern-design-pdf-place", self.egui_ctx.clone(), failed, move || PreparedPdf::read(worker_path))
            .map_err(|e| format!("{path}: {}: {e}", tr(&self.ui.language, "Could not start reading the PDF")))?;
        let placement = Placement { path, uid: st.uid, revision: st.revision, append, rest };
        self.inspecting_pdf = Some(InspectingPdf { placement, choice: None, read });
        self.status(tr(&self.ui.language, "Reading PDF…"));
        Ok(Value::Null)
    }

    pub(super) fn poll_pdf_inspection(&mut self, ctx: &egui::Context) {
        if self.prepared_pdf.is_some()
            && !self.ui.dialog.as_ref().is_some_and(|d| d.id == "pdfImport" && d.fields.get("inspected").and_then(Value::as_bool) == Some(true))
        {
            self.prepared_pdf = None;
        }
        let Some(job) = self.inspecting_pdf.take() else { return };
        if job.placement.target(self).is_none() {
            self.status(tr(&self.ui.language, "PDF import cancelled: the originating document changed or closed"));
            return;
        }
        let result = match job.read.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.inspecting_pdf = Some(job);
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
                return;
            }
            Err(TryRecvError::Disconnected) => Err(EngineError::Other("The PDF could not be read".into())),
        };
        if self.ui.dialog.is_some() {
            self.status(tr(&self.ui.language, "Place cancelled while a dialog is open"));
            return;
        }
        self.status(String::new());
        match result {
            Ok(pdf) => {
                let pages = pdf.pages();
                self.prepared_pdf = Some(NativePdf { placement: job.placement, pdf });
                if pages > 1 && job.choice.is_none() {
                    self.ui.dialog = Some(dialogs::Dialog::new("pdfImport", json!({"inspected": true, "page": "1", "pages": pages})));
                } else if let Err(e) = self.place_inspected_pdf(job.choice) {
                    self.status(e);
                }
            }
            Err(error) => {
                let lang = &self.ui.language;
                let message = engine_error(lang, &error);
                let alert = json!({"title": tr(lang, "Can't Place the File"), "file": job.placement.path, "message": message});
                self.ui.dialog = Some(dialogs::Dialog::new("alert", alert));
                self.status(message);
            }
        }
    }

    pub(crate) fn confirm_inspected_pdf(&mut self, page: u64, crop: String) -> Result<Value, String> {
        let NativePdf { placement, pdf } = self.prepared_pdf.take().ok_or_else(|| tr(&self.ui.language, "PDF import cancelled: no pending file"))?;
        if placement.target(self).is_none() {
            return Err(tr(&self.ui.language, "PDF import cancelled: the originating document changed or closed").into());
        }
        let worker_crop = crop.clone();
        let read = super::opening::spawn_file_job(
            "lantern-design-pdf-place",
            self.egui_ctx.clone(),
            EngineError::Other("The PDF page could not be read".into()),
            move || Ok(pdf.prepare(Some(page), Some(&worker_crop))),
        )
        .map_err(|e| format!("{}: {e}", tr(&self.ui.language, "Could not start reading the PDF page")))?;
        self.inspecting_pdf = Some(InspectingPdf { placement, choice: Some((page, crop)), read });
        self.status(tr(&self.ui.language, "Reading PDF…"));
        Ok(Value::Null)
    }

    fn place_inspected_pdf(&mut self, choice: Option<(u64, String)>) -> Result<Value, String> {
        let NativePdf { placement, pdf } = self.prepared_pdf.take().ok_or_else(|| tr(&self.ui.language, "PDF import cancelled: no pending file"))?;
        let index = placement.target(self).ok_or_else(|| tr(&self.ui.language, "PDF import cancelled: the originating document changed or closed"))?;
        self.run("file.activate", json!({"index": index}))?;
        // Activating can end a text composition. Check the revision again before consuming the read.
        if placement.target(self).is_none() {
            return Err(tr(&self.ui.language, "PDF import cancelled: the originating document changed or closed").into());
        }
        let mut params = json!({"path": placement.path});
        if placement.append || choice.is_some() {
            params["append"] = json!(placement.append);
        }
        if let Some((page, crop)) = choice {
            params["pdfPage"] = json!(page);
            params["pdfCrop"] = json!(crop);
        }
        self.session.staged_pdf = Some(pdf);
        let placed = self.place_file(params);
        // A command refused before its handler runs must also release the snapshot.
        self.session.staged_pdf = None;
        let placed = placed?;
        self.place_paths(placement.rest)?;
        Ok(placed)
    }
}
