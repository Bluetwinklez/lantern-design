// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use super::{Affine, CanvasLayout, Color32, DRect, DesignApp, Point, Pos2, Rect, ScreenMode, Xf};

pub(super) fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// The colour the canvas shows at screen point `pos` (the Color Picker's eyedropper): one device
/// pixel rendered as the page is, over its paper. None off the pages.
pub fn color_at(app: &mut DesignApp, ctx: &egui::Context, pos: Pos2) -> Option<[u8; 3]> {
    let rect = app.canvas_rect.filter(|r| r.contains(pos))?;
    let v = *app.view()?;
    let xf = Xf::new(rect, &v);
    let at = xf.to_canvas(pos);
    let st = app.session.active()?;
    let doc = st.doc.clone();
    let layout = super::canvas_layout(app, st).0;
    let on_page = layout
        .slots
        .iter()
        .any(|slot| doc.spread(slot.spread).is_some_and(|sp| sp.pages.iter().any(|page| slot.xf.transform_rect_bbox(page.bounds()).contains(at))));
    if !on_page {
        return None;
    }
    let placed: Vec<lantern_design_render::Placed> = layout.slots.iter().map(|s| lantern_design_render::Placed { spread: s.spread, xf: s.xf }).collect();
    let ppp = ctx.pixels_per_point() as f64;
    let view = Affine::scale(ppp) * Affine::scale(xf.zoom) * Affine::translate((-at.x, -at.y));
    let mut opts = screen_options(app, &layout, app.ui.screen_mode != ScreenMode::Normal, ppp);
    // The colour picked is applied: an image still decoding is decoded for it here, rather than
    // sampling the placeholder or a coarser stand-in the canvas shows meanwhile.
    opts.defer_images = false;
    let mut img = app.canvas.patcher.render(&doc, &app.session.cache, &placed, (1, 1), view, &opts);
    // The colour as the canvas shows it (proofed).
    screen_post(app, &mut img);
    let [r, g, b, a] = <[u8; 4]>::try_from(img.pixels.get(..4)?).ok()?;
    // Premultiplied over the paper.
    let paper = doc.resolve_color(lantern_design_color::swatch::PAPER, 1.0).unwrap_or(lantern_design_color::Color::WHITE).to_rgba8(1.0);
    let over = |c: u8, p: u8| (u32::from(c) + u32::from(p) * (255 - u32::from(a)) / 255).min(255) as u8;
    Some([over(r, paper[0]), over(g, paper[1]), over(b, paper[2])])
}

/// Render options for the canvas texture.
pub(super) fn screen_options(app: &DesignApp, layout: &CanvasLayout, preview: bool, ppp: f64) -> lantern_design_render::RenderOptions {
    lantern_design_render::RenderOptions {
        printing_only: preview,
        greek_below_px: 3.0 * ppp,
        highlight_missing_fonts: !preview && app.session.prefs.highlight_substituted_fonts,
        highlight_hj: !preview && app.session.prefs.highlight_hj,
        condition_indicators: !preview,
        note_indicators: !preview && app.session.prefs.show_note_anchors,
        change_markup: !preview && app.session.prefs.show_added_text,
        tag_markers: !preview && app.ui.tag_markers,
        highlight_keeps: !preview && app.session.prefs.highlight_keeps,
        highlight_custom_tracking: !preview && app.session.prefs.highlight_custom_tracking,
        quality: app.ui.display_quality,
        rich_black: app.ui.rich_black,
        overprint_preview: app.ui.overprint_preview,
        blend_space_view: !app.ui.proof_colors,
        document_grid: if app.ui.document_grid && !preview { grid_areas(layout) } else { vec![] },
        defer_images: true,
        ..Default::default()
    }
}

/// The area each spread's document grid covers, in spread coordinates: the full-width band of
/// the pasteboard nearest that spread, the band in which `CanvasLayout::spread_at` (and so
/// snapping) picks it.
fn grid_areas(layout: &CanvasLayout) -> Vec<(lantern_design_doc::SpreadRef, DRect)> {
    let pb = layout.pasteboard;
    let slots = &layout.slots;
    slots
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let lo = i.checked_sub(1).and_then(|j| slots.get(j)).map_or(pb.y0, |prev| (prev.bounds.y1 + slot.bounds.y0) / 2.0);
            let hi = slots.get(i + 1).map_or(pb.y1, |next| (slot.bounds.y1 + next.bounds.y0) / 2.0);
            (slot.spread, slot.xf.inverse().transform_rect_bbox(DRect::new(pb.x0, lo, pb.x1, hi)))
        })
        .collect()
}

/// The display options that change how the canvas texture looks without touching the document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayKey {
    quality: lantern_design_render::DisplayQuality,
    rich_black: bool,
    overprint_preview: bool,
    proof_colors: bool,
    tag_markers: bool,
    document_grid: bool,
    highlight_substituted_fonts: bool,
    highlight_hj: bool,
    show_note_anchors: bool,
    show_added_text: bool,
    highlight_keeps: bool,
    highlight_custom_tracking: bool,
}

pub(super) fn display_key(app: &DesignApp) -> DisplayKey {
    let (ui, prefs) = (&app.ui, &app.session.prefs);
    DisplayKey {
        quality: ui.display_quality,
        rich_black: ui.rich_black,
        overprint_preview: ui.overprint_preview,
        proof_colors: ui.proof_colors,
        tag_markers: ui.tag_markers,
        document_grid: ui.document_grid,
        highlight_substituted_fonts: prefs.highlight_substituted_fonts,
        highlight_hj: prefs.highlight_hj,
        show_note_anchors: prefs.show_note_anchors,
        show_added_text: prefs.show_added_text,
        highlight_keeps: prefs.highlight_keeps,
        highlight_custom_tracking: prefs.highlight_custom_tracking,
    }
}

/// When a display option changed, drop the texture and any render in flight: they were drawn with the old options.
pub(super) fn invalidate_on_display_change(app: &mut DesignApp) {
    let key = display_key(app);
    if app.canvas.display_key != Some(key) {
        app.canvas.display_key = Some(key);
        app.canvas.invalidate_texture();
    }
}

/// How often the canvas renders again for images decoded in the background: a page of photos
/// decoding one after another renders a few times, not once per photo.
pub(super) const IMAGE_BATCH_MS: f64 = 250.0;

/// The image generation the canvas renders with, given the `live` one: `seen` (generation, when
/// taken) moves to `live` at most every [`IMAGE_BATCH_MS`], and not while a render is in
/// flight (it would be dropped for the newer one and never shown; finishing it repaints). Also
/// returns how long to wait (ms) before asking again when `live` is newer.
pub(super) fn image_generation(seen: &mut (u64, f64), live: u64, now: f64, rendering: bool) -> (u64, Option<f64>) {
    if live == seen.0 || rendering {
        return (seen.0, None);
    }
    let wait = seen.1 + IMAGE_BATCH_MS - now;
    if wait <= 0.0 {
        *seen = (live, now);
        return (live, None);
    }
    (seen.0, Some(wait))
}

/// Keep the last compatible texture visible while the native worker renders the current view.
pub(super) fn render_texture(
    app: &mut DesignApp,
    ctx: &egui::Context,
    rect: Rect,
    xf: &Xf,
    layout: &std::sync::Arc<CanvasLayout>,
    preview: bool,
) {
    invalidate_on_display_change(app);
    let Some(st) = app.session.active() else { return };
    if st.selection.text.is_none() {
        app.canvas.pixels = None;
    }
    let ppp = ctx.pixels_per_point() as f64;
    let doc_key = (st.uid, std::sync::Arc::as_ptr(&st.doc) as u64, st.revision, preview);
    let editing_parents = st.editing_parents;
    let presentation_spread = (app.ui.screen_mode == ScreenMode::Presentation)
        .then(|| layout.slots.first().map(|slot| slot.spread))
        .flatten();
    let images = {
        let live = lantern_design_render::images::generation();
        let (images, wait) = image_generation(&mut app.canvas.images, live, crate::now_ms(), app.canvas.pending.is_some());
        if let Some(after) = wait.and_then(|ms| std::time::Duration::try_from_secs_f64(ms / 1000.0).ok()) {
            ctx.request_repaint_after(after);
        }
        images
    };
    let max_side = ctx.input(|i| i.max_texture_side) as f32 / ppp as f32;
    let (ow, oh) =
        ((rect.width() * 0.25).min((max_side - rect.width()) / 2.0).max(0.0), (rect.height() * 0.25).min((max_side - rect.height()) / 2.0).max(0.0));
    let target = crate::Shown {
        doc: doc_key,
        editing_parents,
        pixels_per_point: ppp,
        presentation_spread,
        origin: Point::new(xf.origin.x - ow as f64 / xf.zoom, xf.origin.y - oh as f64 / xf.zoom),
        zoom: xf.zoom,
        size: (rect.width() + 2.0 * ow, rect.height() + 2.0 * oh),
        images,
    };
    let covers = |s: &crate::Shown| s.doc == doc_key && same_raster(s, &target) && covers_view(s, xf, rect);

    #[cfg(not(target_arch = "wasm32"))]
    let done = match app.canvas.worker.as_ref().map(|worker| worker.poll()) {
        Some(Ok(done)) => done,
        Some(Err(_)) => {
            app.canvas.worker = None;
            app.canvas.pending = None;
            app.canvas.pending_doc = None;
            app.canvas.patch_base = None;
            log::warn!("canvas render worker disconnected");
            None
        }
        None => None,
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(done) = done
        && let Some((token, rendered)) = app.canvas.pending
        && done.token == token
    {
        let doc = app.canvas.pending_doc.take();
        let patch_base = app.canvas.patch_base.take();
        app.canvas.pending = None;
        if covers(&rendered) {
            use crate::render_worker::Update;
            let shown = match done.update {
                Update::Full(image) => {
                    upload(app, ctx, image);
                    Some(rendered)
                }
                Update::Partial { origin, image } if patch_base == app.canvas.shown && patch_base.is_some_and(|base| covers_view(&base, xf, rect)) => {
                    upload_patch(app, origin, image);
                    patch_base.map(|base| crate::Shown { doc: doc_key, ..base })
                }
                Update::Unchanged if patch_base == app.canvas.shown && patch_base.is_some_and(|base| covers_view(&base, xf, rect)) => {
                    patch_base.map(|base| crate::Shown { doc: doc_key, ..base })
                }
                _ => None,
            };
            if let Some(shown) = shown {
                app.canvas.shown = Some(shown);
                app.canvas.shown_doc = doc;
                app.perf.render_ms = done.ms;
            }
        }
        // A completed or discarded job releases the background image batching gate.
        ctx.request_repaint();
    }

    let needs_pixels = app.canvas.pixels.is_none() && app.session.active().is_some_and(|st| st.selection.text.is_some());
    if app.canvas.shown.is_some_and(|s| covers(&s)) && !needs_pixels {
        return;
    }
    // While a render runs, the next frame after completion submits the latest view. This avoids
    // keeping a queue of document snapshots alive during a drag or a sequence of edits.
    if app.canvas.pending.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
        return;
    }
    let Some(st) = app.session.active() else { return };
    let doc = st.doc.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let fonts = st.fonts.clone();
    let old = app.canvas.shown_doc.clone().filter(|old| old.font_scope == doc.font_scope);
    let patch_base = app.canvas.shown.filter(|s| {
        s.doc != doc_key && s.doc.0 == doc_key.0 && s.doc.3 == preview && same_raster(s, &target) && covers_view(s, xf, rect)
            && !needs_pixels && app.canvas.texture.as_ref().is_some_and(|tex| tex.size() == raster_size(s))
    });
    let placed: Vec<lantern_design_render::Placed> =
        layout.slots.iter().map(|s| lantern_design_render::Placed { spread: s.spread, xf: s.xf }).collect();
    let [w, h] = raster_size(&target);
    let view = patch_view(target, ppp, 0, 0);
    let opts = screen_options(app, layout, preview, ppp);

    #[cfg(not(target_arch = "wasm32"))]
    {
        app.canvas.start_worker(ctx);
        if let Some(worker) = app.canvas.worker.as_ref() {
            let patch = patch_base.zip(old).map(|(shown, old)| crate::render_worker::Patch {
                old, layout: layout.clone(), shown, ppp,
            });
            app.canvas.token += 1;
            let token = app.canvas.token;
            let proof = app.ui.proof_colors.then(|| app.ui.proof_setup.clone());
            let patch_base = patch.as_ref().map(|patch| patch.shown);
            let pending_doc = doc.clone();
            if worker.submit(crate::render_worker::Job {
                token, doc, fonts, cache: app.session.cache.clone(), placed, w: w as u32, h: h as u32, view, opts, proof, patch,
            }) {
                app.canvas.patch_base = patch_base;
                app.canvas.pending = Some((token, target));
                app.canvas.pending_doc = Some(pending_doc);
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            } else {
                app.canvas.worker = None;
                ctx.request_repaint();
            }
            return;
        }
    }
    let t0 = crate::now_ms();
    let shown = patch_base.zip(old).and_then(|(base, old)| {
        let damage = lantern_design_render::damage::damage_with(&old, &doc, Some(&app.session.cache))?;
        let [bw, bh] = raster_size(&base);
        let full = (bw as i64, bh as i64);
        if let Some((x0, y0, x1, y1)) = patch_region(layout, base, ppp, full, &damage) {
            if large_patch((x0, y0, x1, y1), full) {
                return None;
            }
            let view = patch_view(base, ppp, x0, y0);
            let mut img = app.canvas.patcher.render(&doc, &app.session.cache, &placed, ((x1 - x0) as u32, (y1 - y0) as u32), view, &opts);
            screen_post(app, &mut img);
            upload_patch(app, [x0 as usize, y0 as usize], img);
        }
        Some(crate::Shown { doc: doc_key, ..base })
    });
    let shown = shown.unwrap_or_else(|| {
        let mut img = app.canvas.renderer.render(&doc, &app.session.cache, &placed, (w as u32, h as u32), view, &opts);
        screen_post(app, &mut img);
        upload(app, ctx, img);
        target
    });
    app.canvas.shown = Some(shown);
    app.canvas.shown_doc = Some(doc);
    app.canvas.pending = None;
    app.canvas.pending_doc = None;
    app.perf.render_ms = crate::now_ms() - t0;
}

fn same_raster(a: &crate::Shown, b: &crate::Shown) -> bool {
    a.editing_parents == b.editing_parents && a.presentation_spread == b.presentation_spread
        && a.pixels_per_point == b.pixels_per_point && a.images == b.images && (a.zoom - b.zoom).abs() < 1e-9
}

fn covers_view(shown: &crate::Shown, xf: &Xf, rect: Rect) -> bool {
    let x = (xf.origin.x - shown.origin.x) * shown.zoom;
    let y = (xf.origin.y - shown.origin.y) * shown.zoom;
    x >= -0.5 && y >= -0.5 && x + rect.width() as f64 <= shown.size.0 as f64 + 0.5 && y + rect.height() as f64 <= shown.size.1 as f64 + 0.5
}

fn raster_size(shown: &crate::Shown) -> [usize; 2] {
    let pixels = |points: f32| (points as f64 * shown.pixels_per_point).round().max(1.0) as usize;
    [pixels(shown.size.0), pixels(shown.size.1)]
}

pub(crate) fn patch_region(
    layout: &CanvasLayout,
    shown: crate::Shown,
    ppp: f64,
    (width, height): (i64, i64),
    damage: &[(lantern_design_doc::SpreadRef, DRect)],
) -> Option<(i64, i64, i64, i64)> {
    let scale = shown.zoom * ppp;
    let mut px: Option<(i64, i64, i64, i64)> = None;
    for (spread, rect) in damage {
        let c = layout.xf(*spread).transform_rect_bbox(*rect);
        let x0 = ((c.x0 - shown.origin.x) * scale).floor() as i64 - 1;
        let y0 = ((c.y0 - shown.origin.y) * scale).floor() as i64 - 1;
        let x1 = ((c.x1 - shown.origin.x) * scale).ceil() as i64 + 1;
        let y1 = ((c.y1 - shown.origin.y) * scale).ceil() as i64 + 1;
        px = Some(px.map_or((x0, y0, x1, y1), |p| (p.0.min(x0), p.1.min(y0), p.2.max(x1), p.3.max(y1))));
    }
    let (x0, y0, x1, y1) = px.map(|p| (p.0.max(0), p.1.max(0), p.2.min(width), p.3.min(height)))?;
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

pub(crate) fn large_patch((x0, y0, x1, y1): (i64, i64, i64, i64), (w, h): (i64, i64)) -> bool {
    ((x1 - x0) * (y1 - y0)) as f64 > 0.5 * (w * h) as f64
}

pub(crate) fn patch_view(shown: crate::Shown, ppp: f64, x: i64, y: i64) -> Affine {
    Affine::translate((-(x as f64), -(y as f64)))
        * Affine::scale(ppp)
        * Affine::scale(shown.zoom)
        * Affine::translate((-shown.origin.x, -shown.origin.y))
}

fn upload_patch(app: &mut DesignApp, origin: [usize; 2], img: lantern_design_render::Rendered) {
    let ci = egui::ColorImage::from_rgba_premultiplied([img.width as usize, img.height as usize], &img.pixels);
    if let Some(tex) = app.canvas.texture.as_mut() {
        tex.set_partial(origin, ci, egui::TextureOptions::LINEAR);
    }
    if let Some(all) = app.canvas.pixels.as_mut() {
        let all = std::sync::Arc::make_mut(all);
        let (aw, pw) = (all.width as usize, img.width as usize);
        for (row, src) in img.pixels.chunks_exact(pw * 4).enumerate() {
            let start = ((origin[1] + row) * aw + origin[0]) * 4;
            if let Some(dst) = all.pixels.get_mut(start..start + pw * 4) {
                dst.copy_from_slice(src);
            }
        }
        app.canvas.pixels_generation += 1;
    }
    app.canvas.patches += 1;
}

#[cfg(not(target_arch = "wasm32"))]
impl crate::state::CanvasCache {
    pub(crate) fn start_worker(&mut self, ctx: &egui::Context) {
        if !self.worker_started {
            self.worker_started = true;
            // Images decoded in the background are drawn by the next render.
            let wake = ctx.clone();
            lantern_design_render::images::set_waker(move || wake.request_repaint());
            if self.worker.is_none() && !cfg!(test) && std::env::var_os("LANTERN_DESIGN_SYNC_RENDER").is_none() {
                self.worker = crate::render_worker::Worker::spawn(ctx.clone());
            }
        }
    }
}

/// What the canvas does to a render before showing it: Proof Colors. The texture and the
/// eyedropper's sample both go through it.
fn screen_post(app: &DesignApp, img: &mut lantern_design_render::Rendered) {
    if app.ui.proof_colors {
        lantern_design_render::proof_view(img, &app.ui.proof_setup);
    }
}

fn upload(app: &mut DesignApp, ctx: &egui::Context, img: lantern_design_render::Rendered) {
    let ci = egui::ColorImage::from_rgba_premultiplied([img.width as usize, img.height as usize], &img.pixels);
    let ci = crate::widgets::fit_texture(ci, ctx.input(|i| i.max_texture_side));
    match &mut app.canvas.texture {
        Some(tex) => tex.set(ci, egui::TextureOptions::LINEAR),
        None => app.canvas.texture = Some(ctx.load_texture("canvas", ci, egui::TextureOptions::LINEAR)),
    }
    // Kept only while text is selected (see `render_texture`).
    let selecting = app.session.active().is_some_and(|st| st.selection.text.is_some());
    app.canvas.pixels = selecting.then(|| std::sync::Arc::new(img));
    app.canvas.pixels_generation += 1;
}
