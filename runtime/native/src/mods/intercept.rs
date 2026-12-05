use super::*;
use codex_omd::data_store::Origin;
use operations::Caller;

/// Runs a continuation chain off the async runtime; each interceptor's host calls run under its own grants.
#[allow(clippy::too_many_arguments)]
pub(super) async fn chain(
    core: Arc<Core>,
    lead: Arc<Lead>,
    runtime: Arc<Mutex<ModHost>>,
    surface: &'static str,
    required: bool,
    input: Value,
    origin: Value,
    cancelled: CancellationToken,
    executor: impl FnMut(Value) -> std::io::Result<Value> + Send + 'static,
) -> Result<codex_omd::ModChain, String> {
    let secondary = !Arc::ptr_eq(&runtime, &core.runtime);
    let (facts, generation) = {
        let runtime = runtime.lock().map_err(|_| "mod_runtime_poisoned")?;
        (facts(&runtime), runtime.generation())
    };
    let (requests, mut receiver) = tokio::sync::mpsc::channel::<HostRequest>(1);
    let (flag, thread) = (cancelled.clone(), lead.thread.to_string());
    let call_id = (surface == "tool")
        .then(|| origin["call_id"].as_str().map(str::to_owned))
        .flatten();
    let handle = tokio::task::spawn_blocking(move || {
        let _thread = codex_omd::StateThread::enter(Some(thread));
        let active = || !flag.is_cancelled();
        codex_omd::intercept_shared(
            &runtime,
            surface,
            required,
            input,
            origin,
            active,
            |caller, request| {
                if !operations::event_allows("intercept", &request.operation) {
                    return Err(std::io::Error::other(format!(
                        "host_operation_unavailable: {} is not available to interceptors",
                        request.operation
                    )));
                }
                forward(&requests, &facts, caller, request, &active)
            },
            executor,
        )
        .map_err(|error| error.to_string())
    });
    while let Some(call) = receiver.recv().await {
        let generation = if secondary {
            let authority = core.runtime.clone();
            let caller = call.caller.clone();
            let source = call.source.clone();
            let capabilities = call
                .grants
                .as_ref()
                .map(|grants| grants.capabilities.clone());
            let flag = cancelled.clone();
            let current = tokio::task::spawn_blocking(move || {
                let mut runtime = authority
                    .lock()
                    .map_err(|_| "mod_runtime_poisoned".to_owned())?;
                runtime
                    .refresh(&|| !flag.is_cancelled())
                    .map_err(|error| error.to_string())?;
                let grants = runtime.grants(&caller).ok_or("host_caller_inactive")?;
                if grants.source_sha256 != source || Some(grants.capabilities) != capabilities {
                    return Err("callback_authority_changed".into());
                }
                Ok(runtime.generation())
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
            match current {
                Ok(generation) => generation,
                Err(error) => {
                    let _ = call.reply.send(Err(std::io::Error::other(error)));
                    continue;
                }
            }
        } else {
            generation
        };
        let dispatched = operations::dispatch(
            &core,
            &lead,
            Caller {
                id: &call.caller,
                source: &call.source,
                grants: call.grants,
                generation,
                origin: Origin::Event,
                record_changes: true,
            },
            None,
            call.request,
            &cancelled,
        );
        let value = match &call_id {
            Some(id) => expansion::CHAIN_CALL.scope(id.clone(), dispatched).await,
            None => dispatched.await,
        };
        let _ = call.reply.send(value.map_err(std::io::Error::other));
    }
    let result = handle.await.map_err(|error| error.to_string())?;
    core.cleanup_failed(Some(&lead)).await;
    result
}

pub(crate) fn settled_by(chain: &codex_omd::ModChain) -> String {
    chain
        .trace
        .iter()
        .rev()
        .find(|entry| matches!(entry["outcome"].as_str(), Some("returned" | "caught")))
        .and_then(|entry| entry["mod"].as_str())
        .unwrap_or("mod")
        .to_owned()
}

pub(super) fn install_notifier(core: &Arc<Core>) {
    let notified = Arc::downgrade(core);
    core.host.accounts.install_mod_notifier(Arc::new(
        move |terminal_owner: Option<&str>, event: &'static str, payload: Value| {
            let Some(base) = notified.upgrade() else {
                return;
            };
            if event == "model_response" {
                base.inventory.usage(&payload);
            }
            let core = match terminal_owner {
                Some(owner) => {
                    let Ok(owner) = owner.parse() else {
                        return;
                    };
                    let Some(mods) =
                        clients::session_owner(&codex_protocol::turn_input::TerminalOwner(owner))
                    else {
                        return;
                    };
                    mods.core.clone()
                }
                None => base,
            };
            let thread = payload["scope"]["thread_id"]
                .as_str()
                .and_then(|thread| ThreadId::from_string(thread).ok());
            if event == "model_response"
                && let Some(thread) = thread
            {
                core.autonomy
                    .charge(&core.inventory.root_thread(&thread.to_string()), &payload);
            }
            if let Some(thread) = thread {
                expansion::broadcast_thread(&core.expansion, thread, event, payload);
            } else {
                expansion::broadcast(&core.expansion, event, payload);
            }
        },
    ));
}

type Job = Box<dyn FnOnce() + Send>;

static IDLE_WORKERS: Mutex<Vec<(u64, std::sync::mpsc::Sender<Job>)>> = Mutex::new(Vec::new());
static NEXT_WORKER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const WORKER_IDLE: std::time::Duration = std::time::Duration::from_secs(60);

// Host operation futures need a Tokio worker's stack, so they run on reused threads that have one.
fn run_on_worker(job: Job) -> std::io::Result<()> {
    let idle = IDLE_WORKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop();
    let job = match idle {
        Some((_, worker)) => match worker.send(job) {
            Ok(()) => return Ok(()),
            Err(std::sync::mpsc::SendError(job)) => job,
        },
        None => job,
    };
    let (worker, jobs) = std::sync::mpsc::channel::<Job>();
    let _ = worker.send(job);
    let id = NEXT_WORKER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::thread::Builder::new()
        .name("omd-host-call".into())
        .stack_size(codex_async_utils::THREAD_STACK_SIZE_BYTES)
        .spawn(move || {
            loop {
                match jobs.recv_timeout(WORKER_IDLE) {
                    Ok(job) => {
                        job();
                        IDLE_WORKERS
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push((id, worker.clone()));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        let mut idle = IDLE_WORKERS
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(index) = idle.iter().position(|(idle, _)| *idle == id) {
                            idle.swap_remove(index);
                            return;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        })?;
    Ok(())
}

pub(super) fn dispatcher(core: &Arc<Core>) -> codex_omd::host::SessionDispatcher {
    let weak = Arc::downgrade(core);
    let session = tokio::runtime::Handle::try_current().ok();
    let dispatcher: codex_omd::host::SessionDispatcher = Arc::new(
        move |terminal_owner: Option<&str>,
              thread: &str,
              caller: &str,
              expected_source: Option<&str>,
              policy: Option<&Value>,
              request: ModHostCall,
              active: &dyn Fn() -> bool| {
            let unavailable = |reason: &str| {
                std::io::Error::other(format!("host_operation_unavailable: {reason}"))
            };
            let base = weak
                .upgrade()
                .ok_or_else(|| unavailable("native host stopped"))?;
            let core = match terminal_owner {
                Some(owner) => {
                    let owner = codex_protocol::turn_input::TerminalOwner(
                        owner
                            .parse()
                            .map_err(|_| unavailable("invalid terminal owner"))?,
                    );
                    clients::session_owner(&owner)
                        .ok_or_else(|| unavailable("terminal owner stopped"))?
                        .core
                        .clone()
                }
                None => base,
            };
            let (handle, worker) = match tokio::runtime::Handle::try_current() {
                Ok(handle)
                    if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
                {
                    (
                        session
                            .clone()
                            .ok_or_else(|| unavailable("no session runtime"))?,
                        true,
                    )
                }
                Ok(_) => {
                    return Err(unavailable(
                        "host calls from this thread need the multi-threaded session runtime",
                    ));
                }
                Err(_) => (
                    session
                        .clone()
                        .ok_or_else(|| unavailable("no session runtime"))?,
                    false,
                ),
            };
            if !operations::event_allows("intercept", &request.operation) {
                return Err(unavailable(&request.operation));
            }
            let lead = ThreadId::from_string(thread)
                .ok()
                .and_then(|thread| {
                    core.expansion
                        .thread(thread)
                        .or_else(|| core.expansion.lead(thread))
                })
                .ok_or_else(|| unavailable("no session for this thread"))?;
            let ((source, grants), generation) = {
                let mut runtime = core
                    .runtime
                    .lock()
                    .map_err(|_| std::io::Error::other("mod_runtime_poisoned"))?;
                runtime.refresh(active)?;
                (fact(&runtime, caller), runtime.generation())
            };
            let cancelled = CancellationToken::new();
            if expected_source.is_some_and(|expected| expected != source) {
                return Err(std::io::Error::other("host_caller_source_changed"));
            }
            let policy: Option<codex_protocol::models::PermissionProfile> =
                policy.cloned().map(serde_json::from_value).transpose()?;
            let _cancellation = cancelled.clone().drop_guard();
            let (tx, rx) = std::sync::mpsc::channel();
            let stopped = CancellationToken::new();
            let (caller, flag, stop) = (caller.to_owned(), cancelled, stopped.clone());
            let job = move || {
                handle.block_on(async move {
                    let value = tokio::select! {
                        biased;
                        () = stop.cancelled() => Err(std::io::Error::other("callback_cancelled")),
                        value = operations::dispatch_with_policy(
                            &core,
                            &lead,
                            Caller {
                                id: &caller,
                                source: &source,
                                grants,
                                generation,
                                origin: Origin::Event,
                                record_changes: true,
                            },
                            None,
                            request,
                            &flag,
                            policy.as_ref(),
                        ) => value.map_err(std::io::Error::other),
                    };
                    let _ = tx.send(value);
                })
            };
            run_on_worker(Box::new(job))?;
            let wait = || loop {
                match rx.recv_timeout(std::time::Duration::from_millis(20)) {
                    Ok(result) => return result,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !active() {
                            stopped.cancel();
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(unavailable("host operation task failed"));
                    }
                }
            };
            if worker {
                tokio::task::block_in_place(wait)
            } else {
                wait()
            }
        },
    );
    dispatcher
}
