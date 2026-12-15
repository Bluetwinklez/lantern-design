// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::sync::Arc;

use super::{CanvasLayout, DesignApp, Document, Rect, SpreadSlot, Xf};

#[derive(Default)]
pub(crate) struct LayoutCache {
    doc: Option<Arc<Document>>,
    parents: bool,
    layout: Arc<CanvasLayout>,
    ordered: bool,
}

impl LayoutCache {
    fn get(&mut self, doc: &Arc<Document>, parents: bool) -> (Arc<CanvasLayout>, bool) {
        if let Some(previous) = &self.doc
            && self.parents == parents
            && Arc::ptr_eq(previous, doc)
        {
            return (self.layout.clone(), self.ordered);
        }
        if self.parents != parents || self.doc.as_ref().is_none_or(|previous| !same_geometry(previous, doc, parents)) {
            self.layout = Arc::new(CanvasLayout::new(doc, parents));
            let mut end = f64::NEG_INFINITY;
            self.ordered = self.layout.slots.iter().all(|slot| {
                let b = slot.bounds;
                let ordered = [b.x0, b.y0, b.x1, b.y1, b.center().y].into_iter().all(f64::is_finite) && end < b.y0 && b.y0 <= b.y1;
                end = b.y1;
                ordered
            });
        }
        self.parents = parents;
        self.doc = Some(doc.clone());
        (self.layout.clone(), self.ordered)
    }

    pub(super) fn orders(&self, layout: &CanvasLayout) -> bool {
        self.ordered && std::ptr::eq(self.layout.as_ref(), layout)
    }

    pub(crate) fn release_document(&mut self) {
        self.doc = None;
    }
}

fn same_geometry(old: &Document, new: &Document, parents: bool) -> bool {
    let (old_spreads, new_spreads) = if parents { (&old.parents, &new.parents) } else { (&old.spreads, &new.spreads) };
    // These are the only inputs to a slot transform and its pasteboard bounds.
    old.settings.pasteboard == new.settings.pasteboard
        && old_spreads.len() == new_spreads.len()
        && old_spreads.iter().zip(new_spreads).all(|(a, b)| {
            Arc::ptr_eq(a, b)
                || (a.bounds() == b.bounds()
                    && a.spine_x() == b.spine_x()
                    && a.pages.first().map_or(0, |p| p.view_rotation % 4) == b.pages.first().map_or(0, |p| p.view_rotation % 4))
        })
}

pub(super) fn canvas_layout(app: &DesignApp, st: &lantern_design_engine::DocState) -> (Arc<CanvasLayout>, bool) {
    app.canvas.layout.borrow_mut().get(&st.doc, st.editing_parents)
}

pub(super) fn visible_slots<'a>(layout: &'a CanvasLayout, ordered: bool, xf: &Xf, clip: Rect) -> &'a [SpreadSlot] {
    // Include the page shadow and leave a screen point of slack for the f32 screen transform.
    let clip = clip.expand(3.0);
    let a = xf.to_canvas(clip.min).y;
    let b = xf.to_canvas(clip.max).y;
    if !ordered || !a.is_finite() || !b.is_finite() {
        return &layout.slots;
    }
    let first = layout.slots.partition_point(|slot| slot.bounds.y1 < a.min(b));
    let last = layout.slots.partition_point(|slot| slot.bounds.y0 <= a.max(b));
    &layout.slots[first..last]
}

pub(super) fn nearest_slot(layout: &CanvasLayout, ordered: bool, y: f64) -> Option<usize> {
    let slots = &layout.slots;
    let distance = |slot: &SpreadSlot| (slot.bounds.center().y - y).abs();
    if !ordered || !y.is_finite() {
        return slots.iter().enumerate().min_by(|a, b| distance(a.1).total_cmp(&distance(b.1))).map(|(i, _)| i);
    }
    if slots.is_empty() {
        return None;
    }
    let next = slots.partition_point(|slot| slot.bounds.center().y < y);
    let Some(previous) = next.checked_sub(1) else { return Some(0) };
    if slots.get(next).is_none_or(|slot| distance(&slots[previous]) <= distance(slot)) { Some(previous) } else { Some(next) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{Point, View, in_view, pos2};
    use lantern_design_doc::build::NewDocument;

    #[test]
    fn layout_reuses_slots_for_non_geometry_edits_and_rebuilds_for_geometry_and_mode() {
        let mut doc = Arc::new(Document::new(&NewDocument { pages: 5, ..Default::default() }));
        let mut cache = LayoutCache::default();
        let (first, _) = cache.get(&doc, false);
        assert!(Arc::ptr_eq(&first, &cache.get(&doc, false).0));
        Arc::make_mut(&mut doc).title = "Renamed".into();
        assert!(Arc::ptr_eq(&first, &cache.get(&doc, false).0));
        Arc::make_mut(&mut Arc::make_mut(&mut doc).spreads[0]).pages[0].view_rotation = 1;
        let (rotated, _) = cache.get(&doc, false);
        assert!(!Arc::ptr_eq(&first, &rotated));
        assert_eq!(rotated.slots[0].rotation, 1);
        // Horizontal padding is at least the spread width in CanvasLayout::new.
        let widest_spread = rotated.slots.iter().map(|slot| slot.bounds.width()).fold(0.0, f64::max);
        Arc::make_mut(&mut doc).settings.pasteboard.0 = widest_spread + 100.0;
        let (padded, _) = cache.get(&doc, false);
        assert_ne!(rotated.pasteboard, padded.pasteboard);
        assert!(!Arc::ptr_eq(&padded, &cache.get(&doc, true).0));
    }

    #[test]
    fn indexed_culling_matches_the_screen_filter_at_quarter_turns() {
        let doc = Arc::new(Document::new(&NewDocument { pages: 30, ..Default::default() }));
        let (layout, ordered) = LayoutCache::default().get(&doc, false);
        assert!(ordered);
        let clip = Rect::from_min_max(pos2(10.0, 20.0), pos2(250.0, 200.0));
        for rotation in 0..4 {
            let view = View { origin: Point::new(-90.0, 840.0), zoom: 0.25, fitted: true, rotation };
            let xf = Xf::new(crate::canvas::view_rect(clip, rotation), &view);
            let filter = |slots: &[SpreadSlot]| slots.iter().filter(|s| in_view(&xf, clip, s.bounds, 2.0)).map(|s| s.spread).collect::<Vec<_>>();
            let candidate = visible_slots(&layout, ordered, &xf, clip);
            assert!(candidate.len() < layout.slots.len());
            assert_eq!(filter(candidate), filter(&layout.slots));
        }
    }

    #[test]
    fn indexed_nearest_slot_matches_linear_lookup() {
        let doc = Arc::new(Document::new(&NewDocument { pages: 30, ..Default::default() }));
        let (layout, ordered) = LayoutCache::default().get(&doc, false);
        assert!(ordered);
        let centres: Vec<_> = layout.slots.iter().map(|slot| slot.bounds.center().y).collect();
        let between = centres.windows(2).map(|pair| (pair[0] + pair[1]) / 2.0);
        for y in [-1000.0, 100000.0].into_iter().chain(centres.iter().copied()).chain(between) {
            assert_eq!(nearest_slot(&layout, true, y), nearest_slot(&layout, false, y));
        }
    }
}
