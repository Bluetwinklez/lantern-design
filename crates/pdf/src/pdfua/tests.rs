use lantern_design_compose::Cache;
use lantern_design_doc::build::NewDocument;
use lantern_design_doc::{Document, ParaFormat, SpreadRef};
use lantern_design_geom::Rect;

use super::{check_pdfua, finish, heading_issues, heading_level};
use crate::{PdfOptions, export_pdf};

const XMP: &str = "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Test</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";

/// A one-page tagged file: `catalog` and `page` are extra entries of the catalog and the page,
/// `kids` the structure elements under the Document element.
fn tagged(catalog: &str, page: &str, kids: &str) -> Vec<u8> {
    let content = "0 0 10 10 re f";
    let objects = [
        format!("<</Type/Catalog/Pages 2 0 R/Metadata 5 0 R/StructTreeRoot 6 0 R{catalog}>>"),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]/Contents 4 0 R{page}>>"),
        format!("<</Length {}>>\nstream\n{content}\nendstream", content.len()),
        format!("<</Type/Metadata/Subtype/XML/Length {}>>\nstream\n{XMP}\nendstream", XMP.len()),
        "<</Type/StructTreeRoot/K[7 0 R]/ParentTree 8 0 R>>".to_string(),
        format!("<</Type/StructElem/S/Document/P 6 0 R/K[{kids}]>>"),
        "<</Nums[]>>".to_string(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objects.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

const GOOD_KIDS: &str = "<</S/H1/K 0>> <</S/P/K 1>> <</S/H2/K 2>> <</S/Figure/Alt(A blue box)/K 3>>";

/// A file missing only the catalog entries and the identification gets them all from `finish`,
/// and then passes; the identification is added last, so the file never claims more than it has.
#[test]
fn finish_adds_the_catalog_entries_then_names_pdf_ua() {
    let raw = tagged("", "", GOOD_KIDS);
    let before = check_pdfua(&raw);
    for expected in ["/MarkInfo", "/Lang", "/DisplayDocTitle", "pdfuaid:part"] {
        assert!(before.iter().any(|i| i.contains(expected)), "{expected}: {before:?}");
    }
    let done = finish(raw, Some("en-US"));
    assert_eq!(check_pdfua(&done), Vec::<String>::new());
    let text = String::from_utf8_lossy(&done);
    assert!(text.contains("/Lang(en-US)") && text.contains("pdfuaid:part>1<"));
    // Finishing again changes nothing that is already there.
    let again = finish(done.clone(), Some("en-US"));
    assert_eq!(check_pdfua(&again), Vec::<String>::new());
    assert_eq!(String::from_utf8_lossy(&again).matches("pdfuaid:part>1<").count(), 1);
}

/// Without a language the file can't pass, so it isn't identified as PDF/UA-1.
#[test]
fn a_file_without_a_language_is_not_identified() {
    let done = finish(tagged("", "", GOOD_KIDS), None);
    let issues = check_pdfua(&done);
    assert!(issues.iter().any(|i| i.contains("/Lang")), "{issues:?}");
    assert!(!String::from_utf8_lossy(&done).contains("pdfuaid"));
    // A value that would need escaping isn't written.
    let odd = finish(tagged("", "", GOOD_KIDS), Some("en)US"));
    assert!(!String::from_utf8_lossy(&odd).contains("/Lang("));
}

/// Figures need alternative text; headings start at H1 and don't skip levels.
#[test]
fn missing_alt_text_and_skipped_headings_are_reported() {
    let kids = "<</S/H2/K 0>> <</S/H4/K 1>> <</S/Figure/K 2>> <</S/Figure/Alt()/K 3>> <</S/Figure/ActualText(Logo)/K 4>>";
    let done = finish(tagged("", "", kids), Some("de"));
    let issues = check_pdfua(&done);
    assert!(issues.contains(&"2 figure(s) have no alternative text".to_string()), "{issues:?}");
    assert!(issues.contains(&"the first heading is H2, not H1".to_string()), "{issues:?}");
    assert!(issues.contains(&"a heading level is skipped: H2 is followed by H4".to_string()), "{issues:?}");
    assert!(!String::from_utf8_lossy(&done).contains("pdfuaid"), "a failing file isn't identified");
}

/// A file with no structure tree, no metadata title and no parent tree.
#[test]
fn untagged_files_fail() {
    let objects = ["<</Type/Catalog/Pages 2 0 R>>", "<</Type/Pages/Kids[3 0 R]/Count 1>>", "<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 100]>>"];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 4\n0000000000 65535 f\r\n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<</Size 4/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    let issues = check_pdfua(&out);
    assert!(issues.contains(&"the document has no structure tree".to_string()), "{issues:?}");
    assert!(issues.contains(&"the XMP metadata has no dc:title".to_string()), "{issues:?}");
    assert!(!check_pdfua(b"not a pdf").is_empty());
}

/// Pages with annotations get the structure tab order.
#[test]
fn annotated_pages_get_the_structure_tab_order() {
    let raw = tagged("", "/Annots[]", GOOD_KIDS);
    assert!(check_pdfua(&raw).iter().any(|i| i.contains("/Tabs /S): 1")));
    let done = finish(raw, Some("en"));
    assert_eq!(check_pdfua(&done), Vec::<String>::new());
    // A page that names another tab order is reported, not changed.
    let other = finish(tagged("", "/Annots[]/Tabs/R", GOOD_KIDS), Some("en"));
    assert!(check_pdfua(&other).iter().any(|i| i.contains("/Tabs /S): 1")));
}

#[test]
fn heading_levels_are_read_from_numbered_headings_only() {
    assert_eq!(heading_level(b"H1"), Some(1));
    assert_eq!(heading_level(b"H10"), Some(10));
    assert_eq!(heading_level(b"H"), None);
    assert_eq!(heading_level(b"Hx"), None);
    assert_eq!(heading_level(b"P"), None);
    assert!(heading_issues(&[1, 2, 3, 2, 1, 2]).is_empty());
    assert!(heading_issues(&[]).is_empty());
}

/// A tagged export gets the language and title setting; it names PDF/UA-1 exactly when it passes
/// the checks. An untagged export is left as it was.
#[test]
fn tagged_exports_are_finished_for_pdf_ua() {
    let mut d = Document::new(&NewDocument { pages: 1, ..NewDocument::default() });
    let lid = d.default_layer();
    d.add_text_frame(SpreadRef::Doc(0), Rect::new(36.0, 36.0, 400.0, 300.0), lid, "Accessible text", ParaFormat::default()).unwrap();
    assert!(super::document_language(&d).is_some(), "new documents have a language");
    let defaults = PdfOptions { compress: false, ..PdfOptions::default() };
    for opts in [defaults.clone(), PdfOptions { tagged: true, ..defaults.clone() }] {
        let tagged = export_pdf(&d, &Cache::new(), &opts).unwrap();
        let text = String::from_utf8_lossy(&tagged);
        assert!(text.contains("/Lang("), "the catalog was updated");
        let issues = check_pdfua(&tagged);
        assert!(!issues.iter().any(|i| i.contains("/Lang")), "{issues:?}");
        assert_eq!(issues.is_empty(), text.contains("pdfuaid:part>1<"), "{issues:?}");
    }
    let plain = export_pdf(&d, &Cache::new(), &PdfOptions { tagged: false, ..defaults }).unwrap();
    let plain = String::from_utf8_lossy(&plain);
    assert!(!plain.contains("/Lang(") && !plain.contains("pdfuaid"));
}
