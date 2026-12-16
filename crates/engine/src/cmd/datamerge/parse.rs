// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Pure data-merge parsing: text tables, record selection, image paths, and tile slots.
//!
//! The command layer loads bytes and copies documents. These functions only look at strings,
//! rows, and rectangles, and they refuse a table that is over the row or column cap before
//! that table is returned.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lantern_design_doc::{DataField, DataFieldKind, Delimiter, Fingerprint, MergeOptions, RecordOperator, SourceStatus};
use lantern_design_geom::Rect;
use lantern_design_textimport::{DATA_MERGE_MAX_COLS, DATA_MERGE_MAX_ROWS};
use serde_json::Value;

/// A parsed table. `rows` does not include the header. Every row matches `fields` in length.
#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub fields: Vec<DataField>,
    pub rows: Vec<Vec<String>>,
    pub warnings: Vec<String>,
    pub delimiter: Delimiter,
}

#[derive(Clone, Debug)]
struct RawRow {
    /// 1-based line where the record starts (the header is line 1 when it is the first record).
    line: usize,
    cells: Vec<String>,
}

/// Where one merged record sits. `dx` and `dy` are the translation from the original block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileHit {
    pub index: usize,
    pub page: usize,
    pub col: i32,
    pub row: i32,
    pub dx: f64,
    pub dy: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TilePlan {
    pub hits: Vec<TileHit>,
    pub pages: usize,
    /// A second copy did not fit, so every record has its own page.
    pub one_per_page: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct TileInput {
    pub block: Rect,
    pub page_width: f64,
    pub page_height: f64,
    /// Top, right, bottom, left.
    pub insets: [f64; 4],
    pub column_spacing: f64,
    pub row_spacing: f64,
    pub rows_first: bool,
    pub count: usize,
}

/// Comma-separated records, for the existing parser test. Errors become an empty table.
#[cfg(test)]
pub fn parse_csv(s: &str) -> Vec<Vec<String>> {
    parse_delimited(s, ',').map(|rows| rows.into_iter().map(|r| r.cells).collect()).unwrap_or_default()
}

/// UTF-8 text (optional BOM) into a table. `delimiter` overrides sniffing.
pub fn table_from_bytes(bytes: &[u8], name: &str, delimiter: Option<Delimiter>) -> Result<Table, String> {
    let text = decode_utf8(bytes, name)?;
    let delim = match delimiter {
        Some(d) => d,
        None => sniff(name, &text),
    };
    let raw = parse_delimited(&text, delim.char())?;
    let mut table = table_from_raw(&raw)?;
    table.delimiter = delim;
    Ok(table)
}

/// Grid rows whose first row is the header. Used for Excel and for tests.
pub fn table_from_grid(grid: Vec<Vec<String>>, delimiter: Delimiter) -> Result<Table, String> {
    if grid.len() > DATA_MERGE_MAX_ROWS.saturating_add(1) {
        return Err(format!("the file has more than {DATA_MERGE_MAX_ROWS} data rows"));
    }
    let raw = grid.into_iter().enumerate().map(|(i, cells)| RawRow { line: i + 1, cells }).collect::<Vec<_>>();
    let mut table = table_from_raw(&raw)?;
    table.delimiter = delimiter;
    Ok(table)
}

/// Inline `rows`: an array of objects. The first object's key order is the field list.
pub fn table_from_objects(rows: &[Value]) -> Result<Table, String> {
    if rows.is_empty() {
        return Err("no records".into());
    }
    if rows.len() > DATA_MERGE_MAX_ROWS {
        return Err(format!("the file has more than {DATA_MERGE_MAX_ROWS} data rows"));
    }
    let first = rows.first().and_then(Value::as_object).ok_or_else(|| "each row must be an object".to_string())?;
    let keys: Vec<String> = first.keys().cloned().collect();
    if keys.len() > DATA_MERGE_MAX_COLS {
        return Err(format!("the file has {} columns; the limit is {DATA_MERGE_MAX_COLS}", keys.len()));
    }
    if keys.is_empty() {
        return Err("a field name is empty".into());
    }
    let mut fields = Vec::with_capacity(keys.len());
    let mut names = Vec::with_capacity(keys.len());
    for key in &keys {
        let (name, kind) = classify_header(key)?;
        if names.iter().any(|n| n == &name) {
            return Err(format!("duplicate field name \"{name}\""));
        }
        names.push(name.clone());
        fields.push(DataField { name, kind });
    }
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let obj = row.as_object().ok_or_else(|| "each row must be an object".to_string())?;
        let mut cells = Vec::with_capacity(keys.len());
        for key in &keys {
            cells.push(cell_string(obj.get(key))?);
        }
        for key in obj.keys() {
            if !keys.iter().any(|k| k == key) {
                warnings.push(format!("Row {} has an extra field \"{key}\". It was ignored.", i + 1));
            }
        }
        if cells.iter().all(String::is_empty) {
            continue;
        }
        out.push(cells);
    }
    Ok(Table { fields, rows: out, warnings, delimiter: Delimiter::Comma })
}

fn cell_string(v: Option<&Value>) -> Result<String, String> {
    Ok(match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(true)) => "true".into(),
        Some(Value::Bool(false)) => "false".into(),
        Some(Value::Array(_) | Value::Object(_)) => {
            return Err("a cell must be a string, number, bool, or null".into());
        }
    })
}

pub fn table_from_json(bytes: &[u8], name: &str) -> Result<Table, String> {
    let text = decode_utf8(bytes, name)?;
    let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let records = value.as_array().or_else(|| value.get("records").and_then(Value::as_array)).ok_or("expected an array of records")?;
    if records.len() > DATA_MERGE_MAX_ROWS {
        return Err(format!("the file has more than {DATA_MERGE_MAX_ROWS} data rows"));
    }
    let mut keys = BTreeSet::new();
    let mut flat = Vec::with_capacity(records.len());
    for record in records {
        let record = record.as_object().ok_or("each row must be an object")?;
        let mut cells = BTreeMap::new();
        flatten_record(record, "", &mut cells, &mut keys)?;
        flat.push(cells);
    }
    if keys.is_empty() {
        return Err("the file has no header".into());
    }
    let mut names = BTreeSet::new();
    let fields = keys.iter().map(|key| {
        let (name, kind) = classify_header(key)?;
        if !names.insert(name.clone()) {
            return Err(format!("duplicate field name \"{name}\""));
        }
        Ok(DataField { name, kind })
    }).collect::<Result<Vec<_>, String>>()?;
    let rows = flat.into_iter().map(|mut row| keys.iter().map(|key| row.remove(key).unwrap_or_default()).collect()).collect();
    Ok(Table { fields, rows, warnings: Vec::new(), delimiter: Delimiter::Comma })
}

fn flatten_record(
    record: &serde_json::Map<String, Value>,
    prefix: &str,
    cells: &mut BTreeMap<String, String>,
    keys: &mut BTreeSet<String>,
) -> Result<(), String> {
    for (key, value) in record {
        if key.trim().is_empty() {
            return Err("a field name is empty".into());
        }
        let key = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        if let Value::Object(nested) = value {
            flatten_record(nested, &key, cells, keys)?;
        } else {
            keys.insert(key.clone());
            if keys.len() > DATA_MERGE_MAX_COLS {
                return Err(format!("the file has more than {DATA_MERGE_MAX_COLS} columns"));
            }
            let value = if value.is_array() { value.to_string() } else { cell_string(Some(value))? };
            if cells.insert(key.clone(), value).is_some() {
                return Err(format!("duplicate field name \"{key}\""));
            }
        }
    }
    Ok(())
}

/// Original row indices in filtered, sorted order. Equal keys keep their source order.
pub fn row_order(fields: &[DataField], rows: &[Vec<String>], options: &MergeOptions) -> Result<Vec<usize>, String> {
    let column = |name: &str| fields.iter().position(|f| f.name == name).ok_or_else(|| format!("unknown field \"{name}\""));
    let sorts = options.sort.iter().map(|sort| Ok((column(&sort.field)?, sort.descending))).collect::<Result<Vec<_>, String>>()?;
    let mut matches: Vec<usize> = (0..rows.len()).collect();
    for filter in &options.filters {
        let col = column(&filter.field)?;
        let value = filter.value.as_str();
        let regex = if filter.op == RecordOperator::Regex {
            Some(regex::Regex::new(value).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let number = matches!(filter.op, RecordOperator::Greater | RecordOperator::Less)
            .then(|| finite_number(value).ok_or_else(|| "a numeric comparison needs a number".to_string())).transpose()?;
        matches.retain(|&i| {
            let cell = rows[i].get(col).map_or("", String::as_str);
            match filter.op {
                RecordOperator::Equal => cell == value,
                RecordOperator::NotEqual => cell != value,
                RecordOperator::Contains => cell.contains(value),
                RecordOperator::Greater => finite_number(cell).zip(number).is_some_and(|(a, b)| a > b),
                RecordOperator::Less => finite_number(cell).zip(number).is_some_and(|(a, b)| a < b),
                RecordOperator::Regex => regex.as_ref().is_some_and(|re| re.is_match(cell)),
            }
        });
    }
    if !sorts.is_empty() {
        let sorts: Vec<_> = sorts.into_iter().map(|(col, descending)| {
            let numeric = matches.iter().all(|&i| rows[i].get(col).and_then(|cell| finite_number(cell)).is_some());
            (col, descending, numeric)
        }).collect();
        matches.sort_by(|&a, &b| {
            sorts.iter().find_map(|&(col, descending, numeric)| {
                let a = rows[a].get(col).map_or("", String::as_str);
                let b = rows[b].get(col).map_or("", String::as_str);
                let order = if numeric {
                    finite_number(a).zip(finite_number(b)).and_then(|(a, b)| a.partial_cmp(&b)).unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    a.cmp(b)
                };
                (!order.is_eq()).then(|| if descending { order.reverse() } else { order })
            }).unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    Ok(matches)
}

fn finite_number(value: &str) -> Option<f64> {
    value.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

/// 0-based indexes into `count` rows, in first-seen order.
pub fn select_records(count: usize, records: &str, one: u32, range: &str, limit: Option<u32>) -> Result<Vec<usize>, String> {
    let mut idx = Vec::new();
    let mut seen = std::collections::HashSet::new();
    match records {
        "all" => idx.extend(0..count),
        "one" => {
            let i = record_index(one, count)?;
            idx.push(i);
        }
        "range" => {
            // Past this many records nothing more can be kept, so later ranges are only validated.
            let keep = limit.filter(|l| *l > 0).map_or(count, |l| count.min(l as usize));
            select_range(range, count, keep, &mut idx, &mut seen)?
        }
        other => return Err(format!("unknown records value \"{other}\"")),
    }
    if let Some(limit) = limit {
        if limit == 0 {
            return Err("limit must be at least 1".into());
        }
        idx.truncate(limit as usize);
    }
    if idx.is_empty() {
        return Err("no records".into());
    }
    Ok(idx)
}

/// Expand a comma-separated list of record numbers and `a-b` ranges into `idx`, skipping repeats.
/// Every token is still checked, but once `idx` holds `keep` records no more are expanded, so
/// repeated or overlapping ranges cost nothing past that point.
fn select_range(range: &str, count: usize, keep: usize, idx: &mut Vec<usize>, seen: &mut std::collections::HashSet<usize>) -> Result<(), String> {
    if range.trim().is_empty() {
        return Err("no records".into());
    }
    for token in range.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let (a, b) = match token.split_once('-') {
            Some((a, b)) => (parse_record_no(a.trim())?, parse_record_no(b.trim())?),
            None => {
                let n = parse_record_no(token)?;
                (n, n)
            }
        };
        if a > b {
            return Err(format!("range {a}-{b} is reversed"));
        }
        // Both ends in range means every record between them is.
        record_index(a, count)?;
        record_index(b, count)?;
        let mut n = a;
        while n <= b && idx.len() < keep {
            let i = record_index(n, count)?;
            if seen.insert(i) {
                idx.push(i);
            }
            if n == b {
                break;
            }
            n += 1;
        }
    }
    Ok(())
}

fn parse_record_no(s: &str) -> Result<u32, String> {
    // `parse` alone would accept a leading '+'.
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad record \"{s}\""));
    }
    s.parse::<u32>().map_err(|_| format!("bad record \"{s}\""))
}

fn record_index(n: u32, count: usize) -> Result<usize, String> {
    if n == 0 || n as usize > count {
        return Err(format!("record {n} is out of range"));
    }
    Ok((n as usize) - 1)
}

/// Slots for `count` copies of `block` on a page of the given size.
pub fn tile(input: &TileInput) -> TilePlan {
    let n = input.count;
    if n == 0 {
        return TilePlan { hits: Vec::new(), pages: 0, one_per_page: false };
    }
    let step_x = input.block.width() + input.column_spacing;
    let step_y = input.block.height() + input.row_spacing;
    let right = input.page_width - input.insets[1];
    let bottom = input.page_height - input.insets[2];
    let fits_col = |col: i32| step_x > 0.01 && input.block.x1 + f64::from(col) * step_x <= right + 0.01;
    let fits_row = |row: i32| step_y > 0.01 && input.block.y1 + f64::from(row) * step_y <= bottom + 0.01;
    let second_fits = fits_col(1) || fits_row(1);
    let mut hits = Vec::with_capacity(n);
    let push = |hits: &mut Vec<TileHit>, index: usize, page: usize, col: i32, row: i32| {
        hits.push(TileHit { index, page, col, row, dx: f64::from(col) * step_x, dy: f64::from(row) * step_y });
    };
    if n > 1 && !second_fits {
        for i in 0..n {
            push(&mut hits, i, i, 0, 0);
        }
        return TilePlan { hits, pages: n, one_per_page: true };
    }
    let mut col = 0i32;
    let mut row = 0i32;
    let mut page = 0usize;
    push(&mut hits, 0, 0, 0, 0);
    for i in 1..n {
        let (next_col, next_row, new_page) = next_slot(col, row, input.rows_first, &fits_col, &fits_row);
        if new_page {
            page = page.saturating_add(1);
            col = 0;
            row = 0;
        } else {
            col = next_col;
            row = next_row;
        }
        push(&mut hits, i, page, col, row);
    }
    TilePlan { hits, pages: page.saturating_add(1), one_per_page: false }
}

fn next_slot(col: i32, row: i32, rows_first: bool, fits_col: &impl Fn(i32) -> bool, fits_row: &impl Fn(i32) -> bool) -> (i32, i32, bool) {
    if rows_first {
        if fits_col(col.saturating_add(1)) {
            return (col.saturating_add(1), row, false);
        }
        if fits_row(row.saturating_add(1)) {
            return (0, row.saturating_add(1), false);
        }
    } else {
        if fits_row(row.saturating_add(1)) {
            return (col, row.saturating_add(1), false);
        }
        if fits_col(col.saturating_add(1)) {
            return (col.saturating_add(1), 0, false);
        }
    }
    (0, 0, true)
}

/// Files to try for an image cell: an absolute path as it is, a relative one beside the data
/// file, then beside the document. Relative paths are not resolved against the process working
/// directory, and paths that may not be followed ([`crate::io::document_path`]: URLs, other
/// computers, devices) are not candidates. A path that starts with one separator (`\Photos\x.jpg`)
/// is tried as it is first, then beside the data file and the document with that separator dropped.
pub fn image_candidates(cell: &str, data_dir: Option<&Path>, doc_dir: Option<&Path>) -> Vec<PathBuf> {
    let cell = cell.trim();
    if cell.is_empty() {
        return Vec::new();
    }
    let below = cell.strip_prefix(['\\', '/']).filter(|rest| !rest.is_empty() && !rest.starts_with(['\\', '/']));
    let found = std::iter::once(crate::io::document_path(cell, None))
        .chain(data_dir.map(|dir| crate::io::folder_path(cell, dir)))
        .chain(doc_dir.map(|dir| crate::io::folder_path(cell, dir)))
        .chain(below.into_iter().flat_map(|rest| [data_dir, doc_dir].into_iter().flatten().map(move |dir| crate::io::folder_path(rest, dir))));
    let mut out: Vec<PathBuf> = Vec::new();
    for p in found.flatten() {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `target` relative to `from_dir` (the document's folder).
pub fn relative_between(from_dir: &Path, target: &Path) -> String {
    let from: Vec<_> = from_dir.components().collect();
    let to: Vec<_> = target.components().collect();
    let mut i = 0;
    while i < from.len() && i < to.len() && from[i] == to[i] {
        i += 1;
    }
    let mut out = PathBuf::new();
    for _ in i..from.len() {
        out.push("..");
    }
    for c in to.iter().skip(i) {
        out.push(c);
    }
    if out.as_os_str().is_empty() {
        target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        out.to_string_lossy().into_owned()
    }
}

pub fn fingerprint_of(path: &Path) -> Option<Fingerprint> {
    Some(fingerprint_from(&crate::io::metadata(path).ok()?))
}

/// Size and modification time (whole seconds) from a file's metadata.
pub fn fingerprint_from(meta: &crate::io::Metadata) -> Fingerprint {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    Fingerprint { size: meta.len(), mtime }
}

pub fn status_of(path: &Path, previous: Option<Fingerprint>) -> SourceStatus {
    let Some(now) = fingerprint_of(path) else {
        return SourceStatus::Missing;
    };
    match previous {
        Some(old) if old.size != now.size || old.mtime != now.mtime => SourceStatus::Modified,
        _ => SourceStatus::Ok,
    }
}

fn decode_utf8(bytes: &[u8], name: &str) -> Result<String, String> {
    lantern_csv::decode_utf8(bytes).map_err(|_| format!("{name} is not UTF-8"))
}

fn sniff(name: &str, text: &str) -> Delimiter {
    match lantern_file_formats::detect(name, &[]) {
        Some(lantern_file_formats::Format::Tsv) => return Delimiter::Tab,
        Some(lantern_file_formats::Format::Csv) => return Delimiter::Comma,
        _ => {}
    }
    match lantern_csv::sniff_delimiter(text, '"') {
        b'\t' => Delimiter::Tab,
        b';' => Delimiter::Semicolon,
        _ => Delimiter::Comma,
    }
}

/// Header cell: trim, drop one leading apostrophe, then `@` is image and `#` is qr.
fn classify_header(raw: &str) -> Result<(String, DataFieldKind), String> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix('\'').unwrap_or(trimmed).trim();
    let (kind, name) = if let Some(n) = rest.strip_prefix('@') {
        (DataFieldKind::Image, n.trim())
    } else if let Some(n) = rest.strip_prefix('#') {
        (DataFieldKind::Qr, n.trim())
    } else {
        (DataFieldKind::Text, rest)
    };
    if name.is_empty() {
        return Err("a field name is empty".into());
    }
    Ok((name.to_string(), kind))
}

fn table_from_raw(raw: &[RawRow]) -> Result<Table, String> {
    let Some(header) = raw.first() else {
        return Err("the file has no header".into());
    };
    if header.cells.len() > DATA_MERGE_MAX_COLS {
        return Err(format!("the file has {} columns; the limit is {DATA_MERGE_MAX_COLS}", header.cells.len()));
    }
    if header.cells.is_empty() {
        return Err("a field name is empty".into());
    }
    let mut fields = Vec::with_capacity(header.cells.len());
    let mut names = Vec::with_capacity(header.cells.len());
    for cell in &header.cells {
        let (name, kind) = classify_header(cell)?;
        if names.iter().any(|n| n == &name) {
            return Err(format!("duplicate field name \"{name}\""));
        }
        names.push(name.clone());
        fields.push(DataField { name, kind });
    }
    let width = fields.len();
    let mut rows = Vec::new();
    let mut warnings = Vec::new();
    for raw_row in raw.iter().skip(1) {
        if raw_row.cells.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        if raw_row.cells.len() > width {
            warnings.push(format!("Row {} has cells past the header. Those cells were ignored.", raw_row.line));
        }
        let mut cells = Vec::with_capacity(width);
        for i in 0..width {
            cells.push(raw_row.cells.get(i).cloned().unwrap_or_default());
        }
        rows.push(cells);
        if rows.len() > DATA_MERGE_MAX_ROWS {
            return Err(format!("the file has more than {DATA_MERGE_MAX_ROWS} data rows"));
        }
    }
    Ok(Table { fields, rows, warnings, delimiter: Delimiter::Comma })
}

/// Parse delimited text with the shared CSV grammar, then apply Lantern Design's table limits and row policy.
fn parse_delimited(s: &str, delim: char) -> Result<Vec<RawRow>, String> {
    let mut rows = Vec::new();
    let mut line = 1usize;
    let mut error = None;
    lantern_csv::parse_records(s, delim, '"', DATA_MERGE_MAX_COLS.saturating_add(1), |cells| {
        let row_line = line;
        let inside_newlines = cells
            .iter()
            .map(|cell| {
                let mut count = 0usize;
                let mut previous_cr = false;
                for c in cell.chars() {
                    if c == '\r' {
                        count = count.saturating_add(1);
                        previous_cr = true;
                    } else if c == '\n' {
                        if !previous_cr {
                            count = count.saturating_add(1);
                        }
                        previous_cr = false;
                    } else {
                        previous_cr = false;
                    }
                }
                count
            })
            .sum::<usize>();
        line = line.saturating_add(inside_newlines).saturating_add(1);
        if cells.iter().all(|cell| cell.trim().is_empty()) {
            return true;
        }
        if rows.is_empty() && cells.len() > DATA_MERGE_MAX_COLS {
            error = Some(format!("the file has {} columns; the limit is {DATA_MERGE_MAX_COLS}", cells.len()));
            return false;
        }
        if !rows.is_empty() && rows.len() > DATA_MERGE_MAX_ROWS {
            error = Some(format!("the file has more than {DATA_MERGE_MAX_ROWS} data rows"));
            return false;
        }
        rows.push(RawRow { line: row_line, cells });
        true
    });
    if let Some(error) = error {
        return Err(error);
    }
    let Some(width) = rows.first().map(|row| row.cells.len()) else {
        return Ok(rows);
    };
    for row in rows.iter_mut().skip(1) {
        if row.cells.len() > width.saturating_add(1) {
            row.cells.truncate(width.saturating_add(1));
        }
    }
    Ok(rows)
}
