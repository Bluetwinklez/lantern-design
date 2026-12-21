// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
#[cfg(not(target_arch = "wasm32"))]
use super::DocState;
#[cfg(not(target_arch = "wasm32"))]
use super::bytes::from_bytes;
use super::bytes::{bytes_for_path, with_save_extension};
#[cfg(not(target_arch = "wasm32"))]
use super::open::load_document_fonts;
#[cfg(test)]
use super::place::image_place_tests;
use super::{Arc, EngineError, Result, Session, Value, bad, json, str_param};

pub(super) fn file_save(s: &mut Session, p: &Value) -> Result<Value> {
    save_now(s, p, false)
}

pub(super) fn file_save_a_copy(s: &mut Session, p: &Value) -> Result<Value> {
    save_now(s, p, true)
}

fn save_now(s: &mut Session, p: &Value, copy: bool) -> Result<Value> {
    let request = SaveRequest::new(s, p, copy)?;
    let saved = request.write_inner(false)?;
    saved.apply(s).ok_or_else(|| EngineError::Other("the document changed while saving".into()))
}

/// A save owns an immutable document snapshot, including its document font scope.
pub struct SaveRequest {
    uid: u64,
    identity_epoch: u64,
    revision: u64,
    doc: Arc<super::Document>,
    _fonts: Option<Arc<crate::FontScope>>,
    from: Option<String>,
    path: String,
    #[cfg(not(target_arch = "wasm32"))]
    rewritten: bool,
    #[cfg(not(target_arch = "wasm32"))]
    file_stamp: Option<crate::io::FileStamp>,
    #[cfg(not(target_arch = "wasm32"))]
    overwrite_stamp: Option<crate::io::FileStamp>,
    cache: Arc<crate::Cache>,
    copy: bool,
    embed: bool,
    allow_loss: bool,
    /// Preferences › File Handling › Keep a Backup Copy When Saving.
    #[cfg(not(target_arch = "wasm32"))]
    backup: bool,
}

impl SaveRequest {
    fn new(s: &Session, p: &Value, copy: bool) -> Result<Self> {
        let st = s.doc()?;
        let (requested, embed) = if copy {
            let path = str_param(p, "path").ok_or_else(|| bad("file.saveACopy", "missing `path`"))?;
            let embed = match p.get("embedLinks") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| bad("file.saveACopy", "`embedLinks` must be true or false"))?,
            };
            (Some(path), embed)
        } else {
            (str_param(p, "path"), false)
        };
        let path = requested
            .map(with_save_extension)
            // An in-place Save keeps the opened path, including legacy names.
            .or_else(|| st.path.clone())
            .ok_or_else(|| bad("file.save", "missing `path` (document has never been saved)"))?;
        Ok(Self {
            uid: st.uid,
            identity_epoch: st.identity_epoch,
            revision: st.revision,
            doc: st.doc.clone(),
            _fonts: st.fonts.clone(),
            from: st.path.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            rewritten: requested.is_some_and(|requested| requested != path.as_str()),
            #[cfg(not(target_arch = "wasm32"))]
            file_stamp: st.file_stamp,
            #[cfg(not(target_arch = "wasm32"))]
            overwrite_stamp: p.get("overwriteStamp").and_then(|stamp| serde_json::from_value(stamp.clone()).ok()),
            path,
            cache: s.cache.clone(),
            copy,
            embed,
            allow_loss: p.get("allowLoss").and_then(Value::as_bool).unwrap_or(false),
            #[cfg(not(target_arch = "wasm32"))]
            backup: s.prefs.backup_on_save,
        })
    }

    /// Match the preparation of the synchronous, journaled menu commands before taking a snapshot.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture(s: &mut Session, p: &Value, copy: bool) -> Result<Self> {
        if s.tool.composing() {
            s.end_composition()?;
        }
        s.stop_data_preview();
        s.discard_stale_find_scope();
        Self::new(s, p, copy)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn write(self) -> Result<WrittenSave> {
        self.write_inner(true)
    }

    fn write_inner(self, stream: bool) -> Result<WrittenSave> {
        #[cfg(target_arch = "wasm32")]
        let _ = stream;
        if !self.copy {
            crate::file_access::check_write(&self.path).map_err(EngineError::Other)?;
        }
        let destination = std::path::Path::new(&self.path);
        #[cfg(not(target_arch = "wasm32"))]
        let check_destination = {
            crate::file_access::check_write(destination).map_err(EngineError::Other)?;
            let path = self.path.as_str();
            let compare = self.overwrite_stamp.is_some()
                || (!self.rewritten && self.from.as_deref().is_some_and(|from| crate::io::same_save_path(from, path)));
            let expected = self.overwrite_stamp.or(self.file_stamp);
            move || {
                if compare
                    && let Some(stamp) = crate::io::destination_stamp(destination)?
                    && Some(stamp) != expected
                {
                    return Err(EngineError::SaveConflict { path: path.to_string(), stamp });
                }
                Ok(())
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        check_destination()?;
        #[cfg(not(target_arch = "wasm32"))]
        let mut warnings_early = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        if self.backup && !self.copy {
            // A failed backup does not stop the save; it is reported with the save's warnings.
            if let Err(error) = backup_existing(destination) {
                warnings_early.push(format!("could not keep a backup copy of {}: {error}", self.path));
            }
        }
        let from = self.from.as_deref().map(std::path::Path::new);
        let linked = crate::cmd::native_links::for_destination(&self.doc, from, destination);
        let links_changed = linked.is_some();
        let mut saved = linked.unwrap_or_else(|| (*self.doc).clone());
        crate::cmd::datamerge::refresh_relative_paths(&mut saved, destination);
        if self.embed {
            crate::cmd::native_links::embed_linked(&mut saved, "file.saveACopy")?;
        }
        let proxied = crate::cmd::native_links::with_proxies(&saved, || false);
        let proxies_made = proxied.is_some();
        let saved = proxied.unwrap_or(saved);
        let changed = self.copy || links_changed || proxies_made || saved.data_merge != self.doc.data_merge;
        let saved = if changed { Arc::new(saved) } else { self.doc.clone() };
        let mut warnings = crate::cmd::native_links::web_save_warnings(&saved);
        #[cfg(not(target_arch = "wasm32"))]
        warnings.extend(warnings_early);
        let buffered = || -> Result<(u64, Vec<String>)> {
            let (bytes, written) = bytes_for_path(&saved, &self.path, &self.cache, self.allow_loss)?;
            #[cfg(not(target_arch = "wasm32"))]
            crate::io::write_file_with(destination, self.rewritten, check_destination, |file| std::io::Write::write_all(file, &bytes))?;
            #[cfg(target_arch = "wasm32")]
            crate::io::write_file(&self.path, &bytes).map_err(EngineError::Other)?;
            Ok((bytes.len() as u64, written))
        };
        #[cfg(not(target_arch = "wasm32"))]
        let (bytes, written) = if stream && crate::SaveFormat::of_path(&self.path) == crate::SaveFormat::LanternDesign {
            (super::bytes::stream_to_path(&saved, &self.path, &self.cache, self.rewritten, check_destination)?, Vec::new())
        } else {
            buffered()?
        };
        #[cfg(target_arch = "wasm32")]
        let (bytes, written) = buffered()?;
        #[cfg(not(target_arch = "wasm32"))]
        let file_stamp = crate::io::destination_stamp(destination).ok().flatten();
        warnings.extend(written);
        let doc = (!self.copy).then(|| crate::cmd::native_links::after_save(&saved, destination).map_or(saved, Arc::new));
        let value = json!({"path": self.path, "bytes": bytes, "warnings": warnings});
        Ok(WrittenSave {
            uid: self.uid,
            identity_epoch: self.identity_epoch,
            revision: self.revision,
            original: self.doc,
            from: self.from,
            path: self.path,
            #[cfg(not(target_arch = "wasm32"))]
            file_stamp,
            doc,
            value,
        })
    }
}

/// The `.bak` copy of a file about to be replaced: `<name>.<ext>.bak` beside it. A file that does
/// not exist yet has nothing to keep; the copy is written atomically.
#[cfg(not(target_arch = "wasm32"))]
fn backup_existing(path: &std::path::Path) -> std::io::Result<()> {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Ok(());
    }
    let mut name = path.file_name().map(std::ffi::OsString::from).unwrap_or_default();
    name.push(".bak");
    let backup = path.with_file_name(name);
    crate::file_access::check_write(&backup).map_err(std::io::Error::other)?;
    let bytes = std::fs::read(path)?;
    crate::atomic::write_atomic(&backup, &bytes)
}

/// A successful atomic write of a document snapshot.
pub struct WrittenSave {
    uid: u64,
    identity_epoch: u64,
    revision: u64,
    original: Arc<super::Document>,
    from: Option<String>,
    path: String,
    #[cfg(not(target_arch = "wasm32"))]
    file_stamp: Option<crate::io::FileStamp>,
    doc: Option<Arc<super::Document>>,
    value: Value,
}

impl WrittenSave {
    fn apply(self, s: &mut Session) -> Option<Value> {
        let index = s.docs.iter().position(|st| {
            st.uid == self.uid && st.identity_epoch == self.identity_epoch && st.path == self.from
        })?;
        let st = &mut s.docs[index];
        let matches_snapshot = st.revision == self.revision && Arc::ptr_eq(&st.doc, &self.original);
        let changes_path = self.from.as_deref() != Some(self.path.as_str());
        if !matches_snapshot && (self.doc.is_none() || !changes_path) {
            if let Some(doc) = self.doc {
                // The snapshot reached disk even though the live edits are still unsaved.
                st.saved_revision = self.revision;
                st.saved_doc = doc;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    st.file_stamp = self.file_stamp;
                }
            }
            return None;
        }
        if let Some(doc) = self.doc {
            if matches_snapshot {
                if !Arc::ptr_eq(&doc, &st.doc) {
                    st.doc = doc.clone();
                    st.bump_revision();
                }
                st.saved_revision = st.revision;
            } else {
                // Save As wrote an older snapshot. Keep the live edits and their revision.
                if let Some(rebased) = crate::cmd::native_links::rebase_after_save_as(
                    &st.doc,
                    self.from.as_deref().map(std::path::Path::new),
                    std::path::Path::new(&self.path),
                ) {
                    st.doc = Arc::new(rebased);
                    st.bump_revision();
                }
                st.saved_revision = self.revision;
            }
            st.path = Some(self.path.clone());
            #[cfg(not(target_arch = "wasm32"))]
            {
                st.file_stamp = self.file_stamp;
            }
            st.saved_doc = doc;
            #[cfg(not(target_arch = "wasm32"))]
            {
                if !st.is_dirty() {
                    let recovery_dir = s.recovery_dir.clone();
                    crate::recovery::discard_document(s, index, recovery_dir.as_deref());
                }
                s.prefs.note_recent_file(&self.path);
            }
        }
        Some(self.value)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish(self, s: &mut Session, id: &'static str, params: Value) -> Option<Value> {
        let value = self.apply(s)?;
        s.journal.push((id.to_string(), params));
        s.discard_stale_find_scope();
        Some(value)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod snapshot_tests {
    use super::*;

    #[test]
    fn snapshot_save_refuses_a_rewritten_target_created_after_capture() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("snapshot.ldesign");
        let params = json!({"path": dir.path().join("snapshot.dcdoc")});
        let mut session = Session::new();
        session.execute("file.new", &json!({})).unwrap();
        let request = SaveRequest::capture(&mut session, &params, false).unwrap();
        std::fs::write(&target, b"existing file").unwrap();

        let error = request.write().err().expect("rewritten target must be protected");
        assert!(error.to_string().contains("snapshot.ldesign"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), b"existing file");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn stale_save_writes_the_snapshot_without_marking_new_edits_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot.ldesign");
        let params = json!({"path": path.to_str().unwrap()});
        let mut session = Session::new();
        session.execute("file.new", &json!({})).unwrap();
        let request = SaveRequest::capture(&mut session, &params, false).unwrap();
        session.execute("frame.create", &json!({"rect": [10, 10, 80, 80]})).unwrap();
        let written = request.write().unwrap();
        let saved = super::super::bytes::from_bytes(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved.spreads[0].items.is_empty());
        assert!(written.finish(&mut session, "file.saveAs", params).is_some());
        let current = session.active().unwrap();
        assert!(current.is_dirty());
        assert_eq!(current.path.as_deref(), path.to_str());
        assert_eq!(current.doc.spreads[0].items.len(), 1);
    }

    #[test]
    fn in_place_save_records_the_snapshot_even_if_editing_continues() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot.ldesign");
        let mut session = Session::new();
        session.execute("file.new", &json!({})).unwrap();
        session.execute("file.saveAs", &json!({"path": path})).unwrap();
        let edit = json!({"rect": [10, 10, 80, 80]});
        session.execute("frame.create", &edit).unwrap();
        let revision = session.doc().unwrap().revision;
        let params = json!({});
        let request = SaveRequest::capture(&mut session, &params, false).unwrap();
        session.execute("frame.create", &edit).unwrap();
        let written = request.write().unwrap();
        assert!(written.finish(&mut session, "file.save", params).is_none());
        let live = session.doc().unwrap();
        assert!(live.is_dirty());
        assert_eq!(live.saved_revision, revision);
        assert_eq!(live.saved_doc.spreads[0].items.len(), 1);
        session.execute("edit.undo", &json!({})).unwrap();
        assert!(!session.doc().unwrap().is_dirty());
    }

    #[test]
    fn edit_during_save_as_keeps_new_path_and_stays_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.ldesign");
        let destination = dir.path().join("renamed.ldesign");
        let params = json!({"path": destination});
        let mut session = Session::new();
        session.execute("file.new", &json!({})).unwrap();
        session.execute("file.saveAs", &json!({"path": original})).unwrap();
        let original_bytes = std::fs::read(&original).unwrap();

        let edit = json!({"rect": [10, 10, 80, 80]});
        session.execute("frame.create", &edit).unwrap();
        let snapshot_revision = session.doc().unwrap().revision;
        let request = SaveRequest::capture(&mut session, &params, false).unwrap();
        session.execute("frame.create", &edit).unwrap();
        let edited_revision = session.doc().unwrap().revision;
        let written = request.write().unwrap();
        let result = written.finish(&mut session, "file.saveAs", params.clone()).unwrap();

        let current = session.doc().unwrap();
        assert_eq!(result["path"], json!(destination));
        assert_eq!(current.path.as_deref(), destination.to_str());
        assert_eq!(current.saved_revision, snapshot_revision);
        assert_eq!(current.revision, edited_revision);
        assert!(current.is_dirty());
        assert_eq!(current.saved_doc.spreads[0].items.len(), 1);
        assert_eq!(current.doc.spreads[0].items.len(), 2);
        assert_eq!(session.prefs.recent_files.first().map(String::as_str), destination.to_str());
        assert_eq!(session.journal.last(), Some(&("file.saveAs".to_string(), params)));

        let result = session.execute("file.save", &json!({})).unwrap();
        assert_eq!(result["path"], json!(destination));
        assert!(!session.doc().unwrap().is_dirty());
        let saved = super::super::bytes::from_bytes(&std::fs::read(destination).unwrap()).unwrap();
        assert_eq!(saved.spreads[0].items.len(), 2);
        assert_eq!(std::fs::read(original).unwrap(), original_bytes);
    }
}

/// Which access a recovery command needs to the folder it is given.
#[derive(Clone, Copy)]
pub(super) enum FolderAccess {
    Read,
    Write,
    ReadWrite,
}

/// The recovery folder: `dir` when the command names one, else the session's own (set by the
/// host application, so not the automation roots' business). A named folder is checked against
/// the roots for `access`.
pub(super) fn recovery_dir(s: &Session, p: &Value, access: FolderAccess) -> Result<std::path::PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, p, access);
        Err(EngineError::Other("no recovery folder on the web".into()))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(named) = str_param(p, "dir") else {
            return s.recovery_dir.clone().ok_or_else(|| bad("file.recovery", "no recovery folder (give `dir`)"));
        };
        if matches!(access, FolderAccess::Read | FolderAccess::ReadWrite) {
            crate::file_access::check_read(named).map_err(EngineError::Other)?;
        }
        if matches!(access, FolderAccess::Write | FolderAccess::ReadWrite) {
            crate::file_access::check_write(named).map_err(EngineError::Other)?;
        }
        Ok(std::path::PathBuf::from(named))
    }
}

pub(super) fn can_revert(s: &Session) -> std::result::Result<(), String> {
    match s.active() {
        Some(d) if d.path.is_some() && d.is_dirty() => Ok(()),
        Some(d) if d.path.is_none() => Err("the document has never been saved".into()),
        Some(_) => Err("no changes since the last save".into()),
        None => Err("no document open".into()),
    }
}

pub(super) fn file_revert(s: &mut Session, _: &Value) -> Result<Value> {
    let path = s.doc()?.path.clone().ok_or_else(|| bad("file.revert", "the document has never been saved"))?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (bytes, stamp) = crate::io::read_document_file(&path)?;
        let mut d = if super::bytes::detect_format(&path, &bytes) == Some(lantern_file_formats::Format::Idml) {
            crate::cmd::interchange::import_idml_confined(&bytes, Some(std::path::Path::new(&path))).map_err(|e| EngineError::Other(e.to_string()))?
        } else {
            from_bytes(&bytes)?
        };
        // As opened again: the fonts beside it now (unchanged files are shared, not read again),
        // its linked files found again.
        let (fonts, _, _) = load_document_fonts(&mut d, &path);
        let links = crate::cmd::native_links::resolve(&mut d, Some(std::path::Path::new(&path)), true);
        let uid = s.doc()?.uid;
        let recovery_dir = s.recovery_dir.clone();
        let index = s.active_index().ok_or(EngineError::NoDocument)?;
        let mut fresh = DocState::new(d, Some(path.clone()));
        fresh.file_stamp = Some(stamp);
        fresh.fonts = fonts;
        fresh.uid = uid;
        crate::cmd::native_links::start(&mut fresh, links);
        // A new state has a revision no state had before, so caches don't show the old document.
        crate::recovery::discard_document(s, index, recovery_dir.as_deref());
        *s.doc_mut()? = fresh;
        Ok(json!({"path": path}))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, path);
        Err(EngineError::Other("revert isn't available on the web".into()))
    }
}

#[cfg(test)]
mod save_tests {
    use serde_json::json;

    use crate::Session;
    use crate::cmd::file::FAIL_TO_BYTES;

    /// Saving over an existing document replaces it whole and leaves nothing beside it.
    #[test]
    fn save_replaces_the_existing_file_without_leftovers() {
        let dir = std::env::temp_dir().join(format!("dc-save-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.ldesign");
        std::fs::write(&path, vec![b'x'; 1 << 20]).unwrap();
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();
        s.execute("frame.create", &json!({"rect": [36, 36, 300, 200], "content": "text", "text": "Saved whole", "caret": false})).unwrap();
        s.execute("file.save", &json!({"path": path.to_string_lossy()})).unwrap();
        s.execute("file.saveACopy", &json!({"path": path.to_string_lossy()})).unwrap();
        let saved = super::from_bytes(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved.stories.values().any(|st| st.text == "Saved whole"));
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["doc.ldesign"], "no temporary file is left");
        // A folder that doesn't exist: an error naming the path.
        let missing = dir.join("missing").join("doc.ldesign");
        let e = s.execute("file.save", &json!({"path": missing.to_string_lossy()})).unwrap_err();
        assert!(e.to_string().contains("missing"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A document that can't be written is an error: the file on disk, the unsaved state and the
    /// recovery checkpoint all stay as they were.
    #[test]
    fn a_save_that_cannot_write_the_document_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("dc-save-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.ldesign");
        let recovery = dir.join("recovery");
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();
        s.execute("file.save", &json!({"path": path.to_string_lossy()})).unwrap();
        let before = std::fs::read(&path).unwrap();
        s.execute("frame.create", &json!({"rect": [36, 36, 300, 200], "content": "text", "text": "Unsaved", "caret": false})).unwrap();
        s.execute("file.recovery.save", &json!({"dir": recovery.to_string_lossy()})).unwrap();
        let checkpoint = recovery.join(format!("{}.designcraft", s.doc().unwrap().uid));
        assert!(checkpoint.exists());

        FAIL_TO_BYTES.with(|f| f.set(true));
        let save = s.execute("file.save", &json!({}));
        let copy = s.execute("file.saveACopy", &json!({"path": dir.join("copy.ldesign").to_string_lossy()}));
        let save_as = s.execute("file.saveAs", &json!({"path": dir.join("other.ldesign").to_string_lossy()}));
        let serialized = s.execute("file.serialize", &json!({}));
        FAIL_TO_BYTES.with(|f| f.set(false));

        let e = save.unwrap_err();
        assert!(e.to_string().contains("could not write the document"), "{e}");
        assert!(copy.is_err() && serialized.is_err(), "no empty copy and no empty download");
        assert_eq!(std::fs::read(&path).unwrap(), before, "the saved file is untouched");
        assert!(!dir.join("copy.ldesign").exists());
        assert!(save_as.is_err() && !dir.join("other.ldesign").exists());
        assert!(!s.prefs.recent_files.iter().any(|p| p.ends_with("other.ldesign")), "a failed Save As isn't a recent file");
        assert!(s.doc().unwrap().is_dirty(), "the document still has unsaved changes");
        assert!(checkpoint.exists(), "the recovery checkpoint stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1050: a placement whose coordinates overflow to infinity is refused, and Save refuses a
    /// document holding a non-finite rect anyway, leaving the file on disk as it was.
    #[test]
    fn non_finite_coordinates_are_refused_and_never_saved() {
        let image = super::image_place_tests::image_file().unwrap();
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();
        let e = s.execute("file.place", &json!({"path": image.path(), "x": 1e308, "width": 1e308})).unwrap_err();
        assert!(e.to_string().contains("finite"), "{e}");
        assert!(s.doc().unwrap().doc.all_items().is_empty(), "nothing is placed");

        let dir = std::env::temp_dir().join(format!("dc-save-non-finite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.ldesign");
        s.execute("file.save", &json!({"path": path.to_string_lossy()})).unwrap();
        let before = std::fs::read(&path).unwrap();
        let id = lantern_design_doc::ItemId(s.execute("frame.create", &json!({"rect": [36, 36, 300, 200]})).unwrap()["id"].as_u64().unwrap());
        let st = s.doc_mut().unwrap();
        let infinite = lantern_design_geom::Rect::new(36.0, 36.0, f64::INFINITY, 200.0);
        std::sync::Arc::make_mut(&mut st.doc).item_mut(id).unwrap().path = lantern_design_geom::shapes::rectangle(infinite);
        let e = s.execute("file.save", &json!({})).unwrap_err();
        assert!(e.to_string().contains("not a finite number"), "{e}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "the saved file is untouched");
        assert!(s.doc().unwrap().is_dirty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod backup_tests {
    use super::*;

    /// Save twice with the preference `on` or off; returns the bytes after the first and second save.
    fn two_saves(on: bool, dir: &std::path::Path) -> (Vec<u8>, Vec<u8>) {
        let path = dir.join("doc.ldesign");
        let mut s = Session::new();
        s.execute("prefs.set", &json!({"backupOnSave": on})).unwrap();
        s.execute("file.new", &json!({})).unwrap();
        s.execute("file.save", &json!({"path": path.to_string_lossy()})).unwrap();
        let first = std::fs::read(&path).unwrap();
        assert!(!dir.join("doc.ldesign.bak").exists(), "a new file has nothing to keep");
        s.execute("frame.create", &json!({"rect": [36, 36, 300, 200], "content": "text", "text": "Second", "caret": false})).unwrap();
        s.execute("file.save", &json!({})).unwrap();
        (first, std::fs::read(&path).unwrap())
    }

    #[test]
    fn backup_on_save_is_off_by_default() {
        assert!(!Session::new().prefs.backup_on_save);
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = two_saves(false, dir.path());
        assert_ne!(first, second);
        assert!(!dir.path().join("doc.ldesign.bak").exists(), "no backup unless asked for");
    }

    #[test]
    fn backup_on_save_keeps_the_replaced_file() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = two_saves(true, dir.path());
        let backup = dir.path().join("doc.ldesign.bak");
        assert_eq!(std::fs::read(&backup).unwrap(), first, "the backup is the file the save replaced");
        assert_ne!(first, second);
        assert!(dir.path().join("doc.ldesign").exists());
    }
}
