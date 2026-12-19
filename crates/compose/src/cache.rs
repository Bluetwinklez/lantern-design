// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Composition cache shared by the engine, the renderer and exporters.
//!
//! An entry is valid while the inputs it was composed from are the *same allocations*: the story
//! `Arc` (and its revision), the styles `Arc`, the frame items' `Arc`s and the `Arc`s of every
//! wrapping item on the frames' spreads, and the same for every story whose anchored objects wrap
//! its text ([`crate::wrap::neighbours`]). An anchored frame's entry also records where its host
//! story's composition places it. Entries hold clones of those `Arc`s, so the pointers
//! can't be reused by other allocations while the entry lives. The document's Alpha Channel
//! outlines count by serial number, which no other outline shares.
//!
//! When only the story itself differs from an entry's (an edit of its text or formatting), the
//! new composition starts from the entry's and composes the paragraphs the edit can change
//! ([`crate::reuse`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem::{size_of, size_of_val};
use std::sync::{Arc, Mutex, PoisonError};

use lantern_design_doc::numbering::NumberStarts;
use lantern_design_doc::{Document, Item, ItemId, ItemLoc, LayerId, Spread, SpreadRef, Story, StoryId, Styles};

use crate::reuse::{Reuse, Trace};
use crate::vars::RunningIndex;
use crate::{ComposeOptions, ComposedStory};

/// Where a story's frames are shown, which decides what its page-number markers and variables
/// read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShownOn {
    /// In its own frames.
    #[default]
    Own,
    /// As a parent item on this absolute document page.
    Page(usize),
    /// As a base parent's item on this parent spread (index into `parents`): markers show that
    /// parent's prefix.
    Parent(usize),
}

impl From<Option<usize>> for ShownOn {
    fn from(page: Option<usize>) -> Self {
        page.map_or(ShownOn::Own, ShownOn::Page)
    }
}

/// A story, composed for where it is shown, with other stories' anchored objects wrapping it
/// (`true`) or not.
type Key = (StoryId, ShownOn, bool);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CacheKey {
    Current(Key),
    Previous(StoryId),
}

const MAX_CACHE_ENTRIES: usize = 4096;
const MAX_CACHE_BYTES: usize = 128 << 20;

struct Cached {
    entry: Entry,
    stamp: u64,
    bytes: usize,
}

#[derive(Default)]
struct Entries {
    by_key: HashMap<CacheKey, Cached>,
    by_age: BTreeMap<u64, CacheKey>,
    stamp: u64,
    bytes: usize,
}

impl Entries {
    fn get(&mut self, key: CacheKey, matches: impl FnOnce(&[usize]) -> bool) -> Option<Arc<ComposedStory>> {
        let cached = self.by_key.get_mut(&key)?;
        if !matches(&cached.entry.sig) {
            return None;
        }
        self.by_age.remove(&cached.stamp);
        self.stamp += 1;
        cached.stamp = self.stamp;
        self.by_age.insert(self.stamp, key);
        Some(cached.entry.out.clone())
    }

    fn remove(&mut self, key: CacheKey) -> Option<Cached> {
        let cached = self.by_key.remove(&key)?;
        self.by_age.remove(&cached.stamp);
        self.bytes -= cached.bytes;
        Some(cached)
    }

    fn insert(&mut self, key: CacheKey, entry: Entry, bytes: usize, limits: (usize, usize)) {
        self.remove(key);
        let (max_entries, max_bytes) = limits;
        if max_entries == 0 || bytes > max_bytes {
            return;
        }
        while self.by_key.len() >= max_entries || self.bytes > max_bytes - bytes {
            let Some((_, &oldest)) = self.by_age.first_key_value() else { break };
            self.remove(oldest);
        }
        self.stamp += 1;
        self.bytes += bytes;
        self.by_key.insert(key, Cached { entry, stamp: self.stamp, bytes });
        self.by_age.insert(self.stamp, key);
    }
}

/// The hosts and wrap neighbours already resolved while answering one [`Cache::get_on`], by
/// story, whether other stories wrap it, and depth. A story reached from many others (frames of
/// many stories anchored in it, at several levels) is resolved once instead of once per path to
/// it.
struct Resolved {
    stories: HashMap<(StoryId, bool, usize), Arc<ComposedStory>>,
    spreads: Arc<SpreadIndex>,
}

struct Entry {
    sig: Vec<usize>,
    _keep: (Arc<Story>, Arc<Styles>, SignatureItems, Vec<Arc<Story>>),
    out: Arc<ComposedStory>,
    /// For composing the story again after an edit ([`crate::reuse`]).
    trace: Option<Arc<Trace>>,
}

/// The story an entry was composed from, its composition and that composition's trace.
type Before = (Arc<Story>, Arc<ComposedStory>, Arc<Trace>);

/// How many leading values of a [`signature`] identify the story's own allocation and revision;
/// the rest is everything else the composition was made from.
const STORY_SIG: usize = 2;

impl Entry {
    // Charge shared inputs to each entry that pins them. This deliberately errs on the side of
    // eviction when several entries keep the same allocation.
    fn estimated_bytes(&self) -> usize {
        let (story, styles, items, neighbours) = &self._keep;
        size_of::<Cached>()
            + vec_bytes(&self.sig)
            + layout_bytes(&self.out)
            + self.trace.as_deref().map_or(0, Trace::estimated_bytes)
            + story_bytes(story)
            + vec_bytes(&styles.paragraph)
            + vec_bytes(&styles.character)
            + vec_bytes(&styles.object)
            + vec_bytes(&styles.cell)
            + vec_bytes(&styles.table)
            + vec_bytes(neighbours)
            + neighbours.iter().map(|story| story_bytes(story)).sum::<usize>()
            + vec_bytes(&items.frames)
            + items.frames.iter().map(|item| item_bytes(item)).sum::<usize>()
            + items.spreads.values().map(|spread| {
                size_of::<SpreadSignature>() + vec_bytes(&spread._wrap_items)
                    + spread._wrap_items.iter().map(|item| item_bytes(item)).sum::<usize>()
            }).sum::<usize>()
    }

    /// What composing for `sig` can take from this entry: set when only the story itself differs
    /// (an edit of its text or formatting) and the entry's composition left a trace.
    fn before(&self, sig: &[usize]) -> Option<Before> {
        let trace = self.trace.as_ref()?;
        (self.sig.len() == sig.len() && self.sig.get(STORY_SIG..) == sig.get(STORY_SIG..))
            .then(|| (self._keep.0.clone(), self.out.clone(), trace.clone()))
    }
}

fn vec_bytes<T>(vec: &Vec<T>) -> usize {
    vec.capacity() * size_of::<T>()
}

fn item_bytes(item: &Item) -> usize {
    size_of::<Item>() + item.name.capacity() + vec_bytes(&item.path.subpaths)
        + item.path.subpaths.iter().map(|path| vec_bytes(&path.anchors)).sum::<usize>()
        + size_of_val(item.children())
        + item.children().iter().map(|child| item_bytes(child)).sum::<usize>()
}

pub(crate) fn story_bytes(story: &Story) -> usize {
    size_of::<Story>() + story.text.capacity() + vec_bytes(&story.chars) + vec_bytes(&story.paras) + vec_bytes(&story.frames)
        + story.notes.iter().chain(&story.endnotes).map(|note| story_bytes(&note.text)).sum::<usize>()
        + story.objects.iter().map(|object| item_bytes(&object.item)).sum::<usize>()
        + story.tables.values().map(|table| {
            vec_bytes(&table.rows) + vec_bytes(&table.columns) + vec_bytes(&table.cells)
                + table.cells.iter().map(|cell| story_bytes(&cell.text)).sum::<usize>()
        }).sum::<usize>()
}

pub(crate) fn layout_bytes(story: &ComposedStory) -> usize {
    size_of::<ComposedStory>()
        + vec_bytes(&story.styles)
        + vec_bytes(&story.frames)
        + story.frames.iter().map(|frame| {
            vec_bytes(&frame.lines) + vec_bytes(&frame.decos) + vec_bytes(&frame.columns)
                + vec_bytes(&frame.objects) + vec_bytes(&frame.notes) + vec_bytes(&frame.tables)
                + frame.lines.iter().map(|line| vec_bytes(&line.glyphs)
                    + line.glyphs.iter().filter_map(|glyph| glyph.generated_text.as_deref()).map(str::len).sum::<usize>()
                ).sum::<usize>()
                + frame.notes.iter().map(|note| note.source.len() + layout_bytes(&note.text)).sum::<usize>()
                + frame.tables.iter().map(|table| {
                    vec_bytes(&table.cells) + vec_bytes(&table.rows) + vec_bytes(&table.overset_rows) + vec_bytes(&table.strokes)
                        + table.cells.iter().map(|cell| {
                            vec_bytes(&cell.diagonals) + cell.source.len() + layout_bytes(&cell.text)
                        }).sum::<usize>()
                }).sum::<usize>()
        }).sum::<usize>()
}

#[derive(Default)]
pub struct Cache {
    entries: Mutex<Entries>,
    cells: crate::table::CellCache,
    /// The two most recently used spread and layer snapshots. Damage tracking alternates
    /// between the old and new document while comparing story compositions.
    spreads: Mutex<[Option<Arc<SpreadIndex>>; 2]>,
    /// Running-header index with the document signature it was built for.
    running: Mutex<Option<(u64, Arc<RunningIndex>)>>,
    /// Cross-reference anchor pages with the document signature they were built for.
    xrefs: Mutex<Option<(u64, Arc<crate::xref::XrefIndex>)>>,
    /// List, footnote and endnote starts with the signature and spreads they were built for.
    starts: Mutex<Option<StartsEntry>>,
    /// A cache this one reads without writing to: a composition or index found there for the same
    /// inputs is used, and anything composed is kept here only.
    base: Option<Arc<Cache>>,
}

#[derive(Default)]
struct SignatureItems {
    frames: Vec<Arc<Item>>,
    spreads: HashMap<SpreadRef, Arc<SpreadSignature>>,
}

struct SpreadSignature {
    words: [usize; 2],
    // Keep the pointer identities in `words` alive even after the index has been replaced.
    _wrap_items: Vec<Arc<Item>>,
}

struct SpreadIndex {
    // These Arc clones force copy-on-write even for direct edits to the public spread fields.
    doc_spreads: Vec<Arc<Spread>>,
    parents: Vec<Arc<Spread>>,
    layers: Vec<(LayerId, bool)>,
    locations: HashMap<ItemId, ItemLoc>,
    signatures: HashMap<SpreadRef, Arc<SpreadSignature>>,
}

impl SpreadIndex {
    fn matches(&self, doc: &Document) -> bool {
        fn same(a: &[Arc<Spread>], b: &[Arc<Spread>]) -> bool {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b))
        }
        same(&self.doc_spreads, &doc.spreads)
            && same(&self.parents, &doc.parents)
            && self.layers.iter().copied().eq(doc.layers.iter().map(|l| (l.id, l.visible)))
    }

    fn new(doc: &Document) -> Self {
        use std::hash::{Hash, Hasher};

        let mut locations = HashMap::new();
        let mut signatures = HashMap::new();
        let mut path = Vec::new();
        for spread in doc.spread_refs() {
            let sp = doc.spread(spread).expect("spread ref from document");
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            // The page under a frame gives its grid origin, page rect and side.
            sp.pages.len().hash(&mut hash);
            for p in &sp.pages {
                let m = &p.margins;
                ([p.x, p.width, p.height, m.top, m.bottom, m.inside, m.outside].map(f64::to_bits), p.side as usize).hash(&mut hash);
            }
            let mut wrap_items = Vec::new();
            for (i, item) in sp.items.iter().enumerate() {
                path.push(i);
                if index_item(item, spread, &mut path, &mut locations) {
                    (Arc::as_ptr(item), doc.layer(item.layer).is_some_and(|l| !l.visible)).hash(&mut hash);
                    wrap_items.push(item.clone());
                }
                path.pop();
            }
            signatures.insert(spread, Arc::new(SpreadSignature { words: words(hash.finish()), _wrap_items: wrap_items }));
        }
        Self {
            doc_spreads: doc.spreads.clone(),
            parents: doc.parents.clone(),
            layers: doc.layers.iter().map(|l| (l.id, l.visible)).collect(),
            locations,
            signatures,
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static INDEX_ITEM_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Index in the same pre-order as `Document::find` and report whether the root wraps text.
fn index_item(item: &Item, spread: SpreadRef, path: &mut Vec<usize>, locations: &mut HashMap<ItemId, ItemLoc>) -> bool {
    #[cfg(test)]
    INDEX_ITEM_VISITS.with(|visits| visits.set(visits.get() + 1));
    locations.entry(item.id).or_insert_with(|| ItemLoc { spread, path: path.clone() });
    let mut wraps = item.has_wrap();
    for (i, child) in item.children().iter().enumerate() {
        path.push(i);
        wraps |= index_item(child, spread, path, locations);
        path.pop();
    }
    wraps
}

/// A signature's hash, standing in for it in another story's signature.
fn hash_of(sig: &[usize]) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sig.hash(&mut h);
    h.finish() as usize
}

/// Identity of everything a running header can depend on (stories, spreads, styles, variables).
fn doc_signature(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (id, st) in &doc.stories {
        (id.0, Arc::as_ptr(st) as usize, st.rev).hash(&mut h);
    }
    for sp in &doc.spreads {
        (Arc::as_ptr(sp) as usize).hash(&mut h);
    }
    (Arc::as_ptr(&doc.styles) as usize).hash(&mut h);
    format!("{:?}", doc.text_variables).hash(&mut h);
    sections_hash(doc).hash(&mut h);
    // The compositions the indexes are built from also depend on these (see `signature`).
    let g = &doc.settings.baseline_grid;
    (doc.font_scope, g.relative_to == lantern_design_doc::GridRelative::TopMargin, g.start.to_bits(), g.increment.to_bits()).hash(&mut h);
    outlines_hash(doc).hash(&mut h);
    h.finish()
}

/// The Alpha Channel outlines text wraps around: a relink traces a new one while the items and
/// stories stay the same.
fn outlines_hash(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for o in &doc.alpha_outlines {
        o.serial.hash(&mut h);
    }
    h.finish()
}

/// [`Cache::number_starts`]'s entry. Numbering follows the pages frames sit on and the paragraph
/// styles, so it holds the spreads and styles it was built from: while held, they can't be edited
/// in place (`Arc::make_mut` copies them) or freed and their addresses reused (a drag's previews),
/// so `ptr_eq` means unchanged.
struct StartsEntry {
    sig: u64,
    spreads: Vec<Arc<lantern_design_doc::Spread>>,
    styles: Arc<Styles>,
    starts: Arc<NumberStarts>,
}

/// Where each list that continues across stories and that `sid` numbers starts in it, hashed.
fn list_signature(starts: &NumberStarts, sid: StoryId) -> impl Iterator<Item = usize> + '_ {
    starts.lists_in(sid).map(|l| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        l.hash(&mut h);
        h.finish() as usize
    })
}

/// A neighbour's document-wide numbering (its lists, footnotes and endnotes), which sets how
/// long its text is and so where its wrapping objects sit.
fn numbering_signature(starts: &NumberStarts, story: &Story) -> Vec<usize> {
    let mut sig = vec![usize::MAX - 2];
    if !story.notes.is_empty() {
        sig.push(starts.footnote(story.id) as usize);
    }
    if !story.endnotes.is_empty() {
        sig.push(starts.endnote(story.id) as usize);
    }
    sig.extend(list_signature(starts, story.id));
    sig
}

/// Everything page names and section markers are made from.
fn sections_hash(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    doc.sections.len().hash(&mut h);
    for s in &doc.sections {
        (s.start, s.start_number, s.style as u8, &s.prefix, &s.marker, s.include_prefix).hash(&mut h);
    }
    h.finish()
}

impl Cache {
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cache that also uses what `base` holds for the same inputs, and never changes
    /// `base`. A reader of an older state of the document composes that state here instead of
    /// replacing the compositions of the current state in `base`.
    pub fn over(base: Arc<Cache>) -> Self {
        Cache { base: Some(base), ..Self::default() }
    }

    /// The cache given to [`Cache::over`].
    pub fn base(&self) -> Option<&Arc<Cache>> {
        self.base.as_ref()
    }

    /// The composed story, from cache or freshly composed. `page` is the absolute page a
    /// parent-page item is shown on (its page number markers and variables are that page's), or
    /// `None` for a story's own frames. Pages are identified by index, not name: names repeat when
    /// sections restart their numbering.
    pub fn get(&self, doc: &Document, sid: StoryId, page: Option<usize>) -> Arc<ComposedStory> {
        self.get_on(doc, sid, page.into())
    }

    /// [`Cache::get`] for any [`ShownOn`].
    pub fn get_on(&self, doc: &Document, sid: StoryId, on: ShownOn) -> Arc<ComposedStory> {
        let mut resolved = Resolved { stories: HashMap::new(), spreads: self.spread_index(doc) };
        self.get_with(doc, sid, on, true, 0, &mut resolved)
    }

    fn spread_index(&self, doc: &Document) -> Arc<SpreadIndex> {
        let mut entries = self.spreads.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = entries.iter().position(|entry| entry.as_ref().is_some_and(|index| index.matches(doc))) {
            entries.swap(0, i);
            return entries[0].as_ref().expect("matching index").clone();
        }
        let index = self.base.as_ref().and_then(|base| {
            let entries = base.spreads.lock().unwrap_or_else(PoisonError::into_inner);
            entries.iter().flatten().find(|index| index.matches(doc)).cloned()
        });
        let index = index.unwrap_or_else(|| Arc::new(SpreadIndex::new(doc)));
        let previous = entries[0].replace(index.clone());
        entries[1] = previous;
        index
    }

    /// [`Cache::get_with`] for a host or a wrap neighbour (shown in its own frames), once per
    /// traversal.
    fn resolve(&self, doc: &Document, sid: StoryId, cross: bool, depth: usize, resolved: &mut Resolved) -> Arc<ComposedStory> {
        if let Some(c) = resolved.stories.get(&(sid, cross, depth)) {
            return c.clone();
        }
        let c = self.get_with(doc, sid, ShownOn::Own, cross, depth, resolved);
        resolved.stories.insert((sid, cross, depth), c.clone());
        c
    }

    /// Where the host story places anchored text frame `fid`, one of story `sid`'s frames; `None` for
    /// a frame on a spread.
    pub fn placement(&self, doc: &Document, sid: StoryId, fid: ItemId) -> Option<crate::Placement> {
        let index = self.spread_index(doc);
        if index.locations.contains_key(&fid) {
            return None;
        }
        let mut resolved = Resolved { stories: HashMap::new(), spreads: index.clone() };
        let placed = crate::placed::placements_with(doc, sid, &|id| index.locations.get(&id), &mut |host| {
            self.resolve(doc, host, true, 1, &mut resolved)
        });
        placed.into_iter().find_map(|(id, p)| (id == fid).then_some(p))
    }

    /// [`Cache::get_on`], wrapped by other stories' anchored objects only when `cross` is set, for
    /// a story `depth` hosts down from the story asked for.
    fn get_with(&self, doc: &Document, sid: StoryId, on: ShownOn, cross: bool, depth: usize, resolved: &mut Resolved) -> Arc<ComposedStory> {
        let Some(story) = doc.stories.get(&sid) else { return Arc::new(ComposedStory { story: sid, ..Default::default() }) };
        let index = resolved.spreads.clone();
        let (mut sig, mut keep_items) = signature(doc, story, &index);
        let neighbours = if cross {
            crate::wrap::neighbours_with(doc, sid, |id| index.locations.get(&id).map(|loc| loc.spread))
        } else {
            Vec::new()
        };
        // Numbering that continues from stories on earlier pages: this story's, and its
        // neighbours' (their numbers move their text, and with it the objects that wrap this one).
        let has_notes = |st: &Story| !st.notes.is_empty() || !st.endnotes.is_empty();
        let starts = (doc.settings.lists.iter().any(|l| l.continue_across_stories)
            || has_notes(story)
            || neighbours.iter().any(|n| doc.stories.get(n).is_some_and(|st| has_notes(st))))
        .then(|| self.number_starts(doc));
        let mut keep_stories = Vec::new();
        // A neighbour's signature goes in as its hash, and its items only once each: stories on
        // one spread share its wrapping items, so copying every neighbour's whole signature and
        // items made each entry as large as all of theirs together.
        let mut kept: HashSet<*const Item> = keep_items.frames.iter().map(Arc::as_ptr).collect();
        for n in &neighbours {
            if let Some(ns) = doc.stories.get(n) {
                let (s, k) = signature(doc, ns, &index);
                sig.push(usize::MAX - 1);
                sig.push(hash_of(&s));
                if let Some(starts) = &starts {
                    sig.push(hash_of(&numbering_signature(starts, ns)));
                }
                keep_items.frames.extend(k.frames.into_iter().filter(|it| kept.insert(Arc::as_ptr(it))));
                keep_items.spreads.extend(k.spreads);
                keep_stories.push(ns.clone());
            }
        }
        // Anchored frames compose where their host story places them, so the host is composed
        // first and the placements are part of the signature.
        let placed = if depth < crate::placed::MAX_DEPTH {
            crate::placed::placements_with(doc, sid, &|id| index.locations.get(&id), &mut |host| {
                self.resolve(doc, host, true, depth + 1, resolved)
            })
        } else {
            Vec::new()
        };
        for (id, p) in &placed {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (id, p.spread, p.xf.as_coeffs().map(f64::to_bits)).hash(&mut h);
            // The placed spread's pages give the frame its page, side and page rect.
            for pg in doc.spread(p.spread).map_or(&[][..], |sp| &sp.pages[..]) {
                let m = &pg.margins;
                (pg.side as u8, [pg.x, pg.width, pg.height, m.top, m.bottom, m.inside, m.outside].map(f64::to_bits)).hash(&mut h);
            }
            sig.push(h.finish() as usize);
        }
        let key = CacheKey::Current((sid, on, !neighbours.is_empty()));
        // The key holds the page's index, which a renumbering doesn't change: its name (section
        // start number, style, prefix) is part of the signature.
        let (page_name, page) = match on {
            ShownOn::Own => (None, None),
            ShownOn::Page(p) => (Some(doc.page_name(p)), Some(p)),
            ShownOn::Parent(pi) => (doc.parents.get(pi).and_then(|sp| sp.parent.as_ref()).map(|i| i.prefix.clone()), None),
        };
        let section_marker = page.map(|p| crate::section_marker(doc, p));
        if let Some(name) = &page_name {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (name, &section_marker).hash(&mut h);
            sig.push(h.finish() as usize);
        }
        if story.text.contains(lantern_design_doc::story::SECTION_MARKER) {
            // Frames on document pages show their section's marker text.
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            doc.sections.iter().for_each(|s| (s.start, &s.marker).hash(&mut h));
            sig.push(h.finish() as usize);
        }
        let with_vars = crate::vars::has_vars(story);
        let running = with_vars && crate::vars::has_running(doc, story);
        if with_vars {
            // Variables depend on the page count, sections and definitions (and running headers on
            // the whole document).
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{:?}", doc.text_variables).hash(&mut h);
            sig.extend([doc.page_count(), h.finish() as usize]);
            if running {
                sig.push(doc_signature(doc) as usize);
            }
        }
        let with_xrefs = crate::xref::has_xrefs(story);
        if with_xrefs {
            // Cross-references show other stories' text and pages.
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{:?}", doc.xref_formats).hash(&mut h);
            sig.extend([doc_signature(doc) as usize, h.finish() as usize]);
        }
        if !story.notes.is_empty() {
            // Footnote numbers continue from earlier stories; layout follows the options.
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{:?}", doc.footnote_options).hash(&mut h);
            let start = starts.as_ref().map_or(doc.footnote_options.start_at, |s| s.footnote(sid));
            sig.extend([start as usize, h.finish() as usize]);
        }
        // Endnote numbers continue from stories on earlier pages.
        if !story.endnotes.is_empty() {
            sig.push(starts.as_ref().map_or(doc.endnote_options.start_at, |s| s.endnote(sid)) as usize);
        }
        // User hyphenation exceptions.
        if !doc.hyphenation_exceptions.is_empty() {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            doc.hyphenation_exceptions.hash(&mut h);
            sig.push(h.finish() as usize);
        }
        // Hidden conditions take their text out of the layout.
        for (i, c) in doc.conditions.iter().enumerate() {
            if !c.visible {
                sig.push(usize::MAX - i);
            }
        }
        // Advanced Type sizes super/subscripts.
        let a = doc.settings.advanced_type;
        sig.extend([a.superscript_size, a.superscript_position, a.subscript_size, a.subscript_position].into_iter().flat_map(bits));
        // Missing glyphs: fallback fonts or the font's box.
        sig.push(usize::from(doc.settings.glyph_fallback));
        // Named lists continue from earlier stories: only the ones this story numbers.
        if let Some(starts) = &starts {
            sig.extend(list_signature(starts, sid));
        }
        let before = {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(out) = entries.get(key, |s| s == sig.as_slice()) {
                return out;
            }
            entries.by_key.get(&key).and_then(|cached| cached.entry.before(&sig))
        };
        if let Some(base) = &self.base {
            let entries = base.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = entries.by_key.get(&key)
                && cached.entry.sig == sig
            {
                return cached.entry.out.clone();
            }
        }
        // Parent-page items are composed per page: markers show its name, variables need its index.
        let page = page.filter(|_| with_vars);
        let running = running.then(|| self.running_index(doc));
        let others: Vec<Arc<ComposedStory>> = neighbours.iter().map(|n| self.neighbour(doc, *n, depth, resolved)).collect();
        let (out, trace) = crate::wrap::compose_among_traced(
            doc,
            sid,
            &ComposeOptions {
                page_name,
                section_marker,
                page,
                running,
                label: None,
                xrefs: with_xrefs.then(|| self.xref_index(doc)),
                placed,
                starts,
            },
            &others.iter().map(|o| &**o).collect::<Vec<_>>(),
            before.as_ref().map(|(story, composed, trace)| Reuse { story, composed, trace }),
            Some(&self.cells),
        );
        let (out, trace) = (Arc::new(out), trace.map(Arc::new));
        let entry = Entry { sig, _keep: (story.clone(), doc.styles.clone(), keep_items, keep_stories), out: out.clone(), trace };
        let bytes = entry.estimated_bytes();
        let limits = (MAX_CACHE_ENTRIES, MAX_CACHE_BYTES);
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        // Keep the last shown composition for damage tracking under the same budget.
        if let Some(old) = entries.remove(key)
            && on == ShownOn::Own
            && cross
            && old.entry.sig != entry.sig
        {
            let old_bytes = old.bytes - old.entry.trace.as_deref().map_or(0, Trace::estimated_bytes);
            let previous = CacheKey::Previous(sid);
            entries.remove(previous);
            let new_bytes = if bytes <= MAX_CACHE_BYTES { bytes } else { 0 };
            if old_bytes <= MAX_CACHE_BYTES - new_bytes {
                entries.insert(previous, Entry { trace: None, ..old.entry }, old_bytes, limits);
            }
        }
        entries.insert(key, entry, bytes, limits);
        out
    }

    /// The cached composition of `sid` made from exactly this version of `doc` (the current
    /// entry or the one it replaced), without composing anything.
    pub fn composed_for(&self, doc: &Document, sid: StoryId) -> Option<Arc<ComposedStory>> {
        let story = doc.stories.get(&sid)?;
        let (sig, _) = signature(doc, story, &self.spread_index(doc));
        // Only the geometry/story part of the signature (variables etc. add to it).
        let matches = |s: &[usize]| s.len() >= sig.len() && s[..sig.len()] == sig[..];
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        [CacheKey::Current((sid, ShownOn::Own, true)), CacheKey::Current((sid, ShownOn::Own, false)), CacheKey::Previous(sid)]
            .into_iter()
            .find_map(|key| entries.get(key, matches))
    }

    /// Frames whose composed content differs between two compositions of a story.
    pub fn changed_frames(a: &ComposedStory, b: &ComposedStory) -> Vec<lantern_design_doc::ItemId> {
        let same_line = |x: &crate::Line, y: &crate::Line| {
            x.range == y.range
                && (x.baseline - y.baseline).abs() < 1e-9
                && (x.x0 - y.x0).abs() < 1e-9
                && (x.end_x - y.end_x).abs() < 1e-9
                && x.glyphs.len() == y.glyphs.len()
                && x.glyphs
                    .iter()
                    .zip(&y.glyphs)
                    .all(|(g, h)| g.gid == h.gid && g.style == h.style && (g.x - h.x).abs() < 1e-9 && (g.y - h.y).abs() < 1e-9)
        };
        let mut out = Vec::new();
        for fb in &b.frames {
            let same = a.frame(fb.frame).is_some_and(|fa| {
                fa.lines.len() == fb.lines.len()
                    && fa.lines.iter().zip(&fb.lines).all(|(x, y)| same_line(x, y))
                    && fa.decos == fb.decos
                    && fa.tables.is_empty()
                    && fb.tables.is_empty()
                    && fa.notes.is_empty()
                    && fb.notes.is_empty()
                    && fa.objects.is_empty()
                    && fb.objects.is_empty()
            }) && a.styles == b.styles;
            if !same {
                out.push(fb.frame);
            }
        }
        for fa in &a.frames {
            if b.frame(fa.frame).is_none() {
                out.push(fa.frame);
            }
        }
        out
    }

    /// Story `sid` composed for the wrap of its anchored objects in other stories: without other
    /// stories' anchored objects (no cycles), and outside the cache when it needs the document-wide
    /// indexes (they compose every story).
    fn neighbour(&self, doc: &Document, sid: StoryId, depth: usize, resolved: &mut Resolved) -> Arc<ComposedStory> {
        let indexed =
            doc.stories.get(&sid).is_some_and(|st| crate::xref::has_xrefs(st) || (crate::vars::has_vars(st) && crate::vars::has_running(doc, st)));
        if indexed {
            Arc::new(crate::wrap::compose_among(doc, sid, &ComposeOptions::default(), &[]))
        } else {
            self.resolve(doc, sid, false, depth, resolved)
        }
    }

    pub fn clear(&self) {
        *self.entries.lock().unwrap_or_else(PoisonError::into_inner) = Entries::default();
        self.cells.clear();
        *self.spreads.lock().unwrap_or_else(PoisonError::into_inner) = [None, None];
        *self.running.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.xrefs.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.starts.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Anchor pages for cross-references (rebuilt when the document changes).
    pub fn xref_index(&self, doc: &Document) -> Arc<crate::xref::XrefIndex> {
        let sig = doc_signature(doc);
        if let Some((s, r)) = &*self.xrefs.lock().unwrap_or_else(PoisonError::into_inner)
            && *s == sig
        {
            return r.clone();
        }
        if let Some(base) = &self.base
            && let Some((s, r)) = &*base.xrefs.lock().unwrap_or_else(PoisonError::into_inner)
            && *s == sig
        {
            return r.clone();
        }
        let r = Arc::new(crate::xref::XrefIndex::build(doc, &|sid| self.get(doc, sid, None)));
        *self.xrefs.lock().unwrap_or_else(PoisonError::into_inner) = Some((sig, r.clone()));
        r
    }

    /// Where list, footnote and endnote numbering starts in each story (rebuilt when the document
    /// or its numbering options change).
    pub fn number_starts(&self, doc: &Document) -> Arc<NumberStarts> {
        let sig = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            doc_signature(doc).hash(&mut h);
            format!("{:?}{:?}{:?}", doc.settings.lists, doc.footnote_options, doc.endnote_options).hash(&mut h);
            h.finish()
        };
        if let Some(e) = &*self.starts.lock().unwrap_or_else(PoisonError::into_inner)
            && e.sig == sig
            && Arc::ptr_eq(&e.styles, &doc.styles)
            && e.spreads.len() == doc.spreads.len()
            && e.spreads.iter().zip(&doc.spreads).all(|(a, b)| Arc::ptr_eq(a, b))
        {
            return e.starts.clone();
        }
        let r = Arc::new(doc.number_starts());
        *self.starts.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(StartsEntry { sig, spreads: doc.spreads.clone(), styles: doc.styles.clone(), starts: r.clone() });
        r
    }

    /// The running-header index for `doc` (rebuilt when the document changes).
    pub fn running_index(&self, doc: &Document) -> Arc<RunningIndex> {
        let sig = doc_signature(doc);
        if let Some((s, r)) = &*self.running.lock().unwrap_or_else(PoisonError::into_inner)
            && *s == sig
        {
            return r.clone();
        }
        if let Some(base) = &self.base
            && let Some((s, r)) = &*base.running.lock().unwrap_or_else(PoisonError::into_inner)
            && *s == sig
        {
            return r.clone();
        }
        let r = Arc::new(RunningIndex::build(doc, &|sid| self.get(doc, sid, None)));
        *self.running.lock().unwrap_or_else(PoisonError::into_inner) = Some((sig, r.clone()));
        r
    }
}

/// Both halves of `v`'s bits: a 32-bit `usize` (wasm) would drop the high half, where whole
/// numbers keep their differences.
fn bits(v: f64) -> [usize; 2] {
    words(v.to_bits())
}

fn words(b: u64) -> [usize; 2] {
    [(b & 0xffff_ffff) as usize, (b >> 32) as usize]
}

fn signature(doc: &Document, story: &Arc<Story>, index: &SpreadIndex) -> (Vec<usize>, SignatureItems) {
    // The document's font scope: another document's fonts of the same name set it differently.
    // Sections name the pages under the frames (page-number and section markers).
    let g = &doc.settings.baseline_grid;
    let mut sig = vec![
        Arc::as_ptr(story) as usize,
        story.rev as usize,
        Arc::as_ptr(&doc.styles) as usize,
        sections_hash(doc) as usize,
        doc.font_scope as usize,
        usize::from(g.relative_to == lantern_design_doc::GridRelative::TopMargin),
        outlines_hash(doc) as usize,
    ];
    sig.extend([g.start, g.increment].into_iter().flat_map(bits));
    let mut keep = SignatureItems::default();
    for f in &story.frames {
        let Some(loc) = index.locations.get(f) else {
            // Embedded frames live in another story (possibly in a note/cell),
            // so changing their geometry does not change this story's pointer.
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            if let Some(item) = doc.anchored_item(*f) {
                format!("{item:?}").hash(&mut hash);
            }
            sig.push(hash.finish() as usize);
            continue;
        };
        let top = &doc.spread(loc.spread).expect("indexed spread").items[loc.top()];
        sig.push(Arc::as_ptr(top) as usize);
        keep.frames.push(top.clone());
        sig.push(loc.top());
        if let std::collections::hash_map::Entry::Vacant(entry) = keep.spreads.entry(loc.spread) {
            let spread = &index.signatures[&loc.spread];
            sig.extend(spread.words);
            sig.push(usize::MAX);
            entry.insert(spread.clone());
        }
    }
    (sig, keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_oldest_under_either_budget() {
        let key = |id| CacheKey::Current((StoryId(id), ShownOn::Own, false));
        let entry = |id: u64| Entry {
            sig: vec![id as usize],
            _keep: (Arc::new(Story::with_text(StoryId(id), "", Default::default())), Arc::new(Styles::default()), SignatureItems::default(), Vec::new()),
            out: Arc::new(ComposedStory { story: StoryId(id), ..Default::default() }),
            trace: None,
        };
        for limits in [(2, 100), (10, 20)] {
            let mut entries = Entries::default();
            entries.insert(key(1), entry(1), 10, limits);
            entries.insert(key(2), entry(2), 10, limits);
            assert!(entries.get(key(1), |sig| sig == [1].as_slice()).is_some());
            assert!(entries.get(key(2), |sig| sig == [99].as_slice()).is_none(), "a stale signature does not refresh recency");
            entries.insert(key(3), entry(3), 10, limits);
            assert!(!entries.by_key.contains_key(&key(2)));
            assert!(entries.by_key.contains_key(&key(1)));
            assert!(entries.by_key.contains_key(&key(3)));
            assert_eq!(entries.bytes, 20);
            assert_eq!(entries.by_age.len(), 2);

            entries.insert(key(4), entry(4), 101, limits);
            assert_eq!(entries.by_key.len(), 2, "an oversized entry does not evict other entries");
        }
    }
}
