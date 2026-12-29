use super::WARM;
use super::evaluate_warm;
use serde_json::json;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(unix)]
use std::process::Stdio;
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(2);
use super::exclusive_pools;

#[cfg(unix)]
fn file(pipe: std::io::PipeReader) -> std::fs::File {
    std::os::fd::OwnedFd::from(pipe).into()
}

#[cfg(unix)]
#[test]
fn teardown_joins_both_readers_with_writers_still_open() {
    use std::io::Write;
    use std::sync::mpsc;

    for (completed, hold_stdout, hold_stderr) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let (stdout, mut stdout_writer) = std::io::pipe().unwrap();
        let (stderr, mut stderr_writer) = std::io::pipe().unwrap();
        let interrupt = super::Interrupt::new().unwrap();
        let duplicate_shutdown = interrupt.shutdown.try_clone().unwrap();
        let output = super::RunnerOutput::new(file(stdout), file(stderr), interrupt);
        if completed {
            stdout_writer.write_all(b"result\n").unwrap();
            assert_eq!(output.lines.recv_timeout(BUDGET).unwrap(), b"result\n");
        } else {
            stdout_writer.write_all(b"unfinished").unwrap();
        }
        let diagnostic = b"Reached heap limit; heap out of memory".repeat(40);
        stderr_writer.write_all(&diagnostic).unwrap();
        let stdout_writer = hold_stdout.then_some(stdout_writer);
        let stderr_writer = hold_stderr.then_some(stderr_writer);
        let (sent, received) = mpsc::channel();
        let joined = std::thread::spawn(move || sent.send(output.finish()));
        let result = received.recv_timeout(BUDGET);
        drop((stdout_writer, stderr_writer, duplicate_shutdown));
        joined.join().unwrap().unwrap();
        assert_eq!(result.unwrap(), &diagnostic[..super::DIAGNOSTIC_BYTES]);
    }
}

#[test]
fn concurrent_inspections_keep_admitted_runners_for_the_first_callback() {
    let _pools = exclusive_pools();
    use crate::ModHost;
    use crate::ModOpenOptions;
    use crate::ModStore;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap();
    let store = ModStore::create(root.join("store")).unwrap();
    let ids = ["first", "second", "third", "fourth", "rejected"];
    for id in ids {
        let path = root.join(id);
        std::fs::create_dir(&path).unwrap();
        let mut manifest = json!({"schema":1,"id":id,"version":"1.0.0","api":crate::MOD_API_VERSION,"state_version":1,"capabilities":["terminal"]});
        if id == "rejected" {
            manifest["requires"] = json!(["missing"]);
        }
        std::fs::write(path.join("mod.json"), manifest.to_string()).unwrap();
        std::fs::write(
            path.join("index.ts"),
            format!("export default api => api.on('terminal', () => ({{ status: ['{id}'] }}));"),
        )
        .unwrap();
        let inspected = ModStore::inspect_package(&path).unwrap();
        store
            .trust(
                path.clone(),
                inspected["sha256"].as_str().unwrap(),
                vec!["terminal".into()],
                "user",
            )
            .unwrap();
        store.enable(&path, true).unwrap();
    }
    let mut host = ModHost::open(root.join("store"), ModOpenOptions::default()).unwrap();
    let keys = ids.map(|id| {
        format!(
            "runner:{}",
            host.loaded[id].request_metadata.get().unwrap().1
        )
    });
    let pids = || {
        WARM.lock()
            .unwrap()
            .iter()
            .filter(|runner| keys.contains(&runner.key))
            .map(|runner| (runner.key.clone(), runner.child.id()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let inspected = pids();
    assert_eq!(inspected.len(), 4);
    assert!(!inspected.contains_key(&keys[4]));
    let view = host.terminal_view(json!({"event":"draw","ledger":null}), || true);
    assert!(view.diagnostics.is_empty(), "{:?}", view.diagnostics);
    assert_eq!(view.contributors.len(), 4);
    assert_eq!(pids(), inspected);
    for key in keys {
        super::invalidate_warm(&key);
    }
}

#[test]
fn mounted_component_refreshes_background_activation_identity() {
    let _pools = exclusive_pools();
    let mut request = json!({
        "source": "export default api => { const job = api.background('refresh', value => value); api.component('status', {view: () => ({type: 'text', text: job.get().status})}); };",
        "filename": "/fixture/jobs/index.ts", "api": crate::MOD_API_VERSION,
        "capabilities": ["store", "events", "terminal"],
        "surface": {"events": {"timer": "events"}, "replacements": [], "middleware": [], "state": "store", "contracts": "contracts"},
        "settings": {}, "event": "component", "name": "status", "session_model": true,
        "state_scope": "thread", "serve": true, "hook_budget_ms": 1000,
        "payload": {"instance": "status", "columns": 80, "rows": 1, "now": 0}
    });
    for (activation, status) in [("first", "pending"), ("second", "completed")] {
        request["activation_id"] = json!(activation);
        request["state"] =
            json!({"background_refresh": {"activation": activation, "status": status, "token": 1}});
        let reply = evaluate_warm(
            "component-job-activation",
            &request,
            None,
            BUDGET,
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(reply["value"]["tree"][0]["text"], status);
    }
    super::invalidate_warm("component-job-activation");
}

#[test]
fn reused_process_resets_callback_globals_and_reloads_source() {
    let _pools = exclusive_pools();
    let mut request = json!({"source":"let count = 0; export default api => api.command('count', () => { globalThis.marker = (globalThis.marker ?? 0) + 1; Array.prototype.marker = (Array.prototype.marker ?? 0) + 1; return { count: ++count, marker: globalThis.marker, intrinsic: [].marker, state: api.state.get() }; });",
        "filename":"/fixture/fresh/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["commands", "store"],
        "surface":{"events":{},"replacements":[],"middleware":[],"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"command","name":"count","reuse":true,"hook_budget_ms":1000,"payload":null});
    for state in 0..1000 {
        request["state"] = json!({"current":state});
        let reply = super::evaluate_warm(
            "fresh-context",
            &request,
            None,
            BUDGET,
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            reply["value"],
            json!({"count":1,"marker":1,"intrinsic":1,"state":{"current":state}})
        );
    }
    request["source"] =
        json!("export default api => api.command('count', () => { while (true) {} });");
    let started = std::time::Instant::now();
    let error = super::evaluate_warm(
        "fresh-context",
        &request,
        None,
        BUDGET,
        &|| started.elapsed() < Duration::from_millis(100),
        super::Retention::Callback(&|_| true),
        &mut |_| unreachable!(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("callback_cancelled"), "{error}");
    assert!(
        !WARM
            .lock()
            .unwrap()
            .iter()
            .any(|runner| runner.key == "fresh-context")
    );
    request["source"] =
        json!("export default api => api.command('count', () => ({ changed: true }));");
    let reply = super::evaluate_warm(
        "fresh-context",
        &request,
        None,
        BUDGET,
        &|| true,
        super::Retention::Callback(&|_| true),
        &mut |_| unreachable!(),
    )
    .unwrap();
    assert_eq!(reply["value"], json!({"changed":true}));
    request["reuse"] = json!(false);
    let once = super::evaluate(&request, None, BUDGET, &|| true, &mut |_| unreachable!()).unwrap();
    assert_eq!(reply, once);
    super::invalidate_warm("fresh-context");
}

#[test]
fn crypto_package_reuses_its_runner_and_forgets_keys_between_callbacks() {
    let _pools = exclusive_pools();
    use crate::ModHost;
    use crate::ModInvokeOptions;
    use crate::ModOpenOptions;
    use crate::ModStore;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap();
    let path = root.join("keys");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(
        path.join("mod.json"),
        json!({"schema":1,"id":"keys","version":"1.0.0","api":crate::MOD_API_VERSION,"state_version":1,"capabilities":["commands"],"environment":["crypto"]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        path.join("index.ts"),
        "const sign = key => crypto.subtle.sign('HMAC', key, new Uint8Array(1)).then(() => 'signed', error => error.message);
        export default api => {
          api.command('make', async () => {
            globalThis.key = await crypto.subtle.generateKey({ name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
            return [await sign(globalThis.key), await sign({ $key: 0 })];
          });
          api.command('take', async () => [typeof globalThis.key, await sign({ $key: 0 })]);
        };",
    )
    .unwrap();
    let store = ModStore::create(root.join("store")).unwrap();
    let inspected = ModStore::inspect_package(&path).unwrap();
    store
        .trust(
            path.clone(),
            inspected["sha256"].as_str().unwrap(),
            vec!["commands".into()],
            "user",
        )
        .unwrap();
    store.enable(&path, true).unwrap();
    let mut host = ModHost::open(root.join("store"), ModOpenOptions::default()).unwrap();
    let key = format!(
        "runner:{}",
        host.loaded["keys"].request_metadata.get().unwrap().1
    );
    let generation = host.generation();
    let mut run = |name: &str| {
        let value = host
            .invoke(
                "keys",
                generation,
                "command",
                name,
                json!(null),
                ModInvokeOptions::default(),
            )
            .unwrap();
        let runners = WARM.lock().unwrap();
        let runner = runners.iter().find(|runner| runner.key == key);
        (value, runner.expect("the runner stays pooled").child.id())
    };
    let (made, first) = run("make");
    let (taken, second) = run("take");
    assert_eq!(made, json!(["signed", "signed"]));
    assert_eq!(taken, json!(["undefined", "unknown CryptoKey"]));
    assert_eq!(first, second);
    super::invalidate_warm(&key);
}

#[test]
fn reused_process_resends_changed_package_fields_and_replaces_a_runner_that_died_idle() {
    let _pools = exclusive_pools();
    let mut request = json!({"source":"export default api => api.command('v', () => 1);",
        "filename":"/fixture/kept/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["commands"],
        "surface":{"events":{},"replacements":[],"middleware":[],"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"command","name":"v","reuse":true,"hook_budget_ms":1000,"payload":null});
    let run = |request: &serde_json::Value| {
        evaluate_warm(
            "kept-fields",
            request,
            None,
            BUDGET,
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
        .unwrap()["value"]
            .clone()
    };
    assert_eq!(run(&request), json!(1));
    assert_eq!(run(&request), json!(1));
    request["source"] = json!("export default api => api.command('v', () => 2);");
    assert_eq!(
        run(&request),
        json!(2),
        "a live runner gets the changed source"
    );
    watchdog_kill("kept-fields");
    assert_eq!(
        run(&request),
        json!(2),
        "a runner that died idle is replaced"
    );
    super::invalidate_warm("kept-fields");
}

fn watchdog_kill(key: &str) {
    let pid = WARM
        .lock()
        .unwrap()
        .iter()
        .find(|runner| runner.key == key)
        .unwrap()
        .child
        .id();
    let mut tracked = super::TRACKED.lock().unwrap();
    super::terminate(pid);
    tracked.get_mut(&pid).unwrap().0 = true;
    drop(tracked);
    std::thread::sleep(Duration::from_millis(100));
}

#[test]
fn a_render_runner_killed_idle_by_the_watchdog_fails_the_next_render_once() {
    let _pools = exclusive_pools();
    let input = json!({"component":"tool_call"});
    let request = json!({"source":"export default api => api.intercept('render', () => ({ ok: true }));",
        "filename":"/fixture/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["terminal"],
        "surface":{"events":{},"replacements":[],"middleware":[],"intercept":{"render":"terminal"},"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"intercept","name":"0","serve":true,"hook_budget_ms":1000,
        "payload":{"surface":"render","input":input,"original":input,"origin":{"caller":"engine"}}});
    let run = || {
        evaluate_warm(
            "idle-watchdog",
            &request,
            None,
            BUDGET,
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
    };
    run().unwrap();
    watchdog_kill("idle-watchdog");
    let error = run().unwrap_err().to_string();
    assert!(error.starts_with("mod_out_of_memory:"), "{error}");
    run().unwrap();
    super::invalidate_warm("idle-watchdog");
}

#[test]
fn render_runners_fit_every_rendering_package_without_respawning() {
    let _pools = exclusive_pools();
    let input = json!({"component":"tool_call"});
    let request = json!({"source":"export default api => api.intercept('render', () => ({ ok: true }));",
        "filename":"/fixture/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["terminal"],
        "surface":{"events":{},"replacements":[],"middleware":[],"intercept":{"render":"terminal"},"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"intercept","name":"0","serve":true,"hook_budget_ms":1000,
        "payload":{"surface":"render","input":input,"original":input,"origin":{"caller":"engine"}}});
    super::size_pools(
        u64::MAX,
        Some(super::PoolSize {
            callbacks: 0,
            renders: 6,
        }),
    );
    let keys = (0..6)
        .map(|n| format!("render-pool-{n}"))
        .collect::<Vec<_>>();
    let render = |key: &str| {
        evaluate_warm(
            key,
            &request,
            None,
            BUDGET,
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
        .unwrap();
    };
    let pids = || {
        WARM.lock()
            .unwrap()
            .iter()
            .filter(|runner| keys.contains(&runner.key))
            .map(|runner| (runner.key.clone(), runner.child.id()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    for key in &keys {
        render(key);
    }
    let first = pids();
    assert_eq!(first.len(), 6);
    for key in &keys {
        render(key);
    }
    assert_eq!(pids(), first);
    super::size_pools(u64::MAX, None);
    for key in &keys {
        super::invalidate_warm(key);
    }
}

#[test]
fn reused_process_keeps_each_packages_authority_and_host_identity() {
    let _pools = exclusive_pools();
    let mut request = json!({"source":"export default api => { if (globalThis.activated) throw new Error('activation_leaked'); globalThis.activated = true; api.command('identity', () => { let writable = true; try { api.state.set(1); } catch { writable = false; } return {settings:api.settings, package:api.package.id, writable, caller:api.host.call('identity')}; }); };",
        "filename":"/fixture/a/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["commands","store"],
        "surface":{"events":{},"replacements":[],"middleware":[],"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"command","name":"identity","reuse":true,"hook_budget_ms":1000,"payload":null});
    for (package, writable) in [("a", true), ("b", false), ("a", true)] {
        request["filename"] = json!(format!("/fixture/{package}/index.ts"));
        request["package"] = json!({"id":package,"version":"1.0.0"});
        request["settings"] = json!({"owner":package});
        request["capabilities"] = if writable {
            json!(["commands", "store"])
        } else {
            json!(["commands"])
        };
        for event in ["inspect", "command", "inspect"] {
            request["event"] = json!(event);
            let reply = evaluate_warm(
                "cross-package",
                &request,
                None,
                BUDGET,
                &|| true,
                super::Retention::Callback(&|_| true),
                &mut |frame| {
                    assert_eq!(event, "command");
                    assert_eq!(frame["call"]["operation"], "identity");
                    Ok(json!({"value":package}))
                },
            )
            .unwrap();
            assert_eq!(
                reply["registrations"]["commands"],
                json!([{"name":"identity"}])
            );
            if event == "command" {
                assert_eq!(
                    reply["value"],
                    json!({"settings":{"owner":package},"package":package,"writable":writable,"caller":package})
                );
            } else {
                assert!(reply["value"].is_null());
            }
        }
    }
    super::invalidate_warm("cross-package");
}

#[test]
fn a_host_call_batch_is_one_exchange_answered_in_order() {
    let request = json!({"source":"export default api => api.command('batch', () => { const [first, second] = api.host.tryCallAll([['first', 1], ['second', null]]); let refused = ''; try { api.host.tryCallAll([]); } catch (error) { refused = error.message; } return {first, second, refused, single: api.host.tryCallAll([['third', 3]])}; });",
        "filename":"/fixture/batch/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["commands"],
        "surface":{"events":{},"replacements":[],"middleware":[],"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"command","name":"batch","hook_budget_ms":1000,"payload":null});
    let mut frames = Vec::new();
    let reply = super::evaluate(&request, None, BUDGET, &|| true, &mut |frame| {
        frames.push(frame.clone());
        let answer = |call: &serde_json::Value| match call["operation"].as_str() {
            Some("second") => json!({"error":"denied"}),
            _ => json!({"value":call["arguments"]}),
        };
        Ok(match frame["call_batch"].as_array() {
            Some(calls) => calls.iter().map(answer).collect(),
            None => answer(&frame["call"]),
        })
    })
    .unwrap();
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame["call_batch"].clone())
            .collect::<Vec<_>>(),
        [
            json!([{"operation":"first","arguments":1},{"operation":"second","arguments":null}]),
            json!(null)
        ]
    );
    assert_eq!(
        frames[1]["call"],
        json!({"operation":"third","arguments":3})
    );
    assert_eq!(
        reply["value"],
        json!({"first":{"ok":true,"value":1},"second":{"ok":false,"error":"denied"},
            "refused":"invalid_host_call_batch: 1-16 calls","single":[{"ok":true,"value":3}]})
    );
    assert_eq!(reply["calls"].as_array().map(Vec::len), Some(3));
}

#[cfg(windows)]
#[test]
fn runner_over_memory_limit_reports_out_of_memory() {
    let _pools = exclusive_pools();
    for fill in [
        "for (let i = 0; i < 700; i++) kept.push(new Uint8Array(1 << 20).fill(1));",
        "for (let i = 0; i < 2048; i++) { try { kept.push(new Uint8Array(1 << 20).fill(1)); } catch {} }",
        "for (;;) kept.push({ index: kept.length, text: String(kept.length) });",
    ] {
        let request = json!({"source":format!("export default api => api.command('fill', () => {{ const kept = []; {fill} return kept.length; }});"),
            "filename":"/fixture/memory/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["commands"],
            "surface":{"events":{},"replacements":[],"middleware":[],"state":"store","contracts":"contracts"},
            "state":null,"settings":{},"event":"command","name":"fill","reuse":false,"hook_budget_ms":10_000,"payload":null});
        let error = super::evaluate(
            &request,
            None,
            Duration::from_secs(10),
            &|| true,
            &mut |_| unreachable!(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.starts_with("mod_out_of_memory:"), "{fill}: {error}");
        let error = evaluate_warm(
            fill,
            &request,
            None,
            Duration::from_secs(10),
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.starts_with("mod_out_of_memory:"), "{fill}: {error}");
    }
}

#[test]
fn array_buffers_past_the_memory_limit_kill_the_runner_with_a_memory_failure() {
    let _pools = exclusive_pools();
    let mut request = json!({"source":"export default api => api.command('fill', () => { const buffers = []; for (let i = 0; i < 1024; i++) buffers.push(new Uint8Array(1 << 20).fill(1)); return buffers.length; });",
        "filename":"/fixture/memory/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["commands"],
        "surface":{"events":{},"replacements":[],"middleware":[],"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"command","name":"fill","reuse":true,"hook_budget_ms":5000,"payload":null});
    let run = |request: &serde_json::Value| {
        evaluate_warm(
            "memory-limit",
            request,
            None,
            Duration::from_secs(5),
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
    };
    let error = run(&request).unwrap_err().to_string();
    assert!(error.starts_with("mod_out_of_memory:"), "{error}");
    request["reuse"] = json!(false);
    let error = super::evaluate(
        &request,
        None,
        Duration::from_secs(5),
        &|| true,
        &mut |_| unreachable!(),
    )
    .unwrap_err()
    .to_string();
    assert!(error.starts_with("mod_out_of_memory:"), "{error}");
    request["reuse"] = json!(true);
    request["source"] = json!("export default api => api.command('fill', () => 1);");
    assert_eq!(run(&request).unwrap()["value"], 1);
}

#[test]
fn render_registration_mutations_are_refused_and_invalidation_retires_runner() {
    let _pools = exclusive_pools();
    for mutation in [
        "api.on('terminal', () => {})",
        "api.middleware('approval', () => {})",
        "api.replace('completion', () => {})",
        "api.tool({name:'late'}, () => {})",
        "api.command('late', () => {})",
    ] {
        let input = json!({"component":"tool_call"});
        let request = json!({"source":format!("export default api => api.intercept('render', () => {{ {mutation}; return {{}}; }});"),
            "filename":"/fixture/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["terminal","tools","commands","middleware","approvals"],
            "surface":{"events":{"terminal":"terminal","completion":"terminal"},"replacements":["completion"],"middleware":["approval"],"intercept":{"render":"terminal"},"state":"store","contracts":"contracts"},
            "state":null,"settings":{},"event":"intercept","name":"0","serve":true,"hook_budget_ms":1000,
            "payload":{"surface":"render","input":input,"original":input,"origin":{"caller":"engine"}}});
        let error = evaluate_warm(
            "registration-mutation",
            &request,
            None,
            BUDGET,
            &|| true,
            super::Retention::Callback(&|_| true),
            &mut |_| unreachable!(),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("registration_outside_activation"),
            "{error}"
        );
        assert!(
            !WARM
                .lock()
                .unwrap()
                .iter()
                .any(|runner| runner.key == "registration-mutation")
        );
    }
    let input = json!({"component":"tool_call"});
    let request = json!({"source":"export default api => { const spec = {name:'original'}; api.tool(spec, () => {}); api.intercept('render', () => { spec.name = 'changed'; return {}; }); };",
        "filename":"/fixture/index.ts", "api":crate::MOD_API_VERSION, "capabilities":["terminal","tools"],
        "surface":{"events":{},"replacements":[],"middleware":[],"intercept":{"render":"terminal"},"state":"store","contracts":"contracts"},
        "state":null,"settings":{},"event":"intercept","name":"0","serve":true,"hook_budget_ms":1000,
        "payload":{"surface":"render","input":input,"original":input,"origin":{"caller":"engine"}}});
    let reply = evaluate_warm(
        "registration-input",
        &request,
        None,
        BUDGET,
        &|| true,
        super::Retention::Callback(&|_| true),
        &mut |_| unreachable!(),
    )
    .unwrap();
    assert_eq!(reply["registrations"]["tools"][0]["name"], "original");
    super::invalidate_warm("registration-input");
    assert!(
        !WARM
            .lock()
            .unwrap()
            .iter()
            .any(|runner| runner.key == "registration-input")
    );
    let error = evaluate_warm(
        "cancelled-render",
        &request,
        None,
        BUDGET,
        &|| false,
        super::Retention::Callback(&|_| true),
        &mut |_| unreachable!(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("callback_cancelled"));
    assert!(
        !WARM
            .lock()
            .unwrap()
            .iter()
            .any(|runner| runner.key == "cancelled-render")
    );
}

#[test]
#[cfg(target_os = "linux")]
fn os_sandbox_denies_host_files_network_and_children() {
    let temp = tempfile::TempDir::new().unwrap();
    let secret = temp.path().join("fixture-secret");
    std::fs::write(&secret, "synthetic secret\n").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = temp.path().join("socket");
    let _unix = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut outsider = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let mut command = crate::platform::confined(&super::runner_path().unwrap()).unwrap();
    let output = command
        .env(
            "OMD_RUNNER_PROBE",
            format!(
                "{}|{}|{}|{}",
                secret.display(),
                listener.local_addr().unwrap().port(),
                socket.display(),
                outsider.id()
            ),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let _ = outsider.kill();
    let _ = outsider.wait();
    let output = String::from_utf8_lossy(&output.stdout).into_owned();
    for name in [
        "read", "write", "tcp", "unix", "signal", "kill0", "fork", "exec",
    ] {
        assert!(
            output.contains(&format!("{name}=denied")),
            "{name}: {output}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "synthetic secret\n"
    );
}

#[test]
#[cfg(target_os = "macos")]
fn os_sandbox_denies_host_files_network_and_children() {
    let temp = tempfile::TempDir::new().unwrap();
    let secret = temp.path().join("fixture-secret");
    std::fs::write(&secret, "synthetic secret\n").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let script = r#"
        exec 2>&1
        echo started
        read -r line < "$1" && echo read=allowed
        printf bad > "$1" && echo write=allowed
        : 3<>"/dev/tcp/127.0.0.1/$2" && echo network=allowed
        /usr/bin/true && echo child=allowed
    "#;
    let probe = |mut command: std::process::Command| {
        let result = command
            .args(["-c", script, "probe"])
            .arg(&secret)
            .arg(&port)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&result.stdout).into_owned()
    };
    let output = probe(crate::platform::confined(Path::new("/bin/bash")).unwrap());
    let denied = format!("{}: Operation not permitted", secret.display());
    assert!(output.starts_with("started\n"), "{output}");
    assert_eq!(output.matches(&denied).count(), 2, "{output}");
    assert!(
        output.contains("connect: Operation not permitted"),
        "{output}"
    );
    assert!(output.contains("fork: Operation not permitted"), "{output}");
    assert!(!output.contains("allowed"), "{output}");
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "synthetic secret\n"
    );
    assert_eq!(
        probe(std::process::Command::new("/bin/bash")),
        "started\nread=allowed\nwrite=allowed\nnetwork=allowed\nchild=allowed\n"
    );
}

#[cfg(windows)]
#[test]
fn an_idle_runner_over_the_limit_is_stopped() {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("SystemRoot", std::env::var("SystemRoot").unwrap())
        .env("OMD_TEST_GROW", "1")
        .args(["--exact", "--nocapture", "mods::process::tests::grow_role"]);
    let mut child = crate::platform::spawn_child(&command, true, false).unwrap();
    super::track(&child);
    drop(super::InFlight::enter());
    std::thread::sleep(Duration::from_millis(200));
    drop(child.stdin.take());
    let started = std::time::Instant::now();
    while !super::exited(&mut child) {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(super::untrack(child.id()));
}

/// Runs only as the child process of the test above.
#[cfg(windows)]
#[test]
fn grow_role() {
    if std::env::var_os("OMD_TEST_GROW").is_some() {
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        let grown = vec![1_u8; 600 << 20];
        std::thread::sleep(Duration::from_secs(20));
        drop(grown);
    }
}

#[test]
fn a_program_that_stops_reading_ends_the_callback_in_time() {
    #[cfg(windows)]
    let mut command = std::process::Command::new(
        std::path::Path::new(&std::env::var("SystemRoot").unwrap()).join("System32/PING.EXE"),
    );
    #[cfg(windows)]
    command.args(["-n", "60", "127.0.0.1"]);
    #[cfg(unix)]
    let mut command = std::process::Command::new("/bin/sleep");
    #[cfg(unix)]
    command.arg("60");
    let budget = Duration::from_millis(300);
    for (frame, stopped, expected) in [
        (None, false, "callback_timeout"),
        (None, true, "callback_cancelled"),
        (Some(json!({"call": {}})), false, "callback_timeout"),
    ] {
        let mut child = crate::platform::spawn_child(&command, true, false).unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (answered, lines) = std::sync::mpsc::channel();
        let request = match &frame {
            Some(frame) => {
                answered.send(frame.to_string().into_bytes()).unwrap();
                Vec::new()
            }
            None => vec![b' '; 1 << 20],
        };
        let (sent, received) = std::sync::mpsc::channel();
        let talk = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let output = super::converse(
                &mut stdin,
                &lines,
                &request,
                None,
                false,
                budget,
                &|| !stopped || started.elapsed() < Duration::from_millis(50),
                &mut |_| Ok(json!("x".repeat(1 << 20))),
            );
            sent.send(output.0.unwrap_err().to_string())
        });
        let result = received.recv_timeout(Duration::from_secs(10));
        child.kill();
        let _ = child.wait();
        let _ = talk.join();
        drop(answered);
        assert_eq!(result.as_deref(), Ok(expected), "{frame:?}");
    }
}

#[test]
fn a_timer_that_never_reached_its_mod_is_due_again_and_is_no_fault() {
    use crate::ModHost;
    use crate::ModOpenOptions;
    use crate::ModStore;

    let _pools = exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap();
    let store = ModStore::create(root.join("store")).unwrap();
    let path = root.join("ticker");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(
        path.join("mod.json"),
        json!({"schema":1,"id":"ticker","version":"1.0.0","api":crate::MOD_API_VERSION,"state_version":1,"capabilities":["events"]}).to_string(),
    )
    .unwrap();
    std::fs::write(
        path.join("index.ts"),
        "export default api => api.on('timer', () => {});",
    )
    .unwrap();
    let inspected = ModStore::inspect_package(&path).unwrap();
    store
        .trust(
            path.clone(),
            inspected["sha256"].as_str().unwrap(),
            vec!["events".into()],
            "user",
        )
        .unwrap();
    store.enable(&path, true).unwrap();
    let host = std::sync::Mutex::new(
        ModHost::open(root.join("store"), ModOpenOptions::default()).unwrap(),
    );
    let generation = host.lock().unwrap().generation;
    let fire = || {
        let retries = std::cell::Cell::new(true);
        let result = crate::invoke_shared(
            &host,
            "ticker",
            generation,
            "timer",
            "",
            json!({"key": "tick"}),
            crate::ModInvokeOptions {
                retries: Some(&retries),
                ..crate::ModInvokeOptions::default()
            },
        );
        (result, retries.get())
    };
    for _ in 0..5 {
        super::stop_runners();
        super::REFUSED.set(true);
        let (result, due) = fire();
        super::REFUSED.set(false);
        assert_eq!(result.unwrap_err().to_string(), "refused for a test");
        assert!(due);
    }
    let (result, due) = fire();
    result.expect("ticks the mod never saw must not turn it off");
    assert!(!due);
}
