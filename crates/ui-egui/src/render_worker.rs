// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Background canvas and thumbnail rendering on native builds. The UI keeps drawing the
//! previous texture while the worker renders the requested region or thumbnail.

use std::sync::Arc;

use lantern_design_compose::Cache;
use lantern_design_doc::Document;
use lantern_design_geom::Affine;
use lantern_design_render::{Placed, RenderOptions, Rendered};

pub struct Job {
    pub token: u64,
    pub doc: Arc<Document>,
    pub fonts: Option<Arc<lantern_design_engine::FontScope>>,
    pub cache: Arc<Cache>,
    pub placed: Vec<Placed>,
    pub w: u32,
    pub h: u32,
    pub view: Affine,
    pub opts: RenderOptions,
    pub proof: Option<lantern_design_color::cms::ProofSetup>,
    pub patch: Option<Patch>,
}

pub struct Patch {
    pub old: Arc<Document>,
    pub layout: Arc<lantern_design_tools::CanvasLayout>,
    pub shown: crate::Shown,
    pub ppp: f64,
}

pub enum Update {
    Full(Rendered),
    Partial { origin: [usize; 2], image: Rendered },
    Unchanged,
}

pub struct Done {
    pub token: u64,
    pub update: Update,
    pub ms: f64,
}

#[cfg(not(target_arch = "wasm32"))]
enum Request {
    Canvas(Job),
    Thumbnail(Box<dyn FnOnce(&mut lantern_design_render::Renderer) + Send>),
}

#[cfg(not(target_arch = "wasm32"))]
pub struct Worker {
    tx: std::sync::mpsc::Sender<Request>,
    rx: std::sync::mpsc::Receiver<Done>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    pub fn spawn(ctx: egui::Context) -> Option<Self> {
        let (tx, jobs) = std::sync::mpsc::channel::<Request>();
        let (done_tx, rx) = std::sync::mpsc::channel::<Done>();
        std::thread::Builder::new()
            .name("lantern-design-render".into())
            .spawn(move || {
                let mut r = lantern_design_render::Renderer::new();
                r.threads = lantern_design_render::default_threads();
                let mut thumbnails = None;
                let mut next = None;
                while let Some(request) = next.take().or_else(|| jobs.recv().ok()) {
                    let mut job = match request {
                        Request::Canvas(job) => job,
                        Request::Thumbnail(draw) => {
                            draw(thumbnails.get_or_insert_with(|| {
                                let mut renderer = lantern_design_render::Renderer::new();
                                renderer.threads = 0;
                                renderer
                            }));
                            ctx.request_repaint();
                            continue;
                        }
                    };
                    // Only the newest canvas job matters. Keep thumbnail requests in order.
                    while let Ok(newer) = jobs.try_recv() {
                        match newer {
                            Request::Canvas(newer) => job = newer,
                            thumbnail => {
                                next = Some(thumbnail);
                                break;
                            }
                        }
                    }
                    let t0 = crate::now_ms();
                    let mut update = job.patch.as_ref().and_then(|patch| {
                        let shown = patch.shown;
                        let full = ((shown.size.0 as f64 * patch.ppp).round() as i64, (shown.size.1 as f64 * patch.ppp).round() as i64);
                        let damage = lantern_design_render::damage::damage_with(&patch.old, &job.doc, Some(&job.cache))?;
                        let Some((x0, y0, x1, y1)) = crate::canvas::patch_region(&patch.layout, shown, patch.ppp, full, &damage) else {
                            return Some(Update::Unchanged);
                        };
                        if crate::canvas::large_patch((x0, y0, x1, y1), full) {
                            return None;
                        }
                        let view = crate::canvas::patch_view(shown, patch.ppp, x0, y0);
                        let image = r.render(&job.doc, &job.cache, &job.placed, ((x1 - x0) as u32, (y1 - y0) as u32), view, &job.opts);
                        Some(Update::Partial { origin: [x0 as usize, y0 as usize], image })
                    }).unwrap_or_else(|| Update::Full(r.render(&job.doc, &job.cache, &job.placed, (job.w, job.h), job.view, &job.opts)));
                    if let Some(proof) = &job.proof {
                        match &mut update {
                            Update::Full(image) | Update::Partial { image, .. } => lantern_design_render::proof_view(image, proof),
                            Update::Unchanged => {}
                        }
                    }
                    // Keep document fonts registered through all raster and proof work.
                    drop(job.fonts);
                    if done_tx.send(Done { token: job.token, update, ms: crate::now_ms() - t0 }).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })
            .ok()?;
        Some(Worker { tx, rx })
    }
    pub fn submit(&self, job: Job) -> bool {
        self.tx.send(Request::Canvas(job)).is_ok()
    }
    pub(crate) fn submit_thumbnail(&self, draw: impl FnOnce(&mut lantern_design_render::Renderer) + Send + 'static) -> bool {
        self.tx.send(Request::Thumbnail(Box::new(draw))).is_ok()
    }
    pub fn poll(&self) -> Result<Option<Done>, std::sync::mpsc::TryRecvError> {
        use std::sync::mpsc::TryRecvError;
        let mut last = None;
        loop {
            match self.rx.try_recv() {
                Ok(done) => last = Some(done),
                Err(TryRecvError::Empty) => return Ok(last),
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub struct Worker;
