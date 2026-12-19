// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! The canvas is painted as a texture. Its accessibility nodes do not add pointer hit targets.

use egui::accesskit::{Live, Node, Role};
use egui::{Id, Rect, Response, WidgetInfo};
use lantern_design_doc::{Content, Document, Item, ItemId, Selection, SpreadRef};
use lantern_design_engine::DocState;
use lantern_design_geom::Affine;
use lantern_design_tools::{CanvasLayout, SpreadSlot};
use serde_json::json;

use super::{Xf, canvas_layout, current_spread, go_to_spread_rect};
use crate::{DesignApp, ScreenMode, i18n::tr};

pub(super) fn report(app: &DesignApp, resp: &Response, st: &DocState, layout: &CanvasLayout, visible: &[&SpreadSlot], xf: &Xf, clip: Rect) {
    let lang = &app.ui.language;
    let editing = app.ui.screen_mode != ScreenMode::Presentation;
    resp.widget_info(|| WidgetInfo::labeled(Role::Group, resp.enabled(), tr(lang, "Document Canvas")));
    if resp
        .ctx
        .accesskit_node_builder(resp.id, |node| {
            set_bounds(node, clip);
            if editing {
                node.set_description(tr(lang, "Page Down selects the next frame. Page Up selects the previous frame."));
            }
        })
        .is_none()
    {
        return;
    }

    let sel = editing.then_some(&st.selection);
    let active = sel.and_then(|s| s.text.and_then(|text| super::frames::caret_frame(app, &st.doc, text)).or_else(|| s.items.first().copied()));
    let scope = resp.id.with(("document", st.uid));
    let mut tree = CanvasTree { resp, scope, st, lang, xf, clip, sel, active, active_node: None };
    if let Some(sel) = sel {
        let status = resp.id.with("selection");
        let focused = resp.has_focus();
        resp.ctx.register_accesskit_parent(status, resp.id);
        resp.ctx.accesskit_node_builder(status, |node| {
            node.set_role(Role::Label);
            if focused {
                node.set_live(Live::Polite);
            }
            node.set_value(selection_summary(lang, sel));
        });
    }
    for slot in visible {
        tree.spread(app, slot);
    }
    // Keep the selected/caret frame addressable even if the view is panned off its spread.
    if tree.active_node.is_none()
        && let Some(loc) = active.and_then(|id| st.doc.find(id))
        && !visible.iter().any(|slot| slot.spread == loc.spread)
        && let Some(slot) = layout.slot(loc.spread)
    {
        tree.spread(app, slot);
    }
    if let Some(id) = tree.active_node {
        resp.ctx.accesskit_node_builder(resp.id, |node| node.set_active_descendant(id.accesskit_id()));
    }
}

fn selection_summary(lang: &str, sel: &Selection) -> String {
    if sel.cells.is_some() {
        tr(lang, "Selected table cells").into()
    } else if let Some(text) = sel.text {
        if text.is_caret() {
            tr(lang, "Text cursor").into()
        } else {
            tr(lang, "Selected text").into()
        }
    } else if !sel.items.is_empty() {
        tr(lang, "Selected objects: {count}").replace("{count}", &sel.items.len().to_string())
    } else if !sel.guides.is_empty() {
        tr(lang, "Selected guides: {count}").replace("{count}", &sel.guides.len().to_string())
    } else if sel.page.is_some() || sel.parent_page.is_some() {
        tr(lang, "Selected page").into()
    } else {
        tr(lang, "No Selection").into()
    }
}

struct CanvasTree<'a> {
    resp: &'a Response,
    scope: Id,
    st: &'a DocState,
    lang: &'a str,
    xf: &'a Xf,
    clip: Rect,
    sel: Option<&'a Selection>,
    active: Option<ItemId>,
    active_node: Option<Id>,
}

impl CanvasTree<'_> {
    fn spread(&mut self, app: &DesignApp, slot: &SpreadSlot) {
        let st = self.st;
        let doc = &st.doc;
        let Some(spread) = doc.spread(slot.spread) else { return };
        let page_number = match slot.spread {
            SpreadRef::Doc(si) => Some(doc.first_page_of_spread(si)),
            SpreadRef::Parent(_) => None,
        };
        let ctx = &self.resp.ctx;
        let mut page_nodes = Vec::with_capacity(spread.pages.len());
        for (pi, page) in spread.pages.iter().enumerate() {
            let id = self.scope.with(("page", page.id));
            let page_label = match page_number {
                Some(first) => app.session.page_label(first + pi),
                None => spread.parent.as_ref().map_or_else(|| (pi + 1).to_string(), |parent| format!("{} ({})", parent.label(), pi + 1)),
            };
            let selected = self.sel.is_some_and(|sel| match page_number {
                Some(first) => sel.page == Some(first + pi),
                None => sel.parent_page == Some((spread.id, pi)),
            });
            ctx.register_accesskit_parent(id, self.resp.id);
            ctx.accesskit_node_builder(id, |node| {
                node.set_role(Role::Group);
                node.set_label(tr(self.lang, "Page {page}").replace("{page}", &page_label));
                node.set_selected(selected);
                set_bounds(node, self.xf.rect(slot.xf.transform_rect_bbox(page.bounds())).intersect(self.clip));
            });
            page_nodes.push(id);
        }
        for item in &spread.items {
            let parent = spread.page_at_x(item.bounds().center().x).and_then(|pi| page_nodes.get(pi)).copied().unwrap_or(self.resp.id);
            self.item(item, parent, slot.xf, 0);
        }
    }

    fn item(&mut self, item: &Item, parent: Id, to_canvas: Affine, depth: usize) {
        if depth > 64 || !visible_item(&self.st.doc, item) {
            return;
        }
        let id = self.scope.with(("frame", item.id));
        let (role, kind) = match &item.content {
            Content::Text(_) => (Role::Group, "Text Frame"),
            Content::Graphic(_) => (Role::Image, "Frame"),
            Content::Group { .. } => (Role::Group, "Group"),
            Content::Unassigned => (Role::Group, "Frame"),
        };
        let ctx = &self.resp.ctx;
        ctx.register_accesskit_parent(id, parent);
        ctx.accesskit_node_builder(id, |node| {
            node.set_role(role);
            node.set_label(if item.name.trim().is_empty() { tr(self.lang, kind) } else { &item.name });
            if !item.alt_text.trim().is_empty() {
                node.set_description(item.alt_text.as_str());
            }
            node.set_selected(self.sel.is_some_and(|sel| sel.contains(item.id) || self.active == Some(item.id)));
            set_bounds(node, self.xf.rect(to_canvas.transform_rect_bbox(item.visible_bounds())).intersect(self.clip));
        });
        if self.active == Some(item.id) {
            self.active_node = Some(id);
        }
        for child in item.shown_children() {
            self.item(child, id, to_canvas * item.xf, depth + 1);
        }
    }
}

fn visible_item(doc: &Document, item: &Item) -> bool {
    !item.hidden && doc.layer(item.layer).is_some_and(|layer| layer.visible)
}

fn set_bounds(node: &mut Node, rect: Rect) {
    if rect.is_finite() && rect.width() >= 0.0 && rect.height() >= 0.0 {
        node.set_bounds(egui::accesskit::Rect { x0: rect.left().into(), y0: rect.top().into(), x1: rect.right().into(), y1: rect.bottom().into() });
    }
}

/// Visit selectable top-level objects in spread and stacking order. The existing selection
/// commands still provide navigation inside groups.
pub(super) fn step_frame(app: &mut DesignApp, forward: bool) {
    let Some(st) = app.session.active() else { return };
    let current = current_spread(app);
    let layout = canvas_layout(app, st).0;
    let mut frames = Vec::new();
    for slot in &layout.slots {
        if let Some(spread) = st.doc.spread(slot.spread) {
            frames.extend(
                spread.items.iter().filter(|item| {
                    !item.hidden && !item.locked && st.doc.layer(item.layer).is_some_and(|layer| layer.visible && !layer.locked)
                }).map(|item| (slot.spread, item)),
            );
        }
    }
    let n = frames.len();
    if n == 0 {
        return;
    }
    let active = st.selection.text.and_then(|text| super::frames::caret_frame(app, &st.doc, text))
        .or_else(|| st.selection.items.first().copied());
    let selected = active.and_then(|id| st.doc.find(id))
        .and_then(|loc| st.doc.spread(loc.spread)?.items.get(loc.top()));
    let selected = selected.and_then(|item| frames.iter().position(|(_, candidate)| candidate.id == item.id));
    let index = match (selected, forward) {
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
        (None, true) => frames.iter().position(|(spread, _)| Some(*spread) == current).unwrap_or(0),
        (None, false) => frames.iter().rposition(|(spread, _)| Some(*spread) == current).unwrap_or(n - 1),
    };
    let (spread, item) = frames[index];
    let bounds = item.visible_bounds();
    if app.run("selection.set", json!({"ids": [item.id.0]})).is_ok() {
        go_to_spread_rect(app, spread, bounds);
    }
}
