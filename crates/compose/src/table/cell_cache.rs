use std::cell::OnceCell;
use std::collections::{HashMap, VecDeque};
use std::mem::size_of;
use std::sync::{Arc, Mutex, PoisonError};

use lantern_design_doc::numbering::NumberStarts;
use lantern_design_doc::vars::{VarKind, var_index};
use lantern_design_doc::{Cell, Document, EndnoteOptions, FootnoteOptions, ListCounter, Story, StrokeStyleDef, Styles, Table};

use super::{CellLayout, compose_cell};
use crate::ComposeOptions;
use crate::cache::{layout_bytes, story_bytes};

#[cfg(test)]
thread_local! {
    pub(super) static COMPOSED_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

const MAX_TABLES: usize = 64;
const MAX_BYTES: usize = 128 << 20;

#[derive(Default)]
pub(crate) struct CellCache {
    tables: Mutex<VecDeque<Arc<TableLayouts>>>,
}

impl CellCache {
    pub(crate) fn clear(&self) {
        self.tables.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    fn get(&self, table: &Table, inputs: &Inputs, side: (bool, bool)) -> Option<Arc<TableLayouts>> {
        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        let i = tables.iter().position(|entry| entry.matches(table, inputs, side))?;
        let entry = tables.remove(i)?;
        tables.push_back(entry.clone());
        Some(entry)
    }

    fn insert(&self, entry: Arc<TableLayouts>) {
        let Some(inputs) = &entry.inputs else { return };
        if entry.bytes > MAX_BYTES {
            return;
        }
        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        tables.retain(|old| !old.matches(&entry.table, inputs, entry.side));
        let mut bytes = tables.iter().map(|old| old.bytes).sum::<usize>();
        while tables.len() >= MAX_TABLES || bytes > MAX_BYTES - entry.bytes {
            let Some(old) = tables.pop_front() else { break };
            bytes -= old.bytes;
        }
        tables.push_back(entry);
    }
}

#[derive(PartialEq)]
struct Inputs {
    font_scope: u32,
    advanced_type: [u64; 4],
    glyph_fallback: bool,
    hidden_conditions: Vec<String>,
    hyphenation: Vec<String>,
    stroke_styles: Vec<StrokeStyleDef>,
    footnotes: FootnoteOptions,
    endnotes: EndnoteOptions,
    continuing_lists: Vec<String>,
    page: Option<usize>,
    page_number: Option<u32>,
    note_spread: Option<usize>,
    note_section: Option<usize>,
    page_name: Option<String>,
    section_marker: Option<String>,
    label: Option<String>,
}

impl Inputs {
    fn new(doc: &Document, opts: &ComposeOptions) -> Self {
        let a = doc.settings.advanced_type;
        Self {
            font_scope: doc.font_scope,
            advanced_type: [a.superscript_size, a.superscript_position, a.subscript_size, a.subscript_position].map(f64::to_bits),
            glyph_fallback: doc.settings.glyph_fallback,
            hidden_conditions: doc.conditions.iter().filter(|c| !c.visible).map(|c| c.name.clone()).collect(),
            hyphenation: doc.hyphenation_exceptions.clone(),
            stroke_styles: doc.stroke_styles.clone(),
            footnotes: doc.footnote_options.clone(),
            endnotes: doc.endnote_options.clone(),
            continuing_lists: doc.settings.lists.iter().filter(|l| l.continue_across_stories).map(|l| l.name.clone()).collect(),
            page: opts.page,
            page_number: opts.page.map(|page| doc.page_number(page)),
            note_spread: opts.page.and_then(|page| doc.page_loc(page)).map(|(spread, _)| spread),
            note_section: opts.page.and_then(|page| doc.section_of(page)).map(|section| section.start),
            page_name: opts.page_name.clone(),
            section_marker: opts.section_marker.clone(),
            label: opts.label.clone(),
        }
    }
}

/// Resolved values used by the cell story and any notes or tables inside it.
#[derive(PartialEq)]
pub(super) struct External {
    variables: Option<Arc<Vec<String>>>,
    xrefs: HashMap<usize, String>,
    footnote_start: Option<u32>,
    endnote_start: Option<u32>,
    lists: Vec<ListCounter>,
}

struct Dependencies<'a> {
    doc: &'a Document,
    opts: &'a ComposeOptions,
    lists: &'a [String],
    variables: OnceCell<Arc<Vec<String>>>,
    starts: OnceCell<Arc<NumberStarts>>,
}

impl Dependencies<'_> {
    fn for_cell(&self, story: &Story) -> Option<Vec<External>> {
        if self.lists.is_empty() && story.tables.is_empty() && story.notes.is_empty() && story.endnotes.is_empty()
            && story.xrefs.is_empty() && !crate::vars::has_vars(story)
        {
            return Some(Vec::new());
        }
        let mut external = Vec::new();
        let mut stories = vec![story];
        let starts = || self.starts.get_or_init(|| self.opts.starts.clone().unwrap_or_else(|| Arc::new(self.doc.number_starts())));
        while let Some(story) = stories.pop() {
            // Output Date is read during composition and can tick while a cell is measured.
            if story.text.chars().filter_map(var_index).any(|i| {
                self.doc.text_variables.get(i).is_some_and(|v| matches!(&v.kind, VarKind::OutputDate { .. }))
            }) {
                return None;
            }
            let variables = crate::vars::has_vars(story).then(|| {
                self.variables.get_or_init(|| {
                    Arc::new(crate::vars::values(self.doc, self.opts.page, self.opts.running.as_deref()))
                }).clone()
            });
            let xrefs = crate::xref::texts_in(self.doc, story, 0..story.len(), self.opts.xrefs.as_deref());
            let footnote_start = (!story.notes.is_empty()).then(|| starts().footnote(story.id));
            let endnote_start = (!story.endnotes.is_empty()).then(|| starts().endnote(story.id));
            let lists: Vec<_> = self.lists.iter().map(|name| starts().list(story.id, name)).collect();
            if variables.is_some() || !xrefs.is_empty() || footnote_start.is_some() || endnote_start.is_some() || !lists.is_empty() {
                external.push(External { variables, xrefs, footnote_start, endnote_start, lists });
            }
            stories.extend(story.notes.iter().map(|note| &note.text));
            stories.extend(story.tables.values().flat_map(|table| table.cells.iter().map(|cell| &cell.text)));
        }
        Some(external)
    }
}

pub(super) type Layouts = Arc<[Option<Arc<CellLayout>>]>;

struct TableLayouts {
    table: Arc<Table>,
    styles: Arc<Styles>,
    side: (bool, bool),
    inputs: Option<Inputs>,
    layouts: Layouts,
    bytes: usize,
}

fn same_cell_inputs(old: &Cell, cell: &Cell) -> bool {
    old.first_baseline == cell.first_baseline
        && old.first_baseline_min.to_bits() == cell.first_baseline_min.to_bits()
        && old.insets[2].to_bits() == cell.insets[2].to_bits()
        && old.text == cell.text
}

struct LocalLayouts {
    scale: u64,
    measured: Arc<TableLayouts>,
}

impl TableLayouts {
    fn matches(&self, table: &Table, inputs: &Inputs, side: (bool, bool)) -> bool {
        self.table.id == table.id && self.side == side && self.inputs.as_ref() == Some(inputs)
    }
}

/// Measurements already made in this run, including cells with document-wide references.
/// Retain the source table allocation for as long as it is used as a lookup key.
pub(crate) struct LayoutSession<'a> {
    cache: Option<&'a CellCache>,
    local: HashMap<(usize, (bool, bool)), LocalLayouts>,
}

impl<'a> LayoutSession<'a> {
    pub(crate) fn new(cache: Option<&'a CellCache>) -> Self {
        Self { cache, local: HashMap::new() }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn measure(
        &mut self,
        doc: &Document,
        table: &Arc<Table>,
        colx: &[f64],
        owners: &[(usize, usize)],
        opts: &ComposeOptions,
        side: (bool, bool),
        scale: u64,
    ) -> Layouts {
        let key = (Arc::as_ptr(table) as usize, side);
        let local = self.local.get(&key);
        if let Some(local) = local && local.scale == scale {
            return local.measured.layouts.clone();
        }
        let inputs = self.cache.map(|_| Inputs::new(doc, opts));
        let dependencies = inputs.as_ref().map(|inputs| Dependencies {
            doc,
            opts,
            lists: &inputs.continuing_lists,
            variables: OnceCell::new(),
            starts: OnceCell::new(),
        });
        let previous = inputs.as_ref().and_then(|inputs| self.cache?.get(table, inputs, side));
        let previous = previous.filter(|entry| Arc::ptr_eq(&entry.styles, &doc.styles));
        let same_table = previous.as_ref().is_some_and(|entry| Arc::ptr_eq(&entry.table, table));
        let nc = table.ncols();
        let mut all_previous = same_table;
        let layouts: Layouts = owners.iter().enumerate().map(|(i, &owner)| {
            let (r, c) = (i / nc, i % nc);
            if owner != (r, c) {
                return None;
            }
            let cell = &table.cells[i];
            let end = c + (cell.col_span.max(1) as usize).min(nc - c);
            let width = (colx[end] - colx[c] - cell.insets[1] - cell.insets[3]).max(1.0);
            let fits = |layout: &&Arc<CellLayout>| layout.width == width.to_bits();
            if let Some(layout) = local.and_then(|entry| entry.measured.layouts[i].as_ref()).filter(fits) {
                all_previous = false;
                return Some(layout.clone());
            }
            // Table edits copy the table allocation. On that path validate each cell against
            // its previous value, so editing one cell preserves its neighbours' measurements.
            let mut external = None;
            if let Some(layout) = previous.as_ref().and_then(|entry| {
                let layout = entry.layouts.get(i)?.as_ref().filter(fits)?;
                if !same_table && !entry.table.cells.get(i).is_some_and(|old| same_cell_inputs(old, cell)) {
                    return None;
                }
                let prior = layout.external.as_ref()?;
                if prior.is_empty() {
                    return Some(layout);
                }
                let current = dependencies.as_ref()?.for_cell(&cell.text)?;
                if &current == prior {
                    return Some(layout);
                }
                external = Some(current);
                None
            }) {
                return Some(layout.clone());
            }
            all_previous = false;
            let mut layout = compose_cell(doc, cell, width, opts, side);
            layout.external = external.or_else(|| dependencies.as_ref().and_then(|d| d.for_cell(&cell.text)));
            if dependencies.is_some() {
                layout.bytes = size_of::<CellLayout>() + layout_bytes(&layout.text) + layout.source.len()
                    + (layout.line_heights.capacity() + layout.remaining_heights.capacity()) * size_of::<f64>()
                    + story_bytes(&cell.text);
            }
            Some(Arc::new(layout))
        }).collect();
        if all_previous && let Some(entry) = previous {
            let layouts = entry.layouts.clone();
            self.local.insert(key, LocalLayouts { scale, measured: entry });
            return layouts;
        }
        // Only estimate allocations when publishing a new entry to the persistent cache.
        let bytes = inputs.as_ref().map_or(0, |_| {
            size_of::<TableLayouts>() + size_of::<Table>()
                + table.cells.capacity() * (size_of::<Cell>() - size_of::<Story>())
                + std::mem::size_of_val(layouts.as_ref())
                + layouts.iter().zip(&table.cells).map(|(layout, cell)| {
                    layout.as_ref().map_or_else(|| story_bytes(&cell.text), |layout| layout.bytes)
                }).sum::<usize>()
        });
        let entry = Arc::new(TableLayouts { table: table.clone(), styles: doc.styles.clone(), side, inputs, layouts: layouts.clone(), bytes });
        if let Some(cache) = self.cache {
            cache.insert(entry.clone());
        }
        self.local.insert(key, LocalLayouts { scale, measured: entry });
        layouts
    }
}
