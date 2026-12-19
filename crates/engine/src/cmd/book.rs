// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Books (File › New / Open Book): an ordered list of documents with continuous page numbers,
//! styles synchronised from a style source, and one PDF for the whole book. Saved as `.ldesignbook`.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, ok, str_param};
use crate::{EngineError, Result, Session};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Book {
    #[serde(skip)]
    pub path: String,
    pub documents: Vec<String>,
    /// Index of the style source document.
    pub style_source: usize,
}

fn has_book(s: &Session) -> std::result::Result<(), String> {
    if s.book.is_some() { Ok(()) } else { Err("no book open".into()) }
}

fn no_book() -> EngineError {
    bad("book", "no book open")
}

#[cfg(not(target_arch = "wasm32"))]
fn save(b: &Book) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(b).map_err(|e| EngineError::Other(e.to_string()))?;
    crate::io::write_file(&b.path, &bytes).map_err(EngineError::Other)
}

#[cfg(target_arch = "wasm32")]
fn save(_: &Book) -> Result<()> {
    Err(EngineError::Other("books need a file system".into()))
}

/// A chapter's file, resolved against the book's file. A chapter on another computer (other than
/// the book's own network share) or a device is not opened ([`crate::io::document_path`]).
fn chapter(b: &Book, path: &str) -> Result<String> {
    crate::io::document_path(path, Some(std::path::Path::new(&b.path)))
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|why| EngineError::Other(format!("{path}: {why}")))
}

/// Every chapter's file ([`chapter`]), in order.
fn chapters(b: &Book) -> Result<Vec<String>> {
    b.documents.iter().map(|path| chapter(b, path)).collect()
}

fn load(path: &str) -> Result<lantern_design_doc::Document> {
    #[cfg(not(target_arch = "wasm32"))]
    let bytes = crate::io::read_file(path).map_err(EngineError::Other)?;
    #[cfg(target_arch = "wasm32")]
    let bytes: Vec<u8> = {
        let _ = path;
        vec![]
    };
    if super::detect_format(path, &bytes) == Some(lantern_file_formats::Format::Idml) {
        return super::interchange::import_idml_confined(&bytes, Some(std::path::Path::new(path)))
            .map_err(|e| EngineError::Other(format!("{path}: {e}")));
    }
    super::file::from_bytes(&bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))
}

/// Read the requested scope for generated front or back matter.
pub(super) fn include_book(p: &Value, default: bool, command: &'static str) -> Result<bool> {
    match p.get("includeBook") {
        Some(value) => value.as_bool().ok_or_else(|| bad(command, "includeBook must be a boolean")),
        None => Ok(default),
    }
}

/// Visit the open book in page order, with each chapter's zero-based book page offset.
/// Use in-memory edits for open chapters and hold only one loaded chapter at a time.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn visit_chapters(
    s: &Session,
    command: &'static str,
    mut visit: impl FnMut(&lantern_design_doc::Document, usize),
) -> Result<()> {
    let book = s.book.as_ref().ok_or_else(no_book)?;
    if book.documents.len() > MAX_BATCH_CHAPTERS {
        return Err(bad(command, format!("a book supports at most {MAX_BATCH_CHAPTERS} chapters")));
    }
    let active = s.doc()?;
    let active_path = active.path.as_deref().and_then(|p| crate::io::canonicalize(p).ok());
    let paths: Vec<_> = chapters(book)?
        .into_iter()
        .map(|path| {
            let canonical = crate::io::canonicalize(&path).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
            Ok((path, canonical))
        })
        .collect::<Result<_>>()?;
    if !paths.iter().any(|(_, path)| Some(path) == active_path.as_ref()) {
        return Err(bad(command, "the active document must be a chapter of the open book"));
    }
    let open: HashMap<_, _> = s.docs.iter().filter_map(|st| Some((crate::io::canonicalize(st.path.as_deref()?).ok()?, st))).collect();
    let mut offset = 0usize;
    for (path, canonical) in paths {
        let mut loaded;
        let _fonts;
        let doc = if Some(&canonical) == active_path.as_ref() {
            active.doc.as_ref()
        } else if let Some(st) = open.get(&canonical) {
            st.doc.as_ref()
        } else {
            loaded = load(&path)?;
            _fonts = super::file::load_document_fonts(&mut loaded, &path).0;
            &loaded
        };
        let end = offset.checked_add(doc.page_count()).ok_or_else(|| bad(command, "too many pages for continuous numbering"))?;
        visit(doc, offset);
        offset = end;
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub(super) fn visit_chapters(
    _: &Session,
    command: &'static str,
    _: impl FnMut(&lantern_design_doc::Document, usize),
) -> Result<()> {
    Err(bad(command, "books need a file system"))
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_BATCH_CHAPTERS: usize = 4096;

/// A batch keeps only bounded path records in memory. Chapter snapshots live in a private
/// temporary directory; only one document and serialized blob are live while staging.
#[cfg(not(target_arch = "wasm32"))]
struct ChapterBatch {
    directory: tempfile::TempDir,
    chapters: Vec<(String, tempfile::TempPath)>,
    command: &'static str,
}

#[cfg(not(target_arch = "wasm32"))]
impl ChapterBatch {
    fn new(chapters: usize, command: &'static str) -> Result<Self> {
        if chapters > MAX_BATCH_CHAPTERS {
            return Err(bad(command, format!("a book update supports at most {MAX_BATCH_CHAPTERS} chapters")));
        }
        let directory = tempfile::Builder::new()
            .prefix(".lantern-design-book-")
            .tempdir()
            .map_err(|e| EngineError::Other(format!("{command}: cannot stage chapter changes: {e}")))?;
        Ok(Self { directory, chapters: Vec::with_capacity(chapters), command })
    }

    fn stage(&mut self, path: &str, doc: &lantern_design_doc::Document) -> Result<()> {
        use std::io::Write;

        // Propagate serialization errors; an empty fallback must never replace a chapter.
        let bytes = lantern_design_format::save(doc).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
        let mut file = tempfile::Builder::new()
            .prefix("chapter-")
            .tempfile_in(self.directory.path())
            .map_err(|e| EngineError::Other(format!("{path}: cannot stage changes: {e}")))?;
        file.write_all(&bytes).map_err(|e| EngineError::Other(format!("{path}: cannot stage changes: {e}")))?;
        self.chapters.push((path.to_string(), file.into_temp_path()));
        Ok(())
    }

    fn commit(self) -> Result<()> {
        self.commit_with(|path, staged| crate::io::replace_with(path, staged))
    }

    fn commit_with(self, mut write: impl FnMut(&std::path::Path, &std::path::Path) -> std::io::Result<()>) -> Result<()> {
        let mut completed = Vec::with_capacity(self.chapters.len());
        for (path, staged) in self.chapters {
            if let Err(e) = write(std::path::Path::new(&path), &staged) {
                // Each file is atomic; the whole book is not. Keep the successful prefix visible
                // rather than pretending that an error undid earlier chapter replacements.
                return Err(EngineError::Other(format!(
                    "{}: failed to save chapter {path}: {e}; completed chapter paths: {completed:?}",
                    self.command
                )));
            }
            completed.push(path);
        }
        Ok(())
    }
}

/// Batch commands only write closed native chapters. IDML is an imported source, and an open
/// chapter's model (including unsaved edits) cannot be reconciled by a disk-only book update.
#[cfg(not(target_arch = "wasm32"))]
fn writable_chapter(s: &Session, path: &str, command: &'static str) -> Result<()> {
    use std::path::Path;

    if Path::new(path)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| lantern_file_formats::from_extension(ext) == Some(lantern_file_formats::Format::Idml))
    {
        return Err(bad(command, format!("cannot change imported IDML chapter {path}; convert it to a native Lantern Design document first")));
    }
    let target = crate::io::canonicalize(path).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    if s.docs.iter().any(|doc| doc.path.as_ref().is_some_and(|open| crate::io::canonicalize(open).is_ok_and(|open| open == target))) {
        return Err(bad(command, format!("chapter {path} is open; close it before updating the book")));
    }
    if !crate::io::is_file(&target) {
        return Err(bad(command, format!("chapter {path} is not a regular file")));
    }
    // Check both the file and its resolved parent without truncating it. Replacement needs a
    // writable directory even when an in-place write would be permitted.
    crate::io::writable(&target).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let parent = target.parent().ok_or_else(|| bad(command, format!("chapter {path} has no parent folder")))?;
    tempfile::Builder::new().prefix(".lantern-design-book-check-").tempfile_in(parent).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn paginate(s: &Session) -> Result<Value> {
    let b = s.book.as_ref().ok_or_else(no_book)?;
    if b.documents.is_empty() {
        return Ok(json!({"pages": 0, "chapters": []}));
    }
    let mut batch = ChapterBatch::new(b.documents.len(), "book.paginate")?;
    let mut next = 1u32;
    let mut chapter = 0u32;
    let mut chapters = Vec::with_capacity(b.documents.len());
    for path in &self::chapters(b)? {
        writable_chapter(s, path, "book.paginate")?;
        let mut d = load(path)?;
        start_at(&mut d, next);
        let pages = u32::try_from(d.page_count()).map_err(|_| bad("book.paginate", "too many pages for continuous numbering"))?;
        next = next.checked_add(pages).ok_or_else(|| bad("book.paginate", "too many pages for continuous numbering"))?;
        chapter = match d.settings.chapter_source {
            lantern_design_doc::ChapterSource::Automatic => chapter.saturating_add(1),
            lantern_design_doc::ChapterSource::UserDefined => d.settings.chapter_number.max(1),
            lantern_design_doc::ChapterSource::SameAsPrevious => chapter.max(1),
        };
        d.settings.chapter_number = chapter;
        chapters.push(d.chapter_label());
        batch.stage(path, &d)?;
    }
    batch.commit()?;
    Ok(json!({"pages": next - 1, "chapters": chapters}))
}

/// `list` with only the last entry of each name, in the order of those last entries.
#[cfg(not(target_arch = "wasm32"))]
fn keep_last<T>(list: &[T], name: impl Fn(&T) -> &str) -> Vec<&T> {
    let mut seen = HashSet::new();
    let mut out: Vec<&T> = list.iter().rev().filter(|x| seen.insert(name(x))).collect();
    out.reverse();
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_styles(s: &Session) -> Result<Value> {
    let b = s.book.as_ref().ok_or_else(no_book)?;
    let mut batch = ChapterBatch::new(b.documents.len(), "book.syncStyles")?;
    let paths = chapters(b)?;
    let src_path = paths.get(b.style_source).ok_or_else(|| bad("book.syncStyles", "the book is empty"))?;
    let src = load(src_path)?;
    let styles = src.styles.clone();
    let swatches = src.swatches.clone();
    drop(src);
    // A name the source defines twice keeps its last definition, at its last position.
    let paragraph = keep_last(&styles.paragraph, |x| x.name.as_str());
    let character = keep_last(&styles.character, |x| x.name.as_str());
    let (paragraph_names, character_names): (HashSet<&str>, HashSet<&str>) =
        (paragraph.iter().map(|x| x.name.as_str()).collect(), character.iter().map(|x| x.name.as_str()).collect());
    let mut n = 0;
    for (i, path) in paths.iter().enumerate() {
        if i == b.style_source {
            continue;
        }
        writable_chapter(s, path, "book.syncStyles")?;
        let mut d = load(path)?;
        {
            // The source's styles replace the chapter's of the same names and go last, in the
            // source's order (one pass over each list, not one per style).
            let st = d.styles_mut();
            st.paragraph.retain(|x| !paragraph_names.contains(x.name.as_str()));
            st.paragraph.extend(paragraph.iter().map(|x| (*x).clone()));
            st.character.retain(|x| !character_names.contains(x.name.as_str()));
            st.character.extend(character.iter().map(|x| (*x).clone()));
        }
        // First index per name, as Document::swatch resolves colours.
        let mut at: HashMap<String, usize> = HashMap::new();
        for (i, w) in d.swatches.iter().enumerate() {
            at.entry(w.name.clone()).or_insert(i);
        }
        for sw in &swatches {
            match at.get(&sw.name).and_then(|i| d.swatches.get_mut(*i)) {
                Some(w) if !w.locked => *w = sw.clone(),
                Some(_) => {}
                None => {
                    at.insert(sw.name.clone(), d.swatches.len());
                    d.swatches.push(sw.clone());
                }
            }
        }
        batch.stage(path, &d)?;
        n += 1;
    }
    batch.commit()?;
    Ok(json!({"synced": n}))
}

#[cfg(target_arch = "wasm32")]
fn paginate(_: &Session) -> Result<Value> {
    Err(EngineError::Other("books need a file system".into()))
}

#[cfg(target_arch = "wasm32")]
fn sync_styles(_: &Session) -> Result<Value> {
    Err(EngineError::Other("books need a file system".into()))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "book/safety_tests.rs"]
mod safety_tests;

/// Make page numbering of `d` start at `n` (the first section).
#[cfg(not(target_arch = "wasm32"))]
fn start_at(d: &mut lantern_design_doc::Document, n: u32) {
    if !d.sections.iter().any(|x| x.start == 0) {
        d.sections.insert(
            0,
            lantern_design_doc::Section {
                start: 0,
                start_number: None,
                style: Default::default(),
                prefix: String::new(),
                marker: String::new(),
                include_prefix: false,
                layout: None,
            },
        );
    }
    if let Some(first) = d.sections.iter_mut().find(|x| x.start == 0) {
        first.start_number = Some(n.max(1));
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(noundo "book.new", "New Book", ["File", "New"], None, "{path} — an empty book file (.ldesignbook)", always, |s, p| {
            let path = str_param(p, "path").ok_or_else(|| bad("book.new", "`path` required"))?;
            let path = super::with_native_extension(path, "ldesignbook", |ext| ext.eq_ignore_ascii_case("dcbook"));
            let b = Book { path, ..Default::default() };
            save(&b)?;
            s.book = Some(b);
            ok()
        }),
        cmd!(noundo "book.open", "Open Book", [], None, "{path} → {documents}", always, |s, p| {
            let path = str_param(p, "path").ok_or_else(|| bad("book.open", "`path` required"))?.to_string();
            #[cfg(not(target_arch = "wasm32"))]
            let text = crate::io::read_to_string(&path).map_err(EngineError::Other)?;
            #[cfg(target_arch = "wasm32")]
            let text = String::new();
            let mut b: Book = serde_json::from_str(&text).map_err(|e| bad("book.open", format!("not a book: {e}")))?;
            b.path = path;
            let n = b.documents.len();
            s.book = Some(b);
            Ok(json!({"documents": n}))
        }),
        cmd!(noundo "book.close", "Close Book", [], None, "{}", has_book, |s, _| {
            s.book = None;
            ok()
        }),
        cmd!(noundo "book.add", "Add Document", [], None, "{path, at?: index}", has_book, |s, p| {
            let path = str_param(p, "path").ok_or_else(|| bad("book.add", "`path` required"))?.to_string();
            load(&path)?;
            let mut b = s.book.as_ref().ok_or_else(no_book)?.clone();
            let at = p.get("at").and_then(Value::as_u64).map_or(b.documents.len(), |i| (i as usize).min(b.documents.len()));
            // Keep a valid existing source attached to its chapter when inserting before it.
            let shift_source = b.style_source < b.documents.len() && at <= b.style_source;
            b.documents.insert(at, path);
            if shift_source {
                b.style_source += 1;
            }
            save(&b)?;
            s.book = Some(b);
            ok()
        }),
        cmd!(noundo "book.remove", "Remove Document", [], None, "{index}", has_book, |s, p| {
            let i = p.get("index").and_then(Value::as_u64).ok_or_else(|| bad("book.remove", "`index` required"))? as usize;
            let mut b = s.book.as_ref().ok_or_else(no_book)?.clone();
            if i >= b.documents.len() {
                return Err(bad("book.remove", format!("no document {i}")));
            }
            b.documents.remove(i);
            if i < b.style_source {
                b.style_source -= 1;
            }
            if b.style_source >= b.documents.len() {
                b.style_source = 0;
            }
            save(&b)?;
            s.book = Some(b);
            ok()
        }),
        cmd!(noundo "book.styleSource", "Style Source", [], None, "{index}", has_book, |s, p| {
            let i = p.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut b = s.book.as_ref().ok_or_else(no_book)?.clone();
            if i >= b.documents.len() {
                return Err(bad("book.styleSource", format!("no document {i}")));
            }
            b.style_source = i;
            save(&b)?;
            s.book = Some(b);
            ok()
        }),
        cmd!(query "book.list", "Book", [], None, "{} → {path, styleSource, documents: [{path, pages, firstPage}]}", has_book, |s, _| {
            let b = s.book.as_ref().ok_or_else(no_book)?;
            let mut first = 1usize;
            let mut docs = Vec::new();
            for p in &b.documents {
                let pages = chapter(b, p).and_then(|p| load(&p)).map(|d| d.page_count()).unwrap_or(0);
                docs.push(json!({"path": p, "pages": pages, "firstPage": first}));
                first = first.saturating_add(pages);
            }
            Ok(json!({"path": b.path, "styleSource": b.style_source, "documents": docs}))
        }),
        cmd!(noundo "book.paginate", "Update Numbering", [], None, "{} — each document starts numbering where the previous one ended, and takes its chapter number (automatic: one more than the previous document's; same as previous; or its own start) (files are saved) → {pages, chapters}", has_book, |s, _| {
            paginate(s)
        }),
        cmd!(noundo "book.syncStyles", "Synchronize Book", [], None, "{} — paragraph and character styles and swatches of the style source go into every document (by name)", has_book, |s, _| {
            sync_styles(s)
        }),
        cmd!(noundo "book.exportPdf", "Export Book to PDF…", [], None, "{path?} — every document in order as one PDF → {path, bytes, pages} (no path: {base64, …})", has_book, |s, p| {
            let b = s.book.clone().ok_or_else(no_book)?;
            let mut parts = Vec::new();
            for path in &chapters(&b)? {
                let mut d = load(path)?;
                // The chapter's own fonts, for this export (skipped font files are logged).
                let _fonts = super::file::load_document_fonts(&mut d, path).0;
                let cache = lantern_design_compose::Cache::new();
                // The merge places chapter pages as graphics and cannot carry their tags.
                let opts = lantern_design_pdf::PdfOptions { tagged: false, ..Default::default() };
                let r = lantern_design_pdf::export_pdf_with_report(&super::interchange::with_pdf_boxes(&d), &cache, &opts)
                    .map_err(|e| EngineError::Other(e.to_string()))?;
                // Every page's size from one opening of the chapter's PDF (not one per page).
                let sizes: Vec<(f32, f32)> =
                    lantern_design_render::pdf_page_sizes(&r.bytes).unwrap_or_default().into_iter().map(|(w, h)| (w as f32, h as f32)).collect();
                parts.push((r.bytes, sizes));
            }
            let pages: usize = parts.iter().map(|p| p.1.len()).sum();
            let bytes = lantern_design_pdf::merge_owned_pdfs(parts, None).map_err(|e| EngineError::Other(e.to_string()))?;
            match str_param(p, "path") {
                Some(path) => {
                    #[cfg(not(target_arch = "wasm32"))]
                    crate::io::write_file(path, &bytes).map_err(EngineError::Other)?;
                    Ok(json!({"path": path, "bytes": bytes.len(), "pages": pages}))
                }
                None => Ok(json!({"base64": super::file::base64_encode(&bytes), "bytes": bytes.len(), "pages": pages})),
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;

    #[test]
    fn book_numbering_resolves_chapter_numbers_in_order() {
        let dir = std::env::temp_dir().join(format!("dc-book-chapters-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = |n: &str| dir.join(n).to_string_lossy().to_string();
        let mut s = Session::new();
        std::fs::write(p("Field Guide.dcbook"), br#"{"documents":[],"styleSource":0}"#).unwrap();
        assert_eq!(s.execute("book.open", &json!({"path": p("Field Guide.dcbook")})).unwrap()["documents"], 0);
        s.execute("book.new", &json!({"path": p("Field Guide.dcbook")})).unwrap();
        assert_eq!(std::fs::read(p("Field Guide.dcbook")).unwrap(), br#"{"documents":[],"styleSource":0}"#);
        let chapters = [
            ("a.ldesign", json!({"style": "upperRoman"})),
            ("b.ldesign", json!({"source": "sameAsPrevious"})),
            ("c.ldesign", json!({})),
            ("d.ldesign", json!({"start": 7, "style": "lowerLetters"})),
            ("e.ldesign", json!({})),
        ];
        for (name, numbering) in &chapters {
            s.execute("file.new", &json!({})).unwrap();
            if numbering.as_object().is_some_and(|o| !o.is_empty()) {
                s.execute("layout.chapterNumbering", numbering).unwrap();
            }
            s.execute("file.saveAs", &json!({"path": p(name)})).unwrap();
            s.execute("book.add", &json!({"path": p(name)})).unwrap();
            // Book updates write closed chapters only.
            s.execute("file.close", &json!({})).unwrap();
        }
        let r = s.execute("book.paginate", &json!({})).unwrap();
        // Same as previous takes the number, written in the document's own style.
        assert_eq!(r["chapters"], json!(["I", "1", "2", "g", "8"]));
        assert_eq!(super::load(&p("e.ldesign")).unwrap().settings.chapter_number, 8);
        // An open chapter (e) names its book.
        s.execute("file.open", &json!({"path": p("e.ldesign")})).unwrap();
        assert_eq!(s.execute("layout.chapterNumbering", &json!({})).unwrap()["book"], "Field Guide");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn book_paginates_syncs_and_exports() {
        let dir = std::env::temp_dir().join(format!("dc-book-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = |n: &str| dir.join(n).to_string_lossy().to_string();
        let mut s = Session::new();
        for (name, pages, style) in [("a.ldesign", 3, "Chapter Head"), ("b.ldesign", 2, "Other")] {
            s.execute("file.new", &json!({"pages": pages})).unwrap();
            s.execute("style.paragraph.create", &json!({"name": style, "chars": {"size": 20}})).unwrap();
            s.execute("file.saveAs", &json!({"path": p(name)})).unwrap();
            s.execute("file.close", &json!({})).unwrap();
        }
        s.execute("book.new", &json!({"path": p("book.ldesignbook")})).unwrap();
        s.execute("book.add", &json!({"path": p("a.ldesign")})).unwrap();
        s.execute("book.add", &json!({"path": p("b.ldesign")})).unwrap();
        let l = s.execute("book.list", &json!({})).unwrap();
        assert_eq!(l["documents"][1]["firstPage"], 4);
        assert_eq!(s.execute("book.paginate", &json!({})).unwrap()["pages"], 5);
        let b = super::load(&p("b.ldesign")).unwrap();
        assert_eq!(b.page_name(0), "4", "continues after the first document");
        assert_eq!(s.execute("book.syncStyles", &json!({})).unwrap()["synced"], 1);
        assert!(super::load(&p("b.ldesign")).unwrap().styles.para("Chapter Head").is_some());
        let r = s.execute("book.exportPdf", &json!({})).unwrap();
        assert_eq!(r["pages"], 5);
        let bytes = super::super::file::base64_decode(r["base64"].as_str().unwrap());
        assert_eq!(lantern_design_render::pdf_page_count(&bytes), Some(5));
        // A fresh session reopens the book.
        let mut t = Session::new();
        assert_eq!(t.execute("book.open", &json!({"path": p("book.ldesignbook")})).unwrap()["documents"], 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn book_toc_and_index_use_chapter_offsets_and_refresh_in_place() {
        use lantern_design_doc::StoryId;

        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let mut s = Session::new();
        s.execute("book.new", &json!({"path": path("guide.ldesignbook")})).unwrap();
        for (name, pages, heading) in [("first.ldesign", 2, "Getting Started"), ("second.ldesign", 1, "Details")] {
            s.execute("file.new", &json!({"pages": pages, "facingPages": false})).unwrap();
            s.execute("style.paragraph.create", &json!({"name": "Heading"})).unwrap();
            let frame = s.execute("frame.create", &json!({"rect": [72, 72, 360, 220], "content": "text", "text": heading})).unwrap();
            s.execute("text.select", &json!({"story": frame["story"], "anchor": 0, "focus": 0})).unwrap();
            s.execute("style.paragraph.apply", &json!({"name": "Heading"})).unwrap();
            s.execute("index.addReference", &json!({"topic": "Guide"})).unwrap();
            s.execute("file.saveAs", &json!({"path": path(name)})).unwrap();
            s.execute("book.add", &json!({"path": path(name)})).unwrap();
            if pages == 2 {
                s.execute("file.close", &json!({})).unwrap();
            }
        }
        let toc = s.execute("toc.generate", &json!({"styles": ["Heading"], "includeBook": true, "createBookmarks": true})).unwrap();
        let index = s.execute("index.generate", &json!({"includeBook": true})).unwrap();
        let text = |s: &Session, result: &serde_json::Value| {
            s.doc().unwrap().doc.story(StoryId(result["story"].as_u64().unwrap())).unwrap().text.clone()
        };
        let check = |s: &Session| {
            assert_eq!(text(s, &toc), "Contents\nGetting Started\t1\nDetails\t3");
            assert!(text(s, &index).contains("Guide  1, 3"));
            let doc = &s.doc().unwrap().doc;
            assert!(doc.bookmarks.is_empty(), "book offsets are not document bookmark destinations");
            assert!(doc.toc.as_ref().unwrap().include_book);
            assert!(doc.index.as_ref().unwrap().include_book);
        };
        check(&s);
        s.execute("file.save", &json!({})).unwrap();
        s.execute("file.close", &json!({})).unwrap();
        s.execute("book.close", &json!({})).unwrap();
        s.execute("book.open", &json!({"path": path("guide.ldesignbook")})).unwrap();
        s.execute("file.open", &json!({"path": path("second.ldesign")})).unwrap();
        assert_eq!(s.execute("toc.update", &json!({})).unwrap()["story"], toc["story"]);
        assert_eq!(s.execute("index.update", &json!({})).unwrap()["story"], index["story"]);
        check(&s);

        s.execute("book.close", &json!({})).unwrap();
        assert!(s.execute("toc.update", &json!({})).is_err());
        assert!(s.execute("index.update", &json!({})).is_err());
        check(&s);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_source_style_defined_twice_keeps_its_last_definition() {
        let list = [("a", 1), ("b", 2), ("a", 3), ("c", 4)];
        let kept: Vec<_> = super::keep_last(&list, |x| x.0).into_iter().copied().collect();
        // As the one-style-at-a-time loop left them: each name once, at its last position.
        assert_eq!(kept, [("b", 2), ("a", 3), ("c", 4)]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_book_fixture(path: &std::path::Path, documents: &[&str], style_source: usize) -> Session {
        let book = super::Book {
            path: path.to_str().unwrap().to_string(),
            documents: documents.iter().map(|path| path.to_string()).collect(),
            style_source,
        };
        super::save(&book).unwrap();
        let mut s = Session::new();
        s.execute("book.open", &json!({"path": book.path})).unwrap();
        s
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn assert_book_style_source(s: &Session, path: &std::path::Path, index: usize, source: Option<&str>) {
        let mut reopened = Session::new();
        reopened.execute("book.open", &json!({"path": path.to_str().unwrap()})).unwrap();
        for book in [s.book.as_ref().unwrap(), reopened.book.as_ref().unwrap()] {
            assert_eq!(book.style_source, index, "{book:?}");
            assert_eq!(book.documents.get(index).map(String::as_str), source, "{book:?}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn adding_a_chapter_keeps_the_existing_style_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("book.ldesignbook");
        let inserted = dir.path().join("inserted.ldesign");
        let inserted = inserted.to_str().unwrap();
        let doc = lantern_design_doc::Document::new(&Default::default());
        std::fs::write(inserted, lantern_design_format::save(&doc).unwrap()).unwrap();
        let chapters = ["a.ldesign", "b.ldesign", "c.ldesign"];
        for (documents, source, at, expected_index, expected_source) in [
            (&chapters[..], 1, 0, 2, Some("b.ldesign")),
            (&chapters[..], 1, 1, 2, Some("b.ldesign")),
            (&chapters[..], 1, 2, 1, Some("b.ldesign")),
            (&chapters[..], 1, 3, 1, Some("b.ldesign")),
            (&[][..], 0, 0, 0, Some(inserted)),
            (&chapters[..], 3, 0, 3, Some("c.ldesign")),
            (&chapters[..], usize::MAX, 0, usize::MAX, None),
        ] {
            let mut s = open_book_fixture(&path, documents, source);
            s.execute("book.add", &json!({"path": inserted, "at": at})).unwrap();
            assert_book_style_source(&s, &path, expected_index, expected_source);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn removing_a_chapter_keeps_a_surviving_style_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("book.ldesignbook");
        let chapters = ["a.ldesign", "b.ldesign", "c.ldesign"];
        for (documents, source, removed, expected_index, expected_source) in [
            (&chapters[..], 1, 0, 0, Some("b.ldesign")),
            (&chapters[..], 2, 0, 1, Some("c.ldesign")),
            (&chapters[..], 1, 2, 1, Some("b.ldesign")),
            (&chapters[..], 0, 2, 0, Some("a.ldesign")),
            (&chapters[..], 1, 1, 1, Some("c.ldesign")),
            (&chapters[..], 2, 2, 0, Some("a.ldesign")),
            (&chapters[..1], 0, 0, 0, None),
            (&chapters[..], 3, 0, 0, Some("b.ldesign")),
            (&chapters[..], usize::MAX, 0, 0, Some("b.ldesign")),
        ] {
            let mut s = open_book_fixture(&path, documents, source);
            s.execute("book.remove", &json!({"index": removed})).unwrap();
            assert_book_style_source(&s, &path, expected_index, expected_source);
        }
    }
}
