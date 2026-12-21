// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Thin Lantern Design model adapter for the shared native document format.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::path::Path;
use std::sync::Arc;

use lantern_design_doc::package_limits::{MAX_FILE_BYTES, MAX_UNCOMPRESSED_BYTES, check_package};
use lantern_design_doc::{AssetData, AssetId, Document, LinkedSource, Storage};
#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
use std::collections::HashSet;

pub use lantern_lantern_design_format::{Error as FormatError, MAX_PREVIEW_BYTES, PREVIEW, VERSION, is_lantern_design, read_preview};

pub const EXTENSION: &str = "ldesign";
pub const MIME: &str = "application/x-lantern-design";

const BUNDLE: lantern_document_bundle::Spec<'static> = lantern_document_bundle::Spec {
    mimetype_entry: "mimetype",
    mimetype: MIME,
    metadata_entry: "meta.json",
    document_entry: "document.json",
    preview_entry: PREVIEW,
    assets_directory: "assets",
    proxies_directory: lantern_lantern_design_format::PROXIES_DIRECTORY,
    format_name: "lantern-design",
    legacy_assets_field: Some("assetData"),
};

const LEGACY_BUNDLE: lantern_document_bundle::Spec<'static> = lantern_document_bundle::Spec {
    mimetype: "application/vnd.designcraft+zip",
    format_name: "designcraft",
    ..BUNDLE
};

/// Whether the ZIP starts with either native format's stored mimetype entry.
pub fn starts_lantern_design(bytes: &[u8]) -> bool {
    lantern_document_bundle::starts_with_mimetype(bytes, BUNDLE) || lantern_lantern_design_format::starts_lantern_design(bytes)
}

#[cfg(test)]
mod tests;

/// Serialize a Lantern Design document to `.ldesign` bytes.
pub fn save(doc: &Document) -> Result<Vec<u8>, FormatError> {
    save_with_preview(doc, None)
}

/// [`save`], plus a PNG preview of the first page.
pub fn save_with_preview(doc: &Document, preview: Option<&[u8]>) -> Result<Vec<u8>, FormatError> {
    let mut out = std::io::Cursor::new(Vec::new());
    write(&mut out, doc, preview)?;
    Ok(out.into_inner())
}

/// [`save_with_preview`] into `out`, so a writer that stops on cancellation stops the write at
/// its next chunk. Linked assets are stored as their record and proxy only.
pub fn write<W: std::io::Write + std::io::Seek>(out: &mut W, doc: &Document, preview: Option<&[u8]>) -> Result<(), FormatError> {
    write_bundle(out, doc, preview, BUNDLE)
}

/// [`write`] with the legacy package markers, for stores that older builds share (recovery
/// entries are named `.designcraft` and an older build must still read them).
pub fn write_legacy<W: std::io::Write + std::io::Seek>(out: &mut W, doc: &Document, preview: Option<&[u8]>) -> Result<(), FormatError> {
    write_bundle(out, doc, preview, LEGACY_BUNDLE)
}

/// Write a native document using the legacy package markers for legacy destination extensions.
pub fn write_for_path<W: std::io::Write + std::io::Seek>(out: &mut W, doc: &Document, preview: Option<&[u8]>, path: &Path) -> Result<(), FormatError> {
    let bundle = match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("designcraft") || ext.eq_ignore_ascii_case("dcdoc") => LEGACY_BUNDLE,
        _ => BUNDLE,
    };
    write_bundle(out, doc, preview, bundle)
}

fn write_bundle<W: std::io::Write + std::io::Seek>(
    out: &mut W,
    doc: &Document,
    preview: Option<&[u8]>,
    bundle: lantern_document_bundle::Spec<'static>,
) -> Result<(), FormatError> {
    if let Some(id) = doc.non_finite_item() {
        return Err(FormatError::Unsaveable(format!("object {} has a position or size that is not a finite number", id.0)));
    }
    let mut compact = doc.clone();
    compact.compact_assets();
    check_document_readable(&compact)?;
    let mut owned_assets = Vec::new();
    let mut owned_proxies = Vec::new();
    for asset in compact.assets.values() {
        let id = asset.id.0.to_string();
        if let Some(proxy) = &asset.proxy
            && let Some(bytes) = proxy.data.embedded_bytes()
        {
            owned_proxies.push((id.clone(), proxy.mime.clone(), bytes.clone()));
        }
        if asset.storage == Storage::Linked {
            continue;
        }
        let data = asset.data.load().map_err(|e| FormatError::Unsaveable(format!("image {}: {e}", asset.name)))?;
        owned_assets.push((id, asset.mime.clone(), data));
    }
    let assets = owned_assets.iter().map(|(id, mime, data)| lantern_lantern_design_format::Asset { id, mime, data }).collect::<Vec<_>>();
    let proxies = owned_proxies.iter().map(|(id, mime, data)| lantern_lantern_design_format::Asset { id, mime, data }).collect::<Vec<_>>();
    // Infer the schema version from the content for either set of markers.
    let value = serde_json::to_value(&compact).map_err(|error| FormatError::Io(error.to_string()))?;
    let version = lantern_lantern_design_format::required_version(&value, &assets);
    let json = serde_json::to_vec_pretty(&value).map_err(|error| FormatError::Io(error.to_string()))?;
    let total = owned_assets
        .iter()
        .chain(&owned_proxies)
        .map(|(_, _, data)| data.len() as u64)
        .chain([json.len() as u64, preview.map_or(0, |bytes| bytes.len() as u64)])
        .fold(0u64, u64::saturating_add);
    // Reserve room for the mimetype and metadata entries written by the bundle encoder.
    if total > MAX_UNCOMPRESSED_BYTES - 1024 {
        return Err(FormatError::Unsaveable("the document exceeds the package's uncompressed size limit".into()));
    }
    let start = out.stream_position().map_err(|error| FormatError::Io(error.to_string()))?;
    lantern_document_bundle::write_to(&mut *out, &json, version, concat!("Lantern Design ", env!("CARGO_PKG_VERSION")), preview, &assets, &proxies, bundle)?;
    let end = out.stream_position().map_err(|error| FormatError::Io(error.to_string()))?;
    if end.saturating_sub(start) > MAX_FILE_BYTES {
        return Err(FormatError::Unsaveable(format!("encoded file is longer than {MAX_FILE_BYTES} bytes")));
    }
    Ok(())
}

/// The shared writer accepts deeper JSON than its bounded reader. Check the actual encoding,
/// not a group count: groups are only one of several sources of nested document data.
///
/// Leave asset payloads and previews out of this probe. They do not affect document decoding,
/// and rereading them would duplicate potentially large image buffers and defeat streaming
/// recovery writes. This adds one serialization/compression and bounded decode of document
/// metadata only; those temporary buffers are dropped before the real archive is written.
fn check_document_readable(doc: &Document) -> Result<(), FormatError> {
    let probe = lantern_lantern_design_format::save(doc, concat!("Lantern Design ", env!("CARGO_PKG_VERSION")), None, &[], &[])?;
    check_package(&probe).map_err(|error| FormatError::Unsaveable(format!("the document would not reopen: {error}")))?;
    lantern_lantern_design_format::load::<Document>(&probe)
        .map(drop)
        .map_err(|error| FormatError::Unsaveable(format!("the document would not reopen: {error}")))
}

/// Required native format version for a document. Kept for app-side compatibility; inference is
/// performed by the shared codec over the serialized neutral document schema.
#[cfg(test)]
fn required_version(doc: &Document) -> u32 {
    let Ok(value) = serde_json::to_value(doc) else { return VERSION };
    let owned_assets =
        doc.assets.values().map(|asset| (asset.id.0.to_string(), asset.mime.clone(), asset.data.load().unwrap_or_default())).collect::<Vec<_>>();
    let assets = owned_assets.iter().map(|(id, mime, data)| lantern_lantern_design_format::Asset { id, mime, data }).collect::<Vec<_>>();
    lantern_lantern_design_format::required_version(&value, &assets)
}

#[derive(Debug)]
pub enum LoadError {
    Format(FormatError),
    DamagedDocument(lantern_design_doc::DocError),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Format(error) => write!(f, "{error}"),
            Self::DamagedDocument(reason) => write!(f, "Damaged document: {reason}"),
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Format(error) => Some(error),
            Self::DamagedDocument(reason) => Some(reason),
        }
    }
}

/// Read `.ldesign` bytes (ZIP, or legacy single JSON).
pub fn load(bytes: &[u8]) -> Result<Document, LoadError> {
    check_package(bytes).map_err(|error| LoadError::Format(FormatError::NotOurs(error.into())))?;
    // Both ZIP markers use the same layout. The shared reader reads its entries by name.
    let loaded = lantern_lantern_design_format::load::<Document>(bytes).map_err(LoadError::Format)?;
    let mut doc = loaded.document;
    doc.sanitize_table_and_type_sizes();
    let fingerprint = std::collections::hash_map::RandomState::new();
    let mut dedup: HashMap<u64, Vec<AssetData>> = HashMap::new();
    for (raw_id, bytes) in loaded.assets {
        let Ok(id) = raw_id.parse::<u64>() else { continue };
        let asset_id = AssetId(id);
        let Some(asset) = doc.assets.get_mut(&asset_id) else { continue };
        let same = dedup.entry(fingerprint.hash_one(bytes.as_slice())).or_default();
        let data = match same.iter().find(|data| data.embedded_bytes().is_some_and(|b| **b == bytes)) {
            Some(data) => data.clone(),
            None => {
                let data = AssetData::embedded(bytes);
                same.push(data.clone());
                data
            }
        };
        Arc::make_mut(asset).data = data;
    }
    for (raw_id, bytes) in loaded.proxies {
        let Ok(id) = raw_id.parse::<u64>() else { continue };
        let Some(asset) = doc.assets.get_mut(&AssetId(id)) else { continue };
        if asset.proxy.is_some() {
            Arc::make_mut(asset).proxy.iter_mut().for_each(|proxy| proxy.data = AssetData::embedded(bytes.clone()));
        }
    }
    for asset in doc.assets.values_mut() {
        // The document's own path is unknown here; open re-resolves relative links against it.
        if asset.storage == Storage::Linked
            && let Some(source) = LinkedSource::of(asset, None)
        {
            Arc::make_mut(asset).data = AssetData::linked(source);
        }
    }
    doc.merge_duplicate_assets();
    doc.mark_differing_margins_local();
    doc.renumber_duplicate_items();
    doc.check().map_err(LoadError::DamagedDocument)?;
    Ok(doc)
}
