use std::path::PathBuf;
use std::time::{Duration, Instant};

use gravityfile_plugin::{
    Hook, HookContext, Notice, NoticeLevel, PluginConfig, PluginManager, PluginRuntime,
    ProcessRuntime, SandboxConfig, Value,
};
use tokio_util::sync::CancellationToken;

fn runtime(timeout_ms: u64) -> ProcessRuntime {
    let mut runtime = ProcessRuntime::new(PathBuf::from(env!("CARGO_BIN_EXE_grav"))).unwrap();
    runtime
        .init(&PluginConfig::default().with_timeout(timeout_ms))
        .unwrap();
    runtime
}

#[test]
fn oversized_multibyte_worker_logs_do_not_break_following_replies() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("logging.lua");
    std::fs::write(
        &source,
        r#"return {
        on_startup = function(self, hook)
            gf.notify(string.rep("界", 40000))
            return { value = 11 }
        end
    }"#,
    )
    .unwrap();
    let mut runtime = runtime(2000);
    let handle = runtime.load_plugin("logging", &source).unwrap();
    for _ in 0..2 {
        let result = runtime
            .call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
            .unwrap();
        assert_eq!(result.value.unwrap().as_i64(), Some(11));
    }
    runtime.unload_plugin(handle).unwrap();
}

#[tokio::test]
async fn plugin_state_persists_and_hooks_work_across_ipc() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("counter.lua");
    std::fs::write(&source, r#"return {
        counter = 0,
        bump = function(self, n) self.counter = self.counter + n; return self.counter end,
        on_startup = function(self, hook) gf.notify("worker notification"); return { handled = true, value = 42 } end
    }"#).unwrap();
    let mut runtime = runtime(2000);
    let handle = runtime.load_plugin("counter", &source).unwrap();
    assert!(runtime.has_hook(handle, "on_startup"));
    assert_eq!(
        runtime
            .call_method(handle, "bump", vec![Value::Integer(2)])
            .await
            .unwrap()
            .as_i64(),
        Some(2)
    );
    assert_eq!(
        runtime
            .call_method(handle, "bump", vec![Value::Integer(3)])
            .await
            .unwrap()
            .as_i64(),
        Some(5)
    );
    let hook = runtime
        .call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
        .unwrap();
    assert_eq!(hook.value.unwrap().as_i64(), Some(42));
    assert_eq!(
        hook.notices,
        [Notice::new(NoticeLevel::Info, "worker notification")],
        "gf.notify crosses the process boundary"
    );
    runtime.unload_plugin(handle).unwrap();
    assert!(runtime.loaded_plugins().is_empty());
}

#[test]
fn runaway_load_is_terminated_without_harming_another_plugin() {
    let root = tempfile::tempdir().unwrap();
    let good = root.path().join("good.lua");
    let bad = root.path().join("bad.lua");
    std::fs::write(
        &good,
        "return { on_startup = function(self, hook) return { value = 7 } end }",
    )
    .unwrap();
    std::fs::write(&bad, "while true do end").unwrap();
    let mut runtime = runtime(500);
    let healthy = runtime.load_plugin("healthy", &good).unwrap();
    let started = Instant::now();
    assert!(runtime.load_plugin("runaway", &bad).is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        runtime
            .call_hook_sync(healthy, &Hook::OnStartup, &HookContext::new())
            .unwrap()
            .value
            .unwrap()
            .as_i64(),
        Some(7)
    );
}

#[tokio::test]
async fn isolated_workers_execute_code_and_keep_globals() {
    let runtime = runtime(2000);
    let mut sandbox = SandboxConfig::minimal();
    sandbox.timeout_ms = 2000;
    let mut context = runtime.create_isolated_context(&sandbox).unwrap();
    assert_eq!(
        context
            .execute(b"return 6 * 7", CancellationToken::new())
            .await
            .unwrap()
            .as_i64(),
        Some(42)
    );
    context.set_global("answer", Value::Integer(17)).unwrap();
    assert_eq!(context.get_global("answer").unwrap().as_i64(), Some(17));
    assert_eq!(
        context
            .execute(b"return answer + 1", CancellationToken::new())
            .await
            .unwrap()
            .as_i64(),
        Some(18)
    );
}

#[tokio::test]
async fn cancellation_kills_the_isolate_and_requires_a_fresh_context() {
    let runtime = runtime(5000);
    let mut sandbox = SandboxConfig::minimal();
    sandbox.timeout_ms = 5000;
    let context = runtime.create_isolated_context(&sandbox).unwrap();
    let token = CancellationToken::new();
    let cancel = token.clone();
    let task = async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(context.execute(b"while true do end", token), task);
    assert!(matches!(
        result,
        Err(gravityfile_plugin::PluginError::Cancelled { .. })
    ));
    assert!(context.get_global("anything").is_err());
}

#[tokio::test]
async fn oversized_results_fail_without_poisoning_other_workers() {
    let runtime = runtime(2000);
    let context = runtime
        .create_isolated_context(&SandboxConfig::minimal())
        .unwrap();
    assert!(
        context
            .execute(
                b"return string.rep('x', 5 * 1024 * 1024)",
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(context.get_global("anything").is_err());
    let fresh = runtime
        .create_isolated_context(&SandboxConfig::minimal())
        .unwrap();
    assert_eq!(
        fresh
            .execute(b"return 42", CancellationToken::new())
            .await
            .unwrap()
            .as_i64(),
        Some(42)
    );
}

#[test]
fn hook_context_reaches_plugins_in_the_worker() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("where.lua");
    std::fs::write(
        &source,
        r#"return {
        on_navigate = function(self, hook, ctx)
            gf.notify("now in " .. ctx.view_root, "warn")
            return { value = ctx.theme }
        end
    }"#,
    )
    .unwrap();
    let mut runtime = runtime(2000);
    let handle = runtime.load_plugin("where", &source).unwrap();
    let context = HookContext::new()
        .with_view_root(PathBuf::from("/home/me"))
        .with_theme("nord");
    let hook = Hook::OnNavigate {
        from: PathBuf::from("/home"),
        to: PathBuf::from("/home/me"),
    };
    let result = runtime.call_hook_sync(handle, &hook, &context).unwrap();
    assert_eq!(result.value, Some(Value::String("nord".into())));
    assert_eq!(
        result.notices,
        [Notice::new(NoticeLevel::Warn, "now in /home/me")]
    );
    runtime.unload_plugin(handle).unwrap();
}

#[test]
fn the_example_guard_plugin_refuses_to_delete_git_history() {
    let source = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/plugins/lua/guard.lua"
    ));
    let mut runtime = runtime(2000);
    let handle = runtime.load_plugin("guard", &source).unwrap();
    let delete = |items: &[&str]| Hook::OnDeleteStart {
        items: items.iter().map(PathBuf::from).collect(),
        use_trash: true,
    };
    let refused = runtime
        .call_hook_sync(
            handle,
            &delete(&["/work/a.log", "/work/repo/.git"]),
            &HookContext::new(),
        )
        .unwrap();
    assert!(refused.prevent_default);
    assert_eq!(refused.notices[0].level, NoticeLevel::Error);
    let allowed = runtime
        .call_hook_sync(handle, &delete(&["/work/a.log"]), &HookContext::new())
        .unwrap();
    assert!(!allowed.prevent_default && allowed.notices.is_empty());
    let scanned = Hook::OnScanComplete {
        path: PathBuf::from("/work"),
        total_files: 3,
        total_dirs: 1,
        total_size: 2_500_000_000,
    };
    let summary = runtime
        .call_hook_sync(handle, &scanned, &HookContext::new())
        .unwrap();
    assert_eq!(summary.notices[0].message, "Scanned 3 files, 2.5 GB");
    runtime.unload_plugin(handle).unwrap();
}

fn write_plugin(dir: &std::path::Path, file: &str, source: &str) -> PathBuf {
    let path = dir.join(file);
    std::fs::write(&path, source).unwrap();
    path
}

fn manager_with_workers(plugin_dir: &std::path::Path, timeout_ms: u64) -> PluginManager {
    let config = PluginConfig::default()
        .with_plugin_dir(plugin_dir.to_path_buf())
        .with_fs_read_roots(vec![plugin_dir.to_path_buf()])
        .with_timeout(timeout_ms);
    let mut manager = PluginManager::new(config);
    manager
        .register_runtime(Box::new(
            ProcessRuntime::new(PathBuf::from(env!("CARGO_BIN_EXE_grav"))).unwrap(),
        ))
        .unwrap();
    manager.init_runtimes().unwrap();
    manager
}

/// Run futures concurrently, having started each, in the order given, before
/// any is polled twice. `join!` does not promise an order; arrival order is what
/// a queue is about.
async fn started_in_order<'a, T>(
    futures: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>>,
) -> Vec<T> {
    let mut futures: Vec<_> = futures.into_iter().map(Some).collect();
    let mut done: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    for (index, slot) in futures.iter_mut().enumerate() {
        let future = slot.as_mut().unwrap();
        let polled =
            std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx))).await;
        if let std::task::Poll::Ready(value) = polled {
            done[index] = Some(value);
            *slot = None;
        }
    }
    for (index, slot) in futures.into_iter().enumerate() {
        if let Some(future) = slot {
            done[index] = Some(future.await);
        }
    }
    done.into_iter().map(Option::unwrap).collect()
}

fn scan_start() -> Hook {
    Hook::OnScanStart {
        path: PathBuf::from("/work"),
    }
}

#[test]
fn a_plugin_that_prints_does_not_break_the_worker() {
    let root = tempfile::tempdir().unwrap();
    let source = write_plugin(
        root.path(),
        "chatty.lua",
        r#"print("loading", 1, nil)
        return {
          on_startup = function(self, hook)
            print("hello from a hook")
            io_check = io == nil
            return { value = "ok" }
          end,
        }"#,
    );
    let mut runtime = runtime(2000);
    let handle = runtime.load_plugin("chatty", &source).unwrap();
    for _ in 0..3 {
        let result = runtime
            .call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
            .unwrap();
        assert_eq!(result.value, Some(Value::String("ok".into())));
    }
}

#[test]
fn an_ordinary_lua_error_leaves_the_worker_and_its_state_alone() {
    let root = tempfile::tempdir().unwrap();
    let source = write_plugin(
        root.path(),
        "clumsy.lua",
        r#"local count = 0
        return {
          on_scan_start = function(self, hook)
            count = count + 1
            return { value = count }
          end,
          on_navigate = function(self, hook)
            local missing = nil
            return missing.field
          end,
        }"#,
    );
    let mut runtime = runtime(2000);
    let handle = runtime.load_plugin("clumsy", &source).unwrap();
    let count = |runtime: &ProcessRuntime| {
        runtime
            .call_hook_sync(handle, &scan_start(), &HookContext::new())
            .unwrap()
            .value
            .unwrap()
            .as_i64()
    };
    assert_eq!(count(&runtime), Some(1));
    let navigate = Hook::OnNavigate {
        from: PathBuf::from("/a"),
        to: PathBuf::from("/b"),
    };
    for _ in 0..3 {
        let error = runtime
            .call_hook_sync(handle, &navigate, &HookContext::new())
            .unwrap_err();
        assert!(
            error.to_string().contains("attempt to index a nil value"),
            "{error}"
        );
        // The very same worker answers: its counter was not reset.
    }
    assert_eq!(count(&runtime), Some(2));
}

#[tokio::test]
async fn overlapping_hooks_on_one_plugin_queue_instead_of_failing() {
    let root = tempfile::tempdir().unwrap();
    let source = write_plugin(
        root.path(),
        "slow.lua",
        r#"local seen = {}
        local function spin() local n = 0 for i = 1, 2000000 do n = n + i end return n end
        return {
          on_startup = function(self, hook) spin() seen[#seen + 1] = "startup" return { value = #seen } end,
          on_scan_start = function(self, hook) spin() seen[#seen + 1] = "scan" return { value = table.concat(seen, ",") } end,
        }"#,
    );
    let mut runtime = runtime(10_000);
    let handle = runtime.load_plugin("slow", &source).unwrap();
    let context = HookContext::new();
    let (startup_hook, scan_hook) = (Hook::OnStartup, scan_start());
    let mut results = started_in_order(vec![
        Box::pin(runtime.call_hook_async(handle, &startup_hook, &context)),
        Box::pin(runtime.call_hook_async(handle, &scan_hook, &context)),
        Box::pin(runtime.call_hook_async(handle, &scan_hook, &context)),
    ])
    .await;
    let again = results.pop().unwrap();
    assert!(results.remove(0).unwrap().error.is_none());
    assert!(results.remove(0).unwrap().value.is_some());
    // Run in arrival order, one at a time.
    assert_eq!(
        again.unwrap().value,
        Some(Value::String("startup,scan,scan".into()))
    );
}

#[tokio::test]
async fn a_burst_of_navigation_keeps_only_the_newest_queued_call() {
    let root = tempfile::tempdir().unwrap();
    let source = write_plugin(
        root.path(),
        "nav.lua",
        r#"local seen = {}
        local function spin() local n = 0 for i = 1, 3000000 do n = n + i end return n end
        return {
          on_scan_start = function(self, hook) spin() return {} end,
          on_navigate = function(self, hook) seen[#seen + 1] = hook.to return { value = table.concat(seen, ",") } end,
        }"#,
    );
    let mut runtime = runtime(10_000);
    let handle = runtime.load_plugin("nav", &source).unwrap();
    let context = HookContext::new();
    let navigate = |to: &str| Hook::OnNavigate {
        from: PathBuf::from("/"),
        to: PathBuf::from(to),
    };
    let (scan_hook, a, b, c) = (scan_start(), navigate("/a"), navigate("/b"), navigate("/c"));
    let mut results = started_in_order(vec![
        Box::pin(runtime.call_hook_async(handle, &scan_hook, &context)),
        Box::pin(runtime.call_hook_async(handle, &a, &context)),
        Box::pin(runtime.call_hook_async(handle, &b, &context)),
        Box::pin(runtime.call_hook_async(handle, &c, &context)),
    ])
    .await;
    // The first two were replaced in the queue before they ran.
    let newest = results.pop().unwrap().unwrap();
    assert!(results.pop().unwrap().unwrap().value.is_none());
    assert!(results.pop().unwrap().unwrap().value.is_none());
    assert_eq!(newest.value, Some(Value::String("/c".into())));
}

#[test]
fn a_worker_that_timed_out_is_replaced_on_the_next_call() {
    let root = tempfile::tempdir().unwrap();
    let source = write_plugin(
        root.path(),
        "stuck.lua",
        r#"local count = 0
        return {
          on_scan_start = function(self, hook) count = count + 1 return { value = count } end,
          on_startup = function(self, hook) while true do end end,
        }"#,
    );
    let mut runtime = runtime(400);
    let handle = runtime.load_plugin("stuck", &source).unwrap();
    let count = |runtime: &ProcessRuntime| {
        runtime
            .call_hook_sync(handle, &scan_start(), &HookContext::new())
            .map(|result| result.value.unwrap().as_i64().unwrap())
    };
    assert_eq!(count(&runtime).unwrap(), 1);
    assert_eq!(count(&runtime).unwrap(), 2);
    let error = runtime
        .call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
        .unwrap_err();
    assert!(
        matches!(error, gravityfile_plugin::PluginError::Timeout { .. }),
        "{error}"
    );
    // Right after a failure the plugin is given a moment before it restarts.
    let mut restarted = None;
    for _ in 0..50 {
        match count(&runtime) {
            Ok(value) => {
                restarted = Some(value);
                break;
            }
            Err(error) => {
                assert!(error.to_string().contains("restarting"), "{error}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    assert_eq!(restarted, Some(1), "a fresh worker has fresh state");
    assert_eq!(count(&runtime).unwrap(), 2);
}

#[test]
fn a_plugin_that_keeps_failing_is_given_up_on_until_it_is_reloaded() {
    let root = tempfile::tempdir().unwrap();
    let source = write_plugin(
        root.path(),
        "hopeless.lua",
        r#"return {
          on_scan_start = function(self, hook) return { value = "alive" } end,
          on_startup = function(self, hook) while true do end end,
        }"#,
    );
    let mut runtime = runtime(150);
    let handle = runtime.load_plugin("hopeless", &source).unwrap();
    let mut gave_up = false;
    for _ in 0..200 {
        match runtime.call_hook_sync(handle, &Hook::OnStartup, &HookContext::new()) {
            Err(error) if error.to_string().contains("stopped after") => {
                gave_up = true;
                break;
            }
            Err(error) if error.to_string().contains("restarting") => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {}
        }
    }
    assert!(gave_up, "the plugin should be given up on");
    let error = runtime
        .call_hook_sync(handle, &scan_start(), &HookContext::new())
        .unwrap_err();
    assert!(error.to_string().contains("stopped after"), "{error}");
    runtime.reload_plugin(handle).unwrap();
    let result = runtime
        .call_hook_sync(handle, &scan_start(), &HookContext::new())
        .unwrap();
    assert_eq!(result.value, Some(Value::String("alive".into())));
}

#[tokio::test]
async fn a_guard_that_errors_or_hangs_blocks_the_delete() {
    let root = tempfile::tempdir().unwrap();
    write_plugin(
        root.path(),
        "a_fine.lua",
        "return { on_delete_start = function() end }",
    );
    write_plugin(
        root.path(),
        "b_raises.lua",
        "return { on_delete_start = function() error('boom') end }",
    );
    write_plugin(
        root.path(),
        "c_hangs.lua",
        "return { on_delete_start = function() while true do end end }",
    );
    let mut manager = manager_with_workers(root.path(), 500);
    let found = manager.discover().await.unwrap();
    assert_eq!(found.loaded.len(), 3, "{:?}", found.failed);
    let delete = Hook::OnDeleteStart {
        items: vec![PathBuf::from("/work/file")],
        use_trash: true,
    };
    let results = manager.dispatch_hook(&delete, &HookContext::new()).await;
    assert_eq!(results.len(), 3, "every guard is asked: {results:?}");
    assert!(results[0].error.is_none());
    assert!(results[1].error.as_deref().unwrap().contains("boom"));
    assert!(results[2].error.is_some());
    let verdict = gravityfile_plugin::GuardVerdict::of(&results);
    assert!(verdict.is_blocked());
    assert!(
        matches!(&verdict, gravityfile_plugin::GuardVerdict::Failed { plugin, .. }
            if plugin.as_deref() == Some("b_raises")),
        "{verdict:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_guard_sees_paths_that_are_not_valid_utf8() {
    use std::os::unix::ffi::OsStringExt;
    let root = tempfile::tempdir().unwrap();
    write_plugin(
        root.path(),
        "guard.lua",
        r#"return { on_delete_start = function(self, hook)
            for _, path in ipairs(hook.items) do
              if path:find("%.git$") then return { prevent_default = true } end
            end
        end }"#,
    );
    let mut manager = manager_with_workers(root.path(), 2000);
    manager.discover().await.unwrap();
    let odd = PathBuf::from(std::ffi::OsString::from_vec(b"/work/caf\xe9/.git".to_vec()));
    let delete = |items: Vec<PathBuf>| Hook::OnDeleteStart {
        items,
        use_trash: true,
    };
    let results = manager
        .dispatch_hook(
            &delete(vec![odd, PathBuf::from("/work/x")]),
            &HookContext::new(),
        )
        .await;
    assert_eq!(results.len(), 1);
    assert!(results[0].error.is_none(), "{results:?}");
    assert_eq!(
        gravityfile_plugin::GuardVerdict::of(&results),
        gravityfile_plugin::GuardVerdict::Vetoed {
            plugin: Some("guard".into())
        }
    );
    let results = manager
        .dispatch_hook(&delete(vec![PathBuf::from("/work/x")]), &HookContext::new())
        .await;
    assert_eq!(
        gravityfile_plugin::GuardVerdict::of(&results),
        gravityfile_plugin::GuardVerdict::Allowed
    );
}

#[tokio::test]
async fn discovery_loads_scripts_and_reports_failures_without_blocking_the_executor() {
    let root = tempfile::tempdir().unwrap();
    write_plugin(
        root.path(),
        "hello.lua",
        "return { on_startup = function() return { value = 'hi' } end }",
    );
    write_plugin(root.path(), "spins.lua", "while true do end");
    write_plugin(root.path(), "typo.lua", "return {");
    let mut manager = manager_with_workers(root.path(), 800);
    // A ticker that only runs if the loading leaves the executor free.
    let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&ticks);
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let started = Instant::now();
    let found = manager.discover().await.unwrap();
    ticker.abort();
    let elapsed = started.elapsed();
    assert_eq!(
        found
            .loaded
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["hello"]
    );
    let failed: Vec<_> = found.failed.iter().map(|f| f.summary()).collect();
    assert_eq!(failed.len(), 2, "{failed:?}");
    assert!(
        failed.iter().any(|f| f.starts_with("spins.lua: ")),
        "{failed:?}"
    );
    assert!(
        failed.iter().any(|f| f.starts_with("typo.lua: ")),
        "{failed:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(700),
        "the runaway took its timeout"
    );
    let observed = ticks.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        observed as u128 >= elapsed.as_millis() / 40,
        "the executor was blocked: {observed} ticks in {elapsed:?}"
    );
    let results = manager
        .dispatch_hook(&Hook::OnStartup, &HookContext::new())
        .await;
    assert_eq!(results[0].value, Some(Value::String("hi".into())));
}

#[tokio::test]
async fn manifest_permissions_are_enforced_inside_the_worker() {
    let root = tempfile::tempdir().unwrap();
    let scan = root.path().join("scan");
    std::fs::create_dir(&scan).unwrap();
    let sibling = root.path().join("scan-other");
    std::fs::create_dir(&sibling).unwrap();
    std::fs::write(scan.join("a.txt"), "inside").unwrap();
    std::fs::write(sibling.join("b.txt"), "outside").unwrap();
    let plugins = root.path().join("plugins");
    std::fs::create_dir(&plugins).unwrap();
    let body = format!(
        r#"return {{ on_startup = function()
            if fs == nil then return {{ value = "no fs" }} end
            local ok_in, inside = pcall(fs.read, {inside:?})
            local ok_out = pcall(fs.read, {outside:?})
            return {{ value = tostring(ok_in and inside) .. "/" .. tostring(ok_out) }}
        end }}"#,
        inside = scan.join("a.txt").display().to_string(),
        outside = sibling.join("b.txt").display().to_string()
    );
    for (name, permissions) in [
        ("reader", ""),
        ("blind", "[permissions]\nfilesystem = 'none'\n"),
    ] {
        let dir = plugins.join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!("name = '{name}'\n{permissions}"),
        )
        .unwrap();
        std::fs::write(dir.join("main.lua"), &body).unwrap();
    }
    let config = PluginConfig::default()
        .with_plugin_dir(plugins)
        .with_fs_read_roots(vec![scan])
        .with_timeout(2000);
    let mut manager = PluginManager::new(config);
    manager
        .register_runtime(Box::new(
            ProcessRuntime::new(PathBuf::from(env!("CARGO_BIN_EXE_grav"))).unwrap(),
        ))
        .unwrap();
    manager.init_runtimes().unwrap();
    let found = manager.discover().await.unwrap();
    assert!(found.failed.is_empty(), "{:?}", found.failed);
    let results = manager
        .dispatch_hook(&Hook::OnStartup, &HookContext::new())
        .await;
    let answer = |name: &str| {
        results
            .iter()
            .find(|r| r.plugin.as_deref() == Some(name))
            .and_then(|r| r.value.clone())
    };
    assert_eq!(answer("reader"), Some(Value::String("inside/false".into())));
    assert_eq!(answer("blind"), Some(Value::String("no fs".into())));
}

#[cfg(unix)]
#[test]
fn a_worker_ends_when_its_host_goes_away_even_though_its_input_stays_open() {
    use std::process::{Command, Stdio};
    let spawn = |parent: u32| {
        Command::new(env!("CARGO_BIN_EXE_grav"))
            .args(["__plugin-worker", "lua"])
            .env("GRAVITYFILE_PLUGIN_PARENT", parent.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    // The worker was told its host is another process: it is orphaned.
    let mut orphan = spawn(std::process::id().wrapping_add(7_777_777));
    let deadline = Instant::now() + Duration::from_secs(5);
    let ended = loop {
        if let Some(status) = orphan.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            let _ = orphan.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        ended.is_some_and(|status| !status.success()),
        "the orphan must exit"
    );
    // Told its real host, it stays.
    let mut kept = spawn(std::process::id());
    std::thread::sleep(Duration::from_millis(900));
    assert!(
        kept.try_wait().unwrap().is_none(),
        "a worker with a live host keeps running"
    );
    kept.kill().unwrap();
    let _ = kept.wait();
}
