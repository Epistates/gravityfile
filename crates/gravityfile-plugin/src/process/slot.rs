//! One plugin's seat: its worker process, the queue in front of it, and what is
//! needed to start a replacement when the worker dies.
//!
//! A worker is stopped for a timeout, a cancelled call or a broken pipe; its
//! state is then unknown, so it is killed. The plugin is not lost with it: the
//! next call starts a fresh worker from the plugin's source. Starts after
//! failures back off, and a plugin that keeps failing is given up on until it
//! is reloaded, so a broken plugin cannot become a fork loop.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::gate::{Class, Gate, Skip};
use super::protocol::{Request, Response};
use super::{STARTUP_TIMEOUT_MS, Worker, protocol};
use crate::{PluginConfig, PluginMetadata, PluginResult, SandboxConfig};

/// Calls that may wait behind the running one, per class.
const MAX_WAITING: usize = 16;
/// Consecutive failures after which the plugin is given up on.
const MAX_FAILURES: u32 = 5;
/// The first restart waits this long after a failure; each failure doubles it.
const BACKOFF_BASE: Duration = Duration::from_millis(100);
const BACKOFF_MAX: Duration = Duration::from_secs(5);

/// Everything needed to start the plugin's worker.
#[derive(Clone)]
pub(super) struct Spec {
    pub(super) executable: PathBuf,
    pub(super) language: &'static str,
    pub(super) config: PluginConfig,
    pub(super) name: String,
    pub(super) source: PathBuf,
    pub(super) sandbox: Option<SandboxConfig>,
}

impl Spec {
    /// The time one call may take.
    pub(super) fn timeout_ms(&self) -> u64 {
        self.sandbox
            .as_ref()
            .map_or(self.config.default_timeout_ms, |s| s.timeout_ms)
    }
}

/// What a started worker reports about the plugin.
pub(super) struct Started {
    pub(super) worker: Arc<Worker>,
    pub(super) remote: usize,
    pub(super) metadata: PluginMetadata,
    pub(super) hooks: Vec<String>,
}

fn start(spec: &Spec) -> PluginResult<Started> {
    let worker = Worker::spawn(&spec.executable, spec.language)?;
    worker.request(Request::Init(spec.config.clone()), STARTUP_TIMEOUT_MS)?;
    let response = worker.request(
        Request::Load {
            name: spec.name.clone(),
            source: spec.source.clone(),
            sandbox: spec.sandbox.clone(),
        },
        spec.timeout_ms(),
    )?;
    let Response::Loaded {
        handle,
        metadata,
        hooks,
    } = response
    else {
        return Err(protocol("unexpected load response"));
    };
    Ok(Started {
        worker,
        remote: handle,
        metadata: *metadata,
        hooks,
    })
}

#[derive(Default)]
struct State {
    worker: Option<Arc<Worker>>,
    remote: usize,
    /// Consecutive failures since a call last succeeded.
    failures: u32,
    last_failure: Option<Instant>,
    stopped: bool,
}

pub(super) struct Slot {
    spec: Spec,
    gate: Arc<Gate>,
    state: Mutex<State>,
    /// Held while a replacement worker starts, so only one does.
    starting: Mutex<()>,
}

/// What a call did not do, besides failing.
pub(super) enum Outcome {
    Response(Response),
    /// Not run: superseded by a newer call, or shed because the plugin has too
    /// many calls waiting. Only observers are ever skipped this way.
    Skipped,
}

impl Slot {
    /// Start the plugin's first worker. Blocks for as long as loading takes.
    pub(super) fn start(spec: Spec) -> PluginResult<(Arc<Self>, PluginMetadata, Vec<String>)> {
        let started = start(&spec)?;
        let slot = Arc::new(Self {
            spec,
            gate: Gate::new(MAX_WAITING),
            state: Mutex::new(State {
                worker: Some(started.worker),
                remote: started.remote,
                ..State::default()
            }),
            starting: Mutex::new(()),
        });
        Ok((slot, started.metadata, started.hooks))
    }

    /// The time one call to this plugin may take.
    pub(super) fn timeout_ms(&self) -> u64 {
        self.spec.timeout_ms()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Account for a worker found dead.
    fn bury(state: &mut State) {
        state.worker = None;
        state.failures = state.failures.saturating_add(1);
        state.last_failure = Some(Instant::now());
    }

    fn live(&self) -> PluginResult<Option<(Arc<Worker>, usize)>> {
        let mut state = self.state();
        if state.stopped {
            return Err(protocol("plugin was unloaded"));
        }
        if let Some(worker) = &state.worker {
            if worker.is_alive() {
                return Ok(Some((Arc::clone(worker), state.remote)));
            }
            Self::bury(&mut state);
        }
        Ok(None)
    }

    /// The plugin's running worker, starting a replacement if the last one died.
    pub(super) fn ensure(&self) -> PluginResult<(Arc<Worker>, usize)> {
        if let Some(live) = self.live()? {
            return Ok(live);
        }
        let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(live) = self.live()? {
            return Ok(live);
        }
        {
            let state = self.state();
            if state.failures > MAX_FAILURES {
                return Err(protocol(format!(
                    "plugin '{}' stopped after {} failures in a row; reload it or restart gravityfile",
                    self.spec.name, state.failures
                )));
            }
            if let Some(last) = state.last_failure {
                let wait = BACKOFF_BASE
                    .saturating_mul(1 << state.failures.saturating_sub(1).min(10))
                    .min(BACKOFF_MAX);
                if let Some(left) = wait.checked_sub(last.elapsed()) {
                    return Err(protocol(format!(
                        "plugin '{}' is restarting after a failure; try again in {}ms",
                        self.spec.name,
                        left.as_millis().max(1)
                    )));
                }
            }
        }
        match start(&self.spec) {
            Ok(started) => {
                let mut state = self.state();
                if state.stopped {
                    started.worker.terminate();
                    return Err(protocol("plugin was unloaded"));
                }
                state.worker = Some(Arc::clone(&started.worker));
                state.remote = started.remote;
                Ok((started.worker, started.remote))
            }
            Err(error) => {
                Self::bury(&mut self.state());
                Err(error)
            }
        }
    }

    async fn ensure_async(self: &Arc<Self>) -> PluginResult<(Arc<Worker>, usize)> {
        if let Some(live) = self.live()? {
            return Ok(live);
        }
        let slot = Arc::clone(self);
        tokio::task::spawn_blocking(move || slot.ensure())
            .await
            .map_err(|error| protocol(error.to_string()))?
    }

    /// A call finished; keep count of failures and recoveries.
    fn settle(&self, worker: &Arc<Worker>, ok: bool) {
        let mut state = self.state();
        if !state
            .worker
            .as_ref()
            .is_some_and(|w| Arc::ptr_eq(w, worker))
        {
            return;
        }
        if !worker.is_alive() {
            Self::bury(&mut state);
        } else if ok {
            state.failures = 0;
            state.last_failure = None;
        }
    }

    fn refused(class: Class, skip: Skip, name: &str) -> PluginResult<Outcome> {
        match (skip, class) {
            (Skip::Superseded, _) => Ok(Outcome::Skipped),
            (Skip::Overflow, Class::Observer) => {
                tracing::warn!(
                    plugin = name,
                    "plugin has too many calls waiting; dropping one"
                );
                Ok(Outcome::Skipped)
            }
            (Skip::Closed, _) => Err(protocol("plugin was unloaded")),
            (Skip::Overflow | Skip::TimedOut, _) => Err(protocol(format!(
                "plugin '{name}' is busy: its earlier calls have not finished"
            ))),
        }
    }

    /// Queue a call and run it. The call's own deadline, `timeout_ms`, starts
    /// when it gets its turn; waiting for the turn is bounded separately.
    pub(super) async fn call(
        self: &Arc<Self>,
        class: Class,
        key: Option<&'static str>,
        timeout_ms: u64,
        build: impl FnOnce(usize) -> Request,
    ) -> PluginResult<Outcome> {
        let wait = Duration::from_millis(timeout_ms.saturating_mul(2));
        let permit = match tokio::time::timeout(wait, self.gate.acquire(class, key)).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(skip)) => return Self::refused(class, skip, &self.spec.name),
            Err(_) => return Self::refused(class, Skip::TimedOut, &self.spec.name),
        };
        let (worker, remote) = self.ensure_async().await?;
        let result = worker.request_async(build(remote), timeout_ms).await;
        self.settle(&worker, result.is_ok());
        drop(permit);
        result.map(Outcome::Response)
    }

    /// [`call`](Self::call) for a blocking caller.
    pub(super) fn call_blocking(
        &self,
        class: Class,
        key: Option<&'static str>,
        timeout_ms: u64,
        build: impl FnOnce(usize) -> Request,
    ) -> PluginResult<Outcome> {
        let wait = Duration::from_millis(timeout_ms.saturating_mul(2));
        let permit = match self.gate.acquire_blocking(class, key, wait) {
            Ok(permit) => permit,
            Err(skip) => return Self::refused(class, skip, &self.spec.name),
        };
        let (worker, remote) = self.ensure()?;
        let result = worker.request(build(remote), timeout_ms);
        self.settle(&worker, result.is_ok());
        drop(permit);
        result.map(Outcome::Response)
    }

    /// Forget past failures and start the worker again now.
    pub(super) fn reload(&self) -> PluginResult<()> {
        {
            let mut state = self.state();
            if state.stopped {
                return Err(protocol("plugin was unloaded"));
            }
            if let Some(worker) = state.worker.take() {
                worker.terminate();
            }
            state.failures = 0;
            state.last_failure = None;
        }
        self.ensure().map(|_| ())
    }

    /// Unload: fail waiting calls and stop the worker for good.
    pub(super) fn stop(&self) {
        self.gate.close();
        let mut state = self.state();
        state.stopped = true;
        if let Some(worker) = state.worker.take() {
            worker.terminate();
        }
    }
}
