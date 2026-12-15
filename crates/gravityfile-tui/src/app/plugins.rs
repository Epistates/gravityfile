//! Hosting plugins: loading them, firing hooks, and showing what they report.
//!
//! Observer hooks are fired with [`App::fire`] and run on a task, so a slow
//! plugin never holds up the explorer; their results come back through the
//! run loop. `on_delete_start` is awaited because a plugin can veto it, and
//! `on_shutdown` is awaited so plugins can finish before the explorer exits.

use gravityfile_plugin::{Hook, HookContext, HookResult, NoticeLevel};
use tokio::sync::mpsc;

use super::App;

/// How the background plugin load ended.
#[derive(Debug, Default)]
pub(super) struct PluginsLoad {
    /// At least one plugin is running.
    pub any: bool,
    /// One line per plugin that could not be loaded.
    pub problems: Vec<String>,
}

/// Observer hooks held while plugins load, at most this many.
const PENDING_HOOK_LIMIT: usize = 64;

/// Reports a fired hook's results when its task ends, with none if it ended
/// without any (a panic), so the count of hooks in flight always comes back
/// down.
struct HookReport {
    sender: mpsc::UnboundedSender<Vec<HookResult>>,
    sent: bool,
}

impl HookReport {
    fn send(mut self, results: Vec<HookResult>) {
        self.sent = true;
        let _ = self.sender.send(results);
    }
}

impl Drop for HookReport {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.sender.send(Vec::new());
        }
    }
}

impl App {
    /// Start loading the installed plugins in the background and return at
    /// once. Hooks fired meanwhile wait for the load: observers are replayed
    /// when it ends, and `on_delete_start` waits for it, so a delete is never
    /// let through just because its guard was still loading.
    pub(super) async fn init_plugins(&mut self) {
        let Some(pm) = self.plugin_manager.clone() else {
            return;
        };
        // Take the lock before spawning so nothing can read the manager
        // between here and the load.
        let mut manager = pm.write_owned().await;
        let sender = self.plugins_tx.clone();
        self.plugins_loading = true;
        tokio::spawn(async move {
            let mut problems = Vec::new();
            if let Err(error) = manager.init_runtimes() {
                tracing::warn!(%error, "Plugin runtime init error");
                problems.push(error.to_string());
            }
            match manager.discover().await {
                Ok(discovery) => {
                    problems.extend(discovery.failed.iter().map(|failure| failure.summary()));
                }
                Err(error) => {
                    tracing::warn!(%error, "Plugin discovery error");
                    problems.push(error.to_string());
                }
            }
            let any = manager.plugins().next().is_some();
            drop(manager);
            let _ = sender.send(PluginsLoad { any, problems });
        });
    }

    /// The background load finished: say what failed and replay the hooks
    /// that were fired while it ran.
    pub(super) fn finish_plugin_load(&mut self, load: PluginsLoad) {
        self.plugins_loading = false;
        self.plugins_loaded = load.any;
        if !load.problems.is_empty() {
            self.operation_message = Some((
                false,
                format!(
                    "Plugins could not all be loaded: {}",
                    load.problems.join("; ")
                ),
            ));
        }
        for hook in std::mem::take(&mut self.pending_hooks) {
            self.fire(hook);
        }
        self.needs_redraw = true;
    }

    /// What every hook is told: where the explorer is, its theme, and the
    /// selected entry's own metadata (not its children, which can be huge).
    fn hook_context(&self) -> HookContext {
        let mut context = HookContext::new()
            .with_cwd(self.path.clone())
            .with_view_root(self.nav.view_root.clone())
            .with_theme(self.theme.name.clone());
        let selected = self.get_selected_path().and_then(|path| {
            let tree = self.tree.as_ref()?;
            Self::find_node_at_path(&tree.root, &path, &tree.root_path).map(|node| (path, node))
        });
        if let Some((path, node)) = selected {
            let shallow = serde_json::json!({
                "path": path.to_string_lossy(),
                "name": node.name,
                "kind": node.kind,
                "size": node.size,
                "blocks": node.blocks,
                "timestamps": node.timestamps,
                "inode": node.inode,
                "git_status": node.git_status,
                "child_count": node.children.len(),
            });
            if let Ok(value) = serde_json::from_value::<gravityfile_plugin::Value>(shallow) {
                context.set("selected_node", value);
            }
        }
        context
    }

    /// Fire an observer hook without waiting for it.
    pub(super) fn fire(&mut self, hook: Hook) {
        let Some(pm) = self.plugin_manager.clone() else {
            return;
        };
        if self.plugins_loading {
            if self.pending_hooks.len() < PENDING_HOOK_LIMIT {
                self.pending_hooks.push(hook);
            }
            return;
        }
        if !self.plugins_loaded {
            return;
        }
        let context = self.hook_context();
        let report = HookReport {
            sender: self.hook_tx.clone(),
            sent: false,
        };
        self.hooks_in_flight += 1;
        tokio::spawn(async move {
            report.send(pm.read().await.dispatch_hook(&hook, &context).await);
        });
    }

    /// Fire a hook and wait for every plugin's answer, showing what they
    /// report. For hooks whose result the explorer acts on.
    pub(super) async fn dispatch_and_wait(&mut self, hook: Hook) -> Vec<HookResult> {
        // While plugins load, the read below waits for the load to finish.
        let Some(pm) = self
            .plugin_manager
            .clone()
            .filter(|_| self.plugins_loading || self.plugins_loaded)
        else {
            return Vec::new();
        };
        let context = self.hook_context();
        let results = pm.read().await.dispatch_hook(&hook, &context).await;
        self.show_hook_results(&results);
        results
    }

    /// A fired hook finished.
    pub(super) fn finish_hook(&mut self, results: Vec<HookResult>) {
        self.hooks_in_flight = self.hooks_in_flight.saturating_sub(1);
        self.show_hook_results(&results);
    }

    /// Show plugins' notices and failures in the status line, newest last.
    fn show_hook_results(&mut self, results: &[HookResult]) {
        for result in results {
            let plugin = result.plugin.as_deref().unwrap_or("plugin");
            for notice in &result.notices {
                let ok = notice.level == NoticeLevel::Info;
                self.operation_message = Some((ok, format!("{plugin}: {}", notice.message)));
            }
            if let Some(error) = &result.error {
                self.operation_message = Some((false, format!("{plugin} failed: {error}")));
            }
        }
        self.needs_redraw = true;
    }

    /// Fire `on_navigate` if the explorer moved since `old_root`.
    pub(super) fn check_navigation(&mut self, old_root: &std::path::Path) {
        if old_root != self.nav.view_root {
            self.fire(Hook::OnNavigate {
                from: old_root.to_path_buf(),
                to: self.nav.view_root.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_hook_task_that_panics_still_reports_so_the_count_comes_down() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let report = HookReport {
            sender,
            sent: false,
        };
        let task = tokio::spawn(async move {
            let _report = report;
            panic!("plugin runtime failed");
        });
        assert!(task.await.is_err());
        assert_eq!(receiver.recv().await.unwrap().len(), 0);
    }
}
