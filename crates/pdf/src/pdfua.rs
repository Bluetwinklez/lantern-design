//! PDF/UA-1 (ISO 14289-1): the checks this exporter is responsible for, run on a written file,
//! and the finishing step that gives a tagged export the catalog entries krilla doesn't write.
//!
//! [`check_pdfua`] reads the file as objects and reports what's missing: the `/MarkInfo` flag,
//! the structure tree and its parent tree, the document language, the window title setting, the
//! title and the `pdfuaid:part` identification in the XMP metadata, figures without alternative
//! text, headings that don't start at H1 or skip a level, and pages with annotations but no
//! structure tab order. It doesn't check that every piece of content is tagged or an artifact.
//!
//! [`finish`] adds `/Lang`, `/ViewerPreferences << /DisplayDocTitle true >>`, `/MarkInfo` and
//! `/Tabs /S` where they're missing, as incremental updates, and names PDF/UA-1 in the XMP
//! metadata only when the result passes every other check, so a file never claims conformance it
//! doesn't have.

use lantern_pdfkit::syntax::object::String as PdfString;
use lantern_pdfkit::syntax::object::{Dict, Name, Object};

use crate::transitions::{find, int_after, object, rfind};

/// How deep the structure tree walk goes before it stops.
const MAX_STRUCT_DEPTH: usize = 64;
/// How many structure elements the walk looks at before it stops.
const MAX_STRUCT_NODES: usize = 200_000;

/// The XMP description that names PDF/UA-1.
const IDENTIFICATION: &str =
    "<rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\"><pdfuaid:part>1</pdfuaid:part></rdf:Description>";

/// PDF/UA-1 checks on an exported file: what's missing or not allowed (empty = passes these
/// checks).
pub fn check_pdfua(pdf: &[u8]) -> Vec<String> {
    issues(pdf, true)
}

/// The BCP 47 tag of the document's language: the language of the base paragraph formatting,
/// which new text and the default paragraph style use. `None` for `[No Language]` or a language
/// without a tag.
pub fn document_language(doc: &lantern_design_doc::Document) -> Option<&'static str> {
    let (_, base) = doc.styles.resolve_para(&lantern_design_doc::ParaFormat::default());
    lantern_design_doc::language_tag(&base.language)
}

/// Whether `lang` can be written as a PDF literal string without escaping (BCP 47 tags can).
fn plain_tag(lang: &str) -> bool {
    !lang.is_empty() && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Finish a tagged export: the catalog entries PDF/UA-1 needs and krilla doesn't write, the
/// structure tab order on pages with annotations, then the PDF/UA-1 identification when the file
/// passes the other checks. A file this can't update is returned unchanged.
pub(crate) fn finish(pdf: Vec<u8>, language: Option<&str>) -> Vec<u8> {
    let (entries, tabs) = {
        let Ok(file) = lantern_pdfkit::syntax::Pdf::new(pdf.clone()) else { return pdf };
        let xref = file.xref();
        let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else { return pdf };
        let mut entries = String::new();
        if !catalog.contains_key(b"Lang")
            && let Some(lang) = language.filter(|l| plain_tag(l))
        {
            entries.push_str(&format!("/Lang({lang})"));
        }
        if !catalog.contains_key(b"ViewerPreferences") {
            entries.push_str("/ViewerPreferences<</DisplayDocTitle true>>");
        }
        if !catalog.contains_key(b"MarkInfo") && catalog.contains_key(b"StructTreeRoot") {
            entries.push_str("/MarkInfo<</Marked true>>");
        }
        (entries, pages_without_tabs(&file))
    };
    let mut out = pdf;
    if let Some(updated) = crate::transitions::add_catalog_entries(&out, &entries) {
        out = updated;
    }
    if tabs.iter().any(|t| *t) {
        let extra: Vec<Option<String>> = tabs.iter().map(|t| t.then(|| "/Tabs/S".to_string())).collect();
        if let Some(updated) = crate::transitions::add_page_entries(&out, &extra) {
            out = updated;
        }
    }
    if issues(&out, false).is_empty()
        && let Some(updated) = add_identification(&out)
    {
        out = updated;
    }
    out
}

/// For each page (in page order): whether it has annotations and no `/Tabs` entry at all.
fn pages_without_tabs(file: &lantern_pdfkit::syntax::Pdf) -> Vec<bool> {
    file.pages().iter().map(|page| page.raw().contains_key(b"Annots") && !page.raw().contains_key(b"Tabs")).collect()
}

/// The checks; `identification` includes the `pdfuaid:part` one.
fn issues(pdf: &[u8], identification: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(file) = lantern_pdfkit::syntax::Pdf::new(pdf.to_vec()) else {
        return vec!["the file couldn't be read".into()];
    };
    let xref = file.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return vec!["the file has no document catalog".into()];
    };
    if catalog.get::<Dict<'_>>(b"MarkInfo").and_then(|m| m.get::<bool>(b"Marked")) != Some(true) {
        out.push("the document isn't marked as tagged (/MarkInfo /Marked true)".into());
    }
    match catalog.get::<Dict<'_>>(b"StructTreeRoot") {
        None => out.push("the document has no structure tree".into()),
        Some(root) => out.extend(structure_issues(&root)),
    }
    if !catalog.get::<PdfString<'_>>(b"Lang").is_some_and(|l| !String::from_utf8_lossy(l.as_bytes()).trim().is_empty()) {
        out.push("the document has no language (/Lang)".into());
    }
    if catalog.get::<Dict<'_>>(b"ViewerPreferences").and_then(|v| v.get::<bool>(b"DisplayDocTitle")) != Some(true) {
        out.push("the viewer isn't asked to show the document title (/DisplayDocTitle true)".into());
    }
    let text = String::from_utf8_lossy(pdf);
    if !text.contains("<dc:title") {
        out.push("the XMP metadata has no dc:title".into());
    }
    if identification && !text.contains("pdfuaid:part>1<") && !text.contains("pdfuaid:part=\"1\"") {
        out.push("the XMP metadata doesn't name PDF/UA-1 (pdfuaid:part)".into());
    }
    let untabbed: Vec<String> = file
        .pages()
        .iter()
        .enumerate()
        .filter(|(_, page)| page.raw().contains_key(b"Annots") && page.raw().get::<Name<'_>>(b"Tabs").as_deref() != Some(b"S".as_slice()))
        .map(|(i, _)| (i + 1).to_string())
        .take(10)
        .collect();
    if !untabbed.is_empty() {
        out.push(format!("pages with annotations need the structure tab order (/Tabs /S): {}", untabbed.join(", ")));
    }
    out
}

/// The structure tree's own checks: its parent tree, figures' alternative text, heading order.
fn structure_issues(root: &Dict<'_>) -> Vec<String> {
    let mut out = Vec::new();
    if !root.contains_key(b"ParentTree") {
        out.push("the structure tree has no parent tree".into());
    }
    let mut walk = StructWalk::default();
    if let Some(kids) = root.get::<Object<'_>>(b"K") {
        walk.object(kids, 0);
    }
    if walk.elements == 0 {
        out.push("the structure tree is empty".into());
    }
    if walk.figures_without_alt > 0 {
        out.push(format!("{} figure(s) have no alternative text", walk.figures_without_alt));
    }
    out.extend(heading_issues(&walk.headings));
    if walk.cut_short {
        out.push("warning: the structure tree is too large or too deep to check completely".into());
    }
    out
}

/// What the structure tree walk found.
#[derive(Default)]
struct StructWalk {
    elements: usize,
    figures_without_alt: usize,
    /// Heading levels (H1–H6 and beyond), in document order.
    headings: Vec<u32>,
    /// The depth or element limit stopped the walk.
    cut_short: bool,
}

impl StructWalk {
    fn object(&mut self, obj: Object<'_>, depth: usize) {
        if depth > MAX_STRUCT_DEPTH || self.elements >= MAX_STRUCT_NODES {
            self.cut_short = true;
            return;
        }
        match obj {
            Object::Array(items) => {
                for item in items.iter::<Object<'_>>() {
                    self.object(item, depth + 1);
                }
            }
            Object::Dict(dict) => self.element(&dict, depth),
            _ => {}
        }
    }

    /// A structure element, or a marked-content or object reference (which ends the branch).
    fn element(&mut self, dict: &Dict<'_>, depth: usize) {
        if matches!(dict.get::<Name<'_>>(b"Type").as_deref(), Some(b"MCR" | b"OBJR")) {
            return;
        }
        let Some(name) = dict.get::<Name<'_>>(b"S") else { return };
        self.elements += 1;
        let kind: &[u8] = &name;
        if kind == b"Figure" && !has_text(dict, b"Alt") && !has_text(dict, b"ActualText") {
            self.figures_without_alt += 1;
        }
        if let Some(level) = heading_level(kind) {
            self.headings.push(level);
        }
        if let Some(kids) = dict.get::<Object<'_>>(b"K") {
            self.object(kids, depth + 1);
        }
    }
}

/// Whether text entry `key` is there and not blank.
fn has_text(dict: &Dict<'_>, key: &[u8]) -> bool {
    dict.get::<PdfString<'_>>(key).is_some_and(|s| !String::from_utf8_lossy(s.as_bytes()).trim().is_empty())
}

/// The level of a numbered heading structure type (`H1`, `H2`, …); `None` for anything else,
/// the unnumbered `H` included.
fn heading_level(kind: &[u8]) -> Option<u32> {
    let (first, digits) = kind.split_first()?;
    if *first != b'H' || digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// Interpret a paragraph style's export tag the same way the tagged PDF exporter does.
pub fn paragraph_heading_level(tag: &str) -> Option<u16> {
    (tag.len() == 2 && tag.starts_with('h')).then(|| tag[1..].parse::<u16>().unwrap_or(1).clamp(1, 6))
}

/// Numbered headings start at H1 and never skip a level going down.
fn heading_issues(levels: &[u32]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(first) = levels.first()
        && *first != 1
    {
        out.push(format!("the first heading is H{first}, not H1"));
    }
    if let Some((a, b)) = levels.windows(2).filter_map(|w| w.first().zip(w.get(1))).find(|(a, b)| **b > a.saturating_add(1)) {
        out.push(format!("a heading level is skipped: H{a} is followed by H{b}"));
    }
    out
}

/// Name PDF/UA-1 in the XMP metadata, as an incremental update. `None` when the file isn't the
/// simple kind this understands (a classic cross-reference table, uncompressed XMP).
fn add_identification(pdf: &[u8]) -> Option<Vec<u8>> {
    let t_at = rfind(pdf, b"trailer")?;
    let trailer = String::from_utf8_lossy(pdf.get(t_at..)?).to_string();
    let size = int_after(&trailer, "/Size")?;
    let root = int_after(&trailer, "/Root")?;
    let prev = int_after(&trailer, "startxref")?;
    let info = int_after(&trailer, "/Info").map(|i| format!("/Info {i} 0 R")).unwrap_or_default();
    let id = trailer.find("/ID").and_then(|i| trailer.get(i..)?.find(']').and_then(|j| trailer.get(i..i + j + 1)).map(str::to_string));
    let cat = String::from_utf8_lossy(pdf.get(object(pdf, root)?)?).to_string();
    let meta = int_after(&cat, "/Metadata")?;
    let body = pdf.get(object(pdf, meta)?)?;
    let s0 = find(body, b"stream", 0)? + b"stream".len();
    let s0 = s0 + body.get(s0..)?.iter().take_while(|c| **c == b'\r' || **c == b'\n').count();
    let s1 = rfind(body, b"endstream")?;
    let xml = String::from_utf8_lossy(body.get(s0..s1)?).trim_end().to_string();
    let dict = String::from_utf8_lossy(body.get(..find(body, b"stream", 0)?)?).to_string();
    if dict.contains("/Filter") || !xml.contains("</rdf:RDF>") || xml.contains("pdfuaid:part") {
        return None;
    }
    let xml = xml.replacen("</rdf:RDF>", &format!("{IDENTIFICATION}</rdf:RDF>"), 1);
    let dict = {
        let i = dict.find("/Length")?;
        let rest = dict.get(i + 7..)?.trim_start();
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        format!("{}/Length {}{}", dict.get(..i)?, xml.len(), rest.get(end..)?)
    };
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let at = out.len();
    out.extend_from_slice(format!("{meta} 0 obj\n").as_bytes());
    out.extend_from_slice(dict.trim().as_bytes());
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(xml.as_bytes());
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let xref_at = out.len();
    let id = id.unwrap_or_default();
    out.extend_from_slice(
        format!("xref\n{meta} 1\n{at:010} 00000 n\r\ntrailer\n<</Size {size}/Root {root} 0 R{info}{id}/Prev {prev}>>\nstartxref\n{xref_at}\n%%EOF\n")
            .as_bytes(),
    );
    Some(out)
}

#[cfg(test)]
mod tests;
