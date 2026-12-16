//! Background work reporting back to the run loop: scans, analysis,
//! partial refreshes and the channels the loop selects over.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::Poll;

use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use gravityfile_scan::ScanProgress;

use super::constants::MAX_PARKED_SCANS;
use super::state::{AppMode, ParkedScan, ScanResult, UserSettings, View};
use super::{App, Background, deletion, scanning, state};
use crate::ui::TreeState;

impl App {
    /// Whether any background task can still report back.
    pub(super) fn has_background(&self) -> bool {
        self.scan_rx.is_some()
            || self.op_rx.is_some()
            || self.take_rx.is_some()
            || self.preview_rx.is_some()
            || self.archive_rx.is_some()
            || self.refresh_rx.is_some()
            || !self.listings.is_empty()
            || self.resolves_in_flight > 0
            || !self.parked_scans.is_empty()
            || !self.saves_queued.is_empty()
            || self.history_rx.is_some()
            || self.hooks_in_flight > 0
            || self.completions_in_flight > 0
    }

    /// The next result from a background task. Never completes when
    /// [`Self::has_background`] is false.
    pub(super) async fn next_background(&mut self) -> Background {
        tokio::select! {
            result = async {
                self.scan_rx.as_mut().expect("guarded scan receiver").recv().await
            }, if self.scan_rx.is_some() => Background::Scan(result),
            result = async {
                self.op_rx.as_mut().expect("guarded operation receiver").recv().await
            }, if self.op_rx.is_some() => Background::Operation(result),
            take = async {
                self.take_rx.as_mut().expect("guarded take receiver").recv().await
            }, if self.take_rx.is_some() => Background::Take(take),
            preview = async {
                self.preview_rx.as_mut().expect("guarded preview receiver").await.ok()
            }, if self.preview_rx.is_some() => Background::Preview(preview),
            archive = async {
                self.archive_rx.as_mut().expect("guarded archive receiver").await.ok()
            }, if self.archive_rx.is_some() => Background::Archive(archive),
            refreshed = async {
                self.refresh_rx.as_mut().expect("guarded refresh receiver").await.ok()
            }, if self.refresh_rx.is_some() => Background::Refresh(refreshed),
            listed = self.listing_rx.recv(), if !self.listings.is_empty() => Background::Listed(listed),
            resolved = self.resolve_rx.recv(), if self.resolves_in_flight > 0 => Background::Resolved(resolved),
            completed = self.completion_rx.recv(), if self.completions_in_flight > 0 => Background::Completed(completed),
            (root, result) = next_parked(&mut self.parked_scans), if !self.parked_scans.is_empty() => Background::Parked(root, result),
            saved = self.settings_saved_rx.recv(), if !self.saves_queued.is_empty() => Background::Saved(saved),
            previous = async {
                self.history_rx.as_mut().expect("guarded history receiver").await.ok()
            }, if self.history_rx.is_some() => Background::History(previous),
            results = self.hook_rx.recv(), if self.hooks_in_flight > 0 => Background::Hooks(results),
            loaded = self.plugins_rx.recv(), if self.plugins_loading => Background::PluginsLoaded(loaded),
            else => std::future::pending().await,
        }
    }

    pub(super) fn handle_background(&mut self, background: Background) {
        // Progress arrives far faster than it can be read: a scan reports every
        // thousand entries. Keep the latest and let the tick draw it, so a
        // large scan does not turn into hundreds of full redraws a second.
        let progress_only = matches!(
            &background,
            Background::Scan(Some(ScanResult::Progress(_)))
                | Background::Operation(Some(
                    ScanResult::OperationProgress(_) | ScanResult::DeletionProgress(_)
                ))
                | Background::Parked(_, Some(ScanResult::Progress(_)))
        );
        match background {
            Background::Scan(Some(result)) | Background::Operation(Some(result)) => {
                self.handle_scan_result(result)
            }
            Background::Scan(None) => self.handle_scan_channel_closed(),
            Background::Operation(None) => self.handle_operation_channel_closed(),
            Background::Take(take) => {
                self.take_rx = None;
                if let Some(ScanResult::TakeComplete { path, result }) = take {
                    self.finish_take(path, result);
                } else {
                    self.error =
                        Some("Create-and-enter ended without completion; outcome unknown".into());
                }
            }
            Background::Preview(preview) => self.finish_preview(preview),
            Background::Archive(archive) => self.finish_archive_task(archive),
            Background::Refresh(refreshed) => {
                self.refresh_rx = None;
                self.apply_refresh(refreshed.unwrap_or_default());
            }
            Background::Hooks(results) => self.finish_hook(results.unwrap_or_default()),
            Background::PluginsLoaded(load) => self.finish_plugin_load(load.unwrap_or_default()),
            Background::History(previous) => {
                self.history_rx = None;
                self.history_baseline = previous.flatten();
            }
            // The App holds a sender, so the channel never closes.
            Background::Saved(saved) => self.finish_settings_save(saved),
            Background::Parked(root, result) => self.handle_parked_scan(&root, result),
            Background::Resolved(resolved) => {
                self.resolves_in_flight = self.resolves_in_flight.saturating_sub(1);
                if let Some(resolved) = resolved {
                    self.finish_resolve(resolved);
                }
            }
            Background::Completed(completed) => {
                self.completions_in_flight = self.completions_in_flight.saturating_sub(1);
                if let Some(completed) = completed {
                    self.finish_completion(completed);
                }
            }
            Background::Listed(listed) => {
                if let Some(listed) = listed {
                    self.finish_listing(listed);
                }
            }
        }
        // Changes that waited for this task can be picked up now.
        if !self.queued_refresh.is_empty() {
            self.refresh_paths(Vec::new());
        }
        self.finish_pending_quit();
        if !progress_only {
            self.needs_redraw = true;
        }
    }

    /// Write the settings (the bookmarks, when they change) to disk without
    /// holding up the interface.
    pub(super) fn save_bookmarks(&mut self) {
        self.queue_settings_save("bookmarks");
    }

    /// Queue a write of the current settings, which `what` names in the error
    /// shown if it fails. Snapshots are taken now and written one after
    /// another in the order they were taken, so a quick second change cannot
    /// be overwritten by the first, and the last write holds the latest state.
    pub(super) fn queue_settings_save(&mut self, what: &'static str) {
        let settings = self.user_settings.clone();
        let writer = Arc::clone(&self.settings_writer);
        // Without a runtime there is no loop to report to; write in place.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let result = writer(&settings).map_err(|error| error.to_string());
            self.report_settings_save(what, result);
            return;
        };
        let queue = self.settings_queue.get_or_insert_with(|| {
            let (queue, mut queued) = mpsc::unbounded_channel::<UserSettings>();
            let done = self.settings_saved_tx.clone();
            runtime.spawn(async move {
                while let Some(settings) = queued.recv().await {
                    let writer = Arc::clone(&writer);
                    let result = tokio::task::spawn_blocking(move || writer(&settings))
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|written| written.map_err(|error| error.to_string()));
                    if done.send(result).is_err() {
                        break;
                    }
                }
            });
            queue
        });
        if queue.send(settings).is_ok() {
            self.saves_queued.push_back(what);
        }
    }

    /// A queued settings write finished.
    pub(super) fn finish_settings_save(&mut self, saved: Option<Result<(), String>>) {
        match saved {
            Some(result) => {
                let what = self.saves_queued.pop_front().unwrap_or("settings");
                self.report_settings_save(what, result);
            }
            None => {
                self.saves_queued.clear();
                self.report_settings_save("settings", Err("the writer stopped".into()));
            }
        }
    }

    fn report_settings_save(&mut self, what: &str, result: Result<(), String>) {
        if let Err(error) = result {
            self.error = Some(format!("Failed to save {what}: {error}"));
        }
        self.needs_redraw = true;
    }

    /// Wait (briefly) for settings writes still queued, so quitting right
    /// after a change does not lose it.
    pub(super) async fn flush_settings_saves(&mut self) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !self.saves_queued.is_empty() {
            match tokio::time::timeout_at(deadline, self.settings_saved_rx.recv()).await {
                Ok(saved) => self.finish_settings_save(saved),
                Err(_) => break,
            }
        }
    }

    /// Bring the tree up to date for `paths`, which an operation may have
    /// changed, without rescanning anything else: each one still on disk is
    /// scanned again and grafted in place, and the rest are removed.
    pub(super) fn refresh_paths(&mut self, paths: Vec<PathBuf>) {
        if self.snapshot.is_some() {
            return;
        }
        self.queued_refresh.extend(paths);
        // Wait for a running refresh, and for an operation or scan in
        // progress: one could still be changing these paths, and a full scan
        // would cancel it.
        if self.refresh_rx.is_some() || self.scan_rx.is_some() || self.op_rx.is_some() {
            return;
        }
        let Some(tree) = &self.tree else {
            self.queued_refresh.clear();
            return;
        };
        let root = tree.root_path.clone();
        if self.queued_refresh.contains(&root) {
            self.start_scan();
            return;
        }
        let mut paths: Vec<PathBuf> = std::mem::take(&mut self.queued_refresh)
            .into_iter()
            .filter(|path| path.starts_with(&root))
            .collect();
        // Ancestors sort before their descendants; refreshing one covers both.
        paths.sort();
        paths.dedup_by(|later, earlier| later.starts_with(earlier));
        if paths.is_empty() {
            return;
        }
        let config = tree.config.clone();
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let refreshed = paths
                .into_iter()
                .map(|path| state::Refreshed {
                    entry: gravityfile_scan::scan_entry(&path, &config, CancellationToken::new())
                        .map_err(|error| error.to_string()),
                    path,
                })
                .collect();
            let _ = tx.send(refreshed);
        });
        self.refresh_rx = Some(rx);
    }

    /// Rescan the directory being viewed: the whole scan at the scan root,
    /// otherwise just that directory, in place.
    pub(super) fn refresh_view(&mut self) {
        self.marked.clear();
        if self.tree.is_some() {
            self.refresh_paths(vec![self.nav.view_root.clone()]);
        } else {
            self.start_scan();
        }
    }

    /// Graft re-scanned entries into the tree.
    pub(super) fn apply_refresh(&mut self, refreshed: Vec<state::Refreshed>) {
        let renamed = std::mem::take(&mut self.renamed);
        let memo = self.capture_selection().after_renames(&renamed);
        let sort_mode = self.sort_mode;
        let mut warnings = Vec::new();
        let mut errors = Vec::new();
        let mut changed = Vec::new();
        if let Some(tree) = self.tree.as_mut() {
            let tree = Arc::make_mut(tree);
            for state::Refreshed { path, entry } in refreshed {
                match entry {
                    // A rescan that failed says nothing about what is there:
                    // keep what the tree already shows rather than dropping it.
                    Err(error) => errors.push(format!("{}: {error}", path.display())),
                    Ok(entry) => {
                        let entry = entry.map(|entry| {
                            warnings.extend(entry.warnings);
                            entry.node
                        });
                        graft(tree, &path, entry, sort_mode);
                    }
                }
                changed.push(path);
            }
        }
        self.merge_scan_warnings(&warnings);
        if !errors.is_empty() {
            self.error = Some(format!("Cannot refresh {}", errors.join("; ")));
        }
        // Results derived from the previous contents no longer hold. A view
        // that shows them has them recomputed rather than left empty.
        self.duplicates = None;
        self.age_report = None;
        self.duplicates_state.reset();
        self.selected_stale_dir = 0;
        if let Some(cache) = &mut self.scanned_cache {
            cache.retain(|cached, _| {
                !changed
                    .iter()
                    .any(|path| path.starts_with(cached) || cached.starts_with(path))
            });
        }
        self.leave_vanished_view();
        // Rows moved or vanished: keep each cursor on its entry, or in range.
        self.restore_selection(memo);
        self.maybe_start_analysis_for_view();
    }

    /// Start a background scan of the current view_root directory.
    /// Note: Scanning runs in the background while the app remains in Normal mode.
    /// The UI will detect scanning state via `scan_progress.is_some()`.
    /// If we have a quick tree, it remains visible during scanning.
    pub(super) fn start_scan(&mut self) {
        if self.refuse_in_snapshot() {
            return;
        }
        // Cancel any existing scan
        self.scan_token.cancel();
        self.scan_token = CancellationToken::new();
        // A full scan supersedes any refresh of part of the old tree.
        self.refresh_rx = None;
        self.queued_refresh.clear();

        self.scan_progress = Some(ScanProgress::new());
        // Don't clear tree - keep quick listing visible during scan
        // self.tree = None;
        self.duplicates = None;
        self.age_report = None;
        self.analyzing = false;
        self.warnings.clear();
        self.selected_warning = 0;
        // Don't reset cached lengths - keep them for navigation
        // self.cached_tree_len = 0;

        self.scan_rx = Some(scanning::start_scan(
            self.path.clone(),
            self.user_settings.show_hidden,
            self.apparent_size,
            self.user_settings.max_scan_entries,
            self.scan_token.clone(),
        ));
        self.fire(gravityfile_plugin::Hook::OnScanStart {
            path: self.path.clone(),
        });
    }

    /// Add the finished scan to the history, and learn the latest earlier
    /// scan of the same place measured the same way, on the blocking pool.
    pub(super) fn record_history(&mut self) {
        use gravityfile_core::history::Record;
        let (Some(file), Some(tree)) = (self.history_file.clone(), &self.tree) else {
            return;
        };
        self.history_baseline = None;
        self.history_rx = Some(spawn_history_write(file, Record::of(tree), true));
    }

    /// Set the running scan aside because the tree it belongs to is being
    /// replaced by one rooted at `new_root`, so another tab's scan is not
    /// lost by looking at a different place. Returns whether the scan of
    /// `new_root` was already running and is running again for the new tree.
    /// An analysis belongs to the tree it was derived from, so it is stopped.
    pub(super) fn move_scan_aside(&mut self, new_root: &Path) -> bool {
        let resumed = self
            .parked_scans
            .iter()
            .position(|parked| parked.root == new_root)
            .map(|index| self.parked_scans.remove(index));
        if let Some(rx) = self
            .scan_rx
            .take_if(|_| self.scan_progress.is_some() && !self.analyzing)
        {
            let token = std::mem::replace(&mut self.scan_token, CancellationToken::new());
            self.scan_progress = None;
            self.parked_scans.retain(|parked| {
                let same = parked.root == self.path;
                if same {
                    parked.token.cancel();
                }
                !same
            });
            self.parked_scans.push(ParkedScan {
                root: self.path.clone(),
                rx,
                token,
            });
            while self.parked_scans.len() > MAX_PARKED_SCANS {
                let oldest = self.parked_scans.remove(0);
                oldest.token.cancel();
                self.operation_message = Some((
                    false,
                    format!(
                        "Stopped the scan of {}: too many scans in the background",
                        gravityfile_core::escape_filename(oldest.root.as_os_str())
                    ),
                ));
            }
        } else {
            self.cancel_scan();
        }
        let Some(resumed) = resumed else {
            return false;
        };
        self.scan_rx = Some(resumed.rx);
        self.scan_token = resumed.token;
        self.scan_progress = Some(ScanProgress::new());
        true
    }

    /// A scan for a tree that is not shown reported. Its progress is not
    /// shown; its result is kept for when its directory is shown again.
    fn handle_parked_scan(&mut self, root: &Path, result: Option<ScanResult>) {
        let name = gravityfile_core::escape_filename(root.as_os_str());
        match result {
            Some(ScanResult::Progress(_)) => {}
            Some(ScanResult::ScanComplete(Ok(tree))) => {
                self.parked_scans.retain(|parked| parked.root != root);
                self.fire(gravityfile_plugin::Hook::OnScanComplete {
                    path: tree.root_path.clone(),
                    total_files: tree.stats.total_files,
                    total_dirs: tree.stats.total_dirs,
                    total_size: tree.stats.total_size,
                });
                // The scan is history whether or not it is ever shown: record
                // its own tree, and leave the baseline of the displayed one.
                if let Some(file) = self.history_file.clone() {
                    drop(spawn_history_write(
                        file,
                        gravityfile_core::history::Record::of(&tree),
                        false,
                    ));
                }
                if let Some(cache) = &mut self.scanned_cache {
                    cache.insert(tree.root_path.clone(), Arc::new(*tree));
                }
                self.operation_message = Some((
                    true,
                    format!("Scan of {name} finished; it shows when you go back"),
                ));
            }
            Some(ScanResult::ScanComplete(Err(error))) => {
                self.parked_scans.retain(|parked| parked.root != root);
                self.fire(gravityfile_plugin::Hook::OnScanError {
                    path: root.to_path_buf(),
                    error: error.to_string(),
                });
                self.operation_message = Some((false, format!("Scan of {name} failed: {error}")));
            }
            Some(_) | None => {
                self.parked_scans.retain(|parked| parked.root != root);
                self.operation_message =
                    Some((false, format!("Scan of {name} ended without a result")));
            }
        }
    }

    /// Stop the running scan or analysis, whose tree is being replaced.
    pub(super) fn cancel_scan(&mut self) {
        self.scan_token.cancel();
        self.scan_token = CancellationToken::new();
        self.scan_rx = None;
        self.scan_progress = None;
        self.analyzing = false;
    }

    /// Cancel the active scan or post-scan analysis without leaving the explorer.
    pub(super) fn cancel_background_work(&mut self) {
        let was_scanning = self.scan_progress.is_some();
        let was_analyzing = self.analyzing;
        self.cancel_scan();

        if was_scanning {
            self.operation_message =
                Some((true, "Scan cancelled - showing current listing".to_string()));
        } else if was_analyzing {
            self.operation_message = Some((true, "Analysis cancelled".to_string()));
        }
    }

    /// Start duplicate/age analysis for the current full scan when an analysis
    /// surface is active. Keeping this on demand avoids a large memory and I/O
    /// spike immediately after startup scans.
    pub(super) fn maybe_start_analysis_for_view(&mut self) {
        if !matches!(self.view, View::Duplicates | View::Age) {
            return;
        }
        self.start_analysis_for_current_tree();
    }

    pub(super) fn start_analysis_for_current_tree(&mut self) {
        if self.scan_progress.is_some() || self.analyzing || !self.has_full_scan {
            return;
        }
        if self.duplicates.is_some() && self.age_report.is_some() {
            return;
        }

        // Cloning the Arc, not the tree: analysis reads it concurrently.
        let Some(tree) = self.tree.as_ref().map(Arc::clone) else {
            return;
        };

        self.analyzing = true;
        // A snapshot has no file contents to compare, so only ages are analysed.
        let compare_contents = self.snapshot.is_none();
        self.scan_rx = Some(scanning::start_analysis(
            tree,
            compare_contents,
            self.scan_token.clone(),
        ));
    }

    /// Merge final warnings without quadratic path scans or loss of distinct
    /// warning kinds/messages. Borrow keys to avoid duplicating stored strings.
    pub(super) fn merge_scan_warnings(&mut self, warnings: &[gravityfile_core::ScanWarning]) {
        let mut seen: HashSet<&gravityfile_core::ScanWarning> = self.warnings.iter().collect();
        let additional: Vec<_> = warnings
            .iter()
            .filter(|warning| seen.insert(warning))
            .cloned()
            .collect();
        drop(seen);
        self.warnings.extend(additional);
    }

    /// A scan or analysis worker ended without a result.
    pub(super) fn handle_scan_channel_closed(&mut self) {
        let analyzing = self.analyzing;
        self.cancel_scan();
        self.error = Some(if analyzing {
            "Analysis ended without a result".to_string()
        } else {
            "Scan ended without a result; showing the previous listing".to_string()
        });
        self.needs_redraw = true;
    }

    /// Handle a scan result from the background task.
    pub(super) fn handle_scan_result(&mut self, result: ScanResult) {
        match result {
            ScanResult::BulkRenameComplete(result) => {
                self.op_rx = None;
                // After a failure, rollback may have left any of the viewed
                // directory's entries renamed.
                let mut touched = vec![self.nav.view_root.clone()];
                self.operation_message = Some(match result {
                    Ok(renames) => {
                        self.marked.clear();
                        let count = renames.len();
                        for (source, new_path) in renames.clone() {
                            self.fire(gravityfile_plugin::Hook::OnRenameComplete {
                                source,
                                new_path,
                            });
                        }
                        touched = renames
                            .iter()
                            .flat_map(|(from, to)| [from.clone(), to.clone()])
                            .collect();
                        self.renamed.extend(renames.iter().cloned());
                        self.undo_log.record_renames(renames);
                        (true, format!("Renamed {count} items"))
                    }
                    Err(error) => (false, format!("Bulk rename failed: {error}")),
                });
                self.mode = AppMode::Normal;
                self.refresh_paths(touched);
            }
            ScanResult::Progress(progress) => {
                self.scan_progress = Some(progress);
            }
            ScanResult::ScanComplete(Ok(tree)) => {
                let tree = *tree;
                let root_path = tree.root_path.clone();
                let scan_path = root_path.clone();
                let total_files = tree.stats.total_files;
                let total_dirs = tree.stats.total_dirs;
                let total_size = tree.stats.total_size;

                self.merge_scan_warnings(&tree.warnings);

                // The listing shown until now and the finished scan order
                // entries differently; the cursor must stay on its entry.
                let memo = self.capture_selection();
                self.install_tree(tree);
                self.record_history();

                // Preserve tree state (selection, expanded) across rescans
                // Only reset if this is a different root path
                let kept = !(self.nav.tree_state.expanded.is_empty()
                    || !self
                        .nav
                        .tree_state
                        .expanded
                        .iter()
                        .any(|p| p.starts_with(&root_path)));
                if kept {
                    // Just ensure root is expanded
                    self.nav.tree_state.expand(&root_path);
                } else {
                    self.nav.tree_state = TreeState::new(root_path);
                }
                self.update_cached_tree_len();
                self.update_cached_miller_len();
                self.update_cached_treemap_len();

                // Update cached parent tree for Miller columns display
                self.update_cached_parent();

                // Put the cursor back on its entry, kept in range.
                if kept {
                    self.restore_selection(memo);
                } else {
                    self.view_changed();
                }
                self.scan_progress = None;
                self.has_full_scan = true;
                self.analyzing = false;
                self.scan_rx = None;

                // Analysis can be expensive on large scans, so run it when
                // the user actually opens an analysis view.
                self.maybe_start_analysis_for_view();

                self.fire(gravityfile_plugin::Hook::OnScanComplete {
                    path: scan_path,
                    total_files,
                    total_dirs,
                    total_size,
                });
            }
            ScanResult::ScanComplete(Err(e)) => {
                self.error = Some(e.to_string());
                self.fire(gravityfile_plugin::Hook::OnScanError {
                    path: self.path.clone(),
                    error: e.to_string(),
                });
                self.scan_progress = None;
                self.scan_rx = None;
                self.analyzing = false;
            }
            ScanResult::AnalysisComplete {
                duplicates,
                age_report,
                duplicate_scope: (root, counts),
            } => {
                if self.snapshot.is_none() {
                    self.fire(gravityfile_plugin::Hook::OnDuplicatesFound {
                        group_count: duplicates.group_count,
                        wasted_bytes: duplicates.total_wasted_space,
                    });
                }
                self.fire(gravityfile_plugin::Hook::OnAgeAnalysisComplete {
                    stale_dirs: age_report.stale_directories.len(),
                    files: age_report.total_files,
                    average_age_secs: age_report.average_age.as_secs(),
                });
                let duplicates = Arc::new(duplicates);
                // A new report lists different groups and directories.
                self.duplicates_state.reset();
                self.duplicates_state.scope = Some(self.nav.view_root.clone());
                self.selected_stale_dir = 0;
                self.duplicate_filter.seed(&duplicates, root, counts);
                self.duplicates = Some(duplicates);
                self.age_report = Some(age_report);
                self.analyzing = false;
                self.scan_rx = None;
            }
            ScanResult::AnalysisFailed(error) => {
                self.analyzing = false;
                self.scan_rx = None;
                self.error = Some(format!("Analysis failed: {error}"));
            }
            ScanResult::AnalysisCancelled => {
                self.analyzing = false;
                self.scan_rx = None;
            }
            ScanResult::DeletionProgress(progress) => {
                self.deletion_progress = Some(progress);
            }
            ScanResult::DeletionComplete {
                mode,
                deleted,
                failed,
                bytes_freed,
                errors,
                started_at,
            } => {
                self.set_operation_errors(gravityfile_ops::OperationType::Delete, errors);
                self.operation_message = None;
                self.deletion_progress = None;
                self.op_rx = None;

                let (mut success, mut msg) =
                    deletion::format_deletion_result(mode, deleted.len(), failed, bytes_freed);
                if self.op_token.is_cancelled() {
                    success = false;
                    msg.push_str("; deletion cancelled");
                }
                self.fire(gravityfile_plugin::Hook::OnDeleteComplete {
                    deleted: deleted.len(),
                    failed,
                    bytes_freed,
                });
                let touched = deleted.clone();
                if mode == gravityfile_ops::DeleteMode::Trash {
                    self.undo_log.record_trash_at(deleted, started_at);
                }
                self.deletion_message = Some((success, msg));
                self.mode = AppMode::Normal;
                self.refresh_paths(touched);
            }
            ScanResult::TakeComplete { path, result } => self.finish_take(path, result),
            ScanResult::OperationProgress(progress) => {
                self.operation_progress = Some(progress);
            }
            ScanResult::OperationConflict(conflict) => {
                if self.op_token.is_cancelled() {
                    conflict.resolve(gravityfile_ops::ConflictResolution::Abort);
                    return;
                }
                self.pending_conflict = Some(conflict);
                self.mode = AppMode::ConflictResolution;
            }
            ScanResult::OperationComplete {
                cancelled,
                operation_type,
                succeeded,
                failed,
                skipped,
                bytes_processed,
                errors,
                undo_info,
                undo_remaining,
                touched,
            } => {
                self.operation_progress = None;
                self.op_rx = None;
                let error_count = errors.iter().fold(0usize, |total, error| {
                    total.saturating_add(error.represented_count())
                });
                // A move that failed or was cancelled leaves its remaining
                // items cut, ready to paste again.
                let mut left_cut = 0;
                if operation_type == gravityfile_ops::OperationType::Move
                    && let Some(mut cut) = self.active_cut.take()
                    && (cancelled || failed > 0 || error_count > 0)
                {
                    if let Some(gravityfile_ops::UndoableOperation::FilesMoved { moves }) =
                        &undo_info
                    {
                        let moved: HashSet<&PathBuf> = moves.iter().map(|(from, _)| from).collect();
                        cut.paths.retain(|path| !moved.contains(path));
                    }
                    left_cut = cut.paths.len();
                    if left_cut > 0 {
                        self.clipboard = cut;
                    }
                }
                let undo_incomplete = undo_remaining.is_some();
                if let Some(entry) = undo_remaining {
                    let count = entry.operation.item_count();
                    self.undo_log.push(entry);
                    let key = self.keymap.hint(&[crate::event::KeyAction::Undo]);
                    let retry = if key.is_empty() {
                        "run :undo".to_string()
                    } else {
                        format!("press {key} or run :undo")
                    };
                    self.error = Some(format!(
                        "Undo incomplete: {count} item(s) were not restored; fix the cause and {retry} to retry"
                    ));
                }
                self.set_operation_errors(operation_type, errors);
                match (operation_type, &undo_info) {
                    (gravityfile_ops::OperationType::Copy, _) => {
                        self.fire(gravityfile_plugin::Hook::OnCopyComplete {
                            succeeded,
                            failed,
                            bytes_copied: bytes_processed,
                        });
                    }
                    (gravityfile_ops::OperationType::Move, _) => {
                        self.fire(gravityfile_plugin::Hook::OnMoveComplete { succeeded, failed });
                    }
                    (
                        gravityfile_ops::OperationType::Rename,
                        Some(gravityfile_ops::UndoableOperation::FilesRenamed { renames }),
                    ) => {
                        self.renamed.extend(renames.iter().cloned());
                        for (source, new_path) in renames.clone() {
                            self.fire(gravityfile_plugin::Hook::OnRenameComplete {
                                source,
                                new_path,
                            });
                        }
                    }
                    _ => {}
                }

                // Record in undo log if successful
                if let Some(undo) = undo_info {
                    let description = match operation_type {
                        gravityfile_ops::OperationType::Copy => {
                            format!("Copied {} items", succeeded)
                        }
                        gravityfile_ops::OperationType::Move => {
                            format!("Moved {} items", succeeded)
                        }
                        gravityfile_ops::OperationType::Rename => "Renamed item".to_string(),
                        gravityfile_ops::OperationType::CreateFile => "Created file".to_string(),
                        gravityfile_ops::OperationType::CreateDirectory => {
                            "Created directory".to_string()
                        }
                        _ => format!("{:?} operation", operation_type),
                    };
                    self.undo_log.record(undo, description);
                }

                let action = match operation_type {
                    gravityfile_ops::OperationType::Copy => "Copied",
                    gravityfile_ops::OperationType::Move => "Moved",
                    gravityfile_ops::OperationType::Delete => "Deleted",
                    gravityfile_ops::OperationType::Restore => "Restored",
                    gravityfile_ops::OperationType::Rename => "Renamed",
                    gravityfile_ops::OperationType::CreateFile => "Created file",
                    gravityfile_ops::OperationType::CreateDirectory => "Created directory",
                };

                // Skipping is a user decision, not a failure, so it is reported
                // separately and does not mark the operation unsuccessful.
                let success = failed == 0 && error_count == 0 && !cancelled && !undo_incomplete;
                let mut msg = format!("{action} {succeeded} items");
                if matches!(
                    operation_type,
                    gravityfile_ops::OperationType::Copy | gravityfile_ops::OperationType::Move
                ) && bytes_processed > 0
                {
                    msg.push_str(&format!(" ({})", crate::ui::format_size(bytes_processed)));
                }
                if undo_incomplete {
                    msg.push_str("; undo incomplete");
                }
                if skipped > 0 {
                    msg.push_str(&format!(", {skipped} skipped"));
                }
                if failed > 0 {
                    msg.push_str(&format!(", {failed} failed"));
                } else if error_count > 0 {
                    msg.push_str(&format!(", {error_count} errors"));
                }
                if cancelled {
                    msg.push_str("; operation cancelled");
                }
                if left_cut > 0 {
                    msg.push_str(&format!("; {left_cut} still cut, paste to retry"));
                }
                self.operation_message = Some((success, msg));
                self.mode = AppMode::Normal;
                self.refresh_paths(touched);
            }
        }
    }
}

/// Replace the entry at `path` with `node`, or remove it when `node` is `None`,
/// keeping the tree's totals and the chosen sort order without walking the
/// rest of the tree.
fn graft(
    tree: &mut gravityfile_core::FileTree,
    path: &std::path::Path,
    node: Option<gravityfile_core::FileNode>,
    sort_mode: state::SortMode,
) {
    let depth = path
        .strip_prefix(&tree.root_path)
        .map_or(0, |relative| relative.components().count() as u32);
    let removed = tree.remove(path);
    let before = removed.as_ref().map(|node| Tally::of(node, depth));
    let mut after = None;
    if let (Some(mut node), Some(parent)) = (node, path.parent()) {
        App::order_new_subtree(&mut node, sort_mode);
        let tally = Tally::of(&node, depth);
        // A parent outside the loaded tree has nothing to update.
        if tree.insert(parent, node) {
            after = Some(tally);
        }
    }
    if !patch_stats(&mut tree.stats, path, before.as_ref(), after.as_ref()) {
        tree.recount();
    }
    // Changing sizes re-sorted every ancestor by size; restore the chosen order.
    if sort_mode != state::SortMode::SizeDescending {
        App::resort_ancestors(&mut tree.root, &tree.root_path, path, sort_mode);
    }
}

/// What one subtree contributes to a tree's statistics.
struct Tally {
    files: u64,
    dirs: u64,
    symlinks: u64,
    size: u64,
    /// The deepest level reached, counted from the tree's root.
    depth: u32,
    largest: Option<u64>,
    oldest: Option<std::time::SystemTime>,
    newest: Option<std::time::SystemTime>,
}

impl Tally {
    /// Tally `root`, which sits at `depth` below the tree's root.
    fn of(root: &gravityfile_core::FileNode, depth: u32) -> Self {
        use gravityfile_core::NodeKind;
        let mut tally = Self {
            files: 0,
            dirs: 0,
            symlinks: 0,
            size: 0,
            depth,
            largest: None,
            oldest: None,
            newest: None,
        };
        let mut stack = vec![(root, depth)];
        while let Some((node, depth)) = stack.pop() {
            tally.depth = tally.depth.max(depth);
            match node.kind {
                NodeKind::Directory { .. } => {
                    tally.dirs += 1;
                    stack.extend(node.children.iter().map(|child| (child, depth + 1)));
                }
                NodeKind::File { .. } => {
                    tally.files += 1;
                    tally.size = tally.size.saturating_add(node.size);
                    tally.largest = tally.largest.max(Some(node.size));
                    let modified = node.timestamps.modified;
                    tally.oldest = Some(tally.oldest.map_or(modified, |old| old.min(modified)));
                    tally.newest = Some(tally.newest.map_or(modified, |new| new.max(modified)));
                }
                NodeKind::Symlink { .. } => tally.symlinks += 1,
                NodeKind::Other => {}
            }
        }
        tally
    }
}

/// Adjust `stats` for `before` leaving and `after` arriving at `path`.
/// Returns false when the statistics that name a particular file may have
/// changed, which only a full count can settle.
fn patch_stats(
    stats: &mut gravityfile_core::TreeStats,
    path: &std::path::Path,
    before: Option<&Tally>,
    after: Option<&Tally>,
) -> bool {
    let names_a_removed_file = [
        stats.largest_file.as_ref().map(|(path, _)| path),
        stats.oldest_file.as_ref().map(|(path, _)| path),
        stats.newest_file.as_ref().map(|(path, _)| path),
    ]
    .into_iter()
    .flatten()
    .any(|named| named.starts_with(path));
    // Equal values are settled by path order, which the totals do not know.
    let may_take_a_record = after.is_some_and(|after| {
        after.largest.is_some_and(|size| {
            stats
                .largest_file
                .as_ref()
                .is_none_or(|(_, largest)| size >= *largest)
        }) || after.oldest.is_some_and(|time| {
            stats
                .oldest_file
                .as_ref()
                .is_none_or(|(_, oldest)| time <= *oldest)
        }) || after.newest.is_some_and(|time| {
            stats
                .newest_file
                .as_ref()
                .is_none_or(|(_, newest)| time >= *newest)
        })
    });
    let may_lower_the_depth = before.is_some_and(|before| before.depth >= stats.max_depth);
    if names_a_removed_file || may_take_a_record || may_lower_the_depth {
        return false;
    }
    let remove = |total: u64, by: Option<u64>| total.saturating_sub(by.unwrap_or(0));
    stats.total_files = remove(stats.total_files, before.map(|t| t.files));
    stats.total_dirs = remove(stats.total_dirs, before.map(|t| t.dirs));
    stats.total_symlinks = remove(stats.total_symlinks, before.map(|t| t.symlinks));
    stats.total_size = remove(stats.total_size, before.map(|t| t.size));
    if let Some(after) = after {
        stats.total_files = stats.total_files.saturating_add(after.files);
        stats.total_dirs = stats.total_dirs.saturating_add(after.dirs);
        stats.total_symlinks = stats.total_symlinks.saturating_add(after.symlinks);
        stats.total_size = stats.total_size.saturating_add(after.size);
        stats.max_depth = stats.max_depth.max(after.depth);
    }
    true
}

/// The next message from any of the scans set aside, with the root of the
/// one that sent it. Pending while there are none.
async fn next_parked(parked: &mut [ParkedScan]) -> (PathBuf, Option<ScanResult>) {
    std::future::poll_fn(|cx| {
        for scan in parked.iter_mut() {
            if let Poll::Ready(result) = scan.rx.poll_recv(cx) {
                return Poll::Ready((scan.root.clone(), result));
            }
        }
        Poll::Pending
    })
    .await
}

/// Append `record` to the history file on the blocking pool. With `learn`, the
/// answer is the latest earlier record of the same place measured the same
/// way; without it nothing is read and the answer is always empty.
fn spawn_history_write(
    file: PathBuf,
    record: gravityfile_core::history::Record,
    learn: bool,
) -> oneshot::Receiver<Option<gravityfile_core::history::Record>> {
    use gravityfile_core::history;
    let (sender, receiver) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        // A rescan moments ago is not a useful baseline.
        let previous = learn
            .then(|| {
                history::read(&file, Some(&record.root))
                    .ok()
                    .and_then(|records| {
                        history::previous(&records, &record, std::time::Duration::from_secs(60))
                            .cloned()
                    })
            })
            .flatten();
        if let Err(error) = history::append(&file, &record) {
            tracing::warn!(%error, file = %file.display(), "Cannot record the scan");
        }
        let _ = sender.send(previous);
    });
    receiver
}
