//! Foreground file watching with one warm encoder and serial refresh transactions.
use super::{emit_json, freshness, index_setup};
use crate::{registered_root, services::Encoder};
use laravel::{
    Result,
    console::{clap, command},
    container::Inject,
};
use notify::Watcher;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(clap::Parser)]
#[command(name = "watch")]
pub(crate) struct Watch {
    /// Registered directories to watch, or the nearest registered checkout.
    #[arg(conflicts_with = "all_roots")]
    roots: Vec<PathBuf>,
    /// Watch every registered root for the selected model.
    #[arg(long)]
    all_roots: bool,
    /// Quiet time before refreshing a changed root.
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(50..=10_000))]
    debounce_ms: u64,
    /// Register explicitly named roots during the initial sync.
    #[arg(long)]
    register: bool,
    /// Emit lifecycle and refresh events as NDJSON.
    #[arg(long)]
    json: bool,
}

fn emit(json: bool, event: serde_json::Value) -> Result<()> {
    if json {
        emit_json(&event)?;
    } else if event["event"] == "error" {
        eprintln!(
            "{}: {}",
            event["root"].as_str().unwrap_or("watch"),
            event["message"].as_str().unwrap_or("watch failed")
        );
    } else {
        eprintln!(
            "{} {}",
            event["event"].as_str().unwrap_or("watch"),
            event.get("root").and_then(|v| v.as_str()).unwrap_or("")
        );
    }
    Ok(())
}

const EVENT_CAPACITY: usize = 256;
type WatchEvent = (Instant, notify::Result<notify::Event>);

#[derive(Clone)]
struct EventIntake {
    sender: tokio::sync::mpsc::Sender<WatchEvent>,
    rescan: Arc<AtomicBool>,
}

impl EventIntake {
    fn send(&self, event: notify::Result<notify::Event>) {
        // This flag survives a full queue and is independent of backend delivery.
        if event.as_ref().is_err() {
            self.rescan.store(true, Ordering::Release);
        }
        if self.sender.try_send((Instant::now(), event)).is_err() {
            self.rescan.store(true, Ordering::Release);
        }
    }
}

const RETRY_INITIAL: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Retry {
    delay: Duration,
}

impl Retry {
    fn fail(&mut self, now: Instant) -> Instant {
        self.delay = if self.delay.is_zero() {
            RETRY_INITIAL
        } else {
            (self.delay * 2).min(RETRY_MAX)
        };
        now + self.delay
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
struct Pending {
    scan_at: Option<Instant>,
    first_scan_at: Option<Instant>,
    admission_at: Option<Instant>,
    scan_retry: Retry,
    admission_retry: Retry,
}

impl Pending {
    fn record(&mut self, admitted: bool, relevant: bool, at: Instant, debounce: Duration) {
        if admitted {
            // A retry already covers the entire root. New edits must neither
            // bypass its backoff nor postpone it with a fresh debounce window.
            if self.scan_retry.delay.is_zero() {
                let first = *self.first_scan_at.get_or_insert(at);
                self.scan_at = Some((at + debounce).min(first + debounce * 4));
            }
        } else if relevant {
            // Filtered activity can follow an admission settings change.
            self.admission_at.get_or_insert(at + debounce);
        }
    }

    fn take_scan(&mut self) {
        self.scan_at = None;
        self.first_scan_at = None;
    }

    fn retry_scan(&mut self, now: Instant) {
        self.scan_at = Some(self.scan_retry.fail(now));
    }

    fn retry_admission(&mut self, now: Instant) {
        self.admission_at = Some(self.admission_retry.fail(now));
    }

    fn deregistered(&mut self) {
        if !self.scan_retry.delay.is_zero() {
            self.take_scan();
        }
        self.admission_at = None;
        self.scan_retry.reset();
        self.admission_retry.reset();
    }
}

fn relevant_event(event: &notify::Event, root: &Path) -> bool {
    !matches!(event.kind, notify::EventKind::Access(_))
        && event.paths.iter().any(|path| {
            path.strip_prefix(root).is_ok_and(|relative| {
                !relative.starts_with(".git") || relative == Path::new(".git/info/exclude")
            })
        })
}

fn classify_event(
    event: &notify::Event,
    roots: Vec<(PathBuf, bool)>,
) -> Vec<(PathBuf, bool, bool)> {
    let unknown_rescan = event.need_rescan()
        && !roots
            .iter()
            .any(|(root, _)| event.paths.iter().any(|path| path.starts_with(root)));
    roots
        .into_iter()
        .map(|(root, include_ignored)| {
            let relevant = relevant_event(event, &root);
            let admitted = unknown_rescan || schedules_refresh(event, &root, include_ignored);
            (root, admitted, relevant)
        })
        .collect()
}

fn due_root<T>(selected: &BTreeMap<PathBuf, (T, Pending)>, now: Instant) -> Option<PathBuf> {
    selected
        .iter()
        .filter_map(|(root, (_, pending))| {
            pending.scan_at.filter(|at| *at <= now).map(|at| (at, root))
        })
        .min()
        .map(|(_, root)| root.clone())
}

#[command(long_running)]
impl Watch {
    async fn handle(
        self,
        encoder: Inject<Encoder>,
        migrations: Inject<laravel::db::Migrations>,
    ) -> Result<()> {
        index_setup::prepare_database(&migrations, false).await?;
        let name = encoder.indexed_name()?;
        let mut roots = self.roots;
        if self.all_roots {
            let mut tx = crate::evidence::snapshot().await?;
            roots = tx
                .query("SELECT path FROM roots WHERE model=$1 ORDER BY path")
                .bind(name)
                .select()
                .await?
                .into_iter()
                .map(|row| Ok(PathBuf::from(row.try_get::<String>("path")?)))
                .collect::<Result<Vec<_>>>()?;
            tx.commit().await?;
        } else if roots.is_empty() {
            roots = registered_root::nearest_ancestor(name, &std::env::current_dir()?)
                .await?
                .into_iter()
                .collect();
        }
        crate::require!(
            !roots.is_empty(),
            "watch requires a registered root; run semlar index . first or pass a root with --register"
        );
        let mut selected = BTreeMap::new();
        for root in roots {
            let status = registered_root::status(name, &root).await?;
            crate::require!(
                status.registered || self.register,
                "root is not registered: {}; run semlar index first or use --register",
                root.display()
            );
            let root = root.canonicalize()?;
            selected.insert(root, (status, Pending::default()));
        }
        // Install watches before initial sync so edits during synchronization are retained.
        let (sender, mut events) = tokio::sync::mpsc::channel(EVENT_CAPACITY);
        let rescan = Arc::new(AtomicBool::new(false));
        let intake = EventIntake {
            sender,
            rescan: rescan.clone(),
        };
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                intake.send(event);
            })?;
        for root in selected.keys() {
            watcher.watch(root, notify::RecursiveMode::Recursive)?;
        }
        let model = encoder.load_indexed().await?;
        // Register the signal listener before starting work and never cancel refresh futures.
        let shutdown = shutdown()?;
        tokio::pin!(shutdown);
        for (status, _) in selected.values() {
            tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                _ = std::future::ready(()) => {},
            }
            if !status.registered {
                crate::store::refresh_with_admission(
                    &[status.root.clone().into()],
                    &model,
                    status.notes_only,
                    Some(status.include_ignored),
                )
                .await?;
                continue;
            }
            let refreshed = freshness::refresh_root(&model, status).await?;
            let mut event = serde_json::to_value(refreshed)?;
            event["event"] = "refreshed".into();
            emit(self.json, event)?;
        }
        emit(
            self.json,
            serde_json::json!({"event":"ready", "model":name,
            "roots":selected.keys().collect::<Vec<_>>() }),
        )?;
        let debounce = Duration::from_millis(self.debounce_ms);
        let mut tick = tokio::time::interval(Duration::from_millis(25));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => { break; }
                _ = tick.tick() => {
                    if rescan.swap(false, Ordering::AcqRel) {
                        for (_, pending) in selected.values_mut() {
                            pending.record(true, true, Instant::now(), debounce);
                        }
                    }
                    // Filtered activity may follow a manual admission change.
                    // Check settings once after debounce, with no idle polling
                    // and no disk scan unless the stored admission changed.
                    let now = Instant::now();
                    let due_settings = selected.iter_mut()
                        .filter_map(|(root, (status, pending))| {
                            pending.admission_at.filter(|at| *at <= now)
                                .map(|at| (at, root, status, pending))
                        })
                        .min_by(|a, b| (a.0, &*a.1).cmp(&(b.0, &*b.1)));
                    if let Some((_, root, status, pending)) = due_settings {
                        pending.admission_at = None;
                        match registered_root::admission(name, root).await {
                            Ok(Some((notes_only, include_ignored))) => {
                                pending.admission_retry.reset();
                                if include_ignored != status.include_ignored || notes_only != status.notes_only {
                                    pending.record(true, true, Instant::now(), Duration::ZERO);
                                }
                                status.notes_only = notes_only;
                                status.include_ignored = include_ignored;
                            }
                            Ok(None) => pending.deregistered(),
                            Err(error) => {
                                pending.retry_admission(Instant::now());
                                emit(self.json, serde_json::json!({"event":"error", "root":root,
                                    "message":error.to_string()}))?;
                            }
                        }
                    }
                    // Return to signal selection between roots. A pending shutdown
                    // finishes only the transaction that was already in flight.
                    let due = due_root(&selected, Instant::now());
                    if let Some(root) = due {
                        let pending = &mut selected.get_mut(&root).unwrap().1;
                        pending.take_scan();
                        let sync = async {
                            let state = registered_root::check_freshness(name, &root).await?;
                            if !state.snapshot.registered { return Ok::<_, laravel::Error>((false, None)); }
                            if state.fresh { return Ok((true, None)); }
                            freshness::refresh_root(&model, &state.snapshot).await.map(|refreshed| (true, Some(refreshed)))
                        }.await;
                        match sync {
                            Ok((true, refreshed)) => {
                                pending.scan_retry.reset();
                                if let Some(refreshed) = refreshed {
                                    let mut event = serde_json::to_value(refreshed)?;
                                    event["event"] = "refreshed".into();
                                    emit(self.json, event)?;
                                }
                            }
                            Ok((false, _)) => {
                                pending.deregistered();
                                emit(self.json, serde_json::json!({"event":"error", "root":root,
                                    "message":"root is no longer registered; run semlar index to register it again"}))?;
                            }
                            Err(error) => {
                                pending.retry_scan(Instant::now());
                                emit(self.json, serde_json::json!({"event":"error", "root":root,
                                    "message":error.to_string()}))?;
                            }
                        }
                    }
                }
                event = events.recv() => {
                    let Some((at, event)) = event else { break; };
                    match event {
                        Ok(event) => {
                            let roots: Vec<_> = selected.iter().map(|(root, (status, _))|
                                (root.clone(), status.include_ignored)).collect();
                            // Ignore matching and metadata reads can block on disk.
                            let admissions = tokio::task::spawn_blocking(move || classify_event(&event, roots)).await?;
                            for (root, admitted, relevant) in admissions {
                                selected.get_mut(&root).unwrap().1.record(admitted, relevant, at, debounce);
                            }
                        }
                        Err(error) => emit(self.json, serde_json::json!({"event":"error", "message":error.to_string()}))?,
                    }
                }
            }
        }
        drop(watcher);
        Ok(())
    }
}

/// Missing paths and both sides of renames remain relevant. Exclusion is based
/// on path components first so deleted build directories cannot trigger scans.
fn schedules_refresh(event: &notify::Event, root: &Path, include_ignored: bool) -> bool {
    if event.need_rescan() {
        return event.paths.is_empty() || event.paths.iter().any(|path| path.starts_with(root));
    }
    if matches!(event.kind, notify::EventKind::Access(_)) {
        return false;
    }
    event.paths.iter().any(|path| {
        let Ok(relative) = path.strip_prefix(root) else {
            return false;
        };
        if relative.as_os_str().is_empty() {
            return true;
        }
        // This rule file changes admission for the whole checkout even though
        // its containing metadata directory is normally excluded.
        if relative == Path::new(".git/info/exclude") {
            return true;
        }
        if relative.starts_with(".git") {
            return false;
        }
        let ignore_rules = matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some(".gitignore" | ".ignore")
        );
        // None of the directory names pruned by the walker are admitted
        // source filenames. This also handles a removed or renamed directory
        // whose type the backend can no longer report.
        if relative.components().any(|component| {
            crate::store::excluded_source_directory(component.as_os_str(), include_ignored)
        }) {
            return false;
        }
        let metadata = std::fs::symlink_metadata(path).ok();
        if !ignore_rules
            && metadata.as_ref().is_some_and(|m| m.is_file())
            && !crate::passages::supported(path)
        {
            return false;
        }
        // Removing a file or replacing it with a symlink can retire indexed
        // passages. In both cases check the surviving parent for admission.
        let check_parent = ignore_rules || metadata.is_none_or(|m| m.is_symlink());
        let candidate = if check_parent {
            path.parent().unwrap_or(root)
        } else {
            path
        };
        admitted_event_path(root, candidate, include_ignored)
    })
}

/// Reuse ignore's full precedence and hidden-file whitelist semantics. Only
/// inspect the candidate's branch. Pruned build directories never
/// reach this walk. Missing leaves use their nearest surviving parent so
/// deletions of indexed sources remain conservative.
fn admitted_event_path(root: &Path, path: &Path, include_ignored: bool) -> bool {
    let mut surviving = path;
    while !surviving.exists() && surviving != root {
        surviving = surviving.parent().unwrap_or(root);
    }
    let branch = surviving.to_owned();
    crate::store::source_walker(root, include_ignored, move |candidate| {
        branch.starts_with(candidate)
    })
    .build()
    .any(|entry| match entry {
        Ok(entry) => entry.path() == surviving,
        // A transient traversal error must not hide a real source edit.
        Err(_) => true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::{
        Event, EventKind,
        event::{AccessKind, CreateKind, Flag, ModifyKind, RemoveKind, RenameMode},
    };

    #[test]
    fn audit_retries_back_off_without_events_and_reset() {
        let now = Instant::now();
        let mut pending = Pending::default();
        pending.retry_admission(now);
        pending.retry_scan(now);
        assert_eq!(pending.admission_at, Some(now + RETRY_INITIAL));
        assert_eq!(pending.scan_at, Some(now + RETRY_INITIAL));
        for _ in 0..12 {
            pending.retry_admission(now);
            pending.retry_scan(now);
        }
        assert_eq!(pending.admission_at, Some(now + RETRY_MAX));
        assert_eq!(pending.scan_at, Some(now + RETRY_MAX));
        pending.admission_retry.reset();
        pending.scan_retry.reset();
        pending.retry_admission(now);
        pending.retry_scan(now);
        assert_eq!(pending.admission_at, Some(now + RETRY_INITIAL));
        assert_eq!(pending.scan_at, Some(now + RETRY_INITIAL));
        pending.deregistered();
        assert!(pending.admission_at.is_none());
        assert!(pending.scan_at.is_none());
        pending.retry_scan(now);
        assert_eq!(pending.scan_at, Some(now + RETRY_INITIAL));
    }

    #[test]
    fn audit_retry_deadline_survives_events_and_other_roots_are_due() {
        let now = Instant::now();
        let mut selected = BTreeMap::new();
        selected.insert(PathBuf::from("a"), ((), Pending::default()));
        selected.insert(PathBuf::from("b"), ((), Pending::default()));
        let a = &mut selected.get_mut(Path::new("a")).unwrap().1;
        a.retry_scan(now);
        a.retry_admission(now);
        a.record(true, true, now, Duration::from_millis(50));
        a.record(false, true, now, Duration::from_millis(50));
        assert_eq!(a.scan_at, Some(now + RETRY_INITIAL));
        a.record(true, true, now, Duration::from_secs(10));
        assert_eq!(a.scan_at, Some(now + RETRY_INITIAL));
        assert_eq!(a.admission_at, Some(now + RETRY_INITIAL));
        selected.get_mut(Path::new("b")).unwrap().1.record(
            true,
            true,
            now,
            Duration::from_millis(50),
        );
        assert_eq!(
            due_root(&selected, now + Duration::from_millis(50)),
            Some("b".into())
        );
        selected.get_mut(Path::new("b")).unwrap().1.take_scan();
        assert_eq!(due_root(&selected, now + RETRY_INITIAL), Some("a".into()));
    }

    #[test]
    fn continuous_edits_keep_a_hard_deadline_and_due_roots_are_fair() {
        let first = Instant::now();
        let debounce = Duration::from_millis(100);
        let mut selected = BTreeMap::new();
        for name in ["a", "b"] {
            selected.insert(PathBuf::from(name), ((), Pending::default()));
        }
        for step in 0..8 {
            for (_, pending) in selected.values_mut() {
                pending.record(true, true, first + debounce * step, debounce);
            }
        }
        let due = first + debounce * 4;
        assert_eq!(due_root(&selected, due), Some("a".into()));
        selected.get_mut(Path::new("a")).unwrap().1.take_scan();
        selected
            .get_mut(Path::new("a"))
            .unwrap()
            .1
            .record(true, true, due, debounce);
        assert_eq!(due_root(&selected, due), Some("b".into()));
        assert_eq!(selected[Path::new("b")].1.scan_at, Some(due));
    }

    #[test]
    fn backend_rescans_cover_unknown_roots_and_confine_known_roots() {
        let roots = vec![(PathBuf::from("a"), false), (PathBuf::from("b"), false)];
        let unknown = Event::new(EventKind::Any)
            .set_flag(Flag::Rescan)
            .add_path("elsewhere".into());
        assert!(
            classify_event(&unknown, roots.clone())
                .iter()
                .all(|(_, admitted, _)| *admitted)
        );
        let known = Event::new(EventKind::Any)
            .set_flag(Flag::Rescan)
            .add_path("a/work.rs".into());
        let admissions = classify_event(&known, roots);
        assert!(admissions[0].1);
        assert!(!admissions[1].1);
    }

    #[test]
    fn overflow_and_errors_retain_rescans_outside_the_bounded_queue() {
        let (sender, mut events) = tokio::sync::mpsc::channel(EVENT_CAPACITY);
        let rescan = Arc::new(AtomicBool::new(false));
        let intake = EventIntake {
            sender,
            rescan: rescan.clone(),
        };
        for _ in 0..EVENT_CAPACITY {
            intake.send(Ok(Event::new(EventKind::Any)));
        }
        assert!(!rescan.load(Ordering::Acquire));
        intake.send(Ok(Event::new(EventKind::Any).set_flag(Flag::Rescan)));
        assert!(rescan.swap(false, Ordering::AcqRel));
        intake.send(Err(notify::Error::generic("backend error")));
        assert!(rescan.load(Ordering::Acquire));
        let mut count = 0;
        while events.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, EVENT_CAPACITY);
    }

    #[test]
    fn excluded_churn_schedules_no_scans_but_source_changes_do() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for name in [
            "target",
            "vendor",
            "node_modules",
            "dist",
            "build",
            "__pycache__",
            "venv",
            ".git",
        ] {
            let path = root.join(name);
            std::fs::create_dir(&path)?;
            for event in [
                Event::new(EventKind::Create(CreateKind::Folder)).add_path(path.clone()),
                Event::new(EventKind::Remove(RemoveKind::File)).add_path(path.join("gone.rs")),
                Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(path.clone()),
                Event::new(EventKind::Modify(ModifyKind::Any)).add_path(path.join("new.rs")),
            ] {
                assert!(!schedules_refresh(&event, root, false), "{event:?}");
            }
        }
        std::fs::create_dir(root.join("ignored"))?;
        std::fs::write(root.join("ignored/work.rs"), "fn ignored() {}\n")?;
        std::fs::write(root.join("ignored-file.rs"), "fn ignored_file() {}\n")?;
        std::fs::write(root.join(".visible.rs"), "fn visible() {}\n")?;
        std::fs::create_dir(root.join(".visible-dir"))?;
        std::fs::write(root.join(".visible-dir/work.rs"), "fn visible_child() {}\n")?;
        std::fs::write(
            root.join(".gitignore"),
            "ignored/\nignored-file.rs\n!.visible.rs\n!.visible-dir/\n!.visible-dir/**\n!.git/\n!.git/**\n",
        )?;
        let metadata =
            Event::new(EventKind::Create(CreateKind::Folder)).add_path(root.join(".git"));
        assert!(!schedules_refresh(&metadata, root, false));
        assert!(!relevant_event(&metadata, root));
        assert!(!schedules_refresh(&metadata, root, true));
        let removed_folder =
            Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(root.join("target-deleted"));
        // A known excluded leaf must still be filtered after it disappears.
        let removed_build =
            Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(root.join("target"));
        std::fs::remove_dir(root.join("target"))?;
        assert!(!schedules_refresh(&removed_build, root, false));
        assert!(schedules_refresh(&removed_folder, root, false));
        let removed_unknown =
            Event::new(EventKind::Remove(RemoveKind::Any)).add_path(root.join("target"));
        assert!(!schedules_refresh(&removed_unknown, root, false));
        let ignored_file =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("ignored-file.rs"));
        assert!(!schedules_refresh(&ignored_file, root, false));
        assert!(schedules_refresh(&ignored_file, root, true));
        let visible =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join(".visible.rs"));
        assert!(schedules_refresh(&visible, root, false));
        let ignored =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("ignored/work.rs"));
        assert!(!schedules_refresh(&ignored, root, false));
        assert!(schedules_refresh(&ignored, root, true));
        let admitted =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("work.rs"));
        assert!(schedules_refresh(&admitted, root, false));
        let build =
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("target/work.rs"));
        assert!(schedules_refresh(&build, root, true));
        Ok(())
    }

    #[test]
    fn deletions_renames_rules_and_explicit_rescans_are_retained() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for kind in [
            EventKind::Remove(RemoveKind::File),
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
        ] {
            let event = Event::new(kind)
                .add_path(root.join("target/old.rs"))
                .add_path(root.join("new.rs"));
            assert!(schedules_refresh(&event, root, false));
        }
        #[cfg(unix)]
        {
            std::fs::write(root.join("destination"), "outside indexed source")?;
            std::os::unix::fs::symlink(root.join("destination"), root.join("retired.rs"))?;
            let replaced =
                Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("retired.rs"));
            assert!(schedules_refresh(&replaced, root, false));
        }
        for name in [".gitignore", ".ignore", ".git/info/exclude"] {
            assert!(schedules_refresh(
                &Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join(name)),
                root,
                false
            ));
        }
        let access = Event::new(EventKind::Access(AccessKind::Any)).add_path(root.join("work.rs"));
        assert!(!schedules_refresh(&access, root, false));
        assert!(schedules_refresh(
            &access.set_flag(Flag::Rescan),
            root,
            false
        ));
        assert!(!schedules_refresh(
            &Event::new(EventKind::Any).add_path(root.with_extension("outside")),
            root,
            false
        ));
        Ok(())
    }
}

fn shutdown() -> std::io::Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    {
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        Ok(async move {
            tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
        })
    }
    #[cfg(not(unix))]
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}
