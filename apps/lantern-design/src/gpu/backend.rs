// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Which wgpu backend draws the window, and the fallback when one of them takes the process down
//! at start-up.
//!
//! A fault inside a graphics driver can't be caught: on an AMD hybrid-graphics laptop (a Radeon
//! RX 6800M beside an integrated Radeon, two versions of `amdvlk64.dll` loaded into the process)
//! AMD's Vulkan driver faulted with an access violation at the first swapchain present; creating
//! an OpenGL instance crashed inside AMD's `atio6axx.dll` (#167); and creating a Vulkan instance
//! loads every installed Vulkan driver into the process, of which a faulty one (Intel's
//! `igvk64.dll`, Lantern Vector #806) crashed before the window appeared. So each start creates the
//! instance with one backend, chosen before the window exists: on Windows DirectX 12 first, then
//! OpenGL, then Vulkan, each on its own; on Linux Vulkan, with OpenGL beside it as the in-process
//! fallback, then OpenGL alone; on macOS Metal. `WGPU_BACKEND` — wgpu's own variable: `dx12`,
//! `vulkan`, `gl`, `metal`, or a comma-separated list — overrides the choice and turns the
//! fallback off.
//!
//! The fallback: before the window is created, `gpu.json` in the settings directory records the
//! backend being tried; once a frame has been presented, the window closed normally (even before
//! its first frame), or the graphics failed with an error the app caught (see `gpu::finish`), that
//! entry is cleared. An entry still there at the next start
//! means the previous start never got that far — the driver crashed, or the app was killed
//! meanwhile — so that backend joins `failed`, the next candidate is tried and the status bar says
//! so. A caught failure records the adapter or backend left out by the restart. A later launch
//! prefers the backend that last presented a frame, with software renderers allowed if that start
//! needed them. A new Lantern Design version starts with an empty record.
//! `LANTERN_DESIGN_NO_PREFS` records nothing.

use std::path::{Path, PathBuf};

use eframe::wgpu;
use serde::{Deserialize, Serialize};

/// The record's file name inside the settings directory.
pub const FILE: &str = "gpu.json";

/// A graphics backend wgpu can draw the window with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Dx12,
    Vulkan,
    Metal,
    Gl,
}

impl Backend {
    /// The name the status bar and the log use.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Dx12 => "DirectX 12",
            Backend::Vulkan => "Vulkan",
            Backend::Metal => "Metal",
            Backend::Gl => "OpenGL",
        }
    }

    /// wgpu's bit for this backend.
    pub fn bit(self) -> wgpu::Backends {
        match self {
            Backend::Dx12 => wgpu::Backends::DX12,
            Backend::Vulkan => wgpu::Backends::VULKAN,
            Backend::Metal => wgpu::Backends::METAL,
            Backend::Gl => wgpu::Backends::GL,
        }
    }

    /// How a restart's skip list ([`super::skip_arg`]) names the whole backend: wgpu's name for it, which also
    /// starts each of its adapters' keys (`Dx12:10de:2204`).
    pub fn key(self) -> &'static str {
        match self {
            Backend::Dx12 => "Dx12",
            Backend::Vulkan => "Vulkan",
            Backend::Metal => "Metal",
            Backend::Gl => "Gl",
        }
    }

    /// The backend [`Backend::key`] names; `None` for anything else, such as an adapter's key.
    pub fn from_key(key: &str) -> Option<Backend> {
        [Backend::Dx12, Backend::Vulkan, Backend::Metal, Backend::Gl].into_iter().find(|b| b.key() == key)
    }

    /// The backend of the adapter wgpu picked; `None` for the web and no-op backends.
    pub fn of(backend: wgpu::Backend) -> Option<Backend> {
        match backend {
            wgpu::Backend::Dx12 => Some(Backend::Dx12),
            wgpu::Backend::Vulkan => Some(Backend::Vulkan),
            wgpu::Backend::Metal => Some(Backend::Metal),
            wgpu::Backend::Gl => Some(Backend::Gl),
            _ => None,
        }
    }
}

/// The backends to try on this platform, best first. Windows reaches Vulkan last: creating its
/// instance loads every installed Vulkan driver (Lantern Vector #806).
pub fn candidates() -> &'static [Backend] {
    if cfg!(windows) {
        &[Backend::Dx12, Backend::Gl, Backend::Vulkan]
    } else if cfg!(target_os = "macos") {
        &[Backend::Metal]
    } else {
        &[Backend::Vulkan, Backend::Gl]
    }
}

/// What `gpu.json` holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The Lantern Design version that wrote the record; another version starts afresh.
    #[serde(default)]
    pub version: String,
    /// The backend of a start that has not presented a frame yet.
    #[serde(default)]
    pub trying: Option<Backend>,
    /// Backends whose start never presented a frame.
    #[serde(default)]
    pub failed: Vec<Backend>,
    /// Adapter keys and hardware backends exhausted during caught restarts.
    #[serde(default)]
    restart_failed: Vec<String>,
    /// Backends exhausted when software renderers were allowed.
    #[serde(default)]
    software_failed: Vec<Backend>,
    #[serde(default)]
    working: Option<Working>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Working {
    backend: Backend,
    software: bool,
}

/// The backend for a start, from [`choose`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub backend: Backend,
    /// The record to write before the window is created.
    pub record: Record,
    /// The backend the previous start never finished with, when this start moves away from it.
    pub switched_from: Option<Backend>,
}

/// The backends a restart's skip list leaves out ([`super::skip_arg`]): a restart found no adapter
/// of them that could show the window.
pub fn skipped_backends(skip: &[String]) -> Vec<Backend> {
    skip.iter().filter_map(|k| Backend::from_key(k)).collect()
}

/// Pick the backend for this start from the candidates (best first), the previous start's record
/// and the backends a restart left out (`skipped`, not recorded); `None` without candidates.
pub fn choose(candidates: &[Backend], previous: &Record, version: &str, skipped: &[Backend]) -> Option<Choice> {
    let first = *candidates.first()?;
    let same_version = previous.version == version;
    let mut failed: Vec<Backend> = if same_version { previous.failed.clone() } else { Vec::new() };
    // A stored entry that is no candidate here came from another machine and says nothing. The
    // backend the previous start was still on is added after this and stays, candidate or not:
    // the instance can load a backend that is no candidate — everywhere but Windows OpenGL rides
    // along beside the chosen one (`instance_backends`) — and a start that one took down must
    // keep it out of the next instance.
    failed.retain(|b| candidates.contains(b));
    let unfinished = previous.trying.filter(|_| same_version);
    if let Some(b) = unfinished
        && !failed.contains(&b)
    {
        failed.push(b);
    }
    let working = previous.working.filter(|_| same_version);
    let pick = |failed: &[Backend]| {
        let available = |b: &Backend| !failed.contains(b) && !skipped.contains(b);
        working.map(|w| w.backend).filter(available).or_else(|| candidates.iter().copied().find(available))
    };
    let backend = match pick(&failed) {
        Some(b) => b,
        // Every candidate has failed: start over rather than never starting.
        None => {
            failed.clear();
            pick(&failed).unwrap_or(first)
        }
    };
    let switched_from = unfinished.filter(|b| *b != backend);
    let restart_failed = if same_version { previous.restart_failed.clone() } else { Vec::new() };
    let software_failed = if same_version { previous.software_failed.clone() } else { Vec::new() };
    Some(Choice {
        backend,
        record: Record { version: version.to_owned(), trying: Some(backend), failed, restart_failed, software_failed, working },
        switched_from,
    })
}

/// The record in `path`; a missing or unreadable file is an empty record.
pub fn read(path: &Path) -> Record {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Write `record` to `path` (creating the directory).
pub fn write(path: &Path, record: &Record) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
    std::fs::write(path, bytes)
}

/// See [`Fallback::backends`].
fn instance_backends(backend: Backend, failed: &[Backend]) -> wgpu::Backends {
    let mut backends = backend.bit();
    if !cfg!(windows) && !failed.contains(&Backend::Gl) {
        backends |= wgpu::Backends::GL;
    }
    backends
}

/// The first of `candidates` whose bit isn't in `tried` and that hasn't `failed`.
fn next_candidate(candidates: &[Backend], tried: wgpu::Backends, failed: &[Backend]) -> Option<Backend> {
    candidates.iter().copied().find(|b| !tried.contains(b.bit()) && !failed.contains(b))
}

/// A start in progress: the backend chosen for it and the record that says so until a frame has
/// been presented.
#[derive(Debug)]
pub struct Fallback {
    pub backend: Backend,
    pub switched_from: Option<Backend>,
    /// The backends the instance is created with ([`Fallback::backends`]).
    instance: wgpu::Backends,
    /// `gpu.json`, when the record is persisted.
    path: Option<PathBuf>,
    record: Record,
    software: bool,
}

impl Fallback {
    /// Choose the backend for this start and record it in `path` (nothing is recorded without
    /// one), leaving out the backends a restart `skipped`. `None` when `WGPU_BACKEND` is set —
    /// wgpu follows it and the fallback is off — or the platform has no candidates.
    pub fn begin(path: Option<PathBuf>, version: &str, skip: &[String]) -> Option<Fallback> {
        if wgpu::Backends::from_env().is_some_and(|b| !b.is_empty()) {
            log::info!("graphics: WGPU_BACKEND is set, wgpu picks the backend and the start-up fallback is off");
            return None;
        }
        Self::begin_unforced(path, version, skip)
    }

    fn begin_unforced(path: Option<PathBuf>, version: &str, skip: &[String]) -> Option<Fallback> {
        let mut previous = path.as_deref().map(read).unwrap_or_default();
        let software = skip.iter().any(|k| k == super::SOFTWARE)
            || (skip.is_empty() && previous.version == version && previous.working.is_some_and(|w| w.software));
        let mut skipped = skipped_backends(skip);
        if skip.is_empty() && previous.version == version {
            let exhausted = if software { previous.software_failed.clone() } else { skipped_backends(&previous.restart_failed) };
            if candidates().iter().any(|b| !exhausted.contains(b)) {
                skipped = exhausted;
            }
        }
        // OpenGL may have presented a frame as an in-process fallback even on Metal-only macOS.
        previous.working = previous.working.filter(|w| {
            candidates().contains(&w.backend) || (!cfg!(windows) && w.backend == Backend::Gl)
        });
        let choice = choose(candidates(), &previous, version, &skipped)?;
        if let Some(p) = &path
            && let Err(e) = write(p, &choice.record)
        {
            log::warn!("graphics: {}: {e}", p.display());
        }
        match choice.switched_from {
            Some(from) => log::warn!(
                "graphics: the last start with {} never showed a frame; trying {} (failed so far: {:?})",
                from.name(),
                choice.backend.name(),
                choice.record.failed
            ),
            None if choice.record.working.is_some_and(|w| w.backend == choice.backend) => {
                log::info!("graphics: {} (last working backend; set WGPU_BACKEND to choose another)", choice.backend.name())
            }
            None => log::info!("graphics: {} (set WGPU_BACKEND to choose another)", choice.backend.name()),
        }
        skipped.extend(&choice.record.failed);
        let instance = instance_backends(choice.backend, &skipped);
        Some(Fallback { backend: choice.backend, switched_from: choice.switched_from, instance, path, record: choice.record, software })
    }

    pub(super) fn allows_software(&self) -> bool {
        self.software
    }

    pub(super) fn failed_adapters(&self) -> impl Iterator<Item = &String> {
        self.record.restart_failed.iter().filter(|key| Backend::from_key(key).is_none())
    }

    /// The backends wgpu may use: the chosen one, with OpenGL as the in-process fallback when it
    /// has no adapter (unless OpenGL itself has failed). Not on Windows: some OpenGL drivers
    /// (AMD's) crash while the instance is created (#167), before any fallback could help, so
    /// there OpenGL is only ever tried as its own candidate.
    pub fn backends(&self) -> wgpu::Backends {
        self.instance
    }

    /// wgpu picked an adapter of `backend`: record that one, so a crash is blamed on the backend
    /// that is actually drawing.
    pub fn started_with(&mut self, backend: Backend) {
        if self.record.trying == Some(backend) {
            return;
        }
        self.backend = backend;
        self.record.trying = Some(backend);
        self.save();
    }

    /// The backend to start again with when no adapter of this start's backends could show the
    /// window: the next candidate not among them, not failed and not left out by a restart
    /// (`skipped`). `None` when there is none, so the restarts end.
    pub fn next_after(&self, skipped: &[Backend]) -> Option<Backend> {
        let tried = skipped.iter().fold(self.backends(), |set, b| set | b.bit());
        next_candidate(candidates(), tried, &self.record.failed)
    }

    /// The app exited normally, possibly before presenting a frame.
    pub fn finished(&mut self) {
        if self.record.trying.take().is_some() {
            self.save();
        }
    }

    pub(super) fn presented(&mut self) {
        if let Some(backend) = self.record.trying.take() {
            self.record.working = Some(Working { backend, software: self.software });
            self.record.failed.retain(|b| *b != backend);
            if self.software {
                self.record.software_failed.retain(|b| *b != backend);
            } else {
                self.record.restart_failed.retain(|key| key != backend.key());
            }
            self.save();
        }
    }

    /// Save the restart's new exclusions before the child reads the record.
    pub(super) fn caught(&mut self, added: impl Iterator<Item = String>, enabling_software: bool) -> Record {
        let previous = self.record.clone();
        self.record.trying = None;
        let exhausted = enabling_software.then(|| self.backend.key().to_owned());
        for key in added.chain(exhausted) {
            if let Some(backend) = Backend::from_key(&key).filter(|_| self.software) {
                if !self.record.software_failed.contains(&backend) {
                    self.record.software_failed.push(backend);
                }
            } else if !self.record.restart_failed.contains(&key) {
                self.record.restart_failed.push(key);
            }
        }
        self.save();
        previous
    }

    pub(super) fn restore(&mut self, previous: Record) {
        self.record = previous;
        self.save();
    }

    /// The status-bar line for a start that moved away from a backend that crashed.
    pub fn status_line(&self) -> Option<String> {
        let from = self.switched_from?;
        Some(format!(
            "Graphics: switched from {} to {} — the last start with {} never showed a frame (set WGPU_BACKEND to choose).",
            from.name(),
            self.backend.name(),
            from.name()
        ))
    }

    fn save(&self) {
        if let Some(p) = &self.path
            && let Err(e) = write(p, &self.record)
        {
            log::warn!("graphics: {}: {e}", p.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const V: &str = "0.5.0";
    const WIN: &[Backend] = &[Backend::Dx12, Backend::Gl, Backend::Vulkan];

    fn temp_path(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("lantern-design-gpu-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        d.join(FILE)
    }

    fn record(trying: Option<Backend>, failed: &[Backend]) -> Record {
        Record { version: V.into(), trying, failed: failed.to_vec(), ..Record::default() }
    }

    #[test]
    fn every_platform_has_candidates_without_duplicates() {
        let c = candidates();
        assert!(!c.is_empty());
        for (i, b) in c.iter().enumerate() {
            assert!(!c[..i].contains(b), "{b:?} twice in {c:?}");
        }
        if cfg!(windows) {
            assert_eq!(c, WIN, "DirectX 12 first (AMD's Vulkan driver faulted at the first present), Vulkan last (#806)");
        }
        if cfg!(target_os = "macos") {
            assert_eq!(c, &[Backend::Metal]);
        }
    }

    #[test]
    fn a_fresh_start_takes_the_first_candidate() {
        let c = choose(WIN, &Record::default(), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Dx12);
        assert_eq!(c.record, record(Some(Backend::Dx12), &[]));
        assert_eq!(c.switched_from, None);
        assert!(choose(&[], &Record::default(), V, &[]).is_none());
    }

    #[test]
    fn a_start_that_never_presented_moves_to_the_next_candidate() {
        let c = choose(WIN, &record(Some(Backend::Dx12), &[]), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Gl);
        assert_eq!(c.record, record(Some(Backend::Gl), &[Backend::Dx12]));
        assert_eq!(c.switched_from, Some(Backend::Dx12));

        let c = choose(WIN, &record(Some(Backend::Gl), &[Backend::Dx12]), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Vulkan);
        assert_eq!(c.record.failed, &[Backend::Dx12, Backend::Gl]);
        assert_eq!(c.switched_from, Some(Backend::Gl));
    }

    #[test]
    fn a_finished_start_keeps_the_failed_list_and_switches_silently() {
        // `trying` was cleared by a presented frame; the next start still avoids what failed.
        let c = choose(WIN, &record(None, &[Backend::Dx12]), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Gl);
        assert_eq!(c.record.failed, &[Backend::Dx12]);
        assert_eq!(c.switched_from, None);
        // The same backend failing again is listed once.
        let c = choose(WIN, &record(Some(Backend::Dx12), &[Backend::Dx12]), V, &[]).unwrap();
        assert_eq!(c.record.failed, &[Backend::Dx12]);
    }

    #[test]
    fn when_every_candidate_failed_the_list_starts_over() {
        let c = choose(WIN, &record(Some(Backend::Vulkan), &[Backend::Dx12, Backend::Gl]), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Dx12);
        assert_eq!(c.record.failed, &[]);
        assert_eq!(c.switched_from, Some(Backend::Vulkan));
    }

    #[test]
    fn another_version_or_platform_forgets_what_failed() {
        let old = Record { version: "0.4.0".into(), trying: Some(Backend::Dx12), failed: vec![Backend::Vulkan], ..Record::default() };
        let c = choose(WIN, &old, V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Dx12);
        assert_eq!(c.record, record(Some(Backend::Dx12), &[]));
        assert_eq!(c.switched_from, None);
        // A backend that is no candidate here (a record copied from another machine) is dropped.
        let c = choose(&[Backend::Vulkan, Backend::Gl], &record(None, &[Backend::Metal, Backend::Vulkan]), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Gl);
        assert_eq!(c.record.failed, &[Backend::Vulkan]);
    }

    /// The backend the previous start was still on stays in `failed` even where it is no
    /// candidate: on macOS Metal is the only candidate, but the instance loads OpenGL beside it,
    /// so a start OpenGL took down has to keep it out of the next one. Only the stored list is
    /// filtered to this platform's candidates — those entries came from another machine.
    #[test]
    fn the_backend_a_start_was_on_counts_as_failed_even_where_it_is_no_candidate() {
        const MAC: &[Backend] = &[Backend::Metal];
        let c = choose(MAC, &record(Some(Backend::Gl), &[]), V, &[]).unwrap();
        assert_eq!(c.backend, Backend::Metal);
        assert_eq!(c.record.failed, &[Backend::Gl], "OpenGL ran here, so it failed here");
        assert_eq!(c.switched_from, Some(Backend::Gl));
        assert!(!instance_backends(c.backend, &c.record.failed).contains(wgpu::Backends::GL));
        // Stored on another machine, never run here: dropped, and OpenGL may ride along again.
        let c = choose(MAC, &record(None, &[Backend::Gl]), V, &[]).unwrap();
        assert_eq!(c.record.failed, &[]);
    }

    /// A restart that found no adapter of DirectX 12 names the backend in its skip list: that start
    /// takes the next candidate, with or without a record, and the record doesn't keep it as failed
    /// (a later launch tries it again).
    #[test]
    fn backends_a_restart_left_out_are_not_chosen_or_recorded() {
        let skip: Vec<String> = ["Dx12:10de:2204", "Dx12", "Metal:Intel Iris Pro Graphics", "dx12", ""].map(String::from).to_vec();
        assert_eq!(skipped_backends(&skip), [Backend::Dx12]);
        // A backend's key is wgpu's name for it, the prefix of its adapters' keys.
        for w in [wgpu::Backend::Dx12, wgpu::Backend::Vulkan, wgpu::Backend::Metal, wgpu::Backend::Gl] {
            let b = Backend::of(w).expect("native backend");
            assert_eq!(b.key(), format!("{w:?}"));
            assert_eq!(Backend::from_key(b.key()), Some(b));
        }
        let c = choose(WIN, &Record::default(), V, &[Backend::Dx12]).unwrap();
        assert_eq!(c.backend, Backend::Gl);
        assert_eq!(c.record, record(Some(Backend::Gl), &[]));
        let c = choose(WIN, &record(None, &[Backend::Gl]), V, &[Backend::Dx12]).unwrap();
        assert_eq!(c.record, record(Some(Backend::Vulkan), &[Backend::Gl]));
        // Every candidate failed or left out: the record starts over, still without the left-out one.
        let c = choose(WIN, &record(Some(Backend::Vulkan), &[Backend::Gl]), V, &[Backend::Dx12]).unwrap();
        assert_eq!(c.record, record(Some(Backend::Gl), &[]));
        // A backend that is no candidate here is ignored.
        let c = choose(WIN, &Record::default(), V, &[Backend::Metal]).unwrap();
        assert_eq!(c.backend, Backend::Dx12);
    }

    /// When no adapter of a start's backends could show the window, the restart moves on to a
    /// backend not yet tried in this start (an in-process OpenGL fallback counts as tried), and
    /// the restarts end once none is left.
    #[test]
    fn the_next_backend_after_one_without_a_working_adapter() {
        let none = wgpu::Backends::empty();
        assert_eq!(next_candidate(WIN, wgpu::Backends::DX12, &[]), Some(Backend::Gl));
        assert_eq!(next_candidate(WIN, wgpu::Backends::DX12 | wgpu::Backends::GL, &[]), Some(Backend::Vulkan));
        assert_eq!(next_candidate(WIN, wgpu::Backends::DX12, &[Backend::Gl]), Some(Backend::Vulkan));
        assert_eq!(next_candidate(WIN, wgpu::Backends::all(), &[]), None);
        assert_eq!(next_candidate(WIN, none, &[Backend::Dx12, Backend::Gl, Backend::Vulkan]), None);
        // Linux: Vulkan with OpenGL beside it has tried both.
        assert_eq!(next_candidate(&[Backend::Vulkan, Backend::Gl], wgpu::Backends::VULKAN | wgpu::Backends::GL, &[]), None);
        assert_eq!(next_candidate(&[Backend::Metal], wgpu::Backends::METAL | wgpu::Backends::GL, &[]), None);

        let s = Fallback::begin_unforced(None, V, &[]).expect("candidates");
        let next = s.next_after(&[]);
        if cfg!(windows) {
            assert_eq!(next, Some(Backend::Gl));
            assert_eq!(s.next_after(&[Backend::Gl]), Some(Backend::Vulkan));
            assert_eq!(s.next_after(&[Backend::Gl, Backend::Vulkan]), None);
        } else {
            assert_eq!(next, None, "the first start already has OpenGL beside its backend");
        }
    }

    #[test]
    fn the_record_round_trips_and_garbage_reads_as_empty() {
        let path = temp_path("roundtrip");
        assert_eq!(read(&path), Record::default());
        let r = record(Some(Backend::Vulkan), &[Backend::Dx12]);
        write(&path, &r).expect("write");
        assert_eq!(read(&path), r);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("\"trying\": \"vulkan\"") && text.contains("\"dx12\""), "{text}");
        std::fs::write(&path, b"{not json").expect("garbage");
        assert_eq!(read(&path), Record::default());
        // Unknown fields and missing ones are tolerated.
        std::fs::write(&path, br#"{"failed":["gl"],"later":1}"#).expect("partial");
        assert_eq!(read(&path), Record { failed: vec![Backend::Gl], ..Record::default() });
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn a_start_records_its_backend_until_a_frame_is_presented() {
        let path = temp_path("startup");
        let mut s = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("candidates");
        let first = candidates()[0];
        assert_eq!(s.backend, first);
        assert_eq!(read(&path).trying, Some(first));
        assert!(s.backends().contains(first.bit()));
        // OpenGL is the in-process fallback, except on Windows where it is only its own candidate
        // (#167), and Windows never loads Vulkan drivers on its first try (#806).
        assert_eq!(s.backends().contains(wgpu::Backends::GL), !cfg!(windows) || first == Backend::Gl);
        if cfg!(windows) {
            assert_eq!(s.backends(), wgpu::Backends::DX12);
        }
        assert_eq!(s.status_line(), None);

        // wgpu actually picked OpenGL (the chosen backend had no adapter): blame that one.
        s.started_with(Backend::Gl);
        assert_eq!(read(&path).trying, Some(Backend::Gl));
        // A restart takes the entry and puts it back when starting again failed.
        let previous = s.caught(["Gl".to_string()].into_iter(), false);
        assert_eq!(previous.trying, Some(Backend::Gl));
        assert_eq!(read(&path).trying, None);
        assert_eq!(read(&path).restart_failed, ["Gl"]);
        s.restore(previous);
        assert_eq!(read(&path).trying, Some(Backend::Gl));
        s.finished();
        assert_eq!(read(&path), record(None, &[]));
        s.finished();
        assert_eq!(read(&path), record(None, &[]));

        // The next start after one that never presented: switches, says so, and leaves OpenGL
        // out of the set once it failed.
        write(&path, &record(Some(Backend::Gl), &[])).expect("write");
        let s = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("candidates");
        // This synthetic prior start records OpenGL even on Metal-only macOS.
        // Switching depends on the chosen backend, not the candidate count.
        if s.backend != Backend::Gl {
            assert_eq!(s.switched_from, Some(Backend::Gl));
            let line = s.status_line().expect("status");
            assert!(line.contains("OpenGL") && line.contains(s.backend.name()) && line.contains("WGPU_BACKEND"), "{line}");
            assert!(!s.backends().contains(wgpu::Backends::GL));
        } else {
            assert_eq!(s.switched_from, None);
        }
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn second_launch_starts_at_the_recorded_working_backend() {
        let path = temp_path("last-working");
        let first = candidates()[0];
        let mut start = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("first start");
        let adapter = format!("{}:1234:5678", first.key());
        let mut skip = vec![adapter.clone()];
        if cfg!(windows) {
            skip.push(first.key().to_owned());
        }
        // OpenGL is the next Windows candidate or an in-process fallback elsewhere.
        let backend = Backend::Gl;
        start.caught(skip.iter().cloned(), false);
        let mut restarted = Fallback::begin_unforced(Some(path.clone()), V, &skip).expect("restart");
        assert!(restarted.backends().contains(backend.bit()));
        restarted.started_with(backend);
        restarted.presented();

        let saved = read(&path);
        assert_eq!(saved.trying, None);
        assert_eq!(saved.restart_failed, skip);
        assert_eq!(saved.working, Some(Working { backend, software: false }));
        assert_eq!(choose(candidates(), &saved, V, &[]).expect("launch plan").backend, backend);
        let second = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("second launch");
        assert_eq!(second.backend, backend);
        assert_eq!(second.failed_adapters().next(), Some(&adapter));
        let updated = Fallback::begin_unforced(Some(path.clone()), "next", &[]).expect("updated launch");
        assert_eq!(updated.backend, first);
        assert_eq!(updated.failed_adapters().next(), None);
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn second_launch_remembers_when_the_backend_only_worked_with_software_allowed() {
        let path = temp_path("software");
        let mut start = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("hardware start");
        start.caught(std::iter::empty(), true);
        let mut software = Fallback::begin_unforced(Some(path.clone()), V, &[super::super::SOFTWARE.to_owned()]).expect("software restart");
        assert_eq!(software.backend, start.backend);
        software.presented();
        let second = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("second launch");
        assert_eq!(second.backend, start.backend);
        assert!(second.allows_software());
        assert_eq!(read(&path).restart_failed, [start.backend.key()]);
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    /// A window closed before its first frame (#2116): the app was created slowly or not at all,
    /// so neither a frame nor `on_exit` cleared the record, but eframe ended cleanly. No driver
    /// fault took that start down, so the next start keeps the backend.
    #[test]
    fn a_start_that_ends_cleanly_before_its_first_frame_does_not_fail_its_backend() {
        let path = temp_path("clean-end");
        let fallback = Fallback::begin_unforced(Some(path.clone()), V, &[]).expect("candidates");
        let first = fallback.backend;
        assert_eq!(read(&path).trying, Some(first));
        let startup = super::super::Startup::new(Some(fallback), Vec::new());
        assert_eq!(super::super::finish(Ok(Ok(())), &startup), Ok(()));
        assert_eq!(read(&path).trying, None, "a clean end leaves no backend being tried");
        let c = choose(candidates(), &read(&path), V, &[]).expect("candidates");
        assert_eq!((c.backend, c.record.failed, c.switched_from), (first, Vec::new(), None));
        let _ = std::fs::remove_dir_all(path.parent().expect("dir"));
    }

    #[test]
    fn without_a_path_nothing_is_written_and_a_bad_path_is_not_fatal() {
        let mut s = Fallback::begin_unforced(None, V, &[]).expect("candidates");
        s.started_with(Backend::Gl);
        s.finished();
        // A file where the directory should be: every write fails, nothing panics.
        let blocked = temp_path("blocked");
        let dir = blocked.parent().expect("dir");
        std::fs::create_dir_all(dir.parent().expect("tmp")).expect("tmp");
        std::fs::write(dir, "a file where the directory should be").expect("block");
        let mut s = Fallback::begin_unforced(Some(blocked.clone()), V, &[]).expect("candidates");
        s.started_with(Backend::Gl);
        s.finished();
        let _ = std::fs::remove_file(dir);
    }
}
