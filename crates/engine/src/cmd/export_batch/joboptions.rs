//! Parse a bounded data subset of PDF creation settings. Input is never executed.

use std::collections::BTreeMap;

use super::{ExportFormat, ExportVersion, VersionMarks};

pub(super) const MAX_BYTES: usize = 256 * 1024;
const MAX_DEPTH: usize = 16;

type Parsed<T> = std::result::Result<T, &'static str>;
type Dictionary<'a> = BTreeMap<&'a [u8], Setting<'a>>;

enum Setting<'a> {
    Dictionary(Dictionary<'a>),
    Array(Vec<Setting<'a>>),
    Name(&'a [u8]),
    Text(&'a [u8]),
    Atom(&'a [u8]),
    Hex,
}

struct Reader<'a>(&'a [u8]);

const INVALID: &str = "Invalid PDF settings file.";
const UNSUPPORTED: &str = "This PDF standard cannot be exchanged in a settings file.";

fn delimiter(c: u8) -> bool {
    c.is_ascii_whitespace() || b"()<>[]{}/%".contains(&c)
}

impl<'a> Reader<'a> {
    fn trim(&mut self) {
        loop {
            self.0 = self.0.trim_ascii_start();
            if !self.take(b"%") {
                break;
            }
            let end = self.0.iter().position(|&b| matches!(b, b'\n' | b'\r')).unwrap_or(self.0.len());
            self.0 = &self.0[end..];
        }
    }

    fn take(&mut self, prefix: &[u8]) -> bool {
        let Some(rest) = self.0.strip_prefix(prefix) else { return false };
        self.0 = rest;
        true
    }

    fn atom(&mut self) -> Parsed<&'a [u8]> {
        let len = self.0.iter().position(|c| delimiter(*c)).unwrap_or(self.0.len());
        if len == 0 {
            return Err(INVALID);
        }
        let (atom, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(atom)
    }

    fn text(&mut self) -> Parsed<&'a [u8]> {
        let mut depth = 1;
        let mut escaped = false;
        for (i, &byte) in self.0.iter().enumerate() {
            if escaped {
                escaped = false;
                continue;
            }
            match byte {
                b'\\' => escaped = true,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let text = &self.0[..i];
                        self.0 = &self.0[i + 1..];
                        return Ok(text);
                    }
                }
                _ => {}
            }
        }
        Err(INVALID)
    }

    fn value(&mut self, depth: usize) -> Parsed<Setting<'a>> {
        if depth > MAX_DEPTH {
            return Err(INVALID);
        }
        self.trim();
        if self.take(b"<<") {
            let mut dict = Dictionary::new();
            loop {
                self.trim();
                if self.take(b">>") {
                    return Ok(Setting::Dictionary(dict));
                }
                if !self.take(b"/") {
                    return Err(INVALID);
                }
                let key = self.atom()?;
                if dict.insert(key, self.value(depth + 1)?).is_some() {
                    return Err(INVALID);
                }
            }
        }
        if self.take(b"[") {
            let mut values = Vec::new();
            loop {
                self.trim();
                if self.take(b"]") {
                    return Ok(Setting::Array(values));
                }
                values.push(self.value(depth + 1)?);
            }
        }
        if self.take(b"/") {
            return Ok(Setting::Name(self.atom()?));
        }
        if self.take(b"(") {
            return Ok(Setting::Text(self.text()?));
        }
        if self.take(b"<") {
            let end = self.0.iter().position(|&b| b == b'>').ok_or(INVALID)?;
            if !self.0[..end].iter().all(|b| b.is_ascii_hexdigit() || b.is_ascii_whitespace()) {
                return Err(INVALID);
            }
            self.0 = &self.0[end + 1..];
            return Ok(Setting::Hex);
        }
        Ok(Setting::Atom(self.atom()?))
    }

    fn settings(&mut self, operator: &[u8]) -> Parsed<Dictionary<'a>> {
        let Setting::Dictionary(dict) = self.value(0)? else { return Err(INVALID) };
        self.trim();
        if self.atom()? != operator {
            return Err(INVALID);
        }
        Ok(dict)
    }
}

fn flag(dict: &Dictionary<'_>, key: &[u8]) -> Parsed<bool> {
    match dict.get(key) {
        None | Some(Setting::Atom(b"false")) => Ok(false),
        Some(Setting::Atom(b"true")) => Ok(true),
        _ => Err(INVALID),
    }
}

fn namespace_name<'a>(dict: &Dictionary<'a>) -> Option<&'a [u8]> {
    let Setting::Array(entries) = dict.get(b"Namespace".as_slice())? else { return None };
    match entries.as_slice() {
        [Setting::Text(b"Adobe"), Setting::Text(name), Setting::Text(_)] => Some(*name),
        _ => None,
    }
}

pub(super) fn decode(bytes: &[u8], name: String) -> Parsed<ExportVersion> {
    if bytes.len() > MAX_BYTES {
        return Err(INVALID);
    }
    let mut reader = Reader(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
    let root = reader.settings(b"setdistillerparams")?;
    reader.trim();
    if !reader.0.is_empty() {
        let _ = reader.settings(b"setpagedevice")?;
        reader.trim();
        if !reader.0.is_empty() {
            return Err(INVALID);
        }
    }

    let standard = match root.get(b"CheckCompliance".as_slice()) {
        None if !flag(&root, b"PDFX1aCheck")? && !flag(&root, b"PDFX3Check")? => "none",
        Some(Setting::Array(items)) => match items.as_slice() {
            [Setting::Name(b"None")] => "none",
            [Setting::Name(b"PDFX4:2010" | b"PDFX4:2008" | b"PDFX4:2007")] => "x4",
            [Setting::Name(b"PDFX1a:2003")] => "x1a",
            _ => return Err(UNSUPPORTED),
        },
        _ => return Err(UNSUPPORTED),
    };
    let mut version = ExportVersion { name, standard: standard.into(), ..ExportVersion::default() };
    if let Some(Setting::Array(namespaces)) = root.get(b"OtherNamespaces".as_slice()) {
        for ns in namespaces {
            let Setting::Dictionary(dict) = ns else { return Err(INVALID) };
            match namespace_name(dict) {
                Some(b"CreativeSuite") => {
                    version.bleed = flag(dict, b"UseDocumentBleed")?;
                    version.marks = VersionMarks {
                        crop: flag(dict, b"AddCropMarks")?,
                        bleed: flag(dict, b"AddBleedMarks")?,
                        page_info: flag(dict, b"AddPageInfo")?,
                    };
                }
                Some(b"InDesign") => version.spreads = flag(dict, b"AsReaderSpreads")?,
                _ => {}
            }
        }
    }
    Ok(version)
}

pub(super) fn encode(version: &ExportVersion) -> Parsed<String> {
    if version.format != ExportFormat::Pdf {
        return Err(INVALID);
    }
    let (compliance, compatibility) = match lantern_design_pdf::Standard::parse(&version.standard) {
        Some(lantern_design_pdf::Standard::None) => ("None", "1.7"),
        Some(lantern_design_pdf::Standard::PdfX4) => ("PDFX4:2010", "1.6"),
        Some(lantern_design_pdf::Standard::PdfX1a) => ("PDFX1a:2003", "1.4"),
        _ => return Err(UNSUPPORTED),
    };
    Ok(format!(
        "<<\n /CompatibilityLevel {compatibility}\n /CheckCompliance [/{compliance}]\n /OtherNamespaces [\n  \
         << /Namespace [(Adobe) (CreativeSuite) (2.0)]\n   /UseDocumentBleed {}\n   /AddCropMarks {}\n   /AddBleedMarks {}\n   /AddPageInfo {} >>\n  \
         << /Namespace [(Adobe) (InDesign) (4.0)] /AsReaderSpreads {} >>\n ]\n>> setdistillerparams\n",
        version.bleed, version.marks.crop, version.marks.bleed, version.marks.page_info, version.spreads
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::Session;

    #[test]
    fn commands_round_trip_the_supported_pdf_settings() {
        let mut s = Session::new();
        for standard in ["none", "x4", "x1a"] {
            let version = ExportVersion {
                standard: standard.into(),
                bleed: true,
                spreads: true,
                marks: VersionMarks { crop: true, bleed: false, page_info: true },
                ..Default::default()
            };
            let out = s.execute("file.writePdfSettings", &json!({"version": version})).unwrap();
            let imported = s.execute("file.readPdfSettings", &json!({"text": out["text"]})).unwrap();
            assert_eq!(imported["version"], json!(version));
        }
    }

    #[test]
    fn codec_checks_boundaries_and_ignores_unrelated_values() {
        let input = br"% /CheckCompliance [/PDFX3:2003]
<< /CheckCompliance [/None]
   /Description (Ignore \) and /AddCropMarks true)
   /OtherNamespaces [
      << /Namespace [(Different vendor) (CreativeSuite) (2.0)] /AddCropMarks true >>
      << /Namespace [(Adobe) (CreativeSuite) (2.0)] /AddPageInfo true >>
   ]
>> setdistillerparams
<< /PageSize [612 792] >> setpagedevice";
        let version = decode(input, "PDF".into()).unwrap();
        assert!(!version.marks.crop && version.marks.page_info);
        for input in [
            b"<< /CheckCompliance [/PDFX3:2003] >> setdistillerparams".as_slice(),
            b"<< /PDFX3Check true >> setdistillerparams",
            b"<< >> setdistillerparams (other.ps) run",
            b"<< /SomeKey [1 2 >> setdistillerparams",
            b"<< /Repeated true /Repeated false >> setdistillerparams",
        ] {
            assert!(decode(input, "PDF".into()).is_err());
        }
        let deep = format!("<< /Value {} 0 {} >> setdistillerparams", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert!(decode(deep.as_bytes(), "PDF".into()).is_err());
        assert!(decode(&vec![b' '; MAX_BYTES + 1], "PDF".into()).is_err());
    }
}
