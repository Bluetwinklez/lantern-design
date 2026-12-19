// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use super::{Color32, Content, DesignApp, Sense, Stroke, Tokens, json, semibold, vec2};

pub fn start_screen(app: &mut DesignApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let r = ui.available_rect_before_wrap();
    ui.painter().rect_filled(r, 0.0, t.panel_darker);
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(r.shrink(48.0)).layout(egui::Layout::top_down(if crate::i18n::is_rtl(&app.ui.language) {
            egui::Align::Max
        } else {
            egui::Align::Min
        })),
        |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.label(crate::rtl::widget(
                    ui,
                    egui::RichText::new(crate::i18n::tr(&app.ui.language, "Welcome to Lantern Design")).font(semibold(28.0)).color(t.text_strong),
                ));
                ui.label(crate::rtl::widget(
                    ui,
                    egui::RichText::new(crate::i18n::tr(&app.ui.language, "Page layout for print and screen — fast, open and scriptable."))
                        .size(15.0)
                        .color(t.text_dim),
                ));
                ui.add_space(24.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(crate::rtl::widget(
                                ui,
                                egui::RichText::new(crate::i18n::tr(&app.ui.language, "  New file  ")).size(14.0).color(Color32::WHITE),
                            ))
                            .fill(t.accent_strong)
                            .corner_radius(16.0)
                            .min_size(vec2(0.0, 32.0)),
                        )
                        .clicked()
                    {
                        let _ = app.run("app.newDocumentDialog", json!({}));
                    }
                    if ui
                        .add(
                            egui::Button::new(crate::rtl::widget(ui, egui::RichText::new(crate::i18n::tr(&app.ui.language, "  Open  ")).size(14.0)))
                                .corner_radius(16.0)
                                .min_size(vec2(0.0, 32.0)),
                        )
                        .clicked()
                    {
                        let _ = app.run("app.openDialog", json!({}));
                    }
                    if ui
                        .add(
                            egui::Button::new(crate::rtl::widget(
                                ui,
                                egui::RichText::new(crate::i18n::tr(&app.ui.language, "  Open sample magazine  ")).size(14.0),
                            ))
                            .corner_radius(16.0)
                            .min_size(vec2(0.0, 32.0)),
                        )
                        .clicked()
                    {
                        let _ = app.run("file.newSample", json!({}));
                    }
                });
                ui.add_space(20.0);
                recent_files(app, ui);
                ui.add_space(24.0);
                ui.label(crate::rtl::widget(
                    ui,
                    egui::RichText::new(crate::i18n::tr(&app.ui.language, "Start a new document")).font(semibold(15.0)).color(t.text_strong),
                ));
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    for p in lantern_design_doc::build::PRESETS.iter().filter(|p| p.intent == lantern_design_doc::Intent::Print) {
                        let (cr, resp) = ui.allocate_exact_size(vec2(120.0, 150.0), Sense::click());
                        let hov = resp.hovered();
                        ui.painter().rect_filled(cr, 6.0, if hov { t.hover } else { t.panel });
                        let k = (80.0 / p.width.max(p.height)) as f32;
                        let pr = egui::Rect::from_center_size(cr.center() - vec2(0.0, 14.0), vec2(p.width as f32 * k, p.height as f32 * k));
                        ui.painter().rect_filled(pr, 0.0, Color32::from_gray(245));
                        ui.painter().text(
                            egui::pos2(cr.center().x, cr.max.y - 26.0),
                            egui::Align2::CENTER_CENTER,
                            p.name,
                            semibold(12.0),
                            t.text_strong,
                        );
                        ui.painter().text(
                            egui::pos2(cr.center().x, cr.max.y - 11.0),
                            egui::Align2::CENTER_CENTER,
                            format!(
                                "{} × {}",
                                lantern_design_geom::format_measure(p.width, p.units),
                                lantern_design_geom::format_measure(p.height, p.units)
                            ),
                            egui::FontId::proportional(10.0),
                            t.text_dim,
                        );
                        if resp.clicked() {
                            let _ = app.run("file.new", json!({"preset": p.name}));
                        }
                    }
                });
            });
        },
    );
    let _ = Content::Unassigned;
}

/// Recent files shown on the start screen (File › Open Recent has them all).
const START_SCREEN_RECENT: usize = 8;

/// Start screen: the most recent files as cards with the first page's picture (saved in the file)
/// and the name; the full path is the tooltip. A file that is gone is dimmed and says so when
/// clicked. Nothing when the list is empty.
fn recent_files(app: &mut DesignApp, ui: &mut egui::Ui) {
    if app.session.prefs.recent_files.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    ui.add_space(24.0);
    ui.label(crate::rtl::widget(
        ui,
        egui::RichText::new(crate::i18n::tr(&app.ui.language, "Recent files")).font(semibold(15.0)).color(t.text_strong),
    ));
    ui.add_space(8.0);
    let rows: Vec<(usize, String)> = app.session.prefs.recent_files.iter().take(START_SCREEN_RECENT).cloned().enumerate().collect();
    let mut open = None;
    ui.horizontal_wrapped(|ui| {
        for (i, path) in rows {
            #[cfg(not(target_arch = "wasm32"))]
            let (there, preview) = if app.opens_in_background() {
                recent_card(ui.ctx(), &path, true)
            } else {
                recent_card_sync(ui.ctx(), &path)
            };
            #[cfg(target_arch = "wasm32")]
            let (there, preview) = recent_card_sync(ui.ctx(), &path);
            let (cr, resp) = ui.allocate_exact_size(vec2(140.0, 170.0), Sense::click());
            let resp = resp.on_hover_text(&path);
            ui.painter().rect_filled(cr, 6.0, if resp.hovered() { t.hover } else { t.panel });
            let area = egui::Rect::from_min_size(cr.min + vec2(20.0, 12.0), vec2(100.0, 108.0));
            match preview {
                Some(tex) => {
                    let size = tex.size_vec2();
                    let k = (area.width() / size.x).min(area.height() / size.y);
                    let pr = egui::Rect::from_center_size(area.center(), size * k);
                    ui.painter().image(tex.id(), pr, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                    ui.painter().rect_stroke(pr, 0.0, Stroke::new(1.0, t.border), egui::StrokeKind::Outside);
                }
                // No picture (saved before files had one) or the file is gone: a blank page.
                None => {
                    let pr = egui::Rect::from_center_size(area.center(), vec2(62.0, 80.0));
                    ui.painter().rect_filled(pr, 0.0, if there { Color32::from_gray(245) } else { Color32::from_gray(110) });
                }
            }
            let color = if there { t.text_strong } else { t.text_dim };
            // The name without its native extension, on up to two lines (broken after a space or dash).
            let label = crate::menus::recent_label(&path);
            let name = lantern_design_engine::cmd::without_native_extension(&label).to_string();
            let mut job = egui::text::LayoutJob::simple(name, semibold(12.0), color, cr.width() - 12.0);
            job.wrap.max_rows = 2;
            job.halign = egui::Align::Center;
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(egui::pos2(cr.center().x, area.max.y + 8.0), galley, color);
            if resp.clicked() {
                open = Some(i);
            }
        }
    });
    if let Some(i) = open {
        let _ = app.run("app.openRecent", json!({"index": i}));
    }
}

/// How often a recent file is looked up on disk again, in ms: the start screen and the Open Recent
/// menu draw every frame and must not touch the file system each time.
pub(super) const RECENT_STAT_MS: f64 = 3000.0;

/// A recent file as last seen on disk.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RecentStat {
    pub exists: bool,
    pub modified: Option<std::time::SystemTime>,
    checked: f64,
}

/// Whether recent file `path` is there and when it last changed, looked up again at most every
/// [`RECENT_STAT_MS`].
fn recent_file_stat(ctx: &egui::Context, path: &str) -> RecentStat {
    recent_file_stat_at(ctx, path, crate::now_ms())
}

pub(super) fn recent_file_stat_at(ctx: &egui::Context, path: &str, now: f64) -> RecentStat {
    let key = egui::Id::unique(("recent_stat", path));
    if let Some(st) = ctx.data(|d| d.get_temp::<RecentStat>(key))
        && (0.0..RECENT_STAT_MS).contains(&(now - st.checked))
    {
        return st;
    }
    let st = recent_stat_on_disk(path, now);
    ctx.data_mut(|d| d.insert_temp(key, st.clone()));
    st
}

fn recent_stat_on_disk(path: &str, now: f64) -> RecentStat {
    #[cfg(test)]
    RECENT_METADATA_CALLS.with(|count| count.set(count.get() + 1));
    let meta = lantern_design_engine::io::metadata(path).ok().filter(lantern_design_engine::io::Metadata::is_file);
    RecentStat { exists: meta.is_some(), modified: meta.and_then(|m| m.modified().ok()), checked: now }
}

#[cfg(test)]
thread_local! {
    pub(crate) static RECENT_METADATA_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A recent menu entry stays enabled and undimmed until the background probe says it is missing.
pub(crate) fn recent_file_exists(ctx: &egui::Context, path: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        recent_card(ctx, path, false).0
    }
    #[cfg(target_arch = "wasm32")]
    {
        let key = egui::Id::unique(("recent_stat", path));
        ctx.data(|d| d.get_temp::<RecentStat>(key)).is_none_or(|stat| stat.exists)
    }
}

fn recent_card_sync(ctx: &egui::Context, path: &str) -> (bool, Option<egui::TextureHandle>) {
    let stat = recent_file_stat(ctx, path);
    (stat.exists, stat.exists.then(|| recent_preview_texture(ctx, path, stat.modified)).flatten())
}

#[cfg(not(target_arch = "wasm32"))]
struct ProbedRecent {
    stat: RecentStat,
    // None for a metadata-only probe, Some(None) when the file has no preview.
    preview: Option<Option<lantern_design_engine::cmd::RecentPreview>>,
}

#[cfg(not(target_arch = "wasm32"))]
type PreviewRead = std::sync::mpsc::Receiver<Result<ProbedRecent, String>>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
struct RecentCard {
    last: Option<RecentStat>,
    texture: Option<egui::TextureHandle>,
    pending: Option<std::sync::Arc<std::sync::Mutex<PreviewRead>>>,
    preview_due: Option<f64>,
    next_check: f64,
}

/// Look up recent files and decode their previews off the first visible frame.
#[cfg(not(target_arch = "wasm32"))]
fn recent_card(ctx: &egui::Context, path: &str, want_preview: bool) -> (bool, Option<egui::TextureHandle>) {
    use std::sync::{Arc, Mutex, PoisonError, mpsc::TryRecvError};

    let key = egui::Id::unique(("recent_card", path));
    let mut card = ctx.data(|d| d.get_temp::<RecentCard>(key)).unwrap_or_default();
    let now = crate::now_ms();
    if let Some(pending) = card.pending.take() {
        let result = pending.lock().unwrap_or_else(PoisonError::into_inner).try_recv();
        match result {
            Ok(Ok(ProbedRecent { mut stat, preview })) => {
                if !same_recent_version(card.last.as_ref(), &stat) {
                    card.texture = None;
                    card.preview_due = stat.exists.then_some(now);
                }
                if let Some(preview) = preview {
                    card.texture = preview.and_then(|preview| preview_texture(ctx, path, preview));
                    card.preview_due = None;
                }
                stat.checked = now;
                let stat_key = egui::Id::unique(("recent_stat", path));
                ctx.data_mut(|d| d.insert_temp(stat_key, stat.clone()));
                card.last = Some(stat);
                card.next_check = now + RECENT_STAT_MS;
            }
            Err(TryRecvError::Empty) => card.pending = Some(pending),
            _ => {
                card.next_check = now + RECENT_STAT_MS;
                card.preview_due = card.preview_due.map(|_| card.next_check);
            }
        }
    }
    if card.pending.is_none() && (now >= card.next_check || want_preview && card.preview_due.is_some_and(|due| now >= due)) {
        let previous = card.last.clone();
        let missing_preview = card.preview_due.is_some();
        let path = path.to_string();
        let read = crate::app::opening::spawn_file_job(
            "lantern-design-recent-preview", Some(ctx.clone()), "The recent preview could not be read".into(),
            move || {
                let stat = recent_stat_on_disk(&path, now);
                let preview = if want_preview && stat.exists && (missing_preview || !same_recent_version(previous.as_ref(), &stat)) {
                    Some(lantern_design_engine::cmd::recent_preview(&path))
                } else {
                    None
                };
                Ok(ProbedRecent { stat, preview })
            },
        );
        match read {
            Ok(read) => card.pending = Some(Arc::new(Mutex::new(read))),
            Err(e) => {
                log::warn!("could not start loading a recent preview: {e}");
                card.next_check = now + RECENT_STAT_MS;
                card.preview_due = card.preview_due.map(|_| card.next_check);
            }
        }
    }
    if !want_preview && card.pending.is_none() {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((card.next_check - now).max(0.0) / 1000.0));
    }
    let there = card.last.as_ref().is_none_or(|stat| stat.exists);
    let texture = card.texture.clone();
    ctx.data_mut(|d| d.insert_temp(key, card));
    (there, texture)
}

#[cfg(not(target_arch = "wasm32"))]
fn same_recent_version(previous: Option<&RecentStat>, current: &RecentStat) -> bool {
    previous.is_some_and(|old| old.exists == current.exists && old.modified == current.modified)
}

/// The texture of a recent file's saved first-page picture, decoded once per file version.
fn recent_preview_texture(ctx: &egui::Context, path: &str, modified: Option<std::time::SystemTime>) -> Option<egui::TextureHandle> {
    type Cached = (Option<std::time::SystemTime>, Option<egui::TextureHandle>);
    let key = egui::Id::unique(("recent_preview", path));
    if let Some((m, tex)) = ctx.data(|d| d.get_temp::<Cached>(key))
        && m == modified
    {
        return tex;
    }
    let tex = lantern_design_engine::cmd::recent_preview(path).and_then(|p| preview_texture(ctx, path, p));
    ctx.data_mut(|d| d.insert_temp::<Cached>(key, (modified, tex.clone())));
    tex
}

fn preview_texture(ctx: &egui::Context, path: &str, p: lantern_design_engine::cmd::RecentPreview) -> Option<egui::TextureHandle> {
    let size = [usize::try_from(p.width).ok()?, usize::try_from(p.height).ok()?];
    (size[0].checked_mul(size[1])?.checked_mul(4)? == p.rgba.len()).then(|| {
        ctx.load_texture(format!("recent_preview:{path}"), egui::ColorImage::from_rgba_unmultiplied(size, &p.rgba), egui::TextureOptions::LINEAR)
    })
}
