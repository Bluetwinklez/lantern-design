// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Help › About Lantern Design: tabs About · Contributors · Models. About is the splash with the
//! Lantern mark, version, and community links (Discord first and largest), plus the other Lantern
//! apps; Contributors and Models are the compiled-in credits (`crate::credits`).

use lantern_design_engine::links;
use egui::{Color32, Rect, Sense, pos2, vec2};
use serde_json::json;

use crate::DesignApp;
use crate::theme::{Tokens, semibold};

/// Lantern Design accent colour (`#C23B7A`, from `rename/icons.py`).
pub const BRAND: Color32 = Color32::from_rgb(0xc2, 0x3b, 0x7a);

/// Kept empty; Lantern Design links to the Lantern launcher repository instead of upstream apps.
pub const SIBLINGS: &[(&str, &str, &str)] = &[];

/// The About window's tabs, in `UiState::about_tab` order (`help.about {tab}` names them in lowercase).
pub const ABOUT_TABS: [&str; 3] = ["About", "Contributors", "Models"];

/// Paint the Lantern Design mark into `rect` (square), rasterised once per size and cached.
pub fn paint_mark(ui: &egui::Ui, rect: Rect, color: Color32) {
    use lantern_design_render::vello_cpu::{self, kurbo, peniko};
    let ctx = ui.ctx();
    let ppp = ctx.pixels_per_point();
    let px = ((rect.width().min(rect.height()) * ppp).round() as u32).clamp(8, 1024);
    let key = egui::Id::unique(("lantern_mark", px, color.to_array()));
    let tex: Option<egui::TextureHandle> = ctx.data(|d| d.get_temp(key));
    let tex = tex.unwrap_or_else(|| {
        let mut rc = vello_cpu::RenderContext::new_with(px as u16, px as u16, vello_cpu::RenderSettings { num_threads: 0, ..Default::default() });
        rc.set_transform(kurbo::Affine::scale(px as f64 / 128.0));
        let [ar, ag, ab, aa] = color.to_srgba_unmultiplied();
        let shapes: &[(&str, [u8; 4])] = &[
            ("M32,4 H96 A28,28 0 0 1 124,32 V96 A28,28 0 0 1 96,124 H32 A28,28 0 0 1 4,96 V32 A28,28 0 0 1 32,4 Z", [0x10, 0x28, 0x41, 0xff]),
            ("M50.5,33 C50.5,16 77.5,16 77.5,33 H72.5 C72.5,21 55.5,21 55.5,33 Z", [0xf4, 0xe9, 0xd4, 0xff]),
            ("M47,46 L54,34 H74 L81,46 Z M45.5,44 H82.5 A3.5,3.5 0 0 1 82.5,51 H45.5 A3.5,3.5 0 0 1 45.5,44 Z M55,49 H73 A11,11 0 0 1 84,60 V87 A11,11 0 0 1 73,98 H55 A11,11 0 0 1 44,87 V60 A11,11 0 0 1 55,49 Z M45.5,96 H82.5 A3.5,3.5 0 0 1 82.5,103 H45.5 A3.5,3.5 0 0 1 45.5,96 Z", [0xf4, 0xe9, 0xd4, 0xff]),
            ("M55,53 H73 A7,7 0 0 1 80,60 V87 A7,7 0 0 1 73,94 H55 A7,7 0 0 1 48,87 V60 A7,7 0 0 1 55,53 Z", [0xff, 0xcb, 0x5c, 0xff]),
            ("M64,61 C70.5,68.5 73,74.5 73,80 C73,92 55,92 55,80 C55,74.5 57.5,68.5 64,61 Z", [0xff, 0xff, 0xff, 0xff]),
            ("M87,73 H109 A14,14 0 0 1 123,87 V109 A14,14 0 0 1 109,123 H87 A14,14 0 0 1 73,109 V87 A14,14 0 0 1 87,73 Z", [0x0a, 0x18, 0x28, 0xff]),
            ("M87,76 H109 A11,11 0 0 1 120,87 V109 A11,11 0 0 1 109,120 H87 A11,11 0 0 1 76,109 V87 A11,11 0 0 1 87,76 Z", [ar, ag, ab, aa]),
            ("M86,84 H95 A2,2 0 0 1 97,86 V110 A2,2 0 0 1 95,112 H86 A2,2 0 0 1 84,110 V86 A2,2 0 0 1 86,84 Z M102,84 H110 A2,2 0 0 1 112,86 V94 A2,2 0 0 1 110,96 H102 A2,2 0 0 1 100,94 V86 A2,2 0 0 1 102,84 Z M102,99 H110 A2,2 0 0 1 112,101 V110 A2,2 0 0 1 110,112 H102 A2,2 0 0 1 100,110 V101 A2,2 0 0 1 102,99 Z", [0xff, 0xff, 0xff, 0xff]),
        ];
        for &(svg, [r, g, b, a]) in shapes {
            rc.set_paint(peniko::Color::from_rgba8(r, g, b, a));
            if let Ok(p) = kurbo::BezPath::from_svg(svg) {
                rc.fill_path(&p);
            }
        }
        rc.flush();
        let mut pm = vello_cpu::Pixmap::new(px as u16, px as u16);
        let mut res = vello_cpu::Resources::new();
        rc.render(&mut pm, &mut res);
        let ci = egui::ColorImage::from_rgba_premultiplied([px as usize, px as usize], pm.data_as_u8_slice());
        let t = crate::widgets::load_texture(ctx, "lantern_mark", ci, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(key, t.clone()));
        t
    });
    let side = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), vec2(side, side));
    ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

/// A text link that opens `url`. Returns true when clicked.
fn link(ui: &mut egui::Ui, text: &str, url: &str, color: Color32) -> bool {
    let resp = ui.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(color).underline()).sense(Sense::click()));
    let resp = resp.on_hover_text(url).on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.clicked()
}

pub fn show(app: &mut DesignApp, ctx: &egui::Context) {
    if !app.ui.about {
        return;
    }
    let t = Tokens::get(ctx);
    let mut open: Option<&'static str> = None;
    let area = egui::Id::unique("about");
    let instance = area.with("placement");
    let resp = crate::modal_drag::modal(ctx, area, instance).show(ctx, |ui| {
        ui.set_width(if app.ui.about_tab == 0 { 460.0 } else { 820.0_f32.min(ctx.content_rect().width() - 40.0).max(460.0) });
        // The tab row is the title row. The tabs register after the drag area, so they stay clickable.
        let margin = egui::Frame::popup(ui.style()).inner_margin;
        let top = ui.cursor().top();
        let title_row = Rect::from_min_max(
            pos2(ui.max_rect().left() - margin.leftf(), top - margin.topf()),
            pos2(ui.max_rect().right() + margin.rightf(), top + ui.spacing().interact_size.y),
        );
        crate::modal_drag::title_drag(ui, instance, title_row);
        ui.horizontal(|ui| {
            for (i, l) in ABOUT_TABS.iter().enumerate() {
                let i = i as u8;
                if ui.selectable_label(app.ui.about_tab == i, crate::rtl::widget(ui, crate::i18n::tr(&app.ui.language, l))).clicked() {
                    app.ui.about_tab = i;
                }
            }
        });
        ui.separator();
        if app.ui.about_tab != 0 {
            let h = 400.0_f32.min(ctx.content_rect().height() * 0.7).max(160.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), h), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_min_height(h);
                if app.ui.about_tab == 1 {
                    crate::credits::contributors_ui(ui, &app.ui.language);
                } else {
                    crate::credits::models_ui(ui, &app.ui.language);
                }
            });
            ui.separator();
            ui.vertical_centered(|ui| {
                if ui.button(crate::rtl::widget(ui, crate::i18n::tr(&app.ui.language, "  Close  "))).clicked() {
                    app.ui.about = false;
                }
            });
            return;
        }
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            let (r, _) = ui.allocate_exact_size(vec2(72.0, 72.0), Sense::hover());
            paint_mark(ui, r, BRAND);
            ui.add_space(6.0);
            // The channel's own name and version: Lantern Design (stable) or Lantern Design Nightly.
            let channel = crate::channel::current();
            let app_name = match channel {
                crate::channel::Channel::Stable => crate::i18n::tr(&app.ui.language, "Lantern Design").to_string(),
                crate::channel::Channel::NightlyV1 => channel.name().to_string(),
            };
            ui.label(crate::rtl::widget(ui, egui::RichText::new(app_name).font(semibold(26.0)).color(t.text_strong)));
            crate::rtl::label(
                ui,
                egui::RichText::new(format!("{} {}", crate::i18n::tr(&app.ui.language, "Version"), crate::channel::version()))
                    .size(12.0)
                    .color(t.text_dim),
            );
            // A nightly build says which commit it was made from; the links below include Report an issue.
            if let Some(commit) = crate::channel::commit() {
                let short = commit.get(..12).unwrap_or(commit);
                crate::rtl::label(ui, egui::RichText::new(format!("nightly-v1 · {short}")).size(11.0).color(t.text_dim));
            }
            ui.add_space(4.0);
            ui.label(crate::rtl::widget(
                ui,
                egui::RichText::new(crate::i18n::tr(&app.ui.language, "Page layout for print and screen — fast, open and scriptable."))
                    .size(13.0)
                    .color(t.text),
            ));
            ui.label(crate::rtl::widget(
                ui,
                egui::RichText::new(crate::i18n::tr(&app.ui.language, "Part of the Lantern suite of open creative tools."))
                    .size(12.0)
                    .color(t.text_dim),
            ));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                // Centre the row of links.
                let w = 330.0;
                ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                for (text, key) in
                    [("Releases", "appPage"), ("GitHub", "github"), ("Lantern", "website"), ("Report an issue", "issues")]
                {
                    if link(ui, crate::i18n::tr(&app.ui.language, text), links::get(key).unwrap_or_default(), t.accent) {
                        open = Some(key);
                    }
                    ui.add_space(6.0);
                }
            });
            ui.add_space(12.0);
            ui.label(crate::rtl::widget(
                ui,
                egui::RichText::new(crate::i18n::tr(&app.ui.language, "Open source. No telemetry.")).size(11.0).color(t.text_dim),
            ));
            ui.add_space(8.0);
            if ui.button(crate::rtl::widget(ui, crate::i18n::tr(&app.ui.language, "  Close  "))).clicked() {
                app.ui.about = false;
            }
        });
    });
    if resp.should_close() {
        app.ui.about = false;
    }
    if let Some(k) = open {
        let _ = app.run(&format!("help.{k}"), json!({}));
    }
}
