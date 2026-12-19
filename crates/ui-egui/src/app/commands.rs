// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use super::{DesignApp, UiRequest, Value, canvas, dialogs, json, menus};

#[derive(Clone, Copy)]
pub(crate) enum FileOutput {
    Batch,
    Package,
    Print,
}

impl FileOutput {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Batch => "file.exportBatch",
            Self::Package => "file.package",
            Self::Print => "file.print",
        }
    }

    fn status(self, language: &str, result: &Value) -> String {
        use crate::i18n::tr;
        let file_count = || result["files"].as_array().map_or(0, Vec::len).to_string();
        match self {
            Self::Batch => tr(language, "Exported {n} files").replace("{n}", &file_count()),
            Self::Package => tr(language, "Packaged {count} files into {dir}")
                .replace("{count}", &file_count())
                .replace("{dir}", result["dir"].as_str().unwrap_or("")),
            Self::Print => tr(language, "Sent {count} page(s) to {printer}")
                .replace("{count}", &result["pages"].to_string())
                .replace("{printer}", result["printer"].as_str().unwrap_or_else(|| tr(language, "the default printer"))),
        }
    }
}

impl DesignApp {
    pub(crate) fn run_file_output(&mut self, output: FileOutput, params: Value, retry: Option<dialogs::Dialog>) -> Result<Value, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Err(error) = self.check_file_write_idle() {
                return self.finish_file_output(output, Err(error), retry);
            }
            if self.background_exports_enabled() {
                let mut retry = retry;
                return match self.start_file_output(output, params, &mut retry) {
                    Ok(waiting) => Ok(waiting),
                    Err(error) => self.finish_file_output(output, Err(error), retry),
                };
            }
        }
        let result = self.run(output.id(), params);
        self.finish_file_output(output, result, retry)
    }

    pub(super) fn finish_file_output(
        &mut self, output: FileOutput, result: Result<Value, String>, retry: Option<dialogs::Dialog>,
    ) -> Result<Value, String> {
        match &result {
            Ok(value) => self.status(output.status(&self.ui.language, value)),
            Err(error) => {
                self.status(error.clone());
                if self.ui.dialog.is_none()
                    && let Some(mut dialog) = retry
                {
                    dialog.fields.insert("status".into(), json!(error));
                    self.ui.dialog = Some(dialog);
                }
            }
        }
        result
    }

    /// THE entry point for every action (menus, shortcuts, palette, panels, control channel).
    pub fn run(&mut self, id: &str, params: Value) -> Result<Value, String> {
        self.run_with_open_fonts(id, params, None)
    }

    pub(super) fn run_with_open_fonts(&mut self, id: &str, params: Value, font_rows: Option<Vec<Value>>) -> Result<Value, String> {
        if let Some(r) = menus::run_ui(self, id, &params) {
            return r;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(id, "file.save" | "file.saveAs" | "file.saveACopy") {
            self.check_file_write_idle()?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.background_exports_enabled() && params["dryRun"] != true {
            let output = match id {
                "file.exportBatch" if params["dir"].is_string() => Some(FileOutput::Batch),
                "file.package" if params["dir"].is_string() => Some(FileOutput::Package),
                "file.print" => Some(FileOutput::Print),
                _ => None,
            };
            if let Some(output) = output {
                return self.run_file_output(output, params, None);
            }
        }
        // Only user-initiated runs touch the system clipboard, never the control channel's.
        let system_clipboard = !self.in_control && !self.control_input_frame.load(std::sync::atomic::Ordering::Relaxed);
        let mut params = if system_clipboard {
            match self.with_system_clipboard(id, params) {
                super::clipboard::Pasted::Params(params) => params,
                super::clipboard::Pasted::Image(image) => return self.paste_clipboard_image(image),
            }
        } else {
            params
        };
        // Vector art copied in another app (Illustrator, Lantern Vector, Figma) is SVG markup on the
        // system clipboard: with no insertion point it pastes as editable paths where text would go.
        let typing = self.session.active().is_some_and(|d| d.selection.text.is_some());
        let id = match params.as_object_mut() {
            Some(o) if id == "edit.paste" && !typing && o.get("text").and_then(Value::as_str).is_some_and(lantern_design_engine::cmd::is_svg_markup) => {
                if let Some(svg) = o.remove("text") {
                    o.insert("svg".into(), svg);
                }
                "edit.pasteSvg"
            }
            _ => id,
        };
        // Copied objects paste on the spread in view.
        if matches!(id, "edit.paste" | "edit.pasteInPlace" | "edit.pasteSvg")
            && let Some(spread) = canvas::current_spread(self)
            && let Some(p) = params.as_object_mut()
        {
            p.entry("spread").or_insert(json!(spread));
        }
        let r = self.session.execute(id, &params);
        self.after_engine();
        let r = r.map_err(|error| {
            let message = crate::i18n::engine_error(&self.ui.language, &error);
            self.status(message.clone());
            if self.in_control { error.to_string() } else { message }
        });
        match &r {
            // Copied text goes to the system clipboard too, whichever way Copy was chosen.
            Ok(v) if system_clipboard && matches!(id, "edit.copy" | "edit.cut") => {
                let text = match v.get("text").and_then(Value::as_str) {
                    Some(t) => {
                        self.object_clip_text = None;
                        self.object_clip_change = None;
                        Some(t.to_string())
                    }
                    None if !self.native_menu => {
                        self.object_clip_text = Some(lantern_design_engine::cmd::copied_objects_text(&self.session));
                        self.object_clip_change = None;
                        self.object_clip_text.clone()
                    }
                    None => {
                        // Empty text counts as no text, as Paste reads it.
                        self.object_clip_text = self.services.clipboard_text.as_mut().and_then(|f| f()).filter(|t| !t.is_empty());
                        self.object_clip_change = self.services.clipboard_change.as_mut().and_then(|f| f());
                        None
                    }
                };
                if let (Some(t), Some(ctx)) = (text, &self.egui_ctx) {
                    ctx.copy_text(t);
                    ctx.request_repaint();
                }
            }
            _ => {}
        }
        if r.is_ok() && matches!(id, "file.open" | "file.openIdml" | "file.openBytes") {
            if self.ui.dialog.as_ref().is_some_and(|d| d.id == "findFont") {
                self.ui.dialog = None;
            }
            let fonts = font_rows.map(Value::Array).map_or_else(|| self.session.execute("font.list", &json!({})), Ok);
            match fonts {
                Ok(fonts) if fonts.as_array().is_some_and(|fonts| fonts.iter().any(|f| f["missing"] == true || f["styleMissing"] == true)) => {
                    self.ui.dialog = Some(dialogs::Dialog::new("findFont", json!({"_fonts": fonts, "onOpen": true})));
                }
                Err(e) => self.status(crate::i18n::engine_error(&self.ui.language, &e)),
                _ => {}
            }
        }
        if r.is_ok()
            && matches!(id, "font.replace" | "font.reload" | "edit.undo" | "edit.redo")
            && let Some(dialog) = self.ui.dialog.as_mut().filter(|d| d.id == "findFont")
        {
            dialog.fields.remove("_fonts");
        }
        r
    }

    /// Handle requests produced by tools/commands (dialogs, view changes, file pickers).
    pub fn after_engine(&mut self) {
        let reqs = std::mem::take(&mut self.session.ui_requests);
        for r in reqs {
            let was_find = self.ui.dialog.as_ref().is_some_and(|d| d.id == "findChange");
            match r {
                UiRequest::Dialog { id, params } if id == "colorTheme" => dialogs::open_color_theme(self, params),
                UiRequest::Dialog { id, params } if id == "frameSize" => self.ui.dialog = Some(dialogs::frame_size_dialog(self, params)),
                UiRequest::Dialog { id, params } => self.ui.dialog = Some(dialogs::Dialog::new(&id, params)),
                UiRequest::View { params } => canvas::apply_view_request(self, &params),
                UiRequest::Pick { purpose, params } => {
                    let _ = params;
                    let _ = self.pick_and_open(&purpose);
                }
            }
            // Release only when the request actually replaces Find, including a native PDF picker.
            if was_find && self.ui.dialog.as_ref().is_none_or(|d| d.id != "findChange") {
                self.session.reset_find_scope();
            }
        }
        // New documents get a fitted view.
        if let Some(st) = self.session.active() {
            let uid = st.uid;
            self.views.entry(uid).or_default();
        } else if self.session.documents().is_empty() {
            self.layer_items.update(None);
            self.canvas.layout.get_mut().release_document();
            self.canvas.invalidate_texture();
            if let Some((canvas, _)) = self.other_pane.as_mut() {
                canvas.layout.get_mut().release_document();
                canvas.invalidate_texture();
            }
        }
    }

    pub fn select_tool(&mut self, id: &str) {
        let _ = self.run("tool.select", json!({"tool": id}));
        self.ui.flyout = None;
    }
}
