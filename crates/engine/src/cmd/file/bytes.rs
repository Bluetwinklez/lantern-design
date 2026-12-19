// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
#[cfg(test)]
use super::FAIL_TO_BYTES;
use super::{Document, EngineError, Result};
use lantern_file_formats::Format;

/// The document as `.ldesign` bytes, or an error when it can't be written; never an empty file.
pub fn to_bytes(d: &Document) -> Result<Vec<u8>> {
    save_bytes(d, None)
}

/// [`to_bytes`] with `preview` (PNG bytes) stored as the file's first-page picture.
fn save_bytes(d: &Document, preview: Option<&[u8]>) -> Result<Vec<u8>> {
    #[cfg(test)]
    if FAIL_TO_BYTES.with(std::cell::Cell::get) {
        return Err(EngineError::Other("could not write the document: injected failure".into()));
    }
    lantern_design_format::save_with_preview(d, preview).map_err(|e| EngineError::Other(format!("could not write the document: {e}")))
}

/// Whether an extension is a native document extension, including the legacy aliases.
pub fn is_native_extension(ext: &str) -> bool {
    ext.eq_ignore_ascii_case(lantern_design_format::EXTENSION) || lantern_file_formats::from_extension(ext) == Some(Format::LanternDesign)
}

/// Detect formats using the app's current native markers as well as the shared format table.
pub fn detect_format(name: &str, bytes: &[u8]) -> Option<Format> {
    if lantern_design_format::starts_lantern_design(bytes) {
        return Some(Format::LanternDesign);
    }
    lantern_file_formats::detect(name, bytes).or_else(|| {
        let ext = std::path::Path::new(name).extension()?.to_str()?;
        is_native_extension(ext).then_some(Format::LanternDesign)
    })
}

/// The native save path, replacing a legacy extension or appending the current one.
pub fn with_document_extension(path: &str) -> String {
    with_native_extension(path, lantern_design_format::EXTENSION, is_native_extension)
}

/// Add a native suffix, replacing a legacy suffix recognized by the caller.
pub fn with_native_extension(path: &str, extension: &str, matches_extension: impl FnOnce(&str) -> bool) -> String {
    let p = std::path::Path::new(path);
    let ext = p.extension().and_then(std::ffi::OsStr::to_str);
    if p.file_name().is_none() || ext.is_some_and(|e| e.eq_ignore_ascii_case(extension)) {
        return path.to_string();
    }
    if ext.is_some_and(matches_extension) {
        return p.with_extension(extension).to_string_lossy().into_owned();
    }
    format!("{path}.{extension}")
}

/// Strip a native suffix, of any case, from the title of a document opened from bytes.
pub fn without_native_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && is_native_extension(ext) => stem,
        _ => name,
    }
}

/// Whether `bytes` are a document `file.open` reads: a Lantern Design package or an IDML package.
/// The first [`DOCUMENT_SNIFF_BYTES`] of a file are enough for packages that start with their
/// `mimetype` entry, as both formats write them.
pub fn is_document(bytes: &[u8]) -> bool {
    matches!(
        detect_format("", bytes),
        Some(lantern_file_formats::Format::LanternDesign | lantern_file_formats::Format::LanternDesignJson | lantern_file_formats::Format::Idml)
    )
}

/// How much of a file [`is_document`] needs to recognise a package by its `mimetype` entry.
pub const DOCUMENT_SNIFF_BYTES: u64 = 64 << 10;

/// How a refused lossy IDML save's error starts (see [`bytes_for_path`]).
pub const LOSSY_IDML_SAVE: &str = "saving as IDML would lose content";

/// The longer side of the first-page picture saved in the file, in pixels.
pub(super) const PREVIEW_PX: f64 = 320.0;

/// [`to_bytes`] with a picture of the first page, which the start screen shows next to the file
/// in its recent files. A page that can't be drawn just leaves the picture out.
pub(super) fn to_bytes_with_preview(d: &Document, cache: &crate::Cache) -> Result<Vec<u8>> {
    let png = preview_png(d, cache);
    let bytes = save_bytes(d, png.as_deref())?;
    // `file.open` and `file.revert` refuse a longer file, so don't write one the app can't read back.
    if bytes.len() as u64 > crate::io::MAX_FILE_BYTES {
        return Err(EngineError::Other(format!("could not write the document: encoded file is longer than {} bytes", crate::io::MAX_FILE_BYTES)));
    }
    Ok(bytes)
}

fn preview_png(d: &Document, cache: &crate::Cache) -> Option<Vec<u8>> {
    let preview = d.page_loc(0).and_then(|(si, pi)| {
        let b = d.spreads.get(si)?.pages.get(pi)?.bounds();
        let side = b.width().max(b.height());
        (side.is_finite() && side > 0.0).then_some(PREVIEW_PX / side)
    });
    preview.and_then(|scale| lantern_design_render::Renderer::new().render_page(d, cache, 0, scale, false, &Default::default())).map(|r| r.to_png())
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn stream_to_path(
    d: &Document,
    path: &str,
    cache: &crate::Cache,
    rewritten: bool,
    check_destination: impl FnOnce() -> Result<()>,
) -> Result<u64> {
    let png = preview_png(d, cache);
    crate::io::write_file_with(path, rewritten, check_destination, |file| {
        #[cfg(test)]
        if FAIL_TO_BYTES.with(std::cell::Cell::get) {
            return Err(std::io::Error::other("could not write the document: injected failure"));
        }
        lantern_design_format::write(file, d, png.as_deref()).map_err(|e| std::io::Error::other(format!("could not write the document: {e}")))
    })
}

/// The bytes a save to `path` writes: an IDML package (images embedded) for a `.idml` name, else
/// Lantern Design's own format with its first-page picture (Preferences › File Handling › Save
/// documents as). An IDML save that would lose content IDML can't hold (editorial notes,
/// endnotes) is refused unless `allow_loss`: the save marks the document saved and drops its
/// recovery copy, so the loss would be silent and for good. Also → the warnings an IDML export
/// gives (images written as links past the embedded-image limit).
pub fn bytes_for_path(d: &Document, path: &str, cache: &crate::Cache, allow_loss: bool) -> Result<(Vec<u8>, Vec<String>)> {
    match crate::SaveFormat::of_path(path) {
        crate::SaveFormat::Idml => {
            let lost = lantern_design_idml::unwritten(d);
            if !allow_loss && !lost.is_empty() {
                return Err(EngineError::Other(format!(
                    "{LOSSY_IDML_SAVE}: IDML can't keep {} editorial note(s) and {} endnote(s); pass allowLoss to save anyway",
                    lost.editorial_notes, lost.endnotes
                )));
            }
            crate::cmd::interchange::idml_bytes(d, &lantern_design_idml::ExportOptions::default())
        }
        crate::SaveFormat::LanternDesign => Ok((to_bytes_with_preview(d, cache)?, Vec::new())),
    }
}

/// The path a save writes to: a `.idml` name as given (written as IDML, see [`bytes_for_path`]),
/// any other name normalized to `.ldesign` by [`with_document_extension`].
pub fn with_save_extension(path: &str) -> String {
    match crate::SaveFormat::of_path(path) {
        crate::SaveFormat::Idml => path.to_string(),
        crate::SaveFormat::LanternDesign => with_document_extension(path),
    }
}

pub fn from_bytes(b: &[u8]) -> Result<Document> {
    load_bytes(b).map(|(d, _)| d)
}

/// Read `.ldesign` bytes and repair what a hand-edited file can get wrong without failing the
/// open, with a warning for each repair.
pub(super) fn load_bytes(b: &[u8]) -> Result<(Document, Vec<String>)> {
    let mut d = lantern_design_format::load(b).map_err(|e| EngineError::Other(e.to_string()))?;
    let warnings = d.fix_parent_bases();
    Ok((d, warnings))
}

pub use lantern_mime::transfer::base64 as base64_encode;

pub fn base64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        buf = buf << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod extension_tests {
    use serde_json::json;

    use super::{is_document, with_document_extension};
    use crate::Session;

    #[test]
    fn the_document_extension_is_added_when_missing_or_different() {
        assert_eq!(with_document_extension("/a/Brochure"), "/a/Brochure.ldesign");
        assert_eq!(with_document_extension("/a/Brochure.idml"), "/a/Brochure.idml.ldesign");
        assert_eq!(with_document_extension("/a/v1.2 Brochure"), "/a/v1.2 Brochure.ldesign");
        assert_eq!(with_document_extension("/a/Brochure.DesignCraft"), "/a/Brochure.ldesign");
        assert_eq!(with_document_extension("/a/Brochure.dcdoc"), "/a/Brochure.ldesign");
        assert_eq!(with_document_extension("/a/Brochure.LDESIGN"), "/a/Brochure.LDESIGN");
        assert_eq!(with_document_extension("/a/.."), "/a/..");
    }

    #[test]
    fn legacy_document_opens_and_saves_with_lantern_markers() {
        use std::io::{Cursor, Read, Write};

        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("Brochure.designcraft");
        let lantern = dir.path().join("Brochure.ldesign");
        let mut session = Session::new();
        session.execute("file.new", &json!({"pages": 3})).unwrap();

        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(b"application/vnd.designcraft+zip").unwrap();
        zip.start_file("meta.json", stored).unwrap();
        zip.write_all(br#"{"format":"designcraft","version":2}"#).unwrap();
        zip.start_file("document.json", stored).unwrap();
        serde_json::to_writer(&mut zip, session.doc().unwrap().doc.as_ref()).unwrap();
        let legacy_bytes = zip.finish().unwrap().into_inner();
        std::fs::write(&legacy, &legacy_bytes).unwrap();
        assert!(is_document(&legacy_bytes[..128]));

        let mut session = Session::new();
        session.execute("file.open", &json!({"path": legacy})).unwrap();
        assert_eq!(session.doc().unwrap().doc.page_count(), 3);

        let saved_as = session.execute("file.saveAs", &json!({"path": legacy})).unwrap();
        assert_eq!(saved_as["path"], json!(lantern));
        assert_eq!(std::fs::read(&legacy).unwrap(), legacy_bytes);
        let bytes = std::fs::read(&lantern).unwrap();
        assert!(is_document(&bytes[..128]));
        let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let mut mime = String::new();
        zip.by_index(0).unwrap().read_to_string(&mut mime).unwrap();
        assert_eq!(mime, "application/x-lantern-design");
        let meta: serde_json::Value = serde_json::from_reader(zip.by_name("meta.json").unwrap()).unwrap();
        assert_eq!(meta["format"], "lantern-design");

        let mut reopened = Session::new();
        reopened.execute("file.open", &json!({"path": lantern})).unwrap();
        assert_eq!(reopened.doc().unwrap().doc.page_count(), 3);

        // Plain Save on the original targets that file, even when its new-style sibling exists.
        reopened.execute("file.open", &json!({"path": legacy})).unwrap();
        assert_eq!(reopened.execute("file.save", &json!({})).unwrap()["path"], json!(legacy));
        assert!(lantern_design_format::starts_lantern_design(&std::fs::read(&legacy).unwrap()));
        assert_eq!(std::fs::read(&lantern).unwrap(), bytes);
    }

    #[test]
    fn save_adds_the_extension_and_open_recognises_files_by_content() {
        let dir = std::env::temp_dir().join(format!("dc-file-extension-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();

        let bare = dir.join("Brochure");
        let written = dir.join("Brochure.ldesign");
        let r = s.execute("file.saveAs", &json!({"path": bare.to_string_lossy()})).unwrap();
        assert_eq!(r["path"], json!(written.to_string_lossy()), "{r}");
        assert!(written.is_file() && !bare.exists());
        assert_eq!(s.doc().unwrap().path.as_deref(), written.to_str());
        let r = s.execute("file.saveACopy", &json!({"path": dir.join("Copy").to_string_lossy()})).unwrap();
        assert_eq!(r["path"], json!(dir.join("Copy.ldesign").to_string_lossy()), "{r}");

        // A native file without the extension opens, and Save writes back to that same file.
        std::fs::rename(&written, &bare).unwrap();
        let mut t = Session::new();
        t.execute("file.open", &json!({"path": bare.to_string_lossy()})).unwrap();
        let r = t.execute("file.save", &json!({})).unwrap();
        assert_eq!(r["path"], json!(bare.to_string_lossy()), "{r}");
        assert!(!written.exists());

        // An IDML package without the extension opens as IDML, unsaved.
        let idml = dir.join("Package");
        std::fs::write(&idml, lantern_design_idml::export_idml(&s.doc().unwrap().doc)).unwrap();
        assert!(is_document(&std::fs::read(&idml).unwrap()) && is_document(&std::fs::read(&bare).unwrap()));
        // The start of the file is enough.
        for path in [&idml, &bare] {
            let bytes = std::fs::read(path).unwrap();
            assert!(is_document(&bytes[..bytes.len().min(128)]), "{path:?}");
        }
        t.execute("file.open", &json!({"path": idml.to_string_lossy()})).unwrap();
        assert_eq!(t.doc().unwrap().path, None);

        let notes = dir.join("Notes");
        std::fs::write(&notes, b"plain text").unwrap();
        assert!(!is_document(b"plain text"));
        let e = t.execute("file.open", &json!({"path": notes.to_string_lossy()})).unwrap_err();
        assert!(e.to_string().contains("not a Lantern Design or IDML file"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod shared_base64_tests {
    use super::{base64_decode, base64_encode};

    #[test]
    fn serialization_encoding_preserves_all_bytes_and_padding() {
        let bytes: Vec<u8> = (0..=255).collect();
        for n in 0..=bytes.len() {
            let encoded = base64_encode(&bytes[..n]);
            assert_eq!(encoded.len(), n.div_ceil(3) * 4);
            assert!(!encoded.contains(['\r', '\n']));
            assert_eq!(base64_decode(&encoded), bytes[..n]);
        }
        assert_eq!(base64_encode(&[0xfb, 0xff, 0xff]), "+///");
    }
}
