use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecursiveMode, Watcher};

use crate::compiler::{
    BibMode, BuildOptions, BuildReport, DraftPrepass, Engine, InputsChanged, Runner, build,
    build_dependency_paths, current_source_dependency_paths,
};
use crate::lint::{Diagnostic, LintConfig, format_diagnostic, has_errors, lint_paths};
use crate::report::{self, BuildKind, JsonBuildReport, JsonLintReport, WatchEvent};

#[path = "watch_events.rs"]
mod events;
use events::EventReceiver;

#[derive(Debug, Clone)]
pub struct WatchOptions {
    pub main: PathBuf,
    pub root: PathBuf,
    pub build_options: BuildOptions,
    pub final_build_options: Option<BuildOptions>,
    pub final_after_idle: Option<Duration>,
    pub lint_config: LintConfig,
    pub lint: bool,
    pub fail_on_warnings: bool,
    /// Also describe progress as JSON lines on stdout.
    pub report_json: bool,
}

impl WatchOptions {
    fn emit(&self, event: &WatchEvent<'_>) {
        if self.report_json && report::emit(event).is_err() {
            // The editor or script that asked for events is gone. No build runs
            // while an event is written, so nothing is left half finished.
            eprintln!("event reader closed; watch stopped");
            std::process::exit(0);
        }
    }

    fn emit_lint(&self, ok: bool, diagnostics: &[Diagnostic], error: Option<String>) {
        if self.report_json {
            self.emit(&WatchEvent::LintFinished {
                ok,
                error,
                lint: JsonLintReport::from(diagnostics),
            });
        }
    }
}

pub fn watch(options: WatchOptions) -> Result<()> {
    crate::process_runner::initialize_watch_cancellation()
        .context("failed to initialize watch cancellation")?;
    let ignored_out_dir = absolute_output_dir(&options.build_options.out_dir)?;
    let (tx, rx) = events::channel(ignored_out_dir.clone());
    let mut watcher = notify::recommended_watcher(move |result| {
        tx.send(result);
    })
    .context("failed to create filesystem watcher")?;
    watcher
        .watch(&options.root, RecursiveMode::Recursive)
        .with_context(|| format!("failed to watch {}", options.root.display()))?;

    let mut filter = WatchFilter {
        root: canonical_for_watch(&options.root).unwrap_or_else(|| options.root.clone()),
        ignored_out_dir,
        dependency_paths: HashSet::new(),
        watched_dependency_dirs: HashSet::new(),
    };
    let mut hot_preview = HotPreviewState::new(&options);
    eprintln!("watching {}", options.root.display());
    options.emit(&WatchEvent::Watching {
        main: &options.main,
        root: &options.root,
    });
    let mut lint_state = WatchLintState::default();
    let initial_build_ok = run_once(
        &options,
        LintScope::Full(Vec::new()),
        "rebuild",
        None,
        &mut lint_state,
    );
    refresh_dependency_filter(&options, &mut filter, &mut watcher);
    if let Some(hot_preview) = &mut hot_preview {
        hot_preview.synchronize_paths(filter.dependency_paths.iter());
        if initial_build_ok {
            hot_preview.prewarm(&options);
        }
    }

    let mut pending_event = None;
    if initial_build_ok
        && let (Some(final_build_options), Some(final_after_idle)) =
            (&options.final_build_options, options.final_after_idle)
    {
        match wait_for_relevant_event(&rx, final_after_idle, &filter) {
            WaitForEvent::Idle => {
                eprintln!("--- tekai final rebuild {} ---", wall_clock());
                run_build_once(&options, final_build_options, "final rebuild");
                refresh_dependency_filter(&options, &mut filter, &mut watcher);
            }
            WaitForEvent::Event(event) => pending_event = Some(event),
            WaitForEvent::Closed => return Ok(()),
        }
    }

    loop {
        let event = if let Some(event) = pending_event.take() {
            event
        } else {
            rx.recv().context("watch channel closed")??
        };
        let Some(paths) = relevant_event_paths(&event, &filter) else {
            continue;
        };
        let (quiet_duration, max_duration) = debounce_durations(hot_preview.is_some());
        let paths = debounced_relevant_paths(&rx, quiet_duration, max_duration, &filter, paths);
        let build_ok = run_once(
            &options,
            if paths.contains(&filter.root) {
                LintScope::Full(paths)
            } else {
                LintScope::Changed(paths)
            },
            "rebuild",
            hot_preview.as_mut(),
            &mut lint_state,
        );
        refresh_dependency_filter(&options, &mut filter, &mut watcher);
        if let Some(hot_preview) = &mut hot_preview {
            hot_preview.synchronize_paths(filter.dependency_paths.iter());
        }
        if build_ok
            && let (Some(final_build_options), Some(final_after_idle)) =
                (&options.final_build_options, options.final_after_idle)
        {
            match wait_for_relevant_event(&rx, final_after_idle, &filter) {
                WaitForEvent::Idle => {
                    eprintln!("--- tekai final rebuild {} ---", wall_clock());
                    run_build_once(&options, final_build_options, "final rebuild");
                    refresh_dependency_filter(&options, &mut filter, &mut watcher);
                }
                WaitForEvent::Event(event) => pending_event = Some(event),
                WaitForEvent::Closed => break,
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum LintScope {
    Full(Vec<PathBuf>),
    Changed(Vec<PathBuf>),
}

#[derive(Default)]
struct WatchLintState {
    retry_paths: Option<Vec<PathBuf>>,
    source_paths: HashSet<PathBuf>,
}

impl WatchLintState {
    fn current_sources(options: &WatchOptions) -> Option<HashSet<PathBuf>> {
        Some(
            current_source_dependency_paths(&options.main)
                .ok()?
                .iter()
                .filter_map(|path| canonical_for_watch(path))
                .collect(),
        )
    }

    fn check(&mut self, options: &WatchOptions, scope: &LintScope) -> bool {
        if !options.lint {
            self.retry_paths = None;
            self.source_paths.clear();
            return true;
        }
        // Reconcile only on full scans/recovery, not every healthy body edit.
        // Old build-state inputs cannot establish current source membership:
        // they remain stale precisely while a lint failure prevents rebuilding.
        let reconciled = self.retry_paths.is_some() || matches!(scope, LintScope::Full(_));
        let mut current_sources = reconciled.then(|| Self::current_sources(options)).flatten();
        // A changed-file success cannot clear errors in an unchanged file.
        // Stay on full scans after any diagnostic or IO failure until clean.
        let mut targets = lint_targets(options, scope);
        if self.retry_paths.is_some() {
            targets.push(options.root.clone());
        }
        // Watched dependencies may live outside the project root. Keep
        // failed external paths in the retry scan until clean, removed from
        // the discovered source graph, or deleted.
        targets.extend(
            self.retry_paths
                .iter()
                .flatten()
                .filter(|path| path.try_exists().unwrap_or(true))
                .cloned(),
        );
        if let Some(current) = &current_sources {
            let root = canonical_for_watch(&options.root);
            targets.retain(|path| {
                root.as_ref().is_some_and(|root| path.starts_with(root))
                    || !self.source_paths.contains(path)
                    || current.contains(path)
            });
        }
        targets.sort();
        targets.dedup();
        let result = if targets.is_empty() {
            Ok(Vec::new())
        } else {
            lint_paths(&targets, &options.lint_config)
        };
        self.retry_paths = Some(targets);
        let clean = match result {
            Ok(diagnostics) => {
                for diagnostic in &diagnostics {
                    eprintln!("{}", format_diagnostic(diagnostic));
                }
                let blocked = has_errors(&diagnostics)
                    || (options.fail_on_warnings && !diagnostics.is_empty());
                options.emit_lint(!blocked, &diagnostics, None);
                if blocked {
                    eprintln!("lint failed; build skipped");
                    false
                } else {
                    self.retry_paths = None;
                    true
                }
            }
            Err(error) => {
                eprintln!("lint failed: {error:#}");
                options.emit_lint(false, &[], Some(format!("{error:#}")));
                false
            }
        };
        if !clean && !reconciled {
            current_sources = Self::current_sources(options);
        }
        if let Some(current) = current_sources {
            if clean {
                self.source_paths = current;
            } else {
                // Remember previously discovered sources throughout recovery so
                // stale/coalesced events cannot reintroduce a removed input.
                // Recorder-only dependencies remain conservative retry targets.
                self.source_paths.extend(current);
            }
        }
        clean
    }
}

fn run_once(
    options: &WatchOptions,
    lint_scope: LintScope,
    label: &str,
    hot_preview: Option<&mut HotPreviewState>,
    lint_state: &mut WatchLintState,
) -> bool {
    eprintln!("--- tekai {label} {} ---", wall_clock());
    if !lint_state.check(options, &lint_scope) {
        return false;
    }
    if let (Some(hot_preview), LintScope::Changed(paths)) = (hot_preview, &lint_scope) {
        match hot_preview.run(options, paths, label) {
            HotPreviewOutcome::Built(ok) => return ok,
            HotPreviewOutcome::NotApplicable => {}
            HotPreviewOutcome::Failed(error) => {
                eprintln!(
                    "warning: hot preview unavailable: {error:#}; falling back to full preview"
                )
            }
        }
    }
    run_build_once(options, &options.build_options, label)
}

fn run_build_once(options: &WatchOptions, build_options: &BuildOptions, label: &str) -> bool {
    let kind = if build_options.fast || build_options.once {
        BuildKind::Preview
    } else {
        BuildKind::Exact
    };
    run_build(options, build_options, label, kind)
}

/// Saving again while TeX runs is normal in a live session. That result is
/// superseded, not wrong, so build the newer sources without waiting for an
/// event. Other files can change a watched directory without sending one, and
/// the bound keeps an unusable clock or filesystem from looping forever.
const MAX_SUPERSEDED_BUILDS: usize = 3;

fn run_build(
    options: &WatchOptions,
    build_options: &BuildOptions,
    label: &str,
    kind: BuildKind,
) -> bool {
    let mut superseded_builds = 0;
    loop {
        options.emit(&WatchEvent::BuildStarted { kind });
        let error = match build(build_options) {
            Ok(report) => {
                print_build(&report);
                options.emit(&WatchEvent::BuildFinished {
                    kind,
                    ok: true,
                    superseded: false,
                    error: None,
                    report: Some(JsonBuildReport::from(&report)),
                });
                return true;
            }
            Err(error) => error,
        };
        let superseded =
            error.is::<InputsChanged>() && superseded_builds + 1 < MAX_SUPERSEDED_BUILDS;
        options.emit(&WatchEvent::BuildFinished {
            kind,
            ok: false,
            superseded,
            error: Some(format!("{error:#}")),
            report: None,
        });
        if !superseded {
            eprintln!("{label} failed: {error:#}");
            return false;
        }
        superseded_builds += 1;
        eprintln!("{label} superseded by a newer change, rebuilding");
    }
}

fn print_build(report: &BuildReport) {
    if let Some(pdf) = &report.pdf_path {
        if report.skipped {
            eprintln!(
                "cached {} in {:.2?} (inputs unchanged)",
                pdf.display(),
                report.elapsed
            );
        } else if report.tex_runs == 0 {
            eprintln!("built {} in {:.2?}", pdf.display(), report.elapsed);
        } else {
            eprintln!(
                "built {} in {:.2?} ({} TeX run{}, {} bibliography run{}, {} index run{}, {} external run{})",
                pdf.display(),
                report.elapsed,
                report.tex_runs,
                if report.tex_runs == 1 { "" } else { "s" },
                report.bibliography_runs,
                if report.bibliography_runs == 1 {
                    ""
                } else {
                    "s"
                },
                report.index_runs,
                if report.index_runs == 1 { "" } else { "s" },
                report.external_runs,
                if report.external_runs == 1 { "" } else { "s" }
            );
        }
    } else {
        eprintln!("build finished in {:.2?}", report.elapsed);
    }
}

fn debounce_durations(hot_preview: bool) -> (Duration, Duration) {
    if hot_preview {
        (Duration::from_millis(12), Duration::from_millis(100))
    } else {
        // One save settles within a few milliseconds. A longer burst, such as a
        // branch switch, keeps extending this and any overlap is rebuilt.
        (Duration::from_millis(40), Duration::from_millis(1_000))
    }
}

fn lint_targets(options: &WatchOptions, lint_scope: &LintScope) -> Vec<PathBuf> {
    let (mut targets, paths) = match lint_scope {
        LintScope::Full(paths) => (vec![options.root.clone()], paths),
        LintScope::Changed(paths) => (Vec::new(), paths),
    };
    // A full-root event may be coalesced with changes outside the root. Keep
    // those explicit paths rather than discarding them during the rescan.
    targets.extend(
        paths
            .iter()
            .filter(|path| has_lint_extension(path))
            .filter(|path| path.try_exists().unwrap_or(true))
            .filter_map(|path| canonical_for_watch(path)),
    );
    targets
}

fn debounced_relevant_paths(
    rx: &impl EventReceiver,
    quiet_duration: Duration,
    max_duration: Duration,
    filter: &WatchFilter,
    initial_paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    let start = Instant::now();
    let mut quiet_started = start;
    let mut paths = initial_paths.into_iter().collect::<HashSet<_>>();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= max_duration || quiet_started.elapsed() >= quiet_duration {
            break;
        }
        let quiet_remaining = quiet_duration.saturating_sub(quiet_started.elapsed());
        let max_remaining = max_duration.saturating_sub(elapsed);
        let timeout = quiet_remaining
            .min(max_remaining)
            .min(Duration::from_millis(40));
        match rx.recv_timeout(timeout) {
            Ok(Ok(event)) => {
                if let Some(event_paths) = relevant_event_paths(&event, filter) {
                    paths.extend(event_paths);
                    if paths.len() > events::MAX_PATHS
                        || paths.contains(&filter.root)
                        || paths
                            .iter()
                            .map(|path| path.as_os_str().len() + 64)
                            .sum::<usize>()
                            > events::MAX_PATH_BYTES
                    {
                        // A structural marker forces normal build/lint fallback.
                        paths = HashSet::from([filter.root.clone()]);
                    }
                    quiet_started = Instant::now();
                }
            }
            Ok(Err(error)) => eprintln!("warning: watch event failed: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let mut paths = paths.into_iter().collect::<Vec<_>>();
    paths.sort();
    paths
}

#[derive(Debug)]
enum WaitForEvent {
    Idle,
    Event(Event),
    Closed,
}

fn wait_for_relevant_event(
    rx: &impl EventReceiver,
    idle_duration: Duration,
    filter: &WatchFilter,
) -> WaitForEvent {
    let start = Instant::now();
    loop {
        let remaining = idle_duration.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return WaitForEvent::Idle;
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(40))) {
            Ok(Ok(event)) => {
                if relevant_event_paths(&event, filter).is_some() {
                    return WaitForEvent::Event(event);
                }
            }
            Ok(Err(error)) => eprintln!("warning: watch event failed: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if start.elapsed() >= idle_duration {
                    return WaitForEvent::Idle;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return WaitForEvent::Closed,
        }
    }
}

const HOT_PREVIEW_DIR: &str = ".tekai-hmr";
const HOT_PREVIEW_WARM_DIR: &str = ".tekai-hmr-warm";
const HOT_PREVIEW_CONTEXT_BYTES: usize = 900;
const HOT_PREVIEW_MAX_SNIPPET_BYTES: usize = 2_400;
const HOT_PREVIEW_MAX_INLINE_BYTES: u64 = 128 * 1024;
const HOT_PREVIEW_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const HOT_PREVIEW_SNAPSHOT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const HOT_PREVIEW_SNAPSHOT_FILES: usize = 256;

#[derive(Debug)]
enum HotPreviewOutcome {
    Built(bool),
    NotApplicable,
    Failed(anyhow::Error),
}

#[derive(Debug)]
struct HotPreviewState {
    snapshots: HashMap<PathBuf, SourceSnapshot>,
    #[cfg(test)]
    snapshot_reads: usize,
    static_document: Option<HotPreviewStaticDocument>,
    warmed: bool,
}

#[derive(Debug)]
struct SourceSnapshot {
    source: String,
    stamp: Option<SnapshotStamp>,
}

impl SourceSnapshot {
    fn cost(&self, path: &PathBuf) -> usize {
        self.source.capacity() + path.capacity() + std::mem::size_of::<Self>() + 128
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SnapshotStamp {
    len: u64,
    modified: std::time::SystemTime,
    identity: tekai_engine::file_identity::ChangeIdentity,
}

impl SnapshotStamp {
    fn from_metadata(metadata: &fs::Metadata) -> Option<Self> {
        metadata.is_file().then_some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok()?,
            identity: tekai_engine::file_identity::change_identity(metadata)?,
        })
    }
}

#[derive(Debug)]
struct HotPreviewStaticDocument {
    main: PathBuf,
    out_dir: PathBuf,
    hmr_dir: PathBuf,
    preamble: String,
}

#[derive(Debug)]
struct HotPreviewDocument {
    build_options: BuildOptions,
    warm_out_dir: PathBuf,
}

#[derive(Debug)]
struct HotPreviewTarget {
    path: PathBuf,
    source: String,
    edit_offset: usize,
}

impl HotPreviewState {
    fn new(options: &WatchOptions) -> Option<Self> {
        let preview_like = options.build_options.fast
            && options.build_options.once
            && options.build_options.precompile_preamble
            && options.build_options.runner == Runner::Direct;
        preview_like.then(|| Self {
            snapshots: HashMap::new(),
            #[cfg(test)]
            snapshot_reads: 0,
            static_document: None,
            warmed: false,
        })
    }

    fn remember_paths<'a>(&mut self, paths: impl Iterator<Item = &'a PathBuf>) {
        for path in paths {
            if !has_tex_source_extension(path) {
                continue;
            }
            let Some(canonical) = canonical_for_watch(path) else {
                continue;
            };
            let metadata = fs::metadata(&canonical).ok();
            let stamp = metadata.as_ref().and_then(SnapshotStamp::from_metadata);
            if stamp.is_some()
                && self
                    .snapshots
                    .get(&canonical)
                    .is_some_and(|old| old.stamp == stamp)
            {
                continue;
            }
            self.snapshots.remove(&canonical);
            let Ok(mut file) = fs::File::open(&canonical) else {
                continue;
            };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            let stamp = SnapshotStamp::from_metadata(&metadata);
            if metadata.len() > HOT_PREVIEW_SNAPSHOT_FILE_BYTES {
                continue;
            }
            let mut source = String::new();
            #[cfg(test)]
            {
                self.snapshot_reads += 1;
            }
            if file
                .by_ref()
                .take(HOT_PREVIEW_SNAPSHOT_FILE_BYTES + 1)
                .read_to_string(&mut source)
                .is_err()
                || source.len() as u64 > HOT_PREVIEW_SNAPSHOT_FILE_BYTES
            {
                continue;
            }
            // Do not associate mixed bytes with a stable metadata receipt.
            let after = file
                .metadata()
                .ok()
                .as_ref()
                .and_then(SnapshotStamp::from_metadata);
            if stamp != after {
                continue;
            }
            let snapshot = SourceSnapshot { source, stamp };
            let cost = snapshot.cost(&canonical);
            if cost > HOT_PREVIEW_SNAPSHOT_BYTES {
                continue;
            }
            while self.snapshots.len() >= HOT_PREVIEW_SNAPSHOT_FILES
                || self.snapshot_bytes() + cost > HOT_PREVIEW_SNAPSHOT_BYTES
            {
                let Some(largest) = self
                    .snapshots
                    .iter()
                    .max_by_key(|(path, snapshot)| snapshot.cost(path))
                    .map(|(path, _)| path.clone())
                else {
                    break;
                };
                self.snapshots.remove(&largest);
            }
            self.snapshots.insert(canonical, snapshot);
        }
    }

    fn snapshot_bytes(&self) -> usize {
        self.snapshots
            .iter()
            .map(|(path, snapshot)| snapshot.cost(path))
            .sum()
    }

    fn synchronize_paths<'a>(&mut self, paths: impl Iterator<Item = &'a PathBuf>) {
        let mut active = paths
            .filter(|path| has_tex_source_extension(path))
            .filter_map(|path| canonical_for_watch(path))
            .collect::<Vec<_>>();
        active.sort();
        active.dedup();
        self.snapshots
            .retain(|path, _| active.binary_search(path).is_ok());
        self.remember_paths(active.iter());
    }

    fn prewarm(&mut self, options: &WatchOptions) {
        if self.warmed {
            return;
        }
        let document = match self.prepare_document(options, &[]) {
            Ok(Some(document)) => document,
            Ok(None) => return,
            Err(error) => {
                eprintln!("warning: hot preview prewarm skipped: {error:#}");
                return;
            }
        };
        let mut warm_options = document.build_options;
        warm_options.out_dir = document.warm_out_dir;
        warm_options.quiet = true;
        if run_build(
            options,
            &warm_options,
            "hot preview prewarm",
            BuildKind::Prewarm,
        ) {
            self.warmed = true;
        }
    }

    fn run(
        &mut self,
        options: &WatchOptions,
        changed_paths: &[PathBuf],
        _label: &str,
    ) -> HotPreviewOutcome {
        let document = match self.prepare_document(options, changed_paths) {
            Ok(Some(document)) => document,
            Ok(None) => {
                self.static_document = None;
                return HotPreviewOutcome::NotApplicable;
            }
            Err(error) => {
                self.static_document = None;
                return HotPreviewOutcome::Failed(error);
            }
        };
        let ok = run_build(
            options,
            &document.build_options,
            "hot preview",
            BuildKind::Fragment,
        );
        self.remember_paths(changed_paths.iter());
        if ok {
            self.warmed = true;
            HotPreviewOutcome::Built(true)
        } else {
            self.static_document = None;
            HotPreviewOutcome::NotApplicable
        }
    }

    fn prepare_document(
        &mut self,
        options: &WatchOptions,
        changed_paths: &[PathBuf],
    ) -> Result<Option<HotPreviewDocument>> {
        let main = canonical_for_watch(&options.build_options.main)
            .unwrap_or_else(|| options.build_options.main.clone());
        let doc_dir = main
            .parent()
            .context("root TeX file has no parent directory")?
            .to_path_buf();
        let out_dir = absolute_output_dir(&options.build_options.out_dir)?;
        let Some(target) = self.select_target(&main, &out_dir, changed_paths)? else {
            return Ok(None);
        };
        let Some(snippet) = hot_preview_snippet(&main, &target)? else {
            return Ok(None);
        };

        let static_document_matches = self
            .static_document
            .as_ref()
            .is_some_and(|document| document.main == main && document.out_dir == out_dir);
        if !static_document_matches {
            let root_source_storage = if target.path == main {
                None
            } else {
                Some(fs::read_to_string(&main).with_context(|| {
                    format!("failed to read root TeX source {}", main.display())
                })?)
            };
            let root_source = root_source_storage.as_deref().unwrap_or(&target.source);
            let Some(mut preamble) = hot_preview_preamble(&doc_dir, root_source)? else {
                return Ok(None);
            };
            preamble.push_str(&hot_preview_definition_inputs(&doc_dir, root_source)?);
            preamble.push_str(&hot_preview_graphicspath(&doc_dir)?);

            let hmr_dir = out_dir.join(HOT_PREVIEW_DIR);
            fs::create_dir_all(&hmr_dir).with_context(|| {
                format!(
                    "failed to create hot preview directory {}",
                    hmr_dir.display()
                )
            })?;
            copy_hot_preview_local_support(&doc_dir, &hmr_dir)?;
            self.static_document = Some(HotPreviewStaticDocument {
                main: main.clone(),
                out_dir: out_dir.clone(),
                hmr_dir,
                preamble,
            });
        }
        let static_document = self
            .static_document
            .as_ref()
            .context("hot preview static document was not prepared")?;

        let hmr_main = static_document.hmr_dir.join("main.tex");
        let source = assemble_hot_preview_source(&static_document.preamble, &snippet, &target.path);
        write_if_changed(&hmr_main, source.as_bytes()).with_context(|| {
            format!("failed to write hot preview source {}", hmr_main.display())
        })?;

        let mut build_options = options.build_options.clone();
        build_options.main = hmr_main;
        build_options.job_name = Some(hot_preview_job_name(&options.build_options));
        // The CLI embeds this engine. Do not require a standalone sibling that
        // may only exist in a development checkout, not a single-binary install.
        build_options.engine = Engine::PdfLatex;
        build_options.runner = Runner::Direct;
        build_options.bib_mode = BibMode::None;
        build_options.draft_prepass = DraftPrepass::Never;
        build_options.out_dir = out_dir.clone();
        build_options.fast = true;
        build_options.once = true;
        build_options.max_runs = 1;
        build_options.force = true;
        build_options.precompile_preamble = true;
        build_options.synctex = false;
        build_options.print_command = false;

        Ok(Some(HotPreviewDocument {
            build_options,
            warm_out_dir: out_dir.join(HOT_PREVIEW_WARM_DIR),
        }))
    }

    fn select_target(
        &mut self,
        main: &Path,
        out_dir: &Path,
        changed_paths: &[PathBuf],
    ) -> Result<Option<HotPreviewTarget>> {
        let canonical_paths = changed_paths
            .iter()
            .filter_map(|path| canonical_for_watch(path))
            .collect::<Vec<_>>();
        if canonical_paths
            .iter()
            .any(|path| !hot_preview_can_slice_path(path, main, out_dir))
        {
            return Ok(None);
        }
        if let Some(canonical) = canonical_paths.into_iter().next() {
            let source = fs::read_to_string(&canonical).with_context(|| {
                format!("failed to read changed TeX source {}", canonical.display())
            })?;
            let edit_offset = match self.snapshots.get(&canonical) {
                // Duplicate notifications need the normal build/cache path, not an EOF snippet.
                Some(previous) if previous.source == source => return Ok(None),
                Some(previous) => first_diff_offset(&previous.source, &source),
                None => default_hot_preview_offset(&canonical, main, &source),
            };
            return Ok(Some(HotPreviewTarget {
                path: canonical,
                source,
                edit_offset,
            }));
        }

        if !changed_paths.is_empty() {
            return Ok(None);
        }

        let source = fs::read_to_string(main)
            .with_context(|| format!("failed to read root TeX source {}", main.display()))?;
        Ok(Some(HotPreviewTarget {
            path: main.to_path_buf(),
            edit_offset: default_hot_preview_offset(main, main, &source),
            source,
        }))
    }
}

fn hot_preview_can_slice_path(path: &Path, main: &Path, out_dir: &Path) -> bool {
    has_tex_source_extension(path)
        && !is_under_output_dir(path, out_dir)
        && path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| !name.starts_with('.'))
        && (path == main || !looks_like_structural_tex_file(path))
}

fn has_tex_source_extension(path: &Path) -> bool {
    extension_is_any(path, &["tex", "ltx"])
}

fn looks_like_structural_tex_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return true;
    };
    let lower = name.to_ascii_lowercase();
    lower.contains("command")
        || lower.contains("macro")
        || lower.contains("preamble")
        || lower.contains("header")
        || lower == "main.tex"
}

fn hot_preview_job_name(options: &BuildOptions) -> String {
    options.job_name.clone().unwrap_or_else(|| {
        options
            .main
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or("main")
            .to_string()
    })
}

fn hot_preview_preamble(doc_dir: &Path, root_source: &str) -> Result<Option<String>> {
    let Some(begin) = root_source.find("\\begin{document}") else {
        return Ok(None);
    };
    let mut preamble = root_source[..begin].to_string();
    for command in [
        "title",
        "author",
        "date",
        "thanks",
        "icmltitle",
        "icmlauthors",
        "icmlaffiliations",
        "icmlabstract",
        "icmlrunningtitle",
        "icmlpdfinfo",
        "sectionheaderline",
    ] {
        preamble = strip_latex_command_blocks(&preamble, command);
    }
    inline_hot_preview_inputs(doc_dir, &preamble, 0)
        .map(Some)
        .with_context(|| "failed to inline hot preview preamble inputs")
}

fn hot_preview_definition_inputs(doc_dir: &Path, root_source: &str) -> Result<String> {
    let Some(begin) = root_source.find("\\begin{document}") else {
        return Ok(String::new());
    };
    let body = &root_source[begin + "\\begin{document}".len()..];
    let scan_limit = floor_char_boundary(body, 8_192);
    let mut definitions = String::new();
    let mut offset = 0;
    while let Some((input_start, input_end, name)) = next_input_command(&body[..scan_limit], offset)
    {
        offset = input_end;
        let Some(path) = resolve_hot_preview_input(doc_dir, &name) else {
            continue;
        };
        if !definition_like_tex_file(&path)? {
            continue;
        }
        let source = fs::read_to_string(&path)
            .with_context(|| format!("failed to read definition input {}", path.display()))?;
        definitions.push_str("\n% begin hot-preview definition input ");
        definitions.push_str(&name);
        definitions.push('\n');
        definitions.push_str(&source);
        definitions.push_str("\n% end hot-preview definition input\n");
        if input_start > scan_limit {
            break;
        }
    }
    Ok(definitions)
}

fn hot_preview_graphicspath(doc_dir: &Path) -> Result<String> {
    let mut paths = vec![doc_dir.to_path_buf()];
    for name in ["figures", "figure", "images", "img", "toy_figures"] {
        let path = doc_dir.join(name);
        if path.is_dir() {
            paths.push(path);
        }
    }
    let mut source = String::from("\n\\makeatletter\n\\@ifpackageloaded{graphicx}{\\graphicspath{");
    for path in paths {
        source.push('{');
        source.push_str(&escape_tex_path(&path)?);
        source.push_str("/}");
    }
    source.push_str("}}{}\n\\makeatother\n");
    Ok(source)
}

fn hot_preview_snippet(main: &Path, target: &HotPreviewTarget) -> Result<Option<String>> {
    let (body, body_offset) = if target.path == main {
        let Some(begin) = target.source.find("\\begin{document}") else {
            return Ok(None);
        };
        if target.edit_offset < begin {
            return Ok(None);
        }
        let start = begin + "\\begin{document}".len();
        let end = target
            .source
            .find("\\end{document}")
            .unwrap_or(target.source.len());
        (&target.source[start..end], start)
    } else {
        (target.source.as_str(), 0)
    };
    let relative_offset = target
        .edit_offset
        .saturating_sub(body_offset)
        .min(body.len());
    let (start, end) = hot_preview_window(body, relative_offset);
    let mut snippet = body[start..end].to_string();
    for environment in [
        "figure",
        "figure*",
        "table",
        "table*",
        "tikzpicture",
        "algorithm",
        "algorithmic",
        "lstlisting",
        "minted",
    ] {
        snippet = strip_latex_environment(&snippet, environment);
    }
    for command in ["bibliography", "bibliographystyle", "addbibresource"] {
        snippet = strip_latex_command_blocks(&snippet, command);
    }
    snippet = strip_latex_command_blocks(&snippet, "maketitle");
    snippet = strip_latex_command_blocks(&snippet, "icmlmaketitle");
    snippet = strip_input_commands(&snippet);
    snippet = trim_unbalanced_latex_environments(&snippet).to_string();
    if snippet.trim().is_empty() {
        snippet = "\\noindent Live preview source changed.\n".to_string();
    }
    Ok(Some(snippet))
}

fn hot_preview_window(source: &str, offset: usize) -> (usize, usize) {
    if source.is_empty() {
        return (0, 0);
    }
    let offset = floor_char_boundary(source, offset.min(source.len()));
    let half = HOT_PREVIEW_CONTEXT_BYTES / 2;
    let mut start = floor_char_boundary(source, offset.saturating_sub(half));
    let mut end = ceil_char_boundary(source, (offset + half).min(source.len()));
    if let Some(paragraph_start) = source[..start].rfind("\n\n") {
        start = paragraph_start + 2;
    }
    if let Some(paragraph_end) = source[end..].find("\n\n") {
        end += paragraph_end;
    }
    if end.saturating_sub(start) > HOT_PREVIEW_MAX_SNIPPET_BYTES {
        start = floor_char_boundary(source, offset.saturating_sub(half));
        end = ceil_char_boundary(source, (offset + half).min(source.len()));
        if let Some(line_start) = source[..start].rfind('\n') {
            start = line_start + 1;
        }
        if let Some(line_end) = source[end..].find('\n') {
            end += line_end;
        }
    }
    (start.min(source.len()), end.min(source.len()))
}

fn default_hot_preview_offset(path: &Path, main: &Path, source: &str) -> usize {
    if path == main
        && let Some(begin) = source.find("\\begin{document}")
    {
        return begin + "\\begin{document}".len();
    }
    source.len() / 2
}

fn first_diff_offset(previous: &str, current: &str) -> usize {
    let limit = previous.len().min(current.len());
    for (index, (left, right)) in previous.bytes().zip(current.bytes()).enumerate() {
        if left != right {
            return floor_char_boundary(current, index);
        }
    }
    floor_char_boundary(current, limit)
}

fn assemble_hot_preview_source(preamble: &str, snippet: &str, target_path: &Path) -> String {
    format!(
        "% Generated by tekai watch --preview for {}.\n{}\\begin{{document}}\n\\pagestyle{{empty}}\n{}\n\\end{{document}}\n",
        target_path.display(),
        preamble,
        snippet
    )
}

fn inline_hot_preview_inputs(doc_dir: &Path, source: &str, depth: usize) -> Result<String> {
    if depth >= 4 {
        return Ok(source.to_string());
    }
    let mut output = String::with_capacity(source.len());
    let mut offset = 0;
    while let Some((start, end, name)) = next_input_command(source, offset) {
        output.push_str(&source[offset..start]);
        let replacement = resolve_hot_preview_input(doc_dir, &name)
            .filter(|path| hot_preview_inlineable_input(path).unwrap_or(false))
            .map(|path| -> Result<String> {
                let nested = fs::read_to_string(&path)
                    .with_context(|| format!("failed to read TeX input {}", path.display()))?;
                inline_hot_preview_inputs(doc_dir, &nested, depth + 1)
            })
            .transpose()?;
        if let Some(replacement) = replacement {
            output.push_str("\n% begin hot-preview inlined input ");
            output.push_str(&name);
            output.push('\n');
            output.push_str(&replacement);
            output.push_str("\n% end hot-preview inlined input\n");
        } else {
            output.push_str(&source[start..end]);
        }
        offset = end;
    }
    output.push_str(&source[offset..]);
    Ok(output)
}

fn next_input_command(source: &str, offset: usize) -> Option<(usize, usize, String)> {
    let mut search = offset;
    while let Some(relative) = source[search..].find("\\input") {
        let start = search + relative;
        let command_end = start + "\\input".len();
        if source[command_end..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            search = command_end;
            continue;
        }
        let Some((arg_start, arg_end, _name)) = braced_argument_after(source, command_end) else {
            search = command_end;
            continue;
        };
        return Some((
            start,
            arg_end,
            source[arg_start..arg_end - 1].trim().to_string(),
        ));
    }
    None
}

fn braced_argument_after(source: &str, mut offset: usize) -> Option<(usize, usize, String)> {
    while source[offset..]
        .chars()
        .next()
        .is_some_and(char::is_whitespace)
    {
        offset += source[offset..].chars().next()?.len_utf8();
    }
    if source[offset..].chars().next()? != '{' {
        return None;
    }
    let end = find_matching_delimiter(source, offset, '{', '}')?;
    Some((offset + 1, end + 1, source[offset + 1..end].to_string()))
}

fn resolve_hot_preview_input(doc_dir: &Path, name: &str) -> Option<PathBuf> {
    let mut candidate = PathBuf::from(name.trim());
    if candidate.extension().is_none() {
        candidate.set_extension("tex");
    }
    let path = if candidate.is_absolute() {
        candidate
    } else {
        doc_dir.join(candidate)
    };
    path.exists().then_some(path)
}

fn hot_preview_inlineable_input(path: &Path) -> Result<bool> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("failed to stat TeX input {}", path.display()))?;
    if metadata.len() > HOT_PREVIEW_MAX_INLINE_BYTES {
        return Ok(false);
    }
    let source =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    Ok(!source.contains("\\begin{document}") && !source.contains("\\documentclass"))
}

fn definition_like_tex_file(path: &Path) -> Result<bool> {
    if !hot_preview_inlineable_input(path)? {
        return Ok(false);
    }
    let source =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    Ok(![
        "\\section",
        "\\subsection",
        "\\includegraphics",
        "\\bibliography",
        "\\begin{figure",
        "\\begin{table",
        "\\begin{abstract",
    ]
    .iter()
    .any(|needle| source.contains(needle)))
}

fn strip_latex_command_blocks(source: &str, command: &str) -> String {
    let needle = format!("\\{command}");
    let mut output = String::with_capacity(source.len());
    let mut offset = 0;
    while let Some(relative) = source[offset..].find(&needle) {
        let start = offset + relative;
        let command_end = start + needle.len();
        if source[command_end..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            output.push_str(&source[offset..command_end]);
            offset = command_end;
            continue;
        }
        output.push_str(&source[offset..start]);
        let end = latex_command_block_end(source, command_end).unwrap_or(command_end);
        offset = end;
    }
    output.push_str(&source[offset..]);
    output
}

fn latex_command_block_end(source: &str, mut offset: usize) -> Option<usize> {
    while source[offset..]
        .chars()
        .next()
        .is_some_and(char::is_whitespace)
    {
        offset += source[offset..].chars().next()?.len_utf8();
    }
    if source[offset..].starts_with('[') {
        let optional_end = find_matching_delimiter(source, offset, '[', ']')?;
        offset = optional_end + 1;
        while source[offset..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
        {
            offset += source[offset..].chars().next()?.len_utf8();
        }
    }
    if source[offset..].starts_with('{') {
        return find_matching_delimiter(source, offset, '{', '}').map(|end| end + 1);
    }
    Some(offset)
}

fn strip_latex_environment(source: &str, environment: &str) -> String {
    let begin = format!("\\begin{{{environment}}}");
    let end = format!("\\end{{{environment}}}");
    let mut output = String::with_capacity(source.len());
    let mut offset = 0;
    while let Some(relative) = source[offset..].find(&begin) {
        let start = offset + relative;
        output.push_str(&source[offset..start]);
        let body_start = start + begin.len();
        if let Some(end_relative) = source[body_start..].find(&end) {
            offset = body_start + end_relative + end.len();
        } else {
            offset = body_start;
        }
    }
    output.push_str(&source[offset..]);
    output
}

fn strip_input_commands(source: &str) -> String {
    let mut output = String::with_capacity(source.len());
    let mut offset = 0;
    while let Some((start, end, _name)) = next_input_command(source, offset) {
        output.push_str(&source[offset..start]);
        offset = end;
    }
    output.push_str(&source[offset..]);
    output
}

fn trim_unbalanced_latex_environments(source: &str) -> &str {
    let mut stack = Vec::<(String, usize)>::new();
    let mut safe_start = 0;
    let mut offset = 0;
    while let Some((start, end, begin, name)) = next_environment_command(source, offset) {
        if begin {
            stack.push((name, start));
        } else if stack.last().is_some_and(|(open, _)| open == &name) {
            stack.pop();
        } else {
            safe_start = end;
            stack.clear();
        }
        offset = end;
    }
    let safe_end = stack
        .first()
        .map(|(_, start)| *start)
        .unwrap_or(source.len());
    if safe_start >= safe_end {
        ""
    } else {
        &source[safe_start..safe_end]
    }
}

fn next_environment_command(
    source: &str,
    mut offset: usize,
) -> Option<(usize, usize, bool, String)> {
    while offset < source.len() {
        let begin = source[offset..].find("\\begin{").map(|found| {
            let start = offset + found;
            (start, true, start + "\\begin{".len())
        });
        let end = source[offset..].find("\\end{").map(|found| {
            let start = offset + found;
            (start, false, start + "\\end{".len())
        });
        let (start, is_begin, name_start) = match (begin, end) {
            (Some(begin), Some(end)) if begin.0 <= end.0 => begin,
            (Some(_), Some(end)) => end,
            (Some(begin), None) => begin,
            (None, Some(end)) => end,
            (None, None) => return None,
        };
        let relative_end = source[name_start..].find('}')?;
        let command_end = name_start + relative_end + 1;
        if environment_command_is_commented(source, start) {
            offset = command_end;
            continue;
        }
        let name = source[name_start..command_end - 1].trim();
        if name.is_empty() {
            offset = command_end;
            continue;
        }
        return Some((start, command_end, is_begin, name.to_string()));
    }
    None
}

fn environment_command_is_commented(source: &str, command_start: usize) -> bool {
    let line_start = source[..command_start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let bytes = source.as_bytes();
    let mut index = line_start;
    while index < command_start {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        let mut backslashes = 0;
        let mut previous = index;
        while previous > line_start && bytes[previous - 1] == b'\\' {
            backslashes += 1;
            previous -= 1;
        }
        if backslashes % 2 == 0 {
            return true;
        }
        index += 1;
    }
    false
}

fn find_matching_delimiter(
    source: &str,
    open_index: usize,
    open: char,
    close: char,
) -> Option<usize> {
    let mut depth = 0usize;
    let mut escaped = false;
    for (relative, ch) in source[open_index..].char_indices() {
        let index = open_index + relative;
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn copy_hot_preview_local_support(doc_dir: &Path, hmr_dir: &Path) -> Result<()> {
    for entry in fs::read_dir(doc_dir)
        .with_context(|| format!("failed to read document directory {}", doc_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || !extension_is_any(&path, &["sty", "cls", "clo", "def", "cfg"]) {
            continue;
        }
        let target = hmr_dir.join(entry.file_name());
        fs::copy(&path, &target).with_context(|| {
            format!(
                "failed to copy local TeX support {} to {}",
                path.display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    fs::write(path, bytes)?;
    Ok(())
}

fn escape_tex_path(path: &Path) -> Result<String> {
    let path = path
        .canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    Ok(path.replace(' ', "\\space "))
}

fn floor_char_boundary(source: &str, mut index: usize) -> usize {
    index = index.min(source.len());
    while !source.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(source: &str, mut index: usize) -> usize {
    index = index.min(source.len());
    while index < source.len() && !source.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[derive(Debug, Clone)]
struct WatchFilter {
    root: PathBuf,
    ignored_out_dir: PathBuf,
    dependency_paths: HashSet<PathBuf>,
    watched_dependency_dirs: HashSet<PathBuf>,
}

fn refresh_dependency_filter<W: Watcher>(
    options: &WatchOptions,
    filter: &mut WatchFilter,
    watcher: &mut W,
) {
    match watch_dependency_paths(options) {
        Ok(paths) => {
            filter.dependency_paths = paths
                .into_iter()
                .filter_map(|path| canonical_for_watch(&path))
                .collect();
            sync_dependency_watches(watcher, filter);
        }
        Err(error) => {
            eprintln!("warning: failed to refresh dependency watch set: {error:#}");
            filter.dependency_paths.clear();
            sync_dependency_watches(watcher, filter);
        }
    }
}

fn watch_dependency_paths(options: &WatchOptions) -> Result<Vec<PathBuf>> {
    let mut paths = build_dependency_paths(&options.build_options)?;
    if let Some(final_build_options) = &options.final_build_options {
        paths.extend(build_dependency_paths(final_build_options)?);
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn sync_dependency_watches<W: Watcher>(watcher: &mut W, filter: &mut WatchFilter) {
    let desired_dirs = dependency_watch_dirs(
        &filter.root,
        &filter.ignored_out_dir,
        &filter.dependency_paths,
    );

    let stale_dirs = filter
        .watched_dependency_dirs
        .difference(&desired_dirs)
        .cloned()
        .collect::<Vec<_>>();
    for dir in stale_dirs {
        if let Err(error) = watcher.unwatch(&dir) {
            eprintln!(
                "warning: failed to stop watching {}: {error}",
                dir.display()
            );
        }
        filter.watched_dependency_dirs.remove(&dir);
    }

    let new_dirs = desired_dirs
        .difference(&filter.watched_dependency_dirs)
        .cloned()
        .collect::<Vec<_>>();
    for dir in new_dirs {
        match watcher.watch(&dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                filter.watched_dependency_dirs.insert(dir);
            }
            Err(error) => eprintln!(
                "warning: failed to watch dependency dir {}: {error}",
                dir.display()
            ),
        }
    }
}

fn dependency_watch_dirs(
    root: &Path,
    ignored_out_dir: &Path,
    dependency_paths: &HashSet<PathBuf>,
) -> HashSet<PathBuf> {
    dependency_paths
        .iter()
        .filter(|path| !is_under_output_dir(path, ignored_out_dir))
        .filter(|path| !path_is_under_or_equal(path, root))
        .filter(|path| !is_probably_system_dependency(path))
        .filter_map(|path| path.parent().and_then(canonical_for_watch))
        .collect()
}

/// Local time as HH:MM:SS, for the line above each build's output.
fn wall_clock() -> String {
    // D:YYYYMMDDHHMMSS and the time zone.
    let stamp = tekai_engine::runtime::LocalPdfDateFormatter::new()
        .format(std::time::SystemTime::now())
        .unwrap_or_default();
    match (stamp.get(10..12), stamp.get(12..14), stamp.get(14..16)) {
        (Some(hours), Some(minutes), Some(seconds)) => format!("{hours}:{minutes}:{seconds}"),
        _ => String::new(),
    }
}

fn relevant_event_paths(event: &Event, filter: &WatchFilter) -> Option<Vec<PathBuf>> {
    if event.need_rescan() {
        return Some(vec![filter.root.clone()]);
    }
    if is_only_a_read(&event.kind) {
        return None;
    }
    let mut paths = event
        .paths
        .iter()
        .filter(|path| !is_ignored(path, &filter.ignored_out_dir))
        .filter(|path| {
            is_known_dependency(path, &filter.dependency_paths)
                || has_relevant_file_name(path)
                || has_relevant_extension(path)
        })
        .cloned()
        .collect::<Vec<_>>();
    if paths.is_empty() {
        None
    } else {
        paths.sort();
        paths.dedup();
        Some(paths)
    }
}

/// Linux reports opening a file as well as changing it, and every build opens
/// every source. Taking that for an edit would start the next build at once.
fn is_only_a_read(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Access(access) if *access != AccessKind::Close(AccessMode::Write)
    )
}

fn is_known_dependency(path: &Path, dependency_paths: &HashSet<PathBuf>) -> bool {
    canonical_for_watch(path).is_some_and(|path| dependency_paths.contains(&path))
}

fn has_relevant_extension(path: &Path) -> bool {
    extension_is_any(
        path,
        &[
            "tex", "ltx", "sty", "cls", "bib", "bst", "ist", "xdy", "png", "jpg", "jpeg", "pdf",
            "eps", "svg", "svgz", "asy", "mp", "gnuplot", "gp",
        ],
    )
}

fn has_relevant_file_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            ["biber.conf", ".biber.conf"]
                .iter()
                .any(|candidate| name.eq_ignore_ascii_case(candidate))
        })
}

fn has_lint_extension(path: &Path) -> bool {
    extension_is_any(path, &["tex", "ltx", "cls"])
}

fn extension_is_any(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            extensions
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
}

fn is_ignored(path: &Path, ignored_out_dir: &Path) -> bool {
    if is_under_output_dir(path, ignored_out_dir) {
        return true;
    }
    path.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        matches!(name.as_ref(), ".git" | "target" | ".tekai")
    })
}

fn absolute_output_dir(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok(canonicalize_with_missing_tail(&absolute).unwrap_or(absolute))
}

fn canonicalize_with_missing_tail(path: &Path) -> Option<PathBuf> {
    let mut ancestor = path;
    let mut tail = Vec::new();
    loop {
        if let Ok(mut canonical) = ancestor.canonicalize() {
            for component in tail.iter().rev() {
                canonical.push(component);
            }
            return Some(canonical);
        }
        tail.push(ancestor.file_name()?.to_os_string());
        ancestor = ancestor.parent()?;
    }
}

fn is_under_output_dir(path: &Path, out_dir: &Path) -> bool {
    let absolute_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    };
    absolute_path.starts_with(out_dir)
}

fn path_is_under_or_equal(path: &Path, directory: &Path) -> bool {
    canonical_for_watch(path)
        .zip(canonical_for_watch(directory))
        .is_some_and(|(path, directory)| path.starts_with(directory))
}

fn is_probably_system_dependency(path: &Path) -> bool {
    [
        "/Library/TeX",
        "/System",
        "/usr/local/texlive",
        "/usr/share/texlive",
        "/usr/share",
        "/usr/lib",
        "/usr/bin",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
}

fn canonical_for_watch(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok().or_else(|| {
        if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            std::env::current_dir().ok().map(|cwd| cwd.join(path))
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use crate::compiler::{BibMode, DraftPrepass, Engine, Runner, build};
    use notify::event::{AccessKind, AccessMode, DataChange, ModifyKind};
    use notify::{Event, EventKind};

    use super::*;

    #[test]
    fn lint_failures_survive_unrelated_edits_until_the_project_is_clean() {
        for error in [false, true] {
            let root = unique_temp_dir("tekai-watch-lint-retry");
            fs::create_dir_all(&root).unwrap();
            let main = root.join("main.tex");
            let bad = root.join("bad.tex");
            let clean = root.join("clean.tex");
            let image = root.join("figure.png");
            fs::write(&main, "Clean main.\n").unwrap();
            fs::write(&bad, "$x$\n").unwrap();
            fs::write(&clean, "Clean body.\n").unwrap();
            fs::write(&image, "image").unwrap();
            let mut options = watch_options(&main, &root);
            options.fail_on_warnings = !error;
            if error {
                options
                    .lint_config
                    .rule_levels
                    .insert("math/inline-dollar".into(), crate::lint::RuleLevel::Error);
            }
            let mut state = WatchLintState::default();
            assert!(!state.check(&options, &LintScope::Full(Vec::new())));
            for path in [&clean, &image] {
                assert!(!state.check(&options, &LintScope::Changed(vec![path.clone()])));
            }
            fs::write(&bad, "\\(x\\)\n").unwrap();
            assert!(state.check(&options, &LintScope::Changed(vec![bad.clone()])));
            assert!(state.retry_paths.is_none());
            // Healthy watches retain changed-file linting rather than silently
            // turning every edit into a full scan.
            fs::write(&bad, "$x$\n").unwrap();
            assert!(state.check(&options, &LintScope::Changed(vec![clean])));
            assert!(!state.check(&options, &LintScope::Changed(vec![bad.clone()])));
            fs::remove_file(bad).unwrap();
            assert!(state.check(&options, &LintScope::Full(Vec::new())));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn removing_an_external_source_clears_its_obsolete_lint_failure() {
        let root = unique_temp_dir("tekai-watch-removed-external");
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let main = project.join("main.tex");
        let external = root.join("external.tex");
        fs::write(&main, "\\input{../external}\n").unwrap();
        fs::write(&external, "Clean external.\n").unwrap();
        let options = watch_options(&main, &project);
        let mut state = WatchLintState::default();
        assert!(state.check(&options, &LintScope::Full(Vec::new())));
        assert!(
            state
                .source_paths
                .contains(&external.canonicalize().unwrap()),
            "{:?}",
            state.source_paths
        );
        assert!(
            !crate::compiler::tex_source_dependency_paths(&main)
                .unwrap()
                .contains(&external.canonicalize().unwrap()),
            "read-only watch discovery must not expand formatter write targets"
        );
        fs::write(&external, "$x$\n").unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![external.clone()])));
        // A discovery failure must retain the outstanding external diagnostic.
        fs::write(&main, [0xff]).unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![main.clone()])));
        fs::write(&main, "\\input{../external}\n").unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![main.clone()])));
        fs::write(&main, "The external source is no longer included.\n").unwrap();
        assert!(state.check(&options, &LintScope::Changed(vec![main, external.clone()])));
        assert!(state.retry_paths.is_none());
        assert_eq!(fs::read_to_string(external).unwrap(), "$x$\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lint_retries_io_failures_and_failed_external_dependencies() {
        let root = unique_temp_dir("tekai-watch-external-lint-retry");
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let main = project.join("main.tex");
        let external = root.join("external.tex");
        fs::write(&main, "Clean main.\n").unwrap();
        fs::write(&external, [0xff]).unwrap();
        let options = watch_options(&main, &project);
        let mut state = WatchLintState::default();
        assert!(state.check(&options, &LintScope::Full(Vec::new())));
        // An external file can first become dirty while a different failure
        // has already forced full-root retries. Its event must not be lost.
        fs::write(&main, "$x$\n").unwrap();
        assert!(!state.check(&options, &LintScope::Full(Vec::new())));
        fs::write(&external, "$y$\n").unwrap();
        assert!(!state.check(
            &options,
            &LintScope::Full(vec![project.clone(), external.clone()])
        ));
        fs::write(&main, "Clean main.\n").unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![main.clone()])));
        fs::write(&external, "Clean external.\n").unwrap();
        assert!(state.check(&options, &LintScope::Changed(vec![external.clone()])));
        fs::write(&external, [0xff]).unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![external.clone()])));
        assert!(!state.check(&options, &LintScope::Changed(vec![main.clone()])));
        fs::write(&external, "$x$\n").unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![main.clone()])));
        fs::write(&external, "Clean external.\n").unwrap();
        assert!(state.check(&options, &LintScope::Changed(vec![main.clone()])));
        fs::write(&external, "$x$\n").unwrap();
        assert!(!state.check(&options, &LintScope::Changed(vec![external.clone()])));
        fs::remove_file(external).unwrap();
        assert!(state.check(&options, &LintScope::Changed(vec![main])));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn snapshot_refresh_reads_only_changed_sources_and_tracks_file_identity() {
        let root = unique_temp_dir("tekai-watch-snapshot-refresh");
        fs::create_dir_all(&root).unwrap();
        let mut paths = (0..64)
            .map(|n| {
                let path = root.join(format!("part-{n}.tex"));
                fs::write(&path, "original\n").unwrap();
                path.canonicalize().unwrap()
            })
            .collect::<Vec<_>>();
        let mut state = target_test_state();
        state.synchronize_paths(paths.iter());
        assert_eq!(state.snapshot_reads, paths.len());
        for _ in 0..8 {
            state.synchronize_paths(paths.iter());
        }
        assert_eq!(state.snapshot_reads, paths.len());
        let modified = fs::metadata(&paths[0]).unwrap().modified().unwrap();
        fs::write(&paths[0], "modified\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&paths[0])
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        state.synchronize_paths(paths.iter());
        assert_eq!(state.snapshot_reads, paths.len() + 1);
        assert_eq!(state.snapshots[&paths[0]].source, "modified\n");
        let replacement = root.join("replacement");
        fs::write(&replacement, "replaced\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        fs::rename(replacement, &paths[0]).unwrap();
        state.synchronize_paths(paths.iter());
        assert_eq!(state.snapshot_reads, paths.len() + 2);
        assert_eq!(state.snapshots[&paths[0]].source, "replaced\n");
        // Missing identity receipts must not be treated as a cache hit.
        state.snapshots.get_mut(&paths[0]).unwrap().stamp = None;
        state.synchronize_paths(paths.iter());
        assert_eq!(state.snapshot_reads, paths.len() + 3);
        let removed = paths.pop().unwrap();
        fs::remove_file(&removed).unwrap();
        let added = root.join("added.tex");
        fs::write(&added, "added\n").unwrap();
        paths.push(added.canonicalize().unwrap());
        state.synchronize_paths(paths.iter());
        assert_eq!(state.snapshot_reads, paths.len() + 4);
        assert!(!state.snapshots.contains_key(&removed));
        assert_eq!(state.snapshots.len(), paths.len());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshots_follow_active_dependencies_and_have_a_byte_budget() {
        let root = unique_temp_dir("tekai-watch-snapshot-budget");
        fs::create_dir_all(&root).unwrap();
        let mut state = HotPreviewState {
            snapshots: HashMap::new(),
            #[cfg(test)]
            snapshot_reads: 0,
            static_document: None,
            warmed: false,
        };
        for n in 0..25 {
            let path = root.join(format!("part-{n}.tex"));
            fs::write(&path, "a".repeat(1024 * 1024)).unwrap();
            state.synchronize_paths(std::iter::once(&path));
            assert_eq!(state.snapshots.len(), 1);
            assert!(state.snapshots.contains_key(&path.canonicalize().unwrap()));
        }
        let paths = (0..25)
            .map(|n| root.join(format!("part-{n}.tex")))
            .collect::<Vec<_>>();
        state.synchronize_paths(paths.iter());
        assert!(state.snapshot_bytes() <= HOT_PREVIEW_SNAPSHOT_BYTES);
        assert!(state.snapshots.len() < paths.len());
        let huge = root.join("huge.tex");
        fs::write(
            &huge,
            "a".repeat(HOT_PREVIEW_SNAPSHOT_FILE_BYTES as usize + 1),
        )
        .unwrap();
        state.synchronize_paths(std::iter::once(&huge));
        assert!(state.snapshots.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_rescan_event_forces_structural_fallback() {
        let root = PathBuf::from("/paper");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let event = Event::new(EventKind::Any).set_flag(notify::event::Flag::Rescan);
        assert_eq!(relevant_event_paths(&event, &filter), Some(vec![root]));
    }

    #[test]
    fn dependency_paths_are_relevant_even_without_known_extension() {
        let root = unique_temp_dir("tekai-watch-filter-test");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let data_path = root.join("values.dat");
        fs::write(&data_path, "1 2 3\n").expect("failed to write dependency");
        let ignored_out_dir = root.join("out");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir,
            dependency_paths: HashSet::from([data_path.canonicalize().unwrap()]),
            watched_dependency_dirs: HashSet::new(),
        };
        let event = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(data_path.clone());

        assert!(relevant_event_paths(&event, &filter).is_some());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reading_a_source_does_not_count_as_an_edit() {
        let root = unique_temp_dir("tekai-watch-filter-test");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let seen = |access| {
            let event = Event::new(EventKind::Access(access)).add_path(root.join("main.tex"));
            relevant_event_paths(&event, &filter).is_some()
        };
        assert!(!seen(AccessKind::Open(AccessMode::Any)));
        assert!(!seen(AccessKind::Close(AccessMode::Read)));
        assert!(seen(AccessKind::Close(AccessMode::Write)));
    }

    #[test]
    fn unknown_extensions_are_ignored_when_not_recorded_dependencies() {
        let root = unique_temp_dir("tekai-watch-filter-test");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let data_path = root.join("values.dat");
        fs::write(&data_path, "1 2 3\n").expect("failed to write dependency");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let event = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(data_path.clone());

        assert!(relevant_event_paths(&event, &filter).is_none());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dependency_watch_dirs_include_external_dependency_parent() {
        let root = unique_temp_dir("tekai-watch-filter-test");
        let external = unique_temp_dir("tekai-watch-filter-external");
        fs::create_dir_all(&root).expect("failed to create root directory");
        fs::create_dir_all(&external).expect("failed to create external directory");
        let external_dep = external.join("values.dat");
        fs::write(&external_dep, "1 2 3\n").expect("failed to write dependency");
        let inside_root = root.join("inside.dat");
        fs::write(&inside_root, "4 5 6\n").expect("failed to write root dependency");
        let output_dir = root.join("out");
        fs::create_dir_all(&output_dir).expect("failed to create output directory");
        let output_dep = output_dir.join("main.aux");
        fs::write(&output_dep, "generated\n").expect("failed to write output dependency");

        let dependency_paths = HashSet::from([
            external_dep.canonicalize().unwrap(),
            inside_root.canonicalize().unwrap(),
            output_dep.canonicalize().unwrap(),
        ]);
        let dirs = dependency_watch_dirs(&root, &output_dir, &dependency_paths);

        assert!(
            dirs.contains(&external.canonicalize().unwrap()),
            "{dirs:#?}"
        );
        assert!(!dirs.contains(&root.canonicalize().unwrap()), "{dirs:#?}");
        assert!(
            !dirs.contains(&output_dir.canonicalize().unwrap()),
            "{dirs:#?}"
        );

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(external);
    }

    #[test]
    fn source_directory_named_build_is_not_ignored_unless_it_is_the_output_dir() {
        let root = unique_temp_dir("tekai-watch-build-source");
        fs::create_dir_all(root.join("build")).expect("failed to create source build directory");
        let source = root.join("build").join("section.tex");
        fs::write(&source, "\\section{Build}\n").expect("failed to write source file");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let event =
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(source);

        assert!(relevant_event_paths(&event, &filter).is_some());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn configured_output_directory_is_still_ignored() {
        let root = unique_temp_dir("tekai-watch-output-filter");
        let out_dir = root.join("build");
        fs::create_dir_all(&out_dir).expect("failed to create output directory");
        let generated = out_dir.join("main.tex");
        fs::write(&generated, "\\relax\n").expect("failed to write generated file");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: out_dir,
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let event = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(generated);

        assert!(relevant_event_paths(&event, &filter).is_none());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn makeindex_style_files_are_relevant_watch_events() {
        let root = unique_temp_dir("tekai-watch-index-style");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let ist = root.join("main.ist");
        let xdy = root.join("main.xdy");
        fs::write(&ist, "headings_flag 1\n").expect("failed to write ist file");
        fs::write(&xdy, "(markup-index :open \"\")\n").expect("failed to write xdy file");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };

        for path in [ist, xdy] {
            let event =
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path);
            assert!(relevant_event_paths(&event, &filter).is_some());
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn svg_files_are_relevant_watch_events() {
        let root = unique_temp_dir("tekai-watch-svg-event");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let svg = root.join("figure.svg");
        let svgz = root.join("compressed.svgz");
        fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n")
            .expect("failed to write svg file");
        fs::write(&svgz, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n")
            .expect("failed to write svgz file");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };

        for path in [svg, svgz] {
            let event =
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path);
            assert!(relevant_event_paths(&event, &filter).is_some());
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn relevant_watch_extensions_are_case_insensitive() {
        let root = unique_temp_dir("tekai-watch-extension-case");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };

        for name in ["MAIN.TEX", "FIGURE.SVG", "PLOT.EPS", "REFS.BIB"] {
            let path = root.join(name);
            fs::write(&path, "\n").expect("failed to write temp file");
            let event =
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path);
            assert!(relevant_event_paths(&event, &filter).is_some(), "{name}");
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn external_tool_source_files_are_relevant_watch_events() {
        let root = unique_temp_dir("tekai-watch-external-tool-source");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };

        for name in ["figure.asy", "figure.mp", "plot.gnuplot", "plot.gp"] {
            let path = root.join(name);
            fs::write(&path, "\n").expect("failed to write temp file");
            let event =
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path);
            assert!(relevant_event_paths(&event, &filter).is_some(), "{name}");
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn biber_config_files_are_relevant_watch_events() {
        let root = unique_temp_dir("tekai-watch-biber-config");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };

        for name in ["biber.conf", ".biber.conf", "BIBER.CONF"] {
            let path = root.join(name);
            fs::write(&path, "\n").expect("failed to write temp file");
            let event =
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path);
            assert!(relevant_event_paths(&event, &filter).is_some(), "{name}");
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn changed_lint_scope_only_lints_tex_like_paths() {
        let root = unique_temp_dir("tekai-watch-lint-targets");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let main = root.join("main.tex");
        let style = root.join("paper.sty");
        let bib = root.join("refs.bib");
        let figure = root.join("figure.png");
        for path in [&main, &style, &bib, &figure] {
            fs::write(path, "\n").expect("failed to write temp file");
        }

        let options = watch_options(&main, &root);
        let targets = lint_targets(
            &options,
            &LintScope::Changed(vec![
                main.clone(),
                bib.clone(),
                style.clone(),
                figure.clone(),
            ]),
        );

        assert_eq!(targets, vec![main.canonicalize().unwrap()]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn changed_lint_scope_matches_tex_like_paths_case_insensitively() {
        let root = unique_temp_dir("tekai-watch-lint-extension-case");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let main = root.join("MAIN.TEX");
        let style = root.join("PAPER.STY");
        let bib = root.join("REFS.BIB");
        for path in [&main, &style, &bib] {
            fs::write(path, "\n").expect("failed to write temp file");
        }

        let options = watch_options(&main, &root);
        let targets = lint_targets(
            &options,
            &LintScope::Changed(vec![bib.clone(), style.clone(), main.clone()]),
        );

        assert_eq!(targets, vec![main.canonicalize().unwrap()]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn changed_lint_scope_skips_non_tex_events() {
        let root = unique_temp_dir("tekai-watch-lint-empty");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let main = root.join("main.tex");
        let bib = root.join("refs.bib");
        fs::write(&main, "\\documentclass{article}\n").expect("failed to write main");
        fs::write(&bib, "\n").expect("failed to write bibliography");

        let options = watch_options(&main, &root);
        let targets = lint_targets(&options, &LintScope::Changed(vec![bib]));

        assert!(targets.is_empty(), "{targets:#?}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn debounce_extends_until_relevant_events_are_quiet() {
        let root = unique_temp_dir("tekai-watch-debounce");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let first = root.join("main.tex");
        let second = root.join("section.tex");
        let third = root.join("refs.bib");
        for path in [&first, &second, &third] {
            fs::write(path, "\n").expect("failed to write temp file");
        }
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let (tx, rx) = mpsc::channel();
        let second_event =
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(second);
        let third_event =
            Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(third);
        tx.send(Ok(second_event))
            .expect("failed to queue second debounce event");
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(35));
            tx.send(Ok(third_event))
                .expect("failed to send third debounce event");
        });

        let paths = debounced_relevant_paths(
            &rx,
            Duration::from_millis(200),
            Duration::from_millis(800),
            &filter,
            vec![first.clone()],
        );

        assert_eq!(
            paths,
            vec![first, root.join("refs.bib"), root.join("section.tex")]
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_uses_low_latency_debounce() {
        assert_eq!(
            debounce_durations(true),
            (Duration::from_millis(12), Duration::from_millis(100))
        );
    }

    #[test]
    fn idle_wait_ignores_irrelevant_events() {
        let root = unique_temp_dir("tekai-watch-idle-ignore");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let ignored = root.join("notes.tmp");
        fs::write(&ignored, "\n").expect("failed to write ignored file");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(ignored)))
            .expect("failed to send ignored event");

        assert!(matches!(
            wait_for_relevant_event(&rx, Duration::from_millis(30), &filter),
            WaitForEvent::Idle
        ));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn idle_wait_returns_relevant_events() {
        let root = unique_temp_dir("tekai-watch-idle-relevant");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let source = root.join("main.tex");
        fs::write(&source, "\n").expect("failed to write source file");
        let filter = WatchFilter {
            root: root.clone(),
            ignored_out_dir: root.join("out"),
            dependency_paths: HashSet::new(),
            watched_dependency_dirs: HashSet::new(),
        };
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(source.clone())))
            .expect("failed to send source event");

        match wait_for_relevant_event(&rx, Duration::from_millis(200), &filter) {
            WaitForEvent::Event(event) => assert_eq!(event.paths, vec![source]),
            other => panic!("expected relevant event, got {other:?}"),
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preview_watch_dependency_paths_include_final_build_state() {
        const CHILD_ROOT: &str = "TEKAI_TEST_WATCH_FINAL_DEPENDENCY_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let project = root.join("project");
            let main = project.join("main.tex");
            let final_only = root
                .join("external/final-only.dat")
                .canonicalize()
                .expect("failed to resolve final-only input");
            let mut final_options = watch_options(&main, &project).build_options;
            final_options.out_dir = project.join("final-out");
            build(&final_options).expect("failed to seed final build state");
            assert!(
                final_options
                    .out_dir
                    .join(".tekai-main.state.json")
                    .is_file(),
                "the compiler must publish real final build state"
            );
            let final_paths = build_dependency_paths(&final_options)
                .expect("failed to read final-state dependencies");
            assert!(final_paths.contains(&final_only), "{final_paths:#?}");

            let mut options = watch_options(&main, &project);
            options.build_options.fast = true;
            options.build_options.once = true;
            let preview_only =
                watch_dependency_paths(&options).expect("failed to read preview-only dependencies");
            assert!(
                !preview_only.contains(&final_only),
                "the recorder-only external input must be absent from preview and source discovery: {preview_only:#?}"
            );
            options.final_build_options = Some(final_options);
            let paths =
                watch_dependency_paths(&options).expect("failed to read watch dependencies");
            assert!(paths.contains(&final_only), "{paths:#?}");
            return;
        }

        // Run the real compiler against a deterministic recorder fixture in a
        // child process. Only the child gets this PATH; no installed TeX or
        // global engine-environment mutation is required.
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let root = unique_temp_dir("tekai-watch-final-dependencies");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let fixture = Fixture(root.canonicalize().expect("failed to resolve fixture root"));
        let project = fixture.0.join("project");
        let bin = fixture.0.join("bin");
        fs::create_dir_all(&project).expect("failed to create source directory");
        fs::create_dir_all(&bin).expect("failed to create fake engine directory");
        fs::create_dir_all(fixture.0.join("external"))
            .expect("failed to create external input directory");
        let main = project.join("main.tex");
        let final_only = fixture.0.join("external/final-only.dat");
        fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}Hi\\end{document}\n",
        )
        .expect("failed to write main source");
        fs::write(&final_only, "recorder-only final input\n")
            .expect("failed to write external input");
        let engine = bin.join("pdflatex");
        fs::write(
            &engine,
            r#"#!/bin/sh
out=
for arg in "$@"; do
    case "$arg" in
        -output-directory=*) out="${arg#-output-directory=}" ;;
    esac
done
[ -n "$out" ] || exit 2
IFS= read -r payload < "$TEKAI_TEST_WATCH_FINAL_INPUT" || exit 3
printf '%s\n' "$payload" > "$out/main.pdf"
printf '\\relax\n' > "$out/main.aux"
printf 'INPUT %s\nINPUT %s\nOUTPUT %s\n' "$TEKAI_TEST_WATCH_MAIN" "$TEKAI_TEST_WATCH_FINAL_INPUT" "$out/main.pdf" > "$out/main.fls"
printf 'deterministic fixture completed\n' > "$out/main.log"
"#,
        )
        .expect("failed to write fake engine");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&engine, fs::Permissions::from_mode(0o700))
                .expect("failed to make fake engine executable");
        }
        let stdout_path = fixture.0.join("child.stdout");
        let stderr_path = fixture.0.join("child.stderr");
        let mut child = ChildGuard(
            std::process::Command::new(
                std::env::current_exe().expect("test executable is available"),
            )
            .args([
                "--exact",
                "watch::tests::preview_watch_dependency_paths_include_final_build_state",
                "--test-threads=1",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD_ROOT, &fixture.0)
            .env("TEKAI_TEST_WATCH_MAIN", &main)
            .env("TEKAI_TEST_WATCH_FINAL_INPUT", &final_only)
            .env("TEKAI_TEXMF_MODE", "bundled")
            .env("TEKAI_ENGINE_CACHE", fixture.0.join("cache/engine"))
            .env("TEKAI_FORMAT_CACHE", fixture.0.join("cache/formats"))
            .env("TEKAI_AUX_CACHE", fixture.0.join("cache/aux"))
            .env("TEKAI_BIBTEX_CACHE", fixture.0.join("cache/bibtex"))
            .env("PATH", &bin)
            .stdout(fs::File::create(&stdout_path).expect("failed to create child output"))
            .stderr(fs::File::create(&stderr_path).expect("failed to create child error log"))
            .spawn()
            .expect("failed to launch isolated watch fixture"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child
                .0
                .try_wait()
                .expect("failed to wait for watch fixture")
            {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "watch fixture exceeded 30 seconds"
            );
            thread::sleep(Duration::from_millis(10));
        };
        if !status.success() {
            let read_log = |path: &Path| {
                let mut bytes = Vec::new();
                fs::File::open(path)
                    .unwrap()
                    .take(16 * 1024)
                    .read_to_end(&mut bytes)
                    .unwrap();
                String::from_utf8_lossy(&bytes).into_owned()
            };
            panic!(
                "fixture failed\n{}\n{}",
                read_log(&stdout_path),
                read_log(&stderr_path)
            );
        }
    }

    #[test]
    fn watch_dependency_paths_seed_source_inputs_before_first_build() {
        let root = unique_temp_dir("tekai-watch-seed-dependencies");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let main = root.join("main.tex");
        let data = root.join("values.dat");
        let refs = root.join("refs.bib");
        let biber_refs = root.join("bib").join("more.bib");
        let style = root.join("custom.bst");
        let class = root.join("customclass.cls");
        let package = root.join("localpkg.sty");
        let figure = root.join("figures").join("plot.pdf");
        let animation_frame_0 = root.join("figures").join("frames").join("frame-0.png");
        let animation_frame_1 = root.join("figures").join("frames").join("frame-1.png");
        let animation_frame_2 = root.join("figures").join("frames").join("frame-2.png");
        let svg = root.join("figures").join("icon.svg");
        let included_pdf = root.join("figures").join("supplement.pdf");
        let snippet = root.join("snippets").join("example.py");
        let listing = root.join("snippets").join("data.json");
        let kpathsea_listing = root
            .join("shared")
            .join("data")
            .join("kpathsea-listing.json");
        let plot_points = root.join("tables").join("points.dat");
        let plot_curve = root.join("tables").join("curve.csv");
        let kpathsea_curve = root.join("shared").join("data").join("kpathsea-curve.csv");
        let datatool_measurements = root.join("tables").join("measurements.csv");
        let csvsimple_rows = root.join("tables").join("rows.csv");
        let kpathsea_csv_rows = root.join("shared").join("data").join("kpathsea-rows.csv");
        let external_aux = root.join("refs").join("supplement.aux");
        let external_nested_aux = root.join("refs").join("sections").join("chapter.aux");
        let zref_aux = root.join("refs").join("zref.aux");
        let zref_nested_aux = root.join("refs").join("sections").join("zchapter.aux");
        let standalone = root.join("figures").join("standalone.tex");
        let standalone_data = root.join("figures").join("standalone-data.txt");
        let media = root.join("media").join("demo.mp4");
        let attachment = root.join("artifacts").join("data.csv");
        fs::create_dir_all(root.join("bib")).expect("failed to create bibliography directory");
        fs::create_dir_all(root.join("figures")).expect("failed to create figure directory");
        fs::create_dir_all(root.join("figures").join("frames"))
            .expect("failed to create animation frame directory");
        fs::create_dir_all(root.join("shared").join("data"))
            .expect("failed to create shared data directory");
        fs::create_dir_all(root.join("snippets")).expect("failed to create snippets directory");
        fs::create_dir_all(root.join("tables")).expect("failed to create tables directory");
        fs::create_dir_all(root.join("refs")).expect("failed to create external refs directory");
        fs::create_dir_all(root.join("refs").join("sections"))
            .expect("failed to create nested external refs directory");
        fs::create_dir_all(root.join("media")).expect("failed to create media directory");
        fs::create_dir_all(root.join("artifacts")).expect("failed to create artifacts directory");
        fs::write(
            &main,
            "\\documentclass{customclass}\n\
             \\usepackage{localpkg}\n\
             \\graphicspath{{figures/}}\n\
             \\includegraphics{plot}\n\
             \\animategraphics[controls]{12}{frames/frame-}{0}{2}\n\
             \\includesvg{icon}\n\
             \\includepdf{supplement}\n\
             \\inputminted{python}{snippets/example.py}\n\
             \\lstinputlisting{snippets/data.json}\n\
             \\lstinputlisting{data/kpathsea-listing.json}\n\
             \\DTLloaddb[noheader]{measurements}{tables/measurements.csv}\n\
             \\csvreader[head to column names]{tables/rows.csv}{}{\\name}\n\
             \\csvreader{data/kpathsea-rows.csv}{}{\\name}\n\
             \\externaldocument[prefix-]{refs/supplement}\n\
             \\zexternaldocument[z-]{refs/zref}\n\
             \\pgfplotstableread[col sep=comma]{tables/curve.csv}\\curve\n\
             \\pgfplotstableread[col sep=comma]{data/kpathsea-curve.csv}\\sharedcurve\n\
             \\addplot+[blue] table[x=x,y=y] {tables/points.dat};\n\
             \\includestandalone{figures/standalone}\n\
             \\includemedia{Poster}{media/demo.mp4}\n\
             \\attachfile{artifacts/data.csv}\n\
             \\bibliography{refs}\n\
             \\bibliographystyle{custom}\n\
             \\addbibresource[datatype=bibtex]{bib/more.bib}\n\
             \\begin{document}\\input{values.dat}\\end{document}\n",
        )
        .expect("failed to write main source");
        fs::write(&data, [0xff]).expect("failed to write binary data dependency");
        fs::write(&refs, "@book{x,title={X}}\n").expect("failed to write bibliography");
        fs::write(&biber_refs, "@book{y,title={Y}}\n").expect("failed to write Biber bibliography");
        fs::write(&style, "ENTRY{}{}{}\n").expect("failed to write bibliography style");
        fs::write(&class, "\\NeedsTeXFormat{LaTeX2e}\n").expect("failed to write class");
        fs::write(&package, "\\newcommand{\\localpkg}{}\n").expect("failed to write package");
        fs::write(&figure, "%PDF placeholder\n").expect("failed to write figure");
        fs::write(&animation_frame_0, "not a real PNG\n")
            .expect("failed to write animation frame 0");
        fs::write(&animation_frame_1, "not a real PNG\n")
            .expect("failed to write animation frame 1");
        fs::write(&animation_frame_2, "not a real PNG\n")
            .expect("failed to write animation frame 2");
        fs::write(&svg, "<svg/>").expect("failed to write SVG");
        fs::write(&included_pdf, "%PDF supplement\n").expect("failed to write included PDF");
        fs::write(&snippet, "print('hello')\n").expect("failed to write snippet");
        fs::write(&listing, "{\"ok\": true}\n").expect("failed to write listing");
        fs::write(&kpathsea_listing, "{\"shared\": true}\n")
            .expect("failed to write Kpathsea listing");
        fs::write(&plot_points, "x y\n0 0\n1 1\n").expect("failed to write plot points");
        fs::write(&plot_curve, "x,y\n0,0\n1,1\n").expect("failed to write plot curve");
        fs::write(&kpathsea_curve, "x,y\n2,3\n").expect("failed to write Kpathsea plot curve");
        fs::write(&datatool_measurements, "name,value\nalpha,1\n")
            .expect("failed to write datatool measurements");
        fs::write(&csvsimple_rows, "name,value\nbeta,2\n").expect("failed to write csv rows");
        fs::write(&kpathsea_csv_rows, "name,value\ngamma,3\n")
            .expect("failed to write Kpathsea csv rows");
        fs::write(
            &external_aux,
            "\\relax\n\\@input{sections/chapter.aux}\n\\newlabel{x}{{1}{1}}\n",
        )
        .expect("failed to write external aux");
        fs::write(&external_nested_aux, "\\newlabel{nested}{{2}{2}}\n")
            .expect("failed to write nested external aux");
        fs::write(
            &zref_aux,
            "\\relax\n\\@input{sections/zchapter.aux}\n\\zref@newlabel{z}{}\n",
        )
        .expect("failed to write zref aux");
        fs::write(&zref_nested_aux, "\\zref@newlabel{znested}{}\n")
            .expect("failed to write nested zref aux");
        fs::write(&standalone, "\\input{figures/standalone-data.txt}\n")
            .expect("failed to write standalone source");
        fs::write(&standalone_data, "standalone data\n").expect("failed to write standalone data");
        fs::write(&media, "not a real mp4\n").expect("failed to write media");
        fs::write(&attachment, "value\n").expect("failed to write attachment");
        let options = watch_options(&main, &root);

        let paths = watch_dependency_paths(&options).expect("failed to read watch dependencies");

        assert!(
            paths.iter().any(|path| path.ends_with("values.dat")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("refs.bib")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("bib/more.bib")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("custom.bst")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("customclass.cls")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("localpkg.sty")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("figures/plot.pdf")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("figures/frames/frame-0.png")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("figures/frames/frame-1.png")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("figures/frames/frame-2.png")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("figures/icon.svg")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("figures/supplement.pdf")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("snippets/example.py")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("snippets/data.json")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("shared/data/kpathsea-listing.json")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("tables/points.dat")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("tables/curve.csv")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("shared/data/kpathsea-curve.csv")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("tables/measurements.csv")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("tables/rows.csv")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("shared/data/kpathsea-rows.csv")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("refs/supplement.aux")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("refs/sections/chapter.aux")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("refs/zref.aux")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("refs/sections/zchapter.aux")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("figures/standalone.tex")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("figures/standalone-data.txt")),
            "{paths:#?}"
        );
        assert!(
            paths.iter().any(|path| path.ends_with("media/demo.mp4")),
            "{paths:#?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("artifacts/data.csv")),
            "{paths:#?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_preamble_strips_metadata_and_inlines_macro_inputs() {
        let root = unique_temp_dir("tekai-hot-preview-preamble");
        fs::create_dir_all(root.join("content")).expect("failed to create content directory");
        fs::write(
            root.join("math_commands.tex"),
            "\\newcommand{\\vect}[1]{\\mathbf{#1}}\n",
        )
        .expect("failed to write macro input");
        fs::write(root.join("content").join("abstract.tex"), "Abstract body\n")
            .expect("failed to write abstract input");
        let source = "\\documentclass{article}\n\
            \\title{A title}\n\
            \\author{Alice \\And Bob}\n\
            \\icmlabstract{\\input{content/abstract}}\n\
            \\input{math_commands}\n\
            \\begin{document}Body\\end{document}\n";

        let preamble = hot_preview_preamble(&root, source)
            .expect("preamble generation failed")
            .expect("preamble should be generated");

        assert!(!preamble.contains("\\title"), "{preamble}");
        assert!(!preamble.contains("\\author"), "{preamble}");
        assert!(!preamble.contains("\\And"), "{preamble}");
        assert!(!preamble.contains("Abstract body"), "{preamble}");
        assert!(preamble.contains("\\newcommand{\\vect}"), "{preamble}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_moves_definition_only_document_inputs_to_preamble() {
        let root = unique_temp_dir("tekai-hot-preview-definitions");
        fs::create_dir_all(root.join("content")).expect("failed to create content directory");
        fs::write(
            root.join("document_commands.tex"),
            "\\newcommand{\\important}[1]{\\textbf{#1}}\n",
        )
        .expect("failed to write document commands");
        fs::write(root.join("content").join("body.tex"), "\\section{Body}\n")
            .expect("failed to write body");
        let source = "\\documentclass{article}\n\
            \\begin{document}\n\
            \\input{document_commands}\n\
            \\input{content/body}\n\
            \\end{document}\n";

        let definitions = hot_preview_definition_inputs(&root, source)
            .expect("definition input extraction failed");

        assert!(definitions.contains("\\important"), "{definitions}");
        assert!(!definitions.contains("\\section{Body}"), "{definitions}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_definition_scan_keeps_utf8_boundaries_and_byte_limit() {
        let root = unique_temp_dir("tekai-hot-preview-definition-utf8");
        fs::create_dir_all(&root).expect("failed to create definition fixture");
        fs::write(
            root.join("document_commands.tex"),
            "\\newcommand{\\beforelimit}{Before}\n",
        )
        .expect("failed to write early definition input");
        fs::write(
            root.join("other_commands.tex"),
            "\\newcommand{\\afterlimit}{After}\n",
        )
        .expect("failed to write late definition input");
        let early_input = "\\input{document_commands}\n";

        for ch in ['é', '界', '🙂'] {
            for split in 0..=ch.len_utf8() {
                let padding = "a".repeat(8_192 - split - early_input.len());
                let source = format!(
                    "\\begin{{document}}{early_input}{padding}{ch}\n\\input{{other_commands}}\n\\end{{document}}"
                );
                let definitions = hot_preview_definition_inputs(&root, &source)
                    .expect("definition scan must accept every UTF-8 boundary");
                assert!(definitions.contains("\\beforelimit"), "{ch} split {split}");
                assert!(!definitions.contains("\\afterlimit"), "{ch} split {split}");
            }
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_snippet_rejects_root_preamble_edits() {
        let root = unique_temp_dir("tekai-hot-preview-root-edit");
        let main = root.join("main.tex");
        let source = "\\documentclass{article}\n\
            \\newcommand{\\x}{1}\n\
            \\begin{document}\n\
            Before edit.\n\nAfter edit.\n\
            \\end{document}\n";
        let preamble_target = HotPreviewTarget {
            path: main.clone(),
            source: source.to_string(),
            edit_offset: source.find("\\newcommand").unwrap(),
        };
        let body_target = HotPreviewTarget {
            path: main.clone(),
            source: source.to_string(),
            edit_offset: source.find("After edit").unwrap(),
        };

        assert!(
            hot_preview_snippet(&main, &preamble_target)
                .expect("snippet extraction failed")
                .is_none()
        );
        let snippet = hot_preview_snippet(&main, &body_target)
            .expect("snippet extraction failed")
            .expect("body edit should produce a snippet");
        assert!(snippet.contains("After edit"), "{snippet}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_snippet_trims_an_unmatched_environment_tail() {
        let root = unique_temp_dir("tekai-hot-preview-environment-tail");
        let main = root.join("main.tex");
        let first_abstract_paragraph = "a".repeat(600);
        let second_abstract_paragraph = "b".repeat(600);
        let source = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\n\\begin{{abstract}}\n{first_abstract_paragraph}\n\n{second_abstract_paragraph}\n\\end{{abstract}}\n\n\\section{{Introduction}}\nEdited body text.\n\\end{{document}}\n"
        );
        let target = HotPreviewTarget {
            path: main.clone(),
            edit_offset: source.find("Introduction").unwrap(),
            source,
        };

        let snippet = hot_preview_snippet(&main, &target)
            .expect("snippet extraction failed")
            .expect("body edit should produce a snippet");

        assert!(snippet.contains("\\section{Introduction}"), "{snippet}");
        assert!(!snippet.contains("\\end{abstract}"), "{snippet}");
    }

    fn target_test_state() -> HotPreviewState {
        HotPreviewState {
            snapshots: HashMap::new(),
            #[cfg(test)]
            snapshot_reads: 0,
            static_document: None,
            warmed: false,
        }
    }

    #[test]
    fn hot_preview_preparation_uses_the_embedded_engine() {
        let root = unique_temp_dir("tekai-hot-preview-embedded-engine");
        fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\nA preview.\n\\end{document}\n",
        )
        .unwrap();
        let options = watch_options(&main, &root);
        let mut state = target_test_state();
        let document = state.prepare_document(&options, &[]).unwrap().unwrap();

        assert_eq!(document.build_options.engine, Engine::PdfLatex);
        assert_eq!(document.build_options.runner, Runner::Direct);
        assert_eq!(document.build_options.bib_mode, BibMode::None);
        assert_eq!(document.build_options.draft_prepass, DraftPrepass::Never);
        assert!(document.build_options.fast);
        assert!(document.build_options.once);
        assert!(document.build_options.force);
        assert!(document.build_options.precompile_preamble);
        assert_eq!(document.build_options.max_runs, 1);
        assert!(!document.build_options.synctex);
        assert!(document.build_options.main.ends_with(".tekai-hmr/main.tex"));
        assert_eq!(
            document.warm_out_dir,
            document.build_options.out_dir.join(HOT_PREVIEW_WARM_DIR)
        );
        assert!(document.build_options.main.is_file());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hot_preview_target_rejects_identical_sources_after_synchronization() {
        let root = unique_temp_dir("tekai-hot-preview-duplicate-target");
        fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        let body = root.join("body.tex");
        fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\\input{body}\\end{document}\n",
        )
        .unwrap();
        fs::write(&body, "Original body.\n").unwrap();
        let main = main.canonicalize().unwrap();
        let body = body.canonicalize().unwrap();
        let dependencies = [main.clone(), body.clone()];
        let mut state = target_test_state();
        state.synchronize_paths(dependencies.iter());

        for path in [&main, &body] {
            for _ in 0..3 {
                assert!(
                    state
                        .select_target(&main, &root.join("out"), std::slice::from_ref(path))
                        .unwrap()
                        .is_none()
                );
            }
        }
        assert_eq!(state.snapshots.len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hot_preview_target_keeps_genuine_body_edits() {
        let root = unique_temp_dir("tekai-hot-preview-body-target");
        fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        let before = "\\documentclass{article}\n\\begin{document}\nBefore edit.\n\\end{document}\n";
        fs::write(&main, before).unwrap();
        let main = main.canonicalize().unwrap();
        let mut state = target_test_state();
        state.synchronize_paths(std::iter::once(&main));
        let after = before.replace("Before", "After");
        fs::write(&main, &after).unwrap();

        let target = state
            .select_target(&main, &root.join("out"), std::slice::from_ref(&main))
            .unwrap()
            .expect("a genuine body edit must still select a target");
        assert_eq!(target.path, main);
        assert_eq!(target.source, after);
        assert_eq!(target.edit_offset, after.find("After edit").unwrap());
        let snippet = hot_preview_snippet(&main, &target).unwrap().unwrap();
        assert!(snippet.contains("After edit."), "{snippet}");
        assert_eq!(state.snapshots.get(&main).unwrap().source, before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hot_preview_target_keeps_unknown_snapshots_and_prewarm_defaults() {
        let root = unique_temp_dir("tekai-hot-preview-unknown-target");
        fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        let body = root.join("body.tex");
        let source = "\\documentclass{article}\n\\begin{document}Body\\end{document}\n";
        let body_source = "Unknown body source.\n";
        fs::write(&main, source).unwrap();
        fs::write(&body, body_source).unwrap();
        let main = main.canonicalize().unwrap();
        let body = body.canonicalize().unwrap();
        let mut state = target_test_state();
        let root_offset = source.find("\\begin{document}").unwrap() + "\\begin{document}".len();

        for changed in [vec![main.clone()], Vec::new()] {
            let target = state
                .select_target(&main, &root.join("out"), &changed)
                .unwrap()
                .expect("an unknown root or prewarm must retain its default target");
            assert_eq!(target.path, main);
            assert_eq!(target.source, source);
            assert_eq!(target.edit_offset, root_offset);
        }
        let target = state
            .select_target(&main, &root.join("out"), std::slice::from_ref(&body))
            .unwrap()
            .expect("an unknown included source must retain its default target");
        assert_eq!(target.path, body);
        assert_eq!(target.source, body_source);
        assert_eq!(target.edit_offset, body_source.len() / 2);
        assert!(state.snapshots.is_empty());
        state.synchronize_paths([main.clone(), body].iter());
        let target = state
            .select_target(&main, &root.join("out"), &[])
            .unwrap()
            .expect("prewarm must remain available with synchronized snapshots");
        assert_eq!(target.edit_offset, root_offset);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hot_preview_target_rejects_duplicate_after_preamble_fallback() {
        let root = unique_temp_dir("tekai-hot-preview-preamble-duplicate");
        fs::create_dir_all(&root).unwrap();
        let main = root.join("main.tex");
        let before = "\\documentclass{article}\n\\newcommand{\\rotation}{1}\n\\begin{document}\n\\input{body}\n\\end{document}\n";
        fs::write(&main, before).unwrap();
        let main = main.canonicalize().unwrap();
        let mut state = target_test_state();
        state.synchronize_paths(std::iter::once(&main));
        let after = before.replace("{1}", "{2}");
        fs::write(&main, &after).unwrap();

        let target = state
            .select_target(&main, &root.join("out"), std::slice::from_ref(&main))
            .unwrap()
            .expect("the preamble edit must be detected before fallback");
        assert!(target.edit_offset < after.find("\\begin{document}").unwrap());
        assert!(hot_preview_snippet(&main, &target).unwrap().is_none());
        // Watch refreshes the snapshot after the ordinary full-build fallback.
        state.synchronize_paths(std::iter::once(&main));
        assert!(
            state
                .select_target(&main, &root.join("out"), std::slice::from_ref(&main))
                .unwrap()
                .is_none()
        );
        assert_eq!(state.snapshots.get(&main).unwrap().source, after);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hot_preview_rejects_mixed_or_structural_change_sets() {
        let root = unique_temp_dir("tekai-hot-preview-structural-change");
        fs::create_dir_all(&root).expect("failed to create temp directory");
        let main = root.join("main.tex");
        let commands = root.join("document_commands.tex");
        fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}Body\\end{document}\n",
        )
        .expect("failed to write root source");
        fs::write(&commands, "\\newcommand{\\x}{1}\n").expect("failed to write structural source");
        let main = main.canonicalize().unwrap();
        let mut state = HotPreviewState {
            snapshots: HashMap::new(),
            #[cfg(test)]
            snapshot_reads: 0,
            static_document: None,
            warmed: true,
        };

        let target = state
            .select_target(&main, &root.join("out"), &[commands])
            .expect("target selection failed");

        assert!(target.is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn output_dir_canonicalizes_an_existing_symlinked_parent() {
        let root = unique_temp_dir("tekai-watch-output-symlink");
        let actual = root.join("actual");
        let alias = root.join("alias");
        fs::create_dir_all(&actual).expect("failed to create actual output parent");
        std::os::unix::fs::symlink(&actual, &alias)
            .expect("failed to create output parent symlink");

        let output = absolute_output_dir(&alias.join("out")).expect("failed to resolve output");

        assert_eq!(output, actual.canonicalize().unwrap().join("out"));
        let _ = fs::remove_dir_all(root);
    }

    fn watch_options(main: &Path, root: &Path) -> WatchOptions {
        WatchOptions {
            main: main.to_path_buf(),
            root: root.to_path_buf(),
            build_options: BuildOptions {
                main: main.to_path_buf(),
                job_name: None,
                engine: Engine::PdfLatex,
                runner: Runner::Direct,
                bib_mode: BibMode::Auto,
                out_dir: root.join("out"),
                fast: false,
                draft_prepass: DraftPrepass::Never,
                once: false,
                max_runs: 8,
                force: false,
                precompile_preamble: false,
                synctex: false,
                shell_escape: false,
                external_tools: true,
                quiet: true,
                print_command: false,
            },
            final_build_options: None,
            final_after_idle: None,
            lint_config: LintConfig::default(),
            lint: true,
            fail_on_warnings: true,
            report_json: false,
        }
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "{}-{}-{}-{}",
            prefix,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before UNIX epoch")
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }
}
