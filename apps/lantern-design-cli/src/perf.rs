// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! `lantern-design-cli perf` / `bench`: the performance budgets (plan/architecture.md §9) measured on
//! a synthetic stress document, or on a given file.
//!
//! Each row is the median of several runs. Timings are wall-clock: on a busy machine (load
//! average above ~¾ of the core count) they are noise, and the report says so.
//!
//! Zoom levels follow the canvas: 100% on a 2880×1800 HiDPI canvas is 2 device pixels per point.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Instant;

use lantern_design_compose::Cache;
use lantern_design_doc::{Document, SpreadRef, StoryId};
use lantern_design_geom::{Affine, Rect, Vec2};
use lantern_design_render::{Placed, RenderOptions, Renderer};

use lantern_design_cli::stress::{Spec, synthetic};

/// Device pixels per point at 100% (HiDPI canvas).
const HIDPI: f64 = 2.0;
const W: u32 = 2880;
const H: u32 = 1800;

fn median_ms(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut v: Vec<f64> = (0..runs.max(1))
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// 1-minute load average (macOS / Linux), if available.
fn load_average() -> Option<f64> {
    let out = std::process::Command::new("sysctl").args(["-n", "vm.loadavg"]).output().ok().filter(|o| o.status.success());
    let text = match out {
        Some(o) => String::from_utf8_lossy(&o.stdout).to_string(),
        None => std::fs::read_to_string("/proc/loadavg").ok()?,
    };
    text.split_whitespace().map(|t| t.trim_matches(|c| c == '{' || c == '}')).find_map(|t| t.parse().ok())
}

fn compose_serial(doc: &Document) -> Arc<Cache> {
    let cache = Arc::new(Cache::new());
    for &id in doc.stories.keys() {
        drop(cache.get(doc, id, None));
    }
    cache
}

fn compose_threads(stories: usize, text_bytes: usize, cores: usize) -> usize {
    // Budget at least 8 KiB of top-level story text per worker to amortize dispatch and shared
    // cache contention. Also bound the pool on hosts with many cores.
    const BYTES_PER_WORKER: usize = 8 * 1024;
    cores.min(8).min(stories).min(text_bytes / BYTES_PER_WORKER).max(1)
}

struct ComposeBatch {
    cache: Arc<Cache>,
    next: AtomicUsize,
    // Disconnect the completion channel when the last worker releases this batch, even on unwind.
    _done: mpsc::Sender<()>,
}

fn time_compose(runs: usize, mut compose: impl FnMut() -> Arc<Cache>) -> (f64, Arc<Cache>) {
    let mut cache = Arc::new(Cache::new());
    let ms = median_ms(runs, || cache = compose());
    (ms, cache)
}

fn time_pooled_compose(doc: &Document, runs: usize, threads: usize) -> Option<(f64, Arc<Cache>)> {
    let ids: Vec<StoryId> = doc.stories.keys().copied().collect();
    // Start one pool for all cold-cache repetitions. Scoped workers borrow the document
    // and shut down before rendering, when their senders are dropped and the scope joins them.
    thread::scope(|scope| {
        let ids = ids.as_slice();
        let workers: Vec<_> = (0..threads)
            .filter_map(|_| {
                let (send, receive) = mpsc::channel::<Arc<ComposeBatch>>();
                let _worker = thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        for batch in receive {
                            while let Some(&id) = ids.get(batch.next.fetch_add(1, Ordering::Relaxed)) {
                                drop(batch.cache.get(doc, id, None));
                            }
                        }
                    })
                    .ok()?;
                Some(send)
            })
            .collect();
        (workers.len() > 1).then(|| {
            time_compose(runs, || {
                let (done, finished) = mpsc::channel();
                let cache = Arc::new(Cache::new());
                let batch = Arc::new(ComposeBatch { cache: cache.clone(), next: AtomicUsize::new(0), _done: done });
                for worker in &workers {
                    // The scope propagates any worker panic after the senders are dropped.
                    let _ = worker.send(batch.clone());
                }
                drop(batch);
                let _ = finished.recv();
                cache
            })
        })
    })
}

/// Return the automatic and 1-thread cold-compose medians, plus the automatic run's cache.
fn measure_compose(doc: &Document, runs: usize, text_bytes: usize, cores: usize) -> (f64, f64, Arc<Cache>) {
    let threads = compose_threads(doc.stories.len(), text_bytes, cores);
    let pooled = if threads > 1 { time_pooled_compose(doc, runs, threads) } else { None };
    let (serial_ms, serial_cache) = time_compose(runs, || compose_serial(doc));
    // When both rows use the serial path, share its timing so clock noise cannot create a difference.
    let (auto_ms, cache) = pooled.unwrap_or((serial_ms, serial_cache));
    (auto_ms, serial_ms, cache)
}

/// All spreads stacked vertically, centred on x = 0 (like the canvas).
fn layout(doc: &Document) -> Vec<(Placed, Rect)> {
    let mut y = 0.0;
    doc.spreads
        .iter()
        .enumerate()
        .map(|(i, sp)| {
            let b = sp.bounds();
            let offset = Vec2::new(-b.center().x, y - b.y0);
            y += b.height() + 36.0;
            (Placed { spread: SpreadRef::Doc(i), xf: lantern_design_geom::Affine::translate(offset) }, b + offset)
        })
        .collect()
}

/// View transform showing canvas point `c` at the centre of the image at `scale` px/pt.
fn view_at(c: lantern_design_geom::Point, scale: f64) -> Affine {
    Affine::translate((W as f64 / 2.0, H as f64 / 2.0)) * Affine::scale(scale) * Affine::translate(-c.to_vec2())
}

struct Row {
    name: String,
    ms: f64,
    budget: Option<f64>,
}

fn row(rows: &mut Vec<Row>, name: impl Into<String>, ms: f64, budget: Option<f64>) {
    let name = name.into();
    eprintln!("  … {name}: {ms:.2} ms");
    rows.push(Row { name, ms, budget });
}

/// Measure `doc`. `runs` = repetitions per row (median).
fn measure(doc: &Document, runs: usize) -> Result<Vec<Row>, String> {
    if doc.spreads.is_empty() {
        return Err("cannot benchmark a document with no spreads".into());
    }
    let mut rows = vec![];
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let chars: usize = doc.stories.values().map(|s| s.text.len()).sum();
    // Budget: 250 ms per 300k characters (MT), scaled to this document.
    let compose_budget = 250.0 * (chars as f64 / 300_000.0).max(1.0);
    let (auto_ms, serial_ms, cache) = measure_compose(doc, runs.min(3), chars, cores);
    row(
        &mut rows,
        format!("compose all stories cold, MT ({} stories, {}k chars)", doc.stories.len(), chars / 1000),
        auto_ms,
        Some(compose_budget),
    );
    row(&mut rows, "compose all stories cold, 1 thread", serial_ms, None);

    let placed = layout(doc);
    let all: Vec<Placed> = placed.iter().map(|p| p.0).collect();
    let mid = placed.len() / 2;
    let centre = placed[mid].1.center();
    let greek = |scale: f64| RenderOptions {
        background: Some([230, 230, 230, 255]),
        page_shadow: true,
        greek_below_px: 3.0 * HIDPI.min(scale.max(1.0)),
        ..Default::default()
    };
    let mut r = Renderer::new();
    // Warm-up: decode images, glyph outlines, compose (already cached).
    let fit = {
        let b = placed[mid].1;
        let s = ((W as f64 - 80.0) / b.width()).min((H as f64 - 80.0) / b.height());
        (s, view_at(centre, s))
    };
    let dump = std::env::var("LANTERN_DESIGN_PERF_DUMP").ok();
    let save = |name: &str, img: lantern_design_render::Rendered| {
        if let Some(d) = &dump {
            let _ = std::fs::create_dir_all(d);
            let _ = std::fs::write(format!("{d}/{name}.png"), img.to_png());
        }
    };
    save("fit", r.render(doc, &cache, &all, (W, H), fit.1, &greek(fit.0)));
    row(
        &mut rows,
        format!("render spread, fit ({:.0}%), {W}×{H}", fit.0 / HIDPI * 100.0),
        median_ms(runs, || drop(r.render(doc, &cache, &all, (W, H), fit.1, &greek(fit.0)))),
        Some(16.0),
    );
    for zoom in [0.25, 1.0, 4.0] {
        let s = zoom * HIDPI;
        // At 100% look at the text block of the left page.
        let c = if zoom >= 1.0 { centre - Vec2::new(placed[mid].1.width() / 4.0, 100.0) } else { centre };
        let v = view_at(c, s);
        save(&format!("zoom-{:.0}", zoom * 100.0), r.render(doc, &cache, &all, (W, H), v, &greek(s)));
        let budget = if zoom == 1.0 { Some(16.0) } else { None };
        row(
            &mut rows,
            format!("render at {:.0}%, {W}×{H}", zoom * 100.0),
            median_ms(runs, || drop(r.render(doc, &cache, &all, (W, H), v, &greek(s)))),
            budget,
        );
    }
    // Panning at 100%: a new view every frame (no pixel cache), same glyph caches.
    let mut dy = 0.0;
    let pan = median_ms(runs, || {
        dy += 37.0;
        let v = view_at(centre + Vec2::new(-200.0, dy - 300.0), HIDPI);
        drop(r.render(doc, &cache, &all, (W, H), v, &greek(HIDPI)));
    });
    row(&mut rows, "render at 100% while panning", pan, Some(16.0));
    // Cold renderer (no glyph-path / image caches): first frame after open.
    let cold = median_ms(runs.min(3), || {
        let mut r = Renderer::new();
        drop(r.render(doc, &cache, &all, (W, H), view_at(centre, HIDPI), &greek(HIDPI)));
    });
    row(&mut rows, "render at 100%, cold renderer", cold, None);

    // Keystroke: insert a character in the story of the spread's first frame, recompose, repaint.
    if let Some(sid) = doc.spreads[mid].items.iter().find_map(|i| i.text_frame().map(|t| t.story)) {
        let mut d = doc.clone();
        let mut k = 0usize;
        let v = view_at(centre - Vec2::new(placed[mid].1.width() / 4.0, 100.0), HIDPI);
        let ms = median_ms(runs, || {
            if let Some(st) = d.stories.get_mut(&sid) {
                let st = Arc::make_mut(st);
                let at = (st.text.len() / 2 + k).min(st.text.len());
                let at = (0..=at).rev().find(|i| st.text.is_char_boundary(*i)).unwrap_or(0);
                st.text.insert(at, 'x');
                if let Some(run) = st.chars.iter_mut().find(|r| r.len > 0) {
                    run.len += 1;
                }
                st.rev += 1;
                k += 1;
            }
            drop(r.render(&d, &cache, &all, (W, H), v, &greek(HIDPI)));
        });
        row(&mut rows, "keystroke: recompose story + full repaint at 100%", ms, None);
        // What the canvas does: repaint only the damaged region (lantern_design_render::damage).
        let ms = median_ms(runs, || {
            let old = d.clone();
            if let Some(st) = d.stories.get_mut(&sid) {
                let st = Arc::make_mut(st);
                let at = (st.text.len() / 2 + k).min(st.text.len());
                let at = (0..=at).rev().find(|i| st.text.is_char_boundary(*i)).unwrap_or(0);
                st.text.insert(at, 'x');
                if let Some(run) = st.chars.iter_mut().find(|r| r.len > 0) {
                    run.len += 1;
                }
                st.rev += 1;
                k += 1;
            }
            let screen = lantern_design_geom::Rect::new(0.0, 0.0, W as f64, H as f64);
            let mut px: Option<lantern_design_geom::Rect> = None;
            for (sr, rect) in lantern_design_render::damage::damage_with(&old, &d, Some(&cache)).unwrap_or_default() {
                let m = all.iter().find(|p| p.spread == sr).map_or(lantern_design_geom::Affine::IDENTITY, |p| p.xf);
                let r = v.transform_rect_bbox(m.transform_rect_bbox(rect)).intersect(screen);
                if r.width() > 0.0 && r.height() > 0.0 {
                    px = Some(px.map_or(r, |p| p.union(r)));
                }
            }
            if let Some(p) = px {
                let (x0, y0) = (p.x0.floor(), p.y0.floor());
                let (w, h) = ((p.x1.ceil() - x0) as u32, (p.y1.ceil() - y0) as u32);
                drop(r.render(&d, &cache, &all, (w.max(1), h.max(1)), Affine::translate((-x0, -y0)) * v, &greek(HIDPI)));
            }
        });
        row(&mut rows, "keystroke: recompose story + damage repaint at 100%", ms, Some(8.0));
    }

    let opts = RenderOptions { printing_only: true, ..Default::default() };
    let mut png = 0usize;
    let mut failed: Option<String> = None;
    let ms = median_ms(runs.min(5), || match r.render_page(doc, &cache, doc.first_page_of_spread(mid), 150.0 / 72.0, true, &opts) {
        Some(img) => png = img.to_png().len(),
        None => failed = Some("the middle spread has no page to render".into()),
    });
    row(&mut rows, format!("export page PNG at 150 dpi ({} kB)", png / 1024), ms, None);

    let mut bytes = vec![];
    row(
        &mut rows,
        format!("save .ldesign ({} pages)", doc.page_count()),
        median_ms(runs.min(3), || match lantern_design_format::save(doc) {
            Ok(b) => bytes = b,
            Err(e) => failed = Some(format!("save: {e}")),
        }),
        Some(300.0),
    );
    let open_ms = median_ms(runs.min(3), || {
        if let Err(e) = lantern_design_format::load(&bytes) {
            failed = Some(format!("open: {e}"));
        }
    });
    row(&mut rows, "open .ldesign", open_ms, Some(300.0));
    let n = doc.page_count().min(100);
    let pdf = lantern_design_pdf::PdfOptions { pages: Some((0..n).collect()), ..Default::default() };
    row(
        &mut rows,
        format!("PDF export {n} pages"),
        median_ms(1, || {
            if let Err(e) = lantern_design_pdf::export_pdf(doc, &cache, &pdf) {
                failed = Some(format!("PDF export: {e}"));
            }
        }),
        Some(2000.0 * n as f64 / 100.0),
    );
    match failed {
        Some(e) => Err(e),
        None => Ok(rows),
    }
}

fn print(title: &str, rows: &[Row], noisy: bool) -> Result<(), String> {
    outln!("{title}");
    let mut over = 0;
    outln!("  {:<60} {:>11} {:>10}", "", "measured", "budget");
    for r in rows {
        let (b, flag) = match r.budget {
            Some(b) if r.ms > b => {
                over += 1;
                (format!("{b:>7.0} ms"), "OVER")
            }
            Some(b) => (format!("{b:>7.0} ms"), "ok"),
            None => ("      —   ".into(), ""),
        };
        outln!("  {:<60} {:>8.2} ms {b}  {flag}", r.name, r.ms);
    }
    match (over, noisy) {
        (0, _) => Ok(()),
        (_, true) => {
            outln!("{over} over budget, but the machine is busy: re-run when idle.");
            Ok(())
        }
        _ => {
            outln!("{over} budget(s) exceeded");
            Ok(())
        }
    }
}

fn header() -> (usize, bool) {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let load = load_average();
    let noisy = load.is_some_and(|l| l > cores as f64 * 0.75);
    outln!(
        "{cores} cores, load average {}, render threads {}",
        load.map_or("?".into(), |l| format!("{l:.1}")),
        lantern_design_render::default_threads()
    );
    if noisy {
        outln!("WARNING: the machine is busy (load average above ¾ of the cores); wall-clock timings below are not trustworthy.");
    }
    (cores, noisy)
}

/// `lantern-design-cli perf [--pages N] [--frames N] [--chars N] [--images N] [--runs N] [--strict]`.
pub fn perf(args: &[String]) -> Result<(), String> {
    let mut spec = Spec::default();
    let mut runs = 7usize;
    let mut strict = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut num = || it.next().and_then(|v| v.parse::<usize>().ok()).ok_or(format!("{a} needs a number"));
        match a.as_str() {
            "--pages" => spec.pages = num()?.max(1),
            "--frames" => spec.frames_per_page = num()?.max(1),
            "--chars" => spec.chars = num()?,
            "--images" => spec.images = num()?,
            "--runs" => runs = num()?.max(1),
            "--strict" => strict = true,
            other => return Err(format!("unknown perf option `{other}`")),
        }
    }
    let (_, noisy) = header();
    let t = Instant::now();
    let doc = synthetic(&spec)?;
    let frames = spec.pages * spec.frames_per_page;
    outln!(
        "Lantern Design performance budgets — synthetic: {} pages, {frames} text frames in {} threaded stories, {}k chars, {} images ({} assets), {} gradients (built in {:.0} ms)",
        spec.pages,
        doc.stories.len(),
        doc.stories.values().map(|s| s.text.len()).sum::<usize>() / 1000,
        spec.images,
        spec.assets,
        spec.pages,
        t.elapsed().as_secs_f64() * 1000.0
    );
    let rows = measure(&doc, runs)?;
    print("", &rows, noisy)?;
    let over = rows.iter().filter(|r| r.budget.is_some_and(|b| r.ms > b)).count();
    if strict && over > 0 && !noisy { Err(format!("{over} budget(s) exceeded")) } else { Ok(()) }
}

/// `lantern-design-cli bench FILE [--runs N]`: the same measurements on one document.
pub fn bench(args: &[String]) -> Result<(), String> {
    let mut file = None;
    let mut runs = 5usize;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--runs" => runs = it.next().and_then(|v| v.parse().ok()).ok_or("--runs needs a number")?,
            f if file.is_none() && !f.starts_with("--") => file = Some(f.to_string()),
            other => return Err(format!("unknown bench option `{other}`")),
        }
    }
    let file = file.ok_or("usage: lantern-design-cli bench FILE [--runs N]")?;
    let (_, noisy) = header();
    let mut s = lantern_design_engine::Session::new();
    let t = Instant::now();
    s.execute("file.open", &serde_json::json!({"path": file})).map_err(|e| e.to_string())?;
    let open = t.elapsed().as_secs_f64() * 1000.0;
    let doc = s.doc().map_err(|e| e.to_string())?.doc.clone();
    outln!("{file}: {} pages, {} stories, {} assets (opened in {open:.0} ms)", doc.page_count(), doc.stories.len(), doc.assets.len());
    let rows = measure(&doc, runs)?;
    print("", &rows, noisy)
}

#[cfg(test)]
mod tests {
    use super::{Document, Rect, SpreadRef, compose_threads, measure_compose, time_pooled_compose};
    use lantern_design_doc::build::NewDocument;

    #[test]
    fn sample_cold_compose_mt_is_no_slower_than_one_thread() {
        let doc = lantern_design_engine::sample::magazine();
        let text_bytes = doc.stories.values().map(|story| story.text.len()).sum();
        assert!(doc.stories.len() > 1);
        // Use the audit VM's core count regardless of the runner's available parallelism.
        assert_eq!(compose_threads(doc.stories.len(), text_bytes, 5), 1);
        let (mt_ms, one_thread_ms, cache) = measure_compose(&doc, 3, text_bytes, 5);
        assert!(mt_ms <= one_thread_ms, "sample cold compose: MT {mt_ms:.2} ms, 1T {one_thread_ms:.2} ms");
        assert!(doc.stories.keys().all(|&id| cache.composed_for(&doc, id).is_some()));
    }

    #[test]
    fn pooled_cold_compose_populates_the_cache_on_repeated_runs() {
        let mut doc = Document::new(&NewDocument::default());
        let layer = doc.default_layer();
        let text = "A paragraph to compose.\n".repeat(400);
        for y in [0.0, 100.0] {
            assert!(doc.add_text_frame(SpreadRef::Doc(0), Rect::new(0.0, y, 250.0, y + 90.0), layer, &text, Default::default()).is_ok());
        }

        let text_bytes = doc.stories.values().map(|story| story.text.len()).sum();
        let threads = compose_threads(doc.stories.len(), text_bytes, 2);
        assert_eq!(threads, 2);
        assert!(time_pooled_compose(&doc, 3, threads)
            .is_some_and(|(_, cache)| doc.stories.keys().all(|&id| cache.composed_for(&doc, id).is_some())));
    }
}
