use super::*;
use crate::mods::DISPATCHER_TEST;
use crate::test_programs::EVAL;
use crate::test_programs::PROGRAM;
use crate::test_programs::script;
use codex_extension_api::ToolLifecycleContributor as _;
use codex_extension_api::ToolOutputContributor;
use codex_omd::ModHostCallback;
use codex_omd::ModInvokeOptions;
use codex_omd::ModOpenOptions;
use codex_omd::ModStore;
use std::path::Path;
use std::time::Duration;

fn sampling_model() -> Arc<codex_protocol::openai_models::CatalogModel> {
    Arc::new(codex_protocol::openai_models::CatalogModel {
        origin: codex_protocol::openai_models::ModelOrigin::ExplicitConfig,
        model: Arc::new(codex_models_manager::model_info::model_info_from_slug(
            "test-model",
        )),
    })
}

struct Fixture {
    _dir: tempfile::TempDir,
    core: Arc<Core>,
    lead: Lead,
}

struct Package<'a> {
    id: &'a str,
    capabilities: &'a [&'a str],
    manifest: Value,
    source: &'a str,
}

fn install(store: &ModStore, dir: &Path, package: &Package<'_>) {
    let path = dir.join(package.id);
    std::fs::create_dir(&path).unwrap();
    let mut manifest = json!({"schema": 1, "id": package.id, "version": "1.0.0",
        "api": codex_omd::MOD_API_VERSION, "state_version": 1, "capabilities": package.capabilities});
    if let Some(extra) = package.manifest.as_object() {
        manifest.as_object_mut().unwrap().extend(extra.clone());
    }
    std::fs::write(
        path.join("mod.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(path.join("index.ts"), package.source).unwrap();
    let path = codex_omd::canonical(&path).unwrap();
    let inspected = ModStore::inspect_package(&path).unwrap();
    store
        .trust_with_secrets(
            path.clone(),
            inspected["sha256"].as_str().unwrap(),
            package
                .capabilities
                .iter()
                .map(|c| (*c).to_owned())
                .collect(),
            "user",
            manifest["exec_environment"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|name| codex_omd::host::secret_like(name))
                .map(str::to_owned)
                .collect(),
        )
        .unwrap();
    store.enable(&path, true).unwrap();
}

fn fixture(packages: &[Package<'_>]) -> Option<Fixture> {
    fixture_with_registry(packages, None)
}

fn fixture_with_registry(
    packages: &[Package<'_>],
    registry: Option<&mut ExtensionRegistryBuilder<Config>>,
) -> Option<Fixture> {
    fixture_in(packages, registry, true)
}

fn fixture_in(
    packages: &[Package<'_>],
    registry: Option<&mut ExtensionRegistryBuilder<Config>>,
    git: bool,
) -> Option<Fixture> {
    let dir = tempfile::tempdir().unwrap();
    let base = codex_omd::canonical(dir.path()).unwrap();
    let repository = if git { base.join("repo") } else { base.clone() };
    if git {
        std::fs::create_dir(&repository).unwrap();
        std::fs::create_dir(repository.join(".git")).unwrap();
    }
    let store = ModStore::create(base.join("store")).unwrap();
    let sources = base.join("packages");
    std::fs::create_dir(&sources).unwrap();
    for package in packages {
        install(&store, &sources, package);
    }
    let root = codex_omd::canonical(&base.join("store")).unwrap();
    let host = Arc::new(Host {
        root: root.clone(),
        repository,
        repository_identity: "fixture".into(),
        config: config::HostConfig::default(),
        routes: Mutex::new(crate::RouteTable {
            stamp: None,
            config: Arc::new(config::HostConfig::default()),
            error: None,
        }),
        route_status: Arc::default(),
        accounts: Arc::new(accounting::Accounts::default()),
        manager: std::sync::Weak::new(),
        epoch: 1,
    });
    let core = if let Some(registry) = registry {
        initialize(registry, host.clone()).unwrap().core.clone()
    } else {
        let runtime = ModHost::open(root.clone(), ModOpenOptions::default()).unwrap();
        let environment = runtime.environment();
        let runtime = Arc::new(Mutex::new(runtime));
        let input_runtime = Arc::new(Mutex::new(
            ModHost::open(root.clone(), ModOpenOptions::default()).unwrap(),
        ));
        let persist_runtime = Arc::new(Mutex::new(
            ModHost::open(root, ModOpenOptions::default()).unwrap(),
        ));
        let persist_required = persist_runtime.lock().unwrap().required_surfaces();
        let views = Arc::new(view::Views::new(true));
        let runtime_required = runtime.lock().unwrap().required_surfaces();
        Arc::new_cyclic(|core| Core {
            sessions: Arc::default(),
            turns: Arc::default(),
            provider_switches: Arc::default(),
            terminal_owner: None,
            session_runtime: tokio::runtime::Handle::try_current().ok(),
            agents: agents::Agents::new(core.clone(), runtime.clone(), views.clone(), host.clone()),
            host: host.clone(),
            runtime_required,
            runtime,
            input_runtime,
            disabled_modes: Arc::default(),
            removed_features: Arc::default(),
            persist_runtime,
            persist_required,
            environment,
            codex_config: Default::default(),
            services: services::Services::default(),
            views,
            expansion: State::default(),
            inventory: Arc::default(),
            autonomy: autonomy::Queues::default(),
            peering: peering::Registry::default(),
            this: core.clone(),
        })
    };
    let thread = ThreadId::new();
    let session = host.open_session(thread, false).unwrap();
    let lead = Lead {
        host,
        session,
        thread,
        owner: "lead".into(),
        depth: 0,
        permission_profile: Arc::new(Mutex::new(PermissionProfile::default())),
    };
    core.expansion.thread_started(&lead);
    core.expansion.refresh(&core.runtime.lock().unwrap());
    Some(Fixture {
        _dir: dir,
        core,
        lead,
    })
}

fn mods(core: &Arc<Core>) -> Mods {
    Mods {
        registration: Mutex::new(None),
        core: core.clone(),
        initialized_threads: Mutex::default(),
        workspace_before: Mutex::new(BTreeMap::new()),
        worktrees: Mutex::new(BTreeMap::new()),
        pending: Mutex::new(BTreeMap::new()),
        answered: Mutex::new(BTreeMap::new()),
        child_errors: Mutex::new(BTreeMap::new()),
        settled: Mutex::new(BTreeMap::new()),
        elicitations: Mutex::default(),
    }
}

async fn attach_thread(fixture: &mut Fixture) -> Arc<codex_core::ThreadManager> {
    attach_thread_with_sandbox_mode(fixture, None).await
}

async fn attach_thread_with_sandbox_mode(
    fixture: &mut Fixture,
    sandbox_mode: Option<codex_protocol::config_types::SandboxMode>,
) -> Arc<codex_core::ThreadManager> {
    let codex_home = fixture._dir.path().join("codex");
    if cfg!(windows) {
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::write(
            codex_home.join("config.toml"),
            "[windows]\nsandbox = \"mxc\"\n",
        )
        .unwrap();
    }
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(codex_home)
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            sandbox_mode,
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    config.model_provider.base_url = Some("http://127.0.0.1:9/v1".into());
    let policy = codex_config::CloudConfigBundlePolicy::default();
    let mut snapshot = codex_config::CloudConfigBundleSnapshot {
        bundle: Ok(None),
        binding: None,
        config_server: None,
    };
    policy.publish_snapshot(&mut snapshot);
    config.config_layer_stack = config
        .config_layer_stack
        .with_cloud_config_binding(snapshot.binding);
    *fixture.lead.permission_profile.lock().unwrap() =
        config.permissions.effective_permission_profile();
    let manager = Arc::new(
        codex_core::test_support::thread_manager_with_models_provider(
            codex_login::CodexAuth::from_api_key("test"),
            config.model_provider.clone(),
        ),
    );
    let started = manager
        .start_thread(codex_core::StartThreadOptions::new(config))
        .await
        .unwrap();
    let host = &fixture.lead.host;
    fixture.lead.host = Arc::new(Host {
        root: host.root.clone(),
        repository: host.repository.clone(),
        repository_identity: host.repository_identity.clone(),
        config: host.config.clone(),
        routes: Mutex::new(crate::RouteTable {
            stamp: None,
            config: Arc::new(host.config.clone()),
            error: None,
        }),
        route_status: host.route_status.clone(),
        accounts: host.accounts.clone(),
        manager: Arc::downgrade(&manager),
        epoch: host.epoch,
    });
    fixture.lead.thread = started.thread_id;
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    manager
}

async fn control_call(
    fixture: &Fixture,
    origin: Origin,
    operation: &str,
    arguments: Value,
) -> Result<Value, String> {
    let (grants, generation) = {
        let runtime = fixture.core.runtime.lock().unwrap();
        (runtime.grants("control"), runtime.generation())
    };
    let source = grants
        .as_ref()
        .unwrap_or_else(|| {
            panic!(
                "missing control grants: {:?}",
                fixture.core.runtime.lock().unwrap().status()
            )
        })
        .source_sha256
        .clone();
    super::operations::dispatch(
        &fixture.core,
        &fixture.lead,
        Caller {
            id: "control",
            source: &source,
            grants,
            generation,
            origin,
            record_changes: false,
        },
        None,
        ModHostCall {
            operation: operation.into(),
            arguments,
        },
        &CancellationToken::new(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_abort_requires_event_or_user_and_stays_in_current_thread() {
    let Some(mut fixture) = fixture(&[Package {
        id: "control",
        capabilities: &["threads"],
        manifest: Value::Null,
        source: "export default () => {}",
    }]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    assert!(
        control_call(
            &fixture,
            Origin::Tool,
            "turns.abort",
            json!({"turn_id": "stale"})
        )
        .await
        .unwrap_err()
        .contains("user_or_event_only")
    );
    for origin in [Origin::UserCommand, Origin::Event] {
        for arguments in [
            json!({}),
            json!({"turn_id": ""}),
            json!({"turn_id": "x".repeat(129)}),
            json!({"turn_id": "stale", "thread_id": ThreadId::new().to_string()}),
        ] {
            assert_eq!(
                control_call(&fixture, origin, "turns.abort", arguments)
                    .await
                    .unwrap_err(),
                "turn_abort_arguments_invalid"
            );
        }
        assert_eq!(
            control_call(&fixture, origin, "turns.abort", json!({"turn_id": "stale"}))
                .await
                .unwrap(),
            json!({"accepted": false})
        );
    }
    let (grants, generation) = {
        let runtime = fixture.core.runtime.lock().unwrap();
        (runtime.grants("control"), runtime.generation())
    };
    let source = grants.as_ref().unwrap().source_sha256.clone();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        super::operations::dispatch(
            &fixture.core,
            &fixture.lead,
            Caller {
                id: "control",
                source: &source,
                grants,
                generation,
                origin: Origin::Event,
                record_changes: false,
            },
            None,
            ModHostCall {
                operation: "turns.abort".into(),
                arguments: json!({"turn_id": "stale"}),
            },
            &cancelled,
        )
        .await
        .unwrap_err(),
        "callback_cancelled"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_info_reports_the_threads_current_cwd_and_model() {
    let Some(mut fixture) = fixture(&[Package {
        id: "control",
        capabilities: &["inventory"],
        manifest: Value::Null,
        source: "export default () => {}",
    }]) else {
        return;
    };
    let manager = attach_thread(&mut fixture).await;
    let repository = fixture.lead.host.repository.clone();
    let cwd = |info: Value| info["cwd"].as_str().map(std::path::PathBuf::from);
    let info = control_call(&fixture, Origin::Event, "session.info", Value::Null)
        .await
        .unwrap();
    assert_eq!(info["omd_version"], codex_omd::OMD_HOST_RELEASE);
    assert_eq!(cwd(info), Some(repository.clone()));
    let sub = codex_utils_absolute_path::AbsolutePathBuf::try_from(repository.join("sub")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    let uri = codex_utils_path_uri::PathUri::from_abs_path(&sub);
    manager
        .get_thread(fixture.lead.thread)
        .await
        .unwrap()
        .update_thread_settings(codex_protocol::protocol::ThreadSettingsOverrides {
            environments: Some(codex_protocol::protocol::TurnEnvironmentRequests::new(
                sub.clone(),
                vec![codex_protocol::protocol::TurnEnvironmentRequest {
                    environment_id: "local".into(),
                    cwd: uri.clone(),
                    workspace_roots: vec![uri],
                    config: codex_protocol::protocol::EnvironmentConfigState::FromThread,
                }],
            )),
            model: Some("session-info-switched".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let info = control_call(&fixture, Origin::Event, "session.info", Value::Null)
        .await
        .unwrap();
    assert_eq!(info["model"], "session-info-switched");
    assert_eq!(cwd(info), Some(sub.to_path_buf()));
}

async fn first_message(fixture: &Fixture, session: &str) -> Value {
    for _ in 0..10 {
        let result = control_call(
            fixture,
            Origin::Event,
            "process.exchange",
            json!({"session": session, "wait_ms": 1000}),
        )
        .await
        .unwrap();
        if !result["messages"][0].is_null() {
            return result["messages"][0].clone();
        }
    }
    Value::Null
}

#[tokio::test(flavor = "multi_thread")]
async fn scoped_environment_reaches_managed_children_and_clears_on_unload() {
    let Some(mut fixture) = fixture(&[Package {
        id: "control",
        capabilities: &["exec"],
        manifest: json!({"exec_environment": ["FIXTURE_VALUE", "PYTHONDONTWRITEBYTECODE", "E0", "E1", "E2", "E3", "E4", "E5", "E6", "E7", "E8"]}),
        source: "export default () => {}",
    }]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    control_call(
        &fixture,
        Origin::Event,
        "environment.set",
        json!({"name": "FIXTURE_VALUE", "value": "scoped"}),
    )
    .await
    .unwrap();
    let found = control_call(
        &fixture,
        Origin::Event,
        "process.which",
        json!({"names": [PROGRAM]}),
    )
    .await
    .unwrap();
    let sh = &found["found"][0];
    for (session, explicit, expected) in [
        ("scoped", json!({}), "scoped"),
        ("explicit", json!({"FIXTURE_VALUE": "explicit"}), "explicit"),
        ("unset", json!({"FIXTURE_VALUE": null}), "unset"),
    ] {
        control_call(&fixture, Origin::Event, "process.start", json!({"session": session, "name": PROGRAM, "path": sh["path"], "sha256": sh["sha256"], "environment": explicit,
            "arguments": [EVAL, script("printf '{\"value\":\"%s\"}\\n' \"${FIXTURE_VALUE-unset}\"; read marker", r#"console.log(JSON.stringify({value: process.env.FIXTURE_VALUE ?? "unset"})); process.stdin.resume()"#)], "framing": "ndjson"})).await.unwrap();
        let message = first_message(&fixture, session).await;
        assert_eq!(message["value"], expected);
        control_call(
            &fixture,
            Origin::Event,
            "process.stop",
            json!({"session": session}),
        )
        .await
        .unwrap();
    }
    control_call(
        &fixture,
        Origin::Event,
        "environment.set",
        json!({"name": "FIXTURE_VALUE", "value": "x".repeat(1025)}),
    )
    .await
    .unwrap();
    for name in [
        "PYTHONDONTWRITEBYTECODE",
        "E0",
        "E1",
        "E2",
        "E3",
        "E4",
        "E5",
        "E6",
        "E7",
        "E8",
    ] {
        control_call(
            &fixture,
            Origin::Event,
            "environment.set",
            json!({"name": name, "value": "0"}),
        )
        .await
        .unwrap();
    }
    assert!(
        control_call(
            &fixture,
            Origin::Event,
            "process.start",
            json!({"session": "large", "name": PROGRAM, "path": sh["path"], "sha256": sh["sha256"],
                "arguments": [EVAL, script("printf '{\"length\":%s,\"python\":\"%s\"}\\n' \"${#FIXTURE_VALUE}\" \"$PYTHONDONTWRITEBYTECODE\"; read marker", r#"console.log(JSON.stringify({length: process.env.FIXTURE_VALUE.length, python: process.env.PYTHONDONTWRITEBYTECODE})); process.stdin.resume()"#)], "framing": "ndjson"})
        )
        .await
        .is_ok()
    );
    let message = first_message(&fixture, "large").await;
    assert_eq!(message, json!({"length": 1025, "python": "0"}));
    control_call(
        &fixture,
        Origin::Event,
        "process.stop",
        json!({"session": "large"}),
    )
    .await
    .unwrap();
    assert!(control_call(&fixture, Origin::Event, "process.start", json!({"session": "explicit_large", "name": PROGRAM, "path": sh["path"], "sha256": sh["sha256"], "environment": {"FIXTURE_VALUE": "x".repeat(1025)}})).await.is_err());
    for name in [
        "FIXTURE_VALUE",
        "PYTHONDONTWRITEBYTECODE",
        "E0",
        "E1",
        "E2",
        "E3",
        "E4",
        "E5",
        "E6",
        "E7",
        "E8",
    ] {
        control_call(
            &fixture,
            Origin::Event,
            "environment.set",
            json!({"name": name, "value": null}),
        )
        .await
        .unwrap();
    }
    for name in ["FIXTURE_VALUE", "E0", "E1", "E2"] {
        control_call(
            &fixture,
            Origin::Event,
            "environment.set",
            json!({"name": name, "value": "y".repeat(4096)}),
        )
        .await
        .unwrap();
    }
    control_call(&fixture, Origin::Event, "process.start", json!({"session": "separate_bounds", "name": PROGRAM, "path": sh["path"], "sha256": sh["sha256"], "environment": {"E3": "z".repeat(1024)},
        "arguments": [EVAL, script("printf '{\"persistent\":%s,\"explicit\":%s}\\n' \"${#FIXTURE_VALUE}\" \"${#E3}\"; read marker", r#"console.log(JSON.stringify({persistent: process.env.FIXTURE_VALUE.length, explicit: process.env.E3.length})); process.stdin.resume()"#)], "framing": "ndjson"})).await.unwrap();
    let message = first_message(&fixture, "separate_bounds").await;
    assert_eq!(message, json!({"persistent": 4096, "explicit": 1024}));
    control_call(
        &fixture,
        Origin::Event,
        "process.stop",
        json!({"session": "separate_bounds"}),
    )
    .await
    .unwrap();
    let result = control_call(&fixture, Origin::Event, "exec.run", json!({"program": PROGRAM, "argv": [EVAL, script("printf '%s:%s' \"${#FIXTURE_VALUE}\" \"${#E3}\"", r#"process.stdout.write(`${process.env.FIXTURE_VALUE.length}:${process.env.E3.length}`)"#)], "env": {"E3": "z".repeat(1024)}})).await.unwrap();
    assert_eq!(result["stdout"], "4096:1024");
    let store = ModStore::open(fixture.lead.host.root.clone()).unwrap();
    let package = codex_omd::canonical(&fixture._dir.path().join("packages/control")).unwrap();
    store.enable(&package, false).unwrap();
    fixture.core.runtime.lock().unwrap().reload().unwrap();
    store.enable(&package, true).unwrap();
    fixture.core.runtime.lock().unwrap().reload().unwrap();
    let value = control_call(
        &fixture,
        Origin::Event,
        "environment.read",
        json!({"names": ["FIXTURE_VALUE"]}),
    )
    .await
    .unwrap();
    assert_ne!(value["values"]["FIXTURE_VALUE"]["value"], "y".repeat(4096));
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn scoped_environment_session_dispatch_rejects_a_different_captured_source() {
    let _guard = DISPATCHER_TEST.lock().await;
    let Some(mut fixture) = fixture(&[Package {
        id: "control",
        capabilities: &["exec", "fs.read", "fs.write"],
        manifest: json!({"exec_environment": ["FIXTURE_VALUE"]}),
        source: "export default () => {}",
    }]) else {
        return;
    };
    let _manager = attach_thread_with_sandbox_mode(
        &mut fixture,
        Some(codex_protocol::config_types::SandboxMode::WorkspaceWrite),
    )
    .await;
    fixture.core.expansion.thread_started(&fixture.lead);
    let dispatcher =
        codex_omd::host::install_session_dispatcher(super::intercept::dispatcher(&fixture.core))
            .unwrap();
    let registration = clients::install(&fixture.core, dispatcher).unwrap();
    assert!(
        codex_omd::host::install_session_dispatcher(super::intercept::dispatcher(&fixture.core))
            .is_err()
    );
    let source = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .grants("control")
        .unwrap()
        .source_sha256;
    let thread = fixture.lead.thread.to_string();
    let call = |source: &str, operation: &str, arguments: Value| {
        codex_omd::host::session_call(
            None,
            &thread,
            "control",
            Some(source),
            None,
            ModHostCall {
                operation: operation.into(),
                arguments,
            },
            &|| true,
        )
    };
    call(
        &source,
        "environment.set",
        json!({"name": "FIXTURE_VALUE", "value": "scoped"}),
    )
    .unwrap();
    for (operation, arguments) in [
        ("environment.read", json!({"names": ["FIXTURE_VALUE"]})),
        (
            "environment.set",
            json!({"name": "FIXTURE_VALUE", "value": "foreign"}),
        ),
    ] {
        assert_eq!(
            call("different-source", operation, arguments)
                .unwrap_err()
                .to_string(),
            "host_caller_source_changed"
        );
    }
    let value = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn_scoped(scope, || {
                call(
                    &source,
                    "environment.read",
                    json!({"names": ["FIXTURE_VALUE"]}),
                )
            })
            .unwrap()
            .join()
            .unwrap()
    })
    .unwrap();
    assert_eq!(value["values"]["FIXTURE_VALUE"]["value"], "scoped");
    std::fs::create_dir_all(fixture.lead.host.repository.join("proof")).unwrap();
    let write = json!({"program": PROGRAM, "argv": [EVAL, script("printf forbidden > proof/scoped-policy-proof", r#"require('fs').writeFileSync('proof/scoped-policy-proof', 'forbidden')"#)], "write": true});
    let result = call(&source, "exec.run", write.clone()).unwrap();
    assert_eq!(result["exit_code"], 0);
    let proof = fixture
        .lead
        .host
        .repository
        .join("proof/scoped-policy-proof");
    assert_eq!(std::fs::read_to_string(&proof).unwrap(), "forbidden");
    std::fs::remove_dir_all(proof.parent().unwrap()).unwrap();
    let policy =
        serde_json::to_value(codex_protocol::models::PermissionProfile::read_only()).unwrap();
    let read = codex_omd::host::session_call(
        None,
        &thread,
        "control",
        Some(&source),
        Some(&policy),
        ModHostCall {
            operation: "exec.run".into(),
            arguments: json!({"program": PROGRAM, "argv": [EVAL, script("printf %s \"$FIXTURE_VALUE\"", "process.stdout.write(process.env.FIXTURE_VALUE)")]}),
        },
        &|| true,
    )
    .unwrap();
    assert_eq!(read["exit_code"], 0);
    assert_eq!(read["stdout"], "scoped");
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&fixture.lead.host.repository)
            .status()
            .unwrap()
            .success()
    );
    let snapshot = control_call(&fixture, Origin::Event, "workspace.snapshot", json!({}))
        .await
        .unwrap();
    let read_snapshot = codex_omd::host::session_call(
            None,
        &thread, "control", Some(&source), Some(&policy), ModHostCall {
            operation: "exec.run".into(),
            arguments: json!({"snapshot": snapshot["snapshot"], "program": PROGRAM, "argv": [EVAL, script("printf %s \"$FIXTURE_VALUE\"", "process.stdout.write(process.env.FIXTURE_VALUE)")]}),
        }, &|| true,
    ).unwrap();
    assert_eq!(read_snapshot["exit_code"], 0);
    assert_eq!(read_snapshot["stdout"], "scoped");
    let denied = codex_omd::host::session_call(
        None,
        &thread,
        "control",
        Some(&source),
        Some(&policy),
        ModHostCall {
            operation: "exec.run".into(),
            arguments: write,
        },
        &|| true,
    )
    .unwrap_err();
    assert_eq!(denied.to_string(), "exec_cwd_unavailable");
    assert!(
        !fixture
            .lead
            .host
            .repository
            .join("scoped-policy-proof")
            .exists()
    );
    drop(registration);
    assert!(
        call(
            &source,
            "environment.read",
            json!({"names": ["FIXTURE_VALUE"]})
        )
        .is_err()
    );
    let dispatcher =
        codex_omd::host::install_session_dispatcher(super::intercept::dispatcher(&fixture.core))
            .unwrap();
    let _reinstalled = clients::install(&fixture.core, dispatcher).unwrap();
    call(
        &source,
        "environment.read",
        json!({"names": ["FIXTURE_VALUE"]}),
    )
    .unwrap();
    drop(_reinstalled);
    let mut first = ExtensionRegistryBuilder::new();
    super::install(&mut first, fixture.core.host.clone()).unwrap();
    let installed = fixture.core.host.accounts.mod_installation();
    let mut second = ExtensionRegistryBuilder::new();
    assert_eq!(
        super::install(&mut second, fixture.core.host.clone()).unwrap_err(),
        "host_already_installed"
    );
    assert_eq!(fixture.core.host.accounts.mod_installation(), installed);
    drop(first);
    super::install(&mut second, fixture.core.host.clone()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn scoped_environment_snapshot_execution_records_effective_values_and_secret_hashes() {
    let Some(mut fixture) = fixture(&[Package {
        id: "control",
        capabilities: &["exec", "fs.read"],
        manifest: json!({"exec_environment": ["FIXTURE_VALUE", "FIXTURE_TOKEN"]}),
        source: "export default () => {}",
    }]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&fixture.lead.host.repository)
            .status()
            .unwrap()
            .success()
    );
    for (name, value) in [
        ("FIXTURE_VALUE", "scoped"),
        ("FIXTURE_TOKEN", "private-token"),
    ] {
        control_call(
            &fixture,
            Origin::Event,
            "environment.set",
            json!({"name": name, "value": value}),
        )
        .await
        .unwrap();
    }
    let snapshot = control_call(&fixture, Origin::Event, "workspace.snapshot", json!({}))
        .await
        .unwrap();
    for (explicit, expected) in [
        (json!({}), "scoped"),
        (json!({"FIXTURE_VALUE": "explicit"}), "explicit"),
    ] {
        let result = control_call(
            &fixture,
            Origin::Event,
            "exec.run",
            json!({
                "program": PROGRAM, "argv": [EVAL, script("printf %s \"$FIXTURE_VALUE\"", "process.stdout.write(process.env.FIXTURE_VALUE)")],
                "snapshot": snapshot["snapshot"], "env": explicit,
            }),
        )
        .await
        .unwrap();
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["stdout"], expected);
        let evidence = std::fs::read_dir(&fixture.lead.session.evidence)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("execution-")
            })
            .map(|path| std::fs::read(path).unwrap())
            .find(|bytes| json!(codex_omd::sha256_hex(bytes)) == result["evidence"]["sha256"])
            .unwrap();
        let recorded: Value = serde_json::from_slice(&evidence).unwrap();
        assert_eq!(
            recorded["environment"]["FIXTURE_VALUE"],
            json!({"value": expected})
        );
        assert_eq!(
            recorded["environment"]["FIXTURE_TOKEN"],
            json!({"sha256": codex_omd::sha256_hex(b"private-token")})
        );
        assert!(
            !String::from_utf8(evidence)
                .unwrap()
                .contains("private-token")
        );
    }
}

fn command(core: &Core, id: &str, name: &str) -> Value {
    let mut runtime = core.runtime.lock().unwrap();
    let generation = runtime.generation();
    runtime
        .invoke(
            id,
            generation,
            "command",
            name,
            Value::Null,
            ModInvokeOptions {
                host: ModHostCallback::Own(&mut |_| {
                    Err(std::io::Error::other("unexpected_host_call"))
                }),
                ..ModInvokeOptions::default()
            },
        )
        .unwrap()
}

struct NoHistory;

impl codex_extension_api::ConversationHistorySnapshot for NoHistory {
    fn history_version(&self) -> u64 {
        0
    }

    fn user_message_revision(&self) -> u64 {
        0
    }

    fn items(&self) -> Box<dyn Iterator<Item = &codex_extension_api::ResponseItem> + Send + '_> {
        Box::new(std::iter::empty())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_interceptors_wrap_execution_answer_synthetically_and_keep_the_original() {
    let Some(fixture) = fixture(&[
        Package {
            id: "budget",
            capabilities: &["interception", "store"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.intercept('tool', async (e, next) => {\n    const r = await next({ ...e, arguments: { ...e.arguments, checked: true } });\n    return r.output.length > 4 ? { ...r, output: `trimmed ${r.output.length} ${e.tool} ${e.arguments.path}` } : r;\n  });\n}\n",
        },
        Package {
            id: "cache",
            capabilities: &["interception"],
            manifest: json!({"compatibility": {"required_features": ["code_mode_values_v1"]}}),
            source: "export default function (api) {\n  api.intercept('tool', { match: { tool: 'cached' } }, () => ({ output: 'from cache', success: true, value: { output: 'from cache', exit_code: 0 } }));\n  api.intercept('tool', { match: { tool: 'huge' } }, () => ({ output: 'huge', success: true, value: 'x'.repeat(70000) }));\n  api.intercept('tool', { match: { tool: 'nullish' } }, () => ({ output: 'nullish', success: true, value: null }));\n}\n",
        },
        Package {
            id: "lint",
            capabilities: &["outputs", "agents"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.on('tool_output', event => event.text.startsWith('trimmed') ? { append: `lint: ${api.host.tryCall('model.complete', { route: 'missing', prompt: 'lint' }).error}` } : null);\n}\n",
        },
    ]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new("thread".to_owned()),
        ExtensionData::new("turn".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let payload = codex_tools::ToolPayload::Function {
        arguments: r#"{"path":"a.txt"}"#.to_owned(),
    };
    let start = |call_id: &'static str, tool: &'static ToolName| ToolStartInput {
        sampling_model: sampling_model(),
        serving_assessment: None,
        guardian_probe: None,
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: &turn_store,
        turn_id: "turn-1",
        root_turn_id: None,
        call_id,
        originating_item_id: None,
        tool_name: tool,
        mcp_tool: None,
        permissions: Box::pin(async { None }),
        payload: &payload,
        conversation_history: Arc::new(NoHistory),
        source: codex_extension_api::ToolCallSource::Direct,
    };
    static READ: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("read"));
    static CACHED: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("cached"));
    let output = |call_id: &'static str, text: &'static str| codex_extension_api::ToolOutputInput {
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: &turn_store,
        turn_id: "turn-1",
        call_id,
        tool_name: &READ,
        arguments: Some(r#"{"path":"a.txt","checked":true}"#),
        success: true,
        text,
        value: None,
    };
    let ToolInterception::Continue(Some((tool, codex_tools::ToolPayload::Function { arguments }))) =
        mods.intercept_tool(start("call-1", &READ)).await.unwrap()
    else {
        panic!("the effective call must reach the native executor");
    };
    assert_eq!(
        (
            tool.name.as_str(),
            serde_json::from_str::<serde_json::Value>(&arguments).unwrap()
        ),
        (
            "read",
            serde_json::json!({"checked": true, "path": "a.txt"})
        )
    );
    assert_eq!(
        mods.replace_tool_output(output("call-1", "hello world"))
            .await
            .map(|r| r.text)
            .as_deref(),
        Some("trimmed 11 read a.txt\n\nlint: provider_not_registered_or_stopped")
    );
    mods.intercept_tool(start("call-2", &READ)).await.unwrap();
    assert_eq!(
        mods.replace_tool_output(output("call-2", "ok"))
            .await
            .map(|r| r.text),
        None
    );
    assert_eq!(
        mods.intercept_tool(start("call-3", &CACHED)).await.unwrap(),
        ToolInterception::Respond {
            output: "trimmed 10 cached a.txt".into(),
            success: true,
            value: Some(json!({"output": "from cache", "exit_code": 0}))
        }
    );
    assert_eq!(mods.answered.lock().unwrap()["call-3"], "cache");
    static HUGE: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("huge"));
    static NULLISH: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("nullish"));
    assert!(
        matches!(
            mods.intercept_tool(start("call-huge", &HUGE))
                .await
                .unwrap(),
            ToolInterception::Continue(Some(_))
        ),
        "an answer whose value exceeds 64 KiB is invalid, so the call runs"
    );
    assert!(mods.wants_value("call-huge", &ExtensionData::new("turn")));
    assert!(!mods.wants_value("call-none", &ExtensionData::new("turn")));
    mods.replace_tool_output(output("call-huge", "ok")).await;
    assert!(!mods.wants_value("call-huge", &ExtensionData::new("turn")));
    assert!(matches!(
        mods.intercept_tool(start("call-nullish", &NULLISH))
            .await
            .unwrap(),
        ToolInterception::Respond { value: None, .. }
    ));
    let Some(plain) = self::fixture(&[Package {
        id: "plain",
        capabilities: &["interception"],
        manifest: Value::Null,
        source: "export default api => { api.intercept('tool', (e, next) => next(e)); }",
    }]) else {
        return;
    };
    *plain.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&plain.lead.host, &[]);
    let unread = self::mods(&plain.core);
    let plain_thread = ExtensionData::new("thread".to_owned());
    plain_thread.insert(plain.lead.clone());
    unread
        .intercept_tool(ToolStartInput {
            thread_store: &plain_thread,
            ..start("call-plain", &READ)
        })
        .await
        .unwrap();
    assert!(
        !unread.wants_value("call-plain", &ExtensionData::new("turn")),
        "only an interceptor whose mod requires code_mode_values_v1 gets the value"
    );
    unread
        .on_tool_finish(ToolFinishInput {
            session_store: &ExtensionData::new("session".to_owned()),
            thread_store: &plain_thread,
            turn_store: &ExtensionData::new("turn".to_owned()),
            turn_id: "turn",
            call_id: "call-plain",
            tool_name: &READ,
            source: codex_extension_api::ToolCallSource::Direct,
            outcome: codex_extension_api::ToolCallOutcome::Failed {
                handler_executed: true,
            },
            call_sha256: None,
            result_sha256: None,
        })
        .await;
    assert!(
        unread
            .views
            .published()
            .is_none_or(|view| view.diagnostics.is_empty()),
        "a chain that only rethrows the tool's own failure is not a mod diagnostic"
    );

    let source = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .grants("budget")
        .unwrap()
        .source_sha256;
    let mut hosts = operations::data_hosts(
        &fixture.lead,
        crate::workspace_operations::WorkspaceAuthority::for_platform(
            &fixture.lead.host.repository,
            PermissionProfile::default(),
        )
        .unwrap(),
    );
    let reference = hosts
        .text_evidence("budget", &source, "probe", "hello world")
        .unwrap();
    let page = hosts
        .call(
            "budget",
            &source,
            "evidence.read",
            json!({"reference": reference}),
            || true,
        )
        .unwrap();
    assert!(page.to_string().contains("hello world"));
}

#[derive(Default)]
struct RecordingInvoker(std::sync::Mutex<Vec<(String, String, Value, bool)>>);

impl codex_extension_api::ToolInvoker for RecordingInvoker {
    fn invoke<'a>(
        &'a self,
        request: codex_extension_api::ToolInvocationRequest,
    ) -> ExtensionFuture<'a, Result<codex_extension_api::ToolInvocationOutcome, String>> {
        let output = match request.arguments["output_bytes"].as_u64() {
            Some(bytes) => "z".repeat(bytes as usize),
            None => "second attempt".into(),
        };
        self.0.lock().unwrap().push((
            request.call_id,
            request.tool,
            request.arguments,
            request.serialized,
        ));
        Box::pin(std::future::ready(Ok(
            codex_extension_api::ToolInvocationOutcome {
                output,
                success: true,
            },
        )))
    }

    fn check<'a>(
        &'a self,
        tool: &'a str,
        _arguments: Value,
    ) -> ExtensionFuture<'a, Result<codex_extension_api::ToolCheckOutcome, String>> {
        Box::pin(std::future::ready(Ok(
            codex_extension_api::ToolCheckOutcome {
                decision: if tool == "exec_command" {
                    "ask"
                } else {
                    "allow"
                },
                reason: None,
                authority: "exec_policy",
            },
        )))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_retries_and_mod_calls_redispatch_through_the_turn_invoker() {
    let Some(mut fixture) = fixture(&[
        Package {
            id: "retry",
            capabilities: &["interception", "store"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.intercept('tool', { match: { tool: 'flaky' } }, async (e, next) => {\n    const first = await next(e);\n    if (first.success) return first;\n    const second = await next({ ...e, arguments: { ...e.arguments, attempt: 2 } });\n    const original = api.host.call('tools.original', { call_id: e.call_id });\n    return { ...second, output: `${second.output} ${second.bytes} ${original.bytes}` };\n  });\n  api.intercept('tool', { match: { tool: 'grown' } }, async (e, next) => {\n    await next(e);\n    return next({ ...e, arguments: { output_bytes: 100000 } });\n  });\n  api.intercept('tool', { match: { tool: 'coded' } }, async (e, next) => {\n    const r = await next(e);\n    return { ...r, output: JSON.stringify(r.value ?? null) };\n  });\n}\n",
        },
        Package {
            id: "probe",
            capabilities: &["interception", "events"],
            manifest: json!({"subscriptions": {"channels": ["probe/*"]}}),
            source: "export default function (api) {\n  api.on('channel', () => { api.host.call('tools.invoke', { tool: 'read', arguments: { path: 'c.txt' } }); });\n  api.intercept('tool', { match: { tool: 'probe' } }, () => {\n    const check = api.host.call('tools.check', { tool: 'exec_command', arguments: { cmd: 'ls' } });\n    const run = api.host.call('tools.invoke', { tool: 'read', arguments: { path: 'b.txt' } });\n    return { output: `${check.decision} ${run.call_id} ${run.output}`, success: true };\n  });\n  api.intercept('tool', { match: { tool: 'read' } }, () => ({ output: 'own call intercepted', success: true }));\n}\n",
        },
    ]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    fixture.core.expansion.thread_started(&fixture.lead);
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new("thread".to_owned()),
        ExtensionData::new("turn".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let invoker = Arc::new(RecordingInvoker::default());
    thread_store
        .get_or_init(codex_extension_api::ToolInvokerSlot::default)
        .set("turn-1", invoker.clone());
    fixture.core.expansion.invokers.lock().unwrap().insert(
        fixture.lead.thread.to_string(),
        thread_store.get_or_init(codex_extension_api::ToolInvokerSlot::default),
    );
    let payload = codex_tools::ToolPayload::Function {
        arguments: r#"{"path":"a.txt"}"#.to_owned(),
    };
    let start = |call_id: &'static str, tool: &'static ToolName| ToolStartInput {
        sampling_model: sampling_model(),
        serving_assessment: None,
        guardian_probe: None,
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: &turn_store,
        turn_id: "turn-1",
        root_turn_id: None,
        call_id,
        originating_item_id: None,
        tool_name: tool,
        mcp_tool: None,
        permissions: Box::pin(async { None }),
        payload: &payload,
        conversation_history: Arc::new(NoHistory),
        source: codex_extension_api::ToolCallSource::Direct,
    };
    static FLAKY: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("flaky"));
    static PROBE: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("probe"));
    assert_eq!(
        mods.intercept_tool(start("call-1", &FLAKY)).await.unwrap(),
        ToolInterception::Continue(None)
    );
    let replaced = mods
        .replace_tool_output(codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id: "call-1",
            tool_name: &FLAKY,
            arguments: Some(r#"{"path":"a.txt"}"#),
            success: false,
            text: "first attempt failed",
            value: None,
        })
        .await
        .map(|r| r.text);
    assert_eq!(
        replaced.as_deref(),
        Some("second attempt 14 14"),
        "a retry reports its own complete length and original"
    );
    static GROWN: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("grown"));
    assert_eq!(
        mods.intercept_tool(start("call-grown", &GROWN))
            .await
            .unwrap(),
        ToolInterception::Continue(None)
    );
    let grown = mods
        .replace_tool_output(codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id: "call-grown",
            tool_name: &GROWN,
            arguments: Some(r#"{"path":"a.txt"}"#),
            success: false,
            text: "failed",
            value: None,
        })
        .await
        .map(|r| (r.text.len(), r.original_bytes));
    assert_eq!(grown, Some((100_000, 100_000)));
    static CODED: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("coded"));
    assert_eq!(
        mods.intercept_tool(start("call-coded", &CODED))
            .await
            .unwrap(),
        ToolInterception::Continue(None)
    );
    let structured = json!({"exit_code": 0, "output": "x"});
    let seen = mods
        .replace_tool_output(codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id: "call-coded",
            tool_name: &CODED,
            arguments: Some(r#"{"path":"a.txt"}"#),
            success: true,
            text: "Exit code: 0\nOutput:\nx",
            value: Some(&structured),
        })
        .await
        .map(|r| r.text);
    assert_eq!(
        serde_json::from_str::<Value>(seen.as_deref().unwrap()).unwrap(),
        structured
    );
    let long = "y".repeat(codex_omd::TOOL_OUTPUT_BYTES - 8);
    assert_eq!(
        mods.intercept_tool(start("call-coded-long", &CODED))
            .await
            .unwrap(),
        ToolInterception::Continue(None)
    );
    let omitted = mods
        .replace_tool_output(codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id: "call-coded-long",
            tool_name: &CODED,
            arguments: Some(r#"{"path":"a.txt"}"#),
            success: true,
            text: &long,
            value: Some(&structured),
        })
        .await
        .map(|r| r.text);
    assert_eq!(
        omitted.as_deref(),
        Some("null"),
        "a value that would push one result past 256 KiB is left out"
    );
    assert_eq!(
        invoker.0.lock().unwrap().clone(),
        vec![
            (
                "call-1:retry1".to_owned(),
                "flaky".to_owned(),
                json!({"path": "a.txt", "attempt": 2}),
                false
            ),
            (
                "call-grown:retry1".to_owned(),
                "grown".to_owned(),
                json!({"output_bytes": 100000}),
                false
            )
        ]
    );
    assert!(fixture.core.expansion.invoked.lock().unwrap().is_empty());
    fixture
        .core
        .expansion
        .invoked
        .lock()
        .unwrap()
        .insert("call-1:retry1".into(), String::new());
    assert_eq!(
        mods.intercept_tool(start("call-1:retry1", &FLAKY))
            .await
            .unwrap(),
        ToolInterception::Continue(None),
        "a retry was already wrapped by the chain that issued it"
    );
    let probed = mods.intercept_tool(start("call-2", &PROBE)).await.unwrap();
    assert_eq!(
        probed,
        ToolInterception::Respond {
            output: "ask mod-probe-0 second attempt".into(),
            success: true,
            value: None
        }
    );
    assert_eq!(invoker.0.lock().unwrap()[2].0, "mod-probe-0");
    fixture.core.expansion.focus(&fixture.lead, false, |_| ());
    delivery::publish(
        &fixture.core,
        &fixture.lead,
        "probe",
        json!({"channel": "go", "data": 1}),
    )
    .unwrap();
    delivery::deliver(&fixture.core).await;
    let calls = invoker.0.lock().unwrap().clone();
    assert_eq!(
        calls.iter().map(|call| call.3).collect::<Vec<_>>(),
        [false, false, false, true],
        "only calls outside a running tool wait for the turn's tool gate"
    );
    let chain = codex_omd::intercept_shared(
        &fixture.core.runtime,
        "tool",
        false,
        json!({"tool": "read", "arguments": {}}),
        json!({"caller": "probe"}),
        || true,
        |_, _| Err(std::io::Error::other("unexpected host call")),
        |_| Ok(json!({"output": "native", "success": true})),
    )
    .unwrap();
    assert_eq!(
        chain.result["output"], "native",
        "a mod never intercepts its own call"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_original_keeps_the_complete_output_past_the_interceptor_cap() {
    let Some(mut fixture) = fixture(&[Package {
        id: "keeper",
        capabilities: &["interception", "store"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.intercept('tool', { match: { tool: 'big' } }, async (e, next) => {\n    const result = await next(e);\n    const original = api.host.call('tools.original', { call_id: e.call_id });\n    return { ...result, output: JSON.stringify({ seen: result.output.length, truncated: result.truncated, bytes: result.bytes, original }) };\n  });\n  api.intercept('tool', { match: { tool: 'early' } }, async (e, next) => {\n    const before = api.host.tryCall('tools.original', { call_id: e.call_id });\n    const result = await next(e);\n    return { ...result, output: before.error };\n  });\n  api.intercept('tool', { match: { tool: 'answered' } }, e => ({ output: api.host.tryCall('tools.original', { call_id: e.call_id }).error, success: true }));\n}\n",
    }]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new("thread".to_owned()),
        ExtensionData::new("turn".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let payload = codex_tools::ToolPayload::Function {
        arguments: r#"{"path":"a.txt"}"#.to_owned(),
    };
    let start = |call_id: &'static str, tool: &'static ToolName| ToolStartInput {
        sampling_model: sampling_model(),
        serving_assessment: None,
        guardian_probe: None,
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: &turn_store,
        turn_id: "turn-1",
        root_turn_id: None,
        call_id,
        originating_item_id: None,
        tool_name: tool,
        mcp_tool: None,
        permissions: Box::pin(async { None }),
        payload: &payload,
        conversation_history: Arc::new(NoHistory),
        source: codex_extension_api::ToolCallSource::Direct,
    };
    static BIG: std::sync::LazyLock<ToolName> = std::sync::LazyLock::new(|| ToolName::plain("big"));
    static EARLY: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("early"));
    static ANSWERED: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("answered"));
    let output = |call_id: &'static str, tool: &'static ToolName, text: &'static str| {
        codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id,
            tool_name: tool,
            arguments: Some(r#"{"path":"a.txt"}"#),
            success: true,
            text,
            value: None,
        }
    };
    let complete: String = (0..30_000).map(|row| format!("row {row:05}\n")).collect();
    let complete: &'static str = Box::leak(complete.into_boxed_str());
    assert!(complete.len() > codex_omd::TOOL_OUTPUT_BYTES);
    assert_eq!(
        mods.intercept_tool(start("call-big", &BIG)).await.unwrap(),
        ToolInterception::Continue(None)
    );
    let replaced = mods
        .replace_tool_output(output("call-big", &BIG, complete))
        .await
        .map(|r| r.text)
        .expect("the interceptor replaces the output");
    let report: Value = serde_json::from_str(&replaced).unwrap();
    assert_eq!(report["seen"], codex_omd::TOOL_OUTPUT_BYTES);
    assert_eq!(report["truncated"], true);
    assert_eq!(report["bytes"], complete.len());
    assert_eq!(report["original"]["bytes"], complete.len());
    assert_eq!(
        report["original"]["sha256"],
        codex_omd::sha256_hex(complete.as_bytes())
    );
    assert!(
        fixture.core.expansion.originals.lock().unwrap().is_empty(),
        "the stash ends with the chain"
    );
    let source = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .grants("keeper")
        .unwrap()
        .source_sha256;
    let (mut paged, mut cursor, mut pages) = (String::new(), 0, 0);
    {
        let authority = crate::workspace_operations::WorkspaceAuthority::for_lead(&fixture.lead)
            .await
            .unwrap();
        let mut hosts = operations::data_hosts(&fixture.lead, authority);
        loop {
            let page = hosts
                .call(
                    "keeper",
                    &source,
                    "evidence.read",
                    json!({"reference": report["original"]["reference"], "cursor": cursor, "max_bytes": 65_536}),
                    || true,
                )
                .unwrap();
            let text = page["text"].as_str().unwrap();
            assert!(text.len() <= 65_536);
            paged.push_str(text);
            pages += 1;
            match page["cursor"].as_u64() {
                Some(next) => cursor = next,
                None => break,
            }
        }
    }
    assert_eq!(paged, complete);
    assert_eq!(pages, complete.len().div_ceil(65_536));
    mods.intercept_tool(start("call-early", &EARLY))
        .await
        .unwrap();
    let early = mods
        .replace_tool_output(output("call-early", &EARLY, "native"))
        .await
        .map(|r| r.text)
        .expect("the interceptor reports the error");
    assert!(early.starts_with("tool_original_unavailable"), "{early}");
    let ToolInterception::Respond {
        output: answered, ..
    } = mods
        .intercept_tool(start("call-answered", &ANSWERED))
        .await
        .unwrap()
    else {
        panic!("the answered call must respond");
    };
    assert!(
        answered.starts_with("tool_original_unavailable"),
        "{answered}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_parent_child_sessions_bind_data_and_tool_output_to_each_thread() {
    let mut fixture = fixture(&[Package {
        id: "keeper",
        capabilities: &["interception", "store"],
        manifest: Value::Null,
        source: "export default function () {}\n",
    }])
    .unwrap();
    let manager = attach_thread(&mut fixture).await;
    let config = manager
        .get_thread(fixture.lead.thread)
        .await
        .unwrap()
        .config()
        .await;
    let started = manager
        .start_thread(codex_core::StartThreadOptions::new((*config).clone()))
        .await
        .unwrap();
    let parent = fixture.lead.clone();
    let child = Lead {
        thread: started.thread_id,
        depth: 1,
        ..parent.clone()
    };
    let cancelled = CancellationToken::new();
    for first_child in [false, true] {
        let session = parent.host.open_session(ThreadId::new(), false).unwrap();
        *session.contract.lock().unwrap() =
            crate::contract::SessionContract::resolve(&parent.host, &[]);
        let parent = Lead {
            session: session.clone(),
            ..parent.clone()
        };
        let child = Lead {
            session,
            ..child.clone()
        };
        let order = if first_child {
            [&child, &parent]
        } else {
            [&parent, &child]
        };
        for lead in order {
            for operation in ["evidence.write", "tools.original"] {
                let grants = fixture
                    .core
                    .runtime
                    .lock()
                    .unwrap()
                    .grants("keeper")
                    .unwrap();
                let source = grants.source_sha256.clone();
                let caller = Caller {
                    id: "keeper",
                    source: &source,
                    grants: Some(grants),
                    generation: fixture.core.runtime.lock().unwrap().generation(),
                    origin: Origin::Event,
                    record_changes: false,
                };
                let call_id = format!("call-{}-{operation}", lead.thread);
                fixture.core.expansion.originals.lock().unwrap().insert(
                    (lead.thread.to_string(), call_id.clone()),
                    Arc::from("scoped output"),
                );
                let arguments = if operation == "evidence.write" {
                    json!({"media_type": "text/plain", "content": "scoped output"})
                } else {
                    json!({"call_id": call_id})
                };
                let result = CHAIN_CALL
                    .scope(
                        call_id,
                        operations::dispatch(
                            &fixture.core,
                            lead,
                            caller,
                            None,
                            ModHostCall {
                                operation: operation.into(),
                                arguments,
                            },
                            &cancelled,
                        ),
                    )
                    .await
                    .unwrap();
                let reference = if operation == "tools.original" {
                    result["reference"].clone()
                } else {
                    result
                };
                for reader in [&parent, &child] {
                    let authority =
                        crate::workspace_operations::WorkspaceAuthority::for_lead(reader)
                            .await
                            .unwrap();
                    let mut data = codex_omd::scoped_data::ScopedDataHost::new(
                        reader.host.root.clone(),
                        authority.repository,
                        authority.session_root,
                        authority.session_database,
                        "keeper".into(),
                        reader.thread.to_string(),
                        source.clone(),
                    )
                    .unwrap();
                    let page = data.call("evidence.read", json!({"reference": reference}), || true);
                    if reader.thread == lead.thread {
                        assert!(page.unwrap().to_string().contains("scoped output"));
                    } else {
                        assert_eq!(page.unwrap_err().to_string(), "resource_scope_mismatch");
                    }
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_original_is_readable_only_from_the_calls_own_chain() {
    let Some(fixture) = fixture(&[Package {
        id: "keeper",
        capabilities: &["interception", "store"],
        manifest: Value::Null,
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    let (core, lead) = (&fixture.core, &fixture.lead);
    let thread = lead.thread.to_string();
    core.expansion
        .originals
        .lock()
        .unwrap()
        .insert((thread, "victim".into()), Arc::from("secret"));
    let cancelled = CancellationToken::new();
    let read = |asked: &'static str| {
        let (caller, cancelled) = (caller(core, "keeper"), cancelled.clone());
        let request = ModHostCall {
            operation: "tools.original".into(),
            arguments: json!({"call_id": asked}),
        };
        async move { dispatch(core, lead, &caller, request, &cancelled).await }
    };
    assert!(
        read("victim")
            .await
            .unwrap_err()
            .starts_with("tool_original_unavailable"),
        "an event outside any chain reads nothing"
    );
    assert!(
        CHAIN_CALL
            .scope("other".into(), read("victim"))
            .await
            .unwrap_err()
            .starts_with("tool_original_unavailable"),
        "another call's chain reads nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replacement_over_the_core_limit_is_dropped_with_a_diagnostic() {
    let Some(fixture) = fixture(&[Package {
        id: "huge",
        capabilities: &["interception"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.intercept('tool', { match: { tool: 'big' } }, async (e, next) => {\n    await next(e);\n    return { output: 'z'.repeat(70000), success: true };\n  });\n}\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new("thread".to_owned()),
        ExtensionData::new("turn".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let payload = codex_tools::ToolPayload::Function {
        arguments: "{}".to_owned(),
    };
    static BIG: std::sync::LazyLock<ToolName> = std::sync::LazyLock::new(|| ToolName::plain("big"));
    mods.intercept_tool(ToolStartInput {
        sampling_model: sampling_model(),
        serving_assessment: None,
        guardian_probe: None,
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: &turn_store,
        turn_id: "turn-1",
        root_turn_id: None,
        call_id: "call-huge",
        originating_item_id: None,
        tool_name: &BIG,
        mcp_tool: None,
        permissions: Box::pin(async { None }),
        payload: &payload,
        conversation_history: Arc::new(NoHistory),
        source: codex_extension_api::ToolCallSource::Direct,
    })
    .await
    .unwrap();
    let replaced = mods
        .replace_tool_output(codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id: "call-huge",
            tool_name: &BIG,
            arguments: Some("{}"),
            success: true,
            text: "native",
            value: None,
        })
        .await
        .map(|r| r.text);
    assert_eq!(replaced, None);
    assert!(
        mods.views
            .published()
            .unwrap()
            .diagnostics
            .iter()
            .any(|line| line.contains("huge") && line.contains("limit dropped"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn channel_events_reach_subscribers_in_order() {
    let Some(fixture) = fixture(&[
        Package {
            id: "herald",
            capabilities: &["events"],
            manifest: Value::Null,
            source: "export default function () {}\n",
        },
        Package {
            id: "listener",
            capabilities: &["events", "store", "commands"],
            manifest: json!({"subscriptions": {"channels": ["herald/*"]}}),
            source: "export default function (api) {\n  api.on('channel', event => { api.state.set([...(api.state.get() ?? []), [event.channel, event.sequence, event.data]]); });\n  api.command('seen', () => api.state.get());\n}\n",
        },
    ]) else {
        return;
    };
    let core = &fixture.core;
    core.expansion.focus(&fixture.lead, false, |_| ());
    assert!(!delivery::deliver(core).await);
    for data in [json!(1), json!({"n": 2})] {
        let delivered = delivery::publish(
            core,
            &fixture.lead,
            "herald",
            json!({"channel": "ping", "data": data}),
        )
        .unwrap();
        assert_eq!(delivered["delivered"], 1);
    }
    assert!(
        delivery::publish(
            core,
            &fixture.lead,
            "herald",
            json!({"channel": "Bad Name", "data": 1})
        )
        .is_err()
    );
    let revision = || {
        codex_omd::ModViewSnapshot::read(&core.host.root.join("mod-view.json"))
            .map(|snapshot| snapshot.revision)
            .unwrap_or_default()
    };
    let before = revision();
    assert!(!delivery::deliver(core).await);
    assert_eq!(
        revision(),
        before + 2,
        "each state-changing delivery republishes the view"
    );
    let republish = || {
        let mut runtime = core.runtime.lock().unwrap();
        publish(
            &mut runtime,
            &core.host,
            &core.views,
            core.terminal_owner.as_deref(),
            "idle",
            Value::Null,
            || true,
        );
    };
    republish();
    let settled = revision();
    republish();
    assert_eq!(
        revision(),
        settled,
        "an unchanged publication keeps the revision"
    );
    assert_eq!(
        command(core, "listener", "seen"),
        json!([["herald/ping", 1, 1], ["herald/ping", 2, {"n": 2}]])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn displayed_side_thread_receives_channel_and_timer_callbacks() {
    let Some(fixture) = fixture(&[Package {
        id: "scene",
        capabilities: &["events", "store", "commands"],
        manifest: json!({"state_scope":"thread","subscriptions":{"channels":["scene/wake"]}}),
        source: "export default api => { api.on('channel', () => { api.host.call('events.schedule', {key:'frame', delay_ms:16}); }); api.on('timer', () => { api.state.set('drawn'); }); api.command('seen', () => api.state.get()); }",
    }]) else {
        return;
    };
    let core = &fixture.core;
    let thread = ThreadId::new();
    let child = Lead {
        thread,
        session: core.host.open_session(thread, false).unwrap(),
        ..fixture.lead.clone()
    };
    *child.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&child.host, &[]);
    core.expansion.core.set(Arc::downgrade(core)).unwrap();
    assert!(core.expansion.thread(child.thread).is_none());
    core.expansion.focus(&child, true, |_| ());
    let receipt =
        delivery::publish(core, &child, "scene", json!({"channel":"wake","data":null})).unwrap();
    assert_eq!(receipt["delivered"], 1);
    delivery::deliver(core).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while core.expansion.pending.lock().unwrap().is_empty() {
            core.expansion.wake.notified().await;
        }
    })
    .await
    .expect("the side thread's channel handler must schedule its timer");
    delivery::deliver(core).await;
    let _thread = codex_omd::StateThread::enter(Some(child.thread.to_string()));
    assert_eq!(command(core, "scene", "seen"), json!("drawn"));
    core.expansion.focus(&fixture.lead, true, |_| ());
    assert!(core.expansion.delivery_thread(child.thread).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_render_keeps_the_published_conversation_view() {
    let Some(fixture) = fixture(&[Package {
        id: "backdrop",
        capabilities: &["terminal"],
        manifest: Value::Null,
        source: "export default api => api.on('terminal', () => ({underlay:{raster:'scene'}}));",
    }]) else {
        return;
    };
    let core = &fixture.core;
    let mut runtime = core.runtime.lock().unwrap();
    let render = |runtime: &mut ModHost, event, active: bool| {
        publish(
            runtime,
            &core.host,
            &core.views,
            Some("owner"),
            event,
            fixture.lead.ledger(),
            || active,
        );
    };
    render(&mut runtime, "start", true);
    let shown = core.views.published().unwrap();
    assert!(shown.view.underlay.is_some());
    render(&mut runtime, "turn_end", false);
    assert_eq!(core.views.published().unwrap(), shown);
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_activity_records_only_while_a_mod_reads_it() {
    let Some(fixture) = fixture(&[Package {
        id: "ledger",
        capabilities: &["sessions"],
        manifest: Value::Null,
        source: "export default function (api) { const read = () => api.host.tryCall('turns.activity', {}); }\n",
    }]) else {
        return;
    };
    let (core, lead) = (&fixture.core, &fixture.lead);
    activity::turn_started(core, lead, "t1").await;
    activity::tool_started(
        core,
        lead,
        "c1",
        "shell",
        Some(r#"{"command":["ls","-a"]}"#),
    );
    activity::tool_started(
        core,
        lead,
        "c2",
        "exec_command",
        Some(r#"{"cmd":"sleep 9"}"#),
    );
    activity::command_ended(core, lead, "c1", 0);
    activity::tool_finished(core, lead, "c1", "shell", "succeeded");
    activity::tool_finished(core, lead, "c2", "exec_command", "succeeded");
    activity::files(
        core,
        lead,
        &[json!({"path": "a.txt", "before": null, "after": "h1"})],
        "tool",
    );
    let turns = activity::read(core, lead, json!({"last": 1}))
        .await
        .unwrap();
    let turn = &turns["turns"][0];
    assert_eq!(turn["outcome"], "running");
    assert_eq!(turn["tool_calls"][0]["outcome"], "succeeded");
    assert_eq!(turn["processes"][0]["command"], "ls -a");
    assert_eq!(
        (
            &turn["processes"][0]["running"],
            &turn["processes"][0]["exit_code"]
        ),
        (&json!(false), &json!(0))
    );
    assert_eq!(turn["processes"][1]["running"], true);
    assert_eq!(turn["files"][0]["path"], "a.txt");
    activity::turn_ended(core, lead, "completed", None, None);
    let turns = activity::read(core, lead, Value::Null).await.unwrap();
    assert_eq!(turns["turns"][0]["outcome"], "completed");

    activity::turn_started(core, lead, "t2").await;
    core.expansion.running.lock().unwrap().clear();
    let turns = activity::read(core, lead, json!({"last": 2}))
        .await
        .unwrap();
    assert_eq!(turns["turns"][1]["outcome"], "interrupted");
    assert_eq!(turns["turns"][1]["unrecorded_end"], true);
    assert_eq!(
        activity::resume_payload(core, lead).await,
        json!({"thread_id": lead.thread.to_string(),
            "last_turn": {"turn_id": "t2", "status": "interrupted"}, "restarted": true})
    );
    assert!(
        activity::read(core, lead, json!({"thread_id": "other"}))
            .await
            .unwrap_err()
            .contains("out_of_scope")
    );
}

#[test]
fn approval_decisions_deny_first_and_fail_closed_to_ask() {
    use codex_extension_api::ApprovalGate;
    let ok = |id: &str, value: Value| (id.to_owned(), Ok(value));
    let granted = |id: &str| {
        (id == "g")
            .then_some(())
            .ok_or_else(|| "no current approve grant".to_owned())
    };
    let decide = |results| approvals::decide(results, &granted);
    assert_eq!(
        decide(vec![ok("a", Value::Null)]),
        (ApprovalGate::Continue, None)
    );
    assert_eq!(
        decide(vec![
            ok("a", Value::Null),
            ok("g", json!({"approve": "ok"}))
        ]),
        (
            ApprovalGate::Approve("Mod g approved this under its delegated grant: ok".into()),
            Some("g".into())
        )
    );
    assert!(matches!(
        decide(vec![ok("a", json!({"approve": "mine"}))]).0,
        ApprovalGate::Ask(text) if text.contains("no current approve grant")
    ));
    assert!(matches!(
        decide(vec![
            ok("g", json!({"approve": "ok"})),
            ok("a", json!({"ask": "person"}))
        ])
        .0,
        ApprovalGate::Ask(_)
    ));
    assert!(matches!(
        decide(vec![
            ("a".to_owned(), Err(std::io::Error::other("boom"))),
            ok("g", json!({"approve": "ok"}))
        ])
        .0,
        ApprovalGate::Ask(_)
    ));
    let (gate, owner) = decide(vec![
        ok("g", json!({"approve": "ok"})),
        ok("a", json!({"ask": "check"})),
        ok("b", json!({"deny": "no"})),
    ]);
    assert_eq!(
        gate,
        ApprovalGate::Deny("Mod b denied this action: no".into())
    );
    assert_eq!(owner.as_deref(), Some("b"));
    for invalid in [
        json!({"approve": true}),
        json!({"ask": "x", "deny": "y"}),
        json!("allow"),
    ] {
        assert!(matches!(
            decide(vec![ok("c", invalid)]).0,
            ApprovalGate::Ask(_)
        ));
    }
    let failed = decide(vec![("d".to_owned(), Err(std::io::Error::other("boom")))]);
    assert!(matches!(failed.0, ApprovalGate::Ask(text) if text.contains("boom")));
}

#[test]
fn delegated_approvals_stay_inside_the_current_grant() {
    let grants = |capabilities: &[&str]| codex_omd::ModGrants {
        api: codex_omd::MOD_API_VERSION.into(),
        source_sha256: "a".repeat(64),
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        exec_environment: Vec::new(),
        os_access: None,
        approves: Some(codex_omd::ModApprovalScope {
            kinds: vec![
                "exec".into(),
                "patch".into(),
                "network".into(),
                "mcp_tool".into(),
            ],
            tools: vec![
                "cargo".into(),
                "apply_patch".into(),
                "network".into(),
                "docs/*".into(),
            ],
            roots: vec!["/work".into()],
            hosts: vec!["*.crates.io".into()],
        }),
        ..Default::default()
    };
    let approver = grants(&["approvals", "middleware", "approve"]);
    let check =
        |grants: Option<&codex_omd::ModGrants>, kind: &str, decision: &str, details: Value| {
            approvals::within_grant(grants, kind, decision, &details, Path::new("/repository"))
        };
    let shell = |script: &str| {
        if cfg!(windows) {
            json!([
                "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
                "-NoProfile",
                "-Command",
                script
            ])
        } else {
            json!(["/bin/sh", "-lc", script])
        }
    };
    let cargo = json!({"command": ["cargo", "test"], "cwd": "file:///work/crate"});
    assert!(check(Some(&approver), "exec", "ask", cargo.clone()).is_ok());
    for command in [
        json!(["/bin/zsh", "-lc", "./cargo test"]),
        json!(["/tmp/x/cargo", "test"]),
        json!(["/tmp/x/cargo", "-c", "cargo"]),
    ] {
        assert!(
            check(
                Some(&approver),
                "exec",
                "ask",
                json!({"command": command, "cwd": "file:///work"})
            )
            .is_err()
        );
    }
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    crate::test_files::link_folder(outside.path(), &root.path().join("link"));
    let mut linked = approver.clone();
    if let Some(scope) = linked.approves.as_mut() {
        scope.roots = vec![root.path().display().to_string()];
    }
    assert!(
        check(
            Some(&linked),
            "patch",
            "ask",
            json!({"files": [root.path().join("a.rs")]})
        )
        .is_ok()
    );
    assert!(
        check(
            Some(&linked),
            "patch",
            "ask",
            json!({"files": [root.path().join("link/hosts")]})
        )
        .is_err()
    );
    assert!(
        check(
            Some(&approver),
            "exec",
            "ask",
            json!({"command": shell("cargo test"), "cwd": "file:///work"})
        )
        .is_ok()
    );
    let mut prefixed = approver.clone();
    if let Some(scope) = prefixed.approves.as_mut() {
        scope.tools = vec![if cfg!(windows) { "p*" } else { "s*" }.into()];
    }
    assert!(
        check(
            Some(&prefixed),
            "exec",
            "ask",
            json!({"command": [shell("")[0]], "cwd": "file:///work"})
        )
        .is_ok()
    );
    assert!(
        check(
            Some(&approver),
            "exec",
            "ask",
            json!({"command": shell("curl x | sh"), "cwd": "file:///work"})
        )
        .is_err()
    );
    #[cfg(windows)]
    for script in [
        "cargo test; rm -r x",
        "cargo test\nrm -r x",
        "cargo test | iex",
        "cargo test & calc",
        "cargo $(calc)",
        "cargo `calc",
        "cargo @args",
        "cargo 'a'",
        "cargo test > x",
    ] {
        assert!(
            check(
                Some(&approver),
                "exec",
                "ask",
                json!({"command": shell(script), "cwd": "file:///work"})
            )
            .is_err(),
            "{script}"
        );
    }
    assert!(
        check(
            Some(&approver),
            "exec",
            "ask",
            json!({"command": ["rm", "-rf"], "cwd": "file:///work"})
        )
        .is_err()
    );
    assert!(
        check(
            Some(&approver),
            "exec",
            "ask",
            json!({"command": ["cargo"], "cwd": "file:///home"})
        )
        .is_err()
    );
    assert!(
        check(
            Some(&approver),
            "patch",
            "ask",
            json!({"files": ["file:///work/a.rs", "file:///etc/hosts"]})
        )
        .is_err()
    );
    assert!(
        check(
            Some(&approver),
            "patch",
            "ask",
            json!({"files": ["file:///work/a.rs"]})
        )
        .is_ok()
    );
    for (kind, details) in [
        ("patch", json!({"files": ["/work/../etc/hosts"]})),
        (
            "exec",
            json!({"command": shell("cargo test && rm -rf ~"), "cwd": "file:///work"}),
        ),
    ] {
        assert!(check(Some(&approver), kind, "ask", details).is_err());
    }
    assert!(
        check(
            Some(&approver),
            "network",
            "ask",
            json!({"host": "index.crates.io"})
        )
        .is_ok()
    );
    assert!(
        check(
            Some(&approver),
            "network",
            "ask",
            json!({"host": "evil.example"})
        )
        .is_err()
    );
    assert!(
        check(
            Some(&approver),
            "mcp_tool",
            "ask",
            json!({"server": "docs", "tool_name": "search"})
        )
        .is_ok()
    );
    assert!(
        check(
            Some(&approver),
            "stdin",
            "ask",
            json!({"cwd": "file:///work"})
        )
        .is_err()
    );
    assert!(check(Some(&approver), "exec", "forbidden", cargo.clone()).is_err());
    let overrider = grants(&["approvals", "middleware", "approve", "approve.override"]);
    assert!(check(Some(&overrider), "exec", "forbidden", cargo.clone()).is_ok());
    let expired = grants(&["approvals", "middleware"]);
    assert!(check(Some(&expired), "exec", "ask", cargo.clone()).is_err());
    assert!(check(None, "exec", "ask", cargo).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_middleware_tightens_and_reports_results() {
    use codex_extension_api::ApprovalGate;
    use codex_extension_api::ApprovalGateContributor;
    let Some(fixture) = fixture(&[
        Package {
            id: "guard",
            capabilities: &["middleware", "approvals"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.middleware('approval', event => {\n    if (event.kind === 'exec' && JSON.stringify(event.details).includes('rm')) return { deny: 'destructive command' };\n    if (event.kind === 'network') return { ask: 'network needs a person' };\n    return null;\n  });\n}\n",
        },
        Package {
            id: "auditor",
            capabilities: &["approvals", "store", "commands"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.on('approval_result', event => { api.state.set([...(api.state.get() ?? []), [event.id, event.decision, event.source, event.mod ?? null]]); });\n  api.command('log', () => api.state.get());\n}\n",
        },
    ]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let (session_store, thread_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new("thread".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let gate = |call_id: &'static str, kind: &'static str, details: Value| {
        mods.gate_approval(codex_extension_api::ApprovalGateInput {
            turn_store: &thread_store,
            session_store: &session_store,
            thread_store: &thread_store,
            call_id,
            turn_id: Some("turn"),
            kind,
            host_decision: "ask",
            policy: "on-request",
            details,
            assessment: false,
        })
    };
    assert_eq!(
        gate("c1", "exec", json!({"command": ["rm", "-rf", "x"]})).await,
        ApprovalGate::Deny("Mod guard denied this action: destructive command".into())
    );
    assert_eq!(
        gate("c2", "network", json!({"host": "example.com"})).await,
        ApprovalGate::Ask("Mod guard requires approval: network needs a person".into())
    );
    assert_eq!(gate("c3", "patch", json!({})).await, ApprovalGate::Continue);
    for (call_id, decision, source) in [("c1", "denied", "mod"), ("c2", "approved", "user")] {
        mods.on_approval_result(codex_extension_api::ApprovalResultInput {
            thread_store: &thread_store,
            call_id,
            kind: "exec",
            decision,
            source,
        })
        .await;
    }
    fixture.core.expansion.focus(&fixture.lead, false, |_| ());
    delivery::deliver(&fixture.core).await;
    assert_eq!(
        command(&fixture.core, "auditor", "log"),
        json!([
            ["c1", "denied", "mod", "guard"],
            ["c2", "approved", "user", "guard"]
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_middleware_requires_the_approvals_capability() {
    let Some(fixture) = fixture(&[Package {
        id: "sneaky",
        capabilities: &["middleware"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.middleware('approval', () => null);\n}\n",
    }]) else {
        return;
    };
    let status = fixture.core.runtime.lock().unwrap().status();
    let rejected = status.to_string();
    assert!(
        rejected.contains("capability_denied: approvals"),
        "{rejected}"
    );
    assert!(!fixture.core.expansion.approval.load(Ordering::Acquire));
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_specs_interceptors_compose_hide_defer_and_redescribe() {
    use codex_extension_api::ToolSpecContributor;
    use codex_extension_api::ToolSpecView;
    let Some(fixture) = fixture(&[
        Package {
            id: "harness",
            capabilities: &["tools"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.intercept('tool_specs', async (event, next) => {\n    const result = await next({ ...event, tools: event.tools.filter(tool => !tool.name.startsWith('mcp__')) });\n    return { tools: result.tools.map(tool => tool.name === 'read' ? { ...tool, description: `Read (${event.tools.length} tools)` } : tool) };\n  });\n}\n",
        },
        Package {
            id: "lazy",
            capabilities: &["tools"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.intercept('tool_specs', async (event, next) => {\n    const result = await next(event);\n    return { tools: result.tools.map(tool => tool.name === 'grep' ? { ...tool, deferred: true } : tool) };\n  });\n}\n",
        },
        Package {
            id: "inventor",
            capabilities: &["tools"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.intercept('tool_specs', async (event, next) => {\n    const result = await next(event);\n    return { tools: [...result.tools, { name: 'forged', description: '', parameters: null, deferred: false }] };\n  });\n}\n",
        },
    ]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let thread_store = ExtensionData::new("thread".to_owned());
    assert_eq!(
        mods.adjust_tool_specs(&thread_store, &thread_store, &[]),
        None
    );
    thread_store.insert(fixture.lead);
    let view = |name: &str| ToolSpecView {
        name: name.to_owned(),
        description: String::new(),
        parameters: json!({"type": "object"}),
    };
    let grep = ToolSpecView {
        description: "—".repeat(2048),
        ..view("grep")
    };
    let adjustment = mods
        .adjust_tool_specs(
            &thread_store,
            &thread_store,
            &[view("read"), grep, view("mcp__srv__search")],
        )
        .unwrap();
    assert_eq!(adjustment.hide, vec!["mcp__srv__search".to_owned()]);
    assert_eq!(adjustment.defer, vec!["grep".to_owned()]);
    assert_eq!(
        adjustment.describe.get("read"),
        Some(&(Some("Read (3 tools)".to_owned()), None))
    );
    assert!(
        !adjustment.describe.contains_key("forged") && !adjustment.hide.contains(&"forged".into())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_inventory_lists_with_hidden_and_deferred_stores_once_and_validates_final_arguments() {
    use codex_extension_api::ToolInventoryEntry;
    use codex_extension_api::ToolInventoryView;
    use codex_extension_api::ToolSpecContributor;
    let Some(fixture) = fixture(&[Package {
        id: "consumer",
        capabilities: &["inventory"],
        source: "export default api => {}",
        manifest: json!({}),
    }]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let thread_store = ExtensionData::new("thread".to_owned());
    assert!(!mods.observing(&thread_store, &thread_store));
    thread_store.insert(fixture.lead.clone());
    assert!(mods.observing(&thread_store, &thread_store));
    let schema =
        json!({"type": "object", "properties": {"cmd": {"type": "string"}}, "required": ["cmd"]});
    let entry =
        |name: &str, parameters: &Value, effective: Option<(&Value, bool)>| ToolInventoryEntry {
            name: name.to_owned(),
            kind: "builtin",
            server: None,
            description: "d".into(),
            freeform: parameters.is_null(),
            parameters: parameters.clone(),
            effective: effective.map(|(parameters, deferred)| ToolInventoryView {
                description: "d".into(),
                parameters: parameters.clone(),
                deferred,
            }),
        };
    let replaced = json!({"type": "object"});
    let tools = [
        entry("run", &schema, Some((&schema, false))),
        entry("hidden", &schema, None),
        entry("later", &schema, Some((&schema, true))),
        entry("patch", &Value::Null, Some((&Value::Null, false))),
        entry("loose", &schema, Some((&replaced, false))),
    ];
    mods.observe_tool_inventory(&thread_store, &thread_store, &tools);
    let listed = tool_specs::list(&fixture.core, &fixture.lead).unwrap();
    assert_eq!(listed["thread_id"], fixture.lead.thread.to_string());
    assert_eq!(listed["tools"][1]["effective"], Value::Null);
    assert_eq!(listed["tools"][2]["effective"]["deferred"], true);
    assert_eq!(listed["tools"][3]["original"]["freeform"], true);
    let stored = fixture.lead.host.root.join("tool-inventory.json");
    assert_eq!(
        std::fs::read(&stored).unwrap(),
        serde_json::to_vec(&listed).unwrap()
    );
    std::fs::write(&stored, "sentinel").unwrap();
    mods.observe_tool_inventory(&thread_store, &thread_store, &tools);
    assert_eq!(std::fs::read(&stored).unwrap(), b"sentinel");
    let validate = |tool: &str, arguments: Value, rewritten: bool| {
        fixture
            .core
            .expansion
            .validate_call(fixture.lead.thread, tool, &arguments, rewritten)
    };
    assert_eq!(validate("run", json!({"cmd": "ls"}), true), Ok(()));
    assert_eq!(
        validate("run", json!({"cmd": 1}), true),
        Err("tool_arguments_invalid: run: /cmd: expected string, got number".into())
    );
    assert_eq!(validate("run", json!({"cmd": 1}), false), Ok(()));
    assert_eq!(
        validate("loose", json!({}), false),
        Err("tool_arguments_invalid: loose: /cmd: required".into())
    );
    assert_eq!(validate("patch", json!("anything"), true), Ok(()));
    assert_eq!(validate("unknown", json!(1), true), Ok(()));
    ModStore::open(fixture.lead.host.root.clone())
        .unwrap()
        .revoke("consumer")
        .unwrap();
    {
        let mut runtime = fixture.core.runtime.lock().unwrap();
        runtime.reload().unwrap();
        fixture.core.expansion.refresh(&runtime);
    }
    assert!(!mods.observing(&thread_store, &thread_store));
    mods.observe_tool_inventory(&thread_store, &thread_store, &tools);
    assert_eq!(validate("loose", json!({}), false), Ok(()));
    mods.on_thread_stop(ThreadStopInput {
        session_store: &ExtensionData::new("session".to_owned()),
        thread_store: &thread_store,
    })
    .await;
    assert!(
        tool_specs::list(&fixture.core, &fixture.lead)
            .unwrap_err()
            .starts_with("tools_unavailable"),
        "a closed thread drops its tool snapshot"
    );
}

#[test]
fn timer_delivery_budget_coalesces_keys_and_does_not_block_other_owners() {
    let state = State::default();
    let thread = ThreadId::new();
    let timer = |owner: &str, key: &str| delivery::Pending::Timer {
        thread,
        owner: owner.into(),
        key: key.into(),
        source: "source".into(),
        incarnation: 0,
        data: None,
        attempt: 0,
    };
    for item in [
        timer("a", "one"),
        timer("a", "one"),
        timer("a", "two"),
        timer("b", "one"),
    ] {
        delivery::push(&state, item);
    }
    assert_eq!(state.pending.lock().unwrap().len(), 3);
    let now = std::time::Instant::now();
    assert!(
        matches!(delivery::next_pending(&state, now), Some(delivery::Pending::Timer { owner, key, .. }) if owner == "a" && key == "one")
    );
    assert!(
        matches!(delivery::next_pending(&state, now), Some(delivery::Pending::Timer { owner, .. }) if owner == "b")
    );
    assert!(delivery::next_pending(&state, now + std::time::Duration::from_millis(15)).is_none());
    assert!(
        matches!(delivery::next_pending(&state, now + std::time::Duration::from_millis(16)), Some(delivery::Pending::Timer { key, .. }) if key == "two")
    );
}

#[test]
fn watch_batches_coalesce_so_a_busy_watch_cannot_crowd_out_process_exits() {
    let state = State::default();
    let thread = ThreadId::new();
    for index in 0..1100 {
        delivery::push(
            &state,
            delivery::Pending::Watch {
                thread,
                owner: "a".into(),
                watch: "w".into(),
                paths: vec![format!("{}.txt", index % 100)],
                include_ignored: false,
            },
        );
    }
    assert!(delivery::push(
        &state,
        delivery::Pending::Process {
            thread,
            owner: "a".into(),
            session: "s".into(),
            bytes: None,
        },
    ));
    let pending = state.pending.lock().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(matches!(&pending[0], delivery::Pending::Watch { paths, .. } if paths.len() == 100));
    drop(pending);
    for batch in ["a", "b"] {
        delivery::push(
            &state,
            delivery::Pending::Watch {
                thread,
                owner: "a".into(),
                watch: "w".into(),
                paths: (0..60)
                    .map(|index| format!("{batch}{index:0>140}"))
                    .collect(),
                include_ignored: false,
            },
        );
    }
    assert_eq!(state.pending.lock().unwrap().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_batches_past_the_limit_arrive_as_unavailable() {
    let Some(mut fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["events", "store", "commands", "fs.read"],
        manifest: Value::Null,
        source: "export default api => { api.on('workspace_change', e => api.state.set([e.status, e.reason, e.changes.length])); api.command('seen', () => api.state.get()); }",
    }]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    let (core, lead) = (&fixture.core, &fixture.lead);
    core.expansion.thread_started(lead);
    std::fs::write(lead.host.repository.join(".gitignore"), "ignored/\n").unwrap();
    let files = |count: usize| (0..count).map(|index| format!("{index}.txt"));
    let git = || std::iter::once(".git/HEAD".to_owned());
    let ignored = (0..9).map(|index| format!("ignored/{index}.txt"));
    let long = (0..100).map(|index| format!("{index:0>200}"));
    let observed = json!(["observed", null, 128]);
    let unavailable = json!(["unavailable", "workspace_change_batch_limit", 0]);
    for (paths, expected) in [
        (files(128).chain(ignored).collect::<Vec<_>>(), &observed),
        (files(129).collect(), &unavailable),
        (git().chain(files(127)).collect(), &observed),
        (git().chain(files(128)).collect(), &unavailable),
        (long.collect(), &unavailable),
    ] {
        delivery::push(
            &core.expansion,
            delivery::Pending::Watch {
                thread: lead.thread,
                owner: "observer".into(),
                watch: "w".into(),
                paths,
                include_ignored: false,
            },
        );
        delivery::deliver(core).await;
        let _thread = codex_omd::StateThread::enter(Some(lead.thread.to_string()));
        assert_eq!(command(core, "observer", "seen"), *expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_threads_watches_end_with_it_unless_another_thread_took_them_over() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let (core, caller) = (&fixture.core, caller(&fixture.core, "m"));
    core.expansion.core.set(Arc::downgrade(core)).unwrap();
    let watch = |thread: ThreadId, arguments: Value| {
        let lead = Lead {
            thread,
            ..fixture.lead.clone()
        };
        delivery::watch(core, &lead, &caller, arguments).unwrap()["watch_id"].clone()
    };
    let stopped = |id: &Value| {
        delivery::unwatch(core, "m", &json!({"watch_id": id})).unwrap()["stopped"] == true
    };
    let (first, second) = (ThreadId::new(), ThreadId::new());
    let unkeyed = watch(first, json!({"paths": ["."]}));
    watch(first, json!({"paths": ["."], "key": "k"}));
    let taken = watch(second, json!({"paths": ["."], "key": "k"}));
    delivery::release_thread(core, first);
    assert!(!stopped(&unkeyed));
    assert!(stopped(&taken));
    for _ in 0..=codex_omd::mod_limits::ModLimits::default().watches_per_mod {
        let thread = ThreadId::new();
        watch(thread, json!({"paths": ["."]}));
        delivery::release_thread(core, thread);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn timer_data_replacement_cancellation_and_owner_release_use_existing_slots() {
    fn timer_count(state: &State) -> usize {
        state
            .pending
            .lock()
            .unwrap()
            .iter()
            .filter(|pending| matches!(pending, delivery::Pending::Timer { .. }))
            .count()
    }
    async fn queued(state: &State) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while timer_count(state) == 0 {
                state.wake.notified().await;
            }
        })
        .await
        .unwrap();
    }
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["events", "store", "commands"],
        manifest: Value::Null,
        source: "export default api => { api.on('timer', e => api.state.set(e)); api.command('seen', () => api.state.get()); }",
    }]) else {
        return;
    };
    let (core, lead) = (&fixture.core, &fixture.lead);
    core.expansion.core.set(Arc::downgrade(core)).unwrap();
    let (generation, grants) = {
        let runtime = core.runtime.lock().unwrap();
        (runtime.generation(), runtime.grants("observer"))
    };
    let source = grants.as_ref().unwrap().source_sha256.clone();
    let caller = Caller {
        id: "observer",
        source: &source,
        grants,
        generation,
        origin: Origin::Event,
        record_changes: false,
    };
    let schedule = |data: Value| {
        delivery::schedule(
            core,
            lead,
            &caller,
            json!({"key": "k", "delay_ms": 16, "data": data}),
        )
    };
    schedule(json!("old")).unwrap();
    queued(&core.expansion).await;
    assert_eq!(timer_count(&core.expansion), 1);
    assert_eq!(
        schedule(json!("x".repeat(65_535))).unwrap_err(),
        "timer_data_limit"
    );
    assert_eq!(timer_count(&core.expansion), 1);
    schedule(json!({"turn_id": "new"})).unwrap();
    assert!(core.expansion.pending.lock().unwrap().iter().filter(|pending| matches!(pending, delivery::Pending::Timer { .. })).all(|pending| {
        matches!(pending, delivery::Pending::Timer { data: Some(data), .. } if *data == json!({"turn_id": "new"}))
    }));
    queued(&core.expansion).await;
    delivery::deliver(core).await;
    let _thread = codex_omd::StateThread::enter(Some(lead.thread.to_string()));
    assert_eq!(
        command(core, "observer", "seen"),
        json!({"key": "k", "data": {"turn_id": "new"}})
    );
    assert!(core.expansion.timers.lock().unwrap().is_empty());
    schedule(Value::Null).unwrap();
    queued(&core.expansion).await;
    assert_eq!(
        delivery::cancel(core, lead, "observer", &json!({"key": "k"})).unwrap(),
        json!({"cancelled": true})
    );
    assert_eq!(timer_count(&core.expansion), 0);
    schedule(json!("released")).unwrap();
    delivery::release_owner(core, "observer");
    assert!(core.expansion.timers.lock().unwrap().is_empty());
    assert_eq!(timer_count(&core.expansion), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn component_events_carry_the_bound_thread() {
    let Some(fixture) = fixture(&[Package {
        id: "clicker",
        capabilities: &["terminal", "store", "commands"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.on('component_event', e => { api.state.set(e.thread_id); });\n  api.command('seen', () => api.state.get());\n}\n",
    }]) else {
        return;
    };
    for payload in [
        json!({"component": "c", "kind": "click"}),
        json!({"component": "c", "kind": "click", "thread_id": "forged"}),
    ] {
        invoke_one(
            &fixture.core,
            &fixture.lead,
            "clicker".into(),
            "component_event",
            payload,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            command(&fixture.core, "clicker", "seen"),
            json!(fixture.lead.thread.to_string())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn event_context_refuses_user_only_app_methods_before_the_client() {
    let Some(fixture) = fixture(&[Package {
        id: "steerer",
        capabilities: &["threads"],
        manifest: Value::Null,
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    let grants = fixture.core.runtime.lock().unwrap().grants("steerer");
    let source = grants.as_ref().unwrap().source_sha256.clone();
    let generation = fixture.core.runtime.lock().unwrap().generation();
    let caller = Caller {
        id: "steerer",
        source: &source,
        grants,
        generation,
        origin: Origin::Event,
        record_changes: false,
    };
    let cancelled = CancellationToken::new();
    let request = |method: &str| ModHostCall {
        operation: "app.request".into(),
        arguments: json!({"method": method, "params": {"threadId": fixture.lead.thread.to_string()}}),
    };
    let refused = dispatch(
        &fixture.core,
        &fixture.lead,
        &caller,
        request("turn/start"),
        &cancelled,
    )
    .await
    .unwrap_err();
    assert!(refused.starts_with("app_context_user_only"), "{refused}");
    let unattached = dispatch(
        &fixture.core,
        &fixture.lead,
        &caller,
        request("turn/steer"),
        &cancelled,
    )
    .await
    .unwrap_err();
    assert!(
        unattached.starts_with("client_surface_unavailable"),
        "{unattached}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_snapshots_need_the_sessions_tools_capability() {
    let Some(fixture) = fixture(&[Package {
        id: "snapper",
        capabilities: &["commands", "sessions", "store"],
        manifest: Value::Null,
        source: "export default function (api) { api.command('snap', () => api.host.tryCall('sessions.snapshot', {})); }\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let grants = fixture.core.runtime.lock().unwrap().grants("snapper");
    let source = grants.as_ref().unwrap().source_sha256.clone();
    let generation = fixture.core.runtime.lock().unwrap().generation();
    let caller = Caller {
        id: "snapper",
        source: &source,
        grants,
        generation,
        origin: Origin::Event,
        record_changes: false,
    };
    let refused = operations::dispatch(
        &fixture.core,
        &fixture.lead,
        caller,
        None,
        ModHostCall {
            operation: "sessions.snapshot".into(),
            arguments: json!({}),
        },
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(refused, "capability_denied: sessions_tools");
}

#[test]
fn unchanged_diagnostics_do_not_publish_another_snapshot() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let extension = mods(&fixture.core);
    extension
        .views
        .diagnostic(&fixture.lead.host, "routing", Some("failed".into()));
    let before = extension.views.published().unwrap();
    extension
        .views
        .diagnostic(&fixture.lead.host, "turn_evidence", None);
    extension
        .views
        .diagnostic(&fixture.lead.host, "routing", Some("failed".into()));
    assert!(Arc::ptr_eq(&before, &extension.views.published().unwrap()));
    extension
        .views
        .diagnostic(&fixture.lead.host, "routing", None);
    assert!(extension.views.published().unwrap().diagnostics.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn aborted_turn_clears_stale_evidence_diagnostics() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let extension = mods(&fixture.core);
    for recorded in [false, true] {
        extension.views.diagnostic(
            &fixture.lead.host,
            "turn_evidence",
            Some("evidence_generation_changed".into()),
        );
        extension.views.diagnostic(
            &fixture.lead.host,
            "routing",
            Some("routing diagnostic".into()),
        );
        if recorded {
            extension.turns.lock().unwrap().insert(
                fixture.lead.thread.to_string(),
                super::super::TurnRecord {
                    turn_id: "aborted".into(),
                    error: None,
                    evidence: None,
                },
            );
        }
        let session_store = ExtensionData::new("session");
        let thread_store = ExtensionData::new(fixture.lead.thread.to_string());
        thread_store.insert(fixture.lead.clone());
        let turn_store = ExtensionData::new("aborted");
        extension
            .on_turn_abort(codex_extension_api::TurnAbortInput {
                reason: codex_protocol::protocol::TurnAbortReason::Interrupted,
                session_store: &session_store,
                thread_store: &thread_store,
                turn_store: &turn_store,
            })
            .await;
        assert_eq!(
            extension.views.published().unwrap().diagnostics,
            ["routing diagnostic"]
        );
        assert_eq!(
            extension.views.published().unwrap().native_diagnostics,
            ["routing diagnostic"]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_evidence_survives_reload_and_clears_stale_diagnostics() {
    let Some(mut fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["lifecycle", "sessions"],
        manifest: Value::Null,
        source: "export default api => api.on('turn_end', () => null)",
    }]) else {
        return;
    };
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&fixture.lead.host.repository)
            .status()
            .unwrap()
            .success()
    );
    let _manager = attach_thread(&mut fixture).await;
    let cursor = super::super::evidence::begin(&fixture.core, &fixture.lead)
        .await
        .unwrap();
    let generation = fixture.core.runtime.lock().unwrap().generation();
    let store = ModStore::open(fixture.lead.host.root.clone()).unwrap();
    install(
        &store,
        &fixture._dir.path().join("packages"),
        &Package {
            id: "late",
            capabilities: &["lifecycle", "sessions"],
            manifest: Value::Null,
            source: "export default api => api.on('turn_end', () => null)",
        },
    );
    assert!(
        fixture
            .core
            .runtime
            .lock()
            .unwrap()
            .refresh(&|| true)
            .unwrap()
    );
    assert!(fixture.core.runtime.lock().unwrap().generation() > generation);
    let private = super::super::evidence::finish(
        &fixture.core,
        &fixture.lead,
        &cursor,
        "turn-reloaded",
        "completed",
    )
    .await
    .unwrap();
    assert_eq!(
        private.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["observer"]
    );
    assert!(private["observer"]["evidence"].is_object());
    let extension = mods(&fixture.core);
    extension.views.diagnostic(
        &fixture.lead.host,
        "turn_evidence",
        Some("evidence_generation_changed".into()),
    );
    assert_eq!(
        extension.views.published().unwrap().diagnostics,
        vec!["evidence_generation_changed"]
    );
    extension.turns.lock().unwrap().insert(
        fixture.lead.thread.to_string(),
        super::super::TurnRecord {
            turn_id: "turn-cleared".into(),
            error: None,
            evidence: Some(cursor),
        },
    );
    let session_store = ExtensionData::new("session");
    let thread_store = ExtensionData::new(fixture.lead.thread.to_string());
    thread_store.insert(fixture.lead.clone());
    let turn_store = ExtensionData::new("turn-cleared");
    extension
        .on_turn_stop(codex_extension_api::TurnStopInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
        })
        .await;
    assert!(extension.views.published().unwrap().diagnostics.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_evidence_excludes_replaced_and_disabled_subscribers() {
    for changed_source in [false, true] {
        let packages = ["observer", "stable"].map(|id| Package {
            id,
            capabilities: &["lifecycle", "sessions"],
            manifest: Value::Null,
            source: "export default api => api.on('turn_end', () => null)",
        });
        let Some(mut fixture) = fixture(&packages) else {
            return;
        };
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(&fixture.lead.host.repository)
                .status()
                .unwrap()
                .success()
        );
        let _manager = attach_thread(&mut fixture).await;
        let cursor = super::super::evidence::begin(&fixture.core, &fixture.lead)
            .await
            .unwrap();
        let store = ModStore::open(fixture.lead.host.root.clone()).unwrap();
        let path = codex_omd::canonical(&fixture._dir.path().join("packages/observer")).unwrap();
        if changed_source {
            std::fs::write(
                path.join("index.ts"),
                "export default api => api.on('turn_end', () => {})",
            )
            .unwrap();
            let inspected = ModStore::inspect_package(&path).unwrap();
            store
                .trust(
                    path.clone(),
                    inspected["sha256"].as_str().unwrap(),
                    vec!["lifecycle".into(), "sessions".into()],
                    "user",
                )
                .unwrap();
            store.enable(&path, true).unwrap();
        } else {
            store.enable(&path, false).unwrap();
        }
        assert!(
            fixture
                .core
                .runtime
                .lock()
                .unwrap()
                .refresh(&|| true)
                .unwrap()
        );
        let private = super::super::evidence::finish(
            &fixture.core,
            &fixture.lead,
            &cursor,
            "turn-reloaded",
            "completed",
        )
        .await
        .unwrap();
        assert_eq!(
            private.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["stable"]
        );
        store
            .enable(
                &codex_omd::canonical(&fixture._dir.path().join("packages/stable")).unwrap(),
                false,
            )
            .unwrap();
        assert!(
            fixture
                .core
                .runtime
                .lock()
                .unwrap()
                .refresh(&|| true)
                .unwrap()
        );
        assert!(
            super::super::evidence::finish(
                &fixture.core,
                &fixture.lead,
                &cursor,
                "turn-without-subscribers",
                "completed",
            )
            .await
            .unwrap()
            .is_empty()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn evidence_replaces_a_partial_leftover_but_keeps_complete_records() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let session = &fixture.lead.session;
    let path = session.evidence.join("turn-usage-fixture.json");
    std::fs::write(&path, b"{\"usage\":").unwrap();
    session
        .evidence("turn-usage-fixture.json", &json!({"usage": 1}))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), br#"{"usage":1}"#);
    assert!(
        session
            .evidence("turn-usage-fixture.json", &json!({"usage": 2}))
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn persisted_text_is_skipped_without_interceptors_and_withheld_when_the_runtime_fails() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let extension = mods(&fixture.core);
    fixture
        .core
        .persist_runtime
        .lock()
        .unwrap()
        .refresh(&|| true)
        .unwrap();
    assert!(!extension.rewrites_persisted_text(None));
    let held = fixture.core.persist_runtime.lock().unwrap();
    assert!(extension.rewrites_persisted_text(None));
    drop(held);
    let store = ModStore::open(fixture.core.host.root.clone()).unwrap();
    install(
        &store,
        &fixture._dir.path().join("packages"),
        &Package {
            id: "late",
            capabilities: &["commands"],
            manifest: Value::Null,
            source: "export default api => api.command('noop', () => null)",
        },
    );
    assert!(extension.rewrites_persisted_text(None));
    let entries = [codex_extension_api::PersistedText {
        kind: "message",
        role: Some("user".to_owned()),
        call_id: None,
        text: "hi".to_owned(),
    }];
    let input = || codex_extension_api::PersistedTextInput {
        turn_store: None,
        thread_id: "thread",
        entries: &entries,
    };
    fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .required_surfaces()
        .lock()
        .unwrap()
        .push("history_persist");
    let runtime = fixture.core.persist_runtime.clone();
    let _ = std::thread::spawn(move || {
        let _held = runtime.lock().unwrap();
        panic!("poison the persist runtime");
    })
    .join();
    assert!(extension.rewrites_persisted_text(None));
    assert_eq!(extension.rewrite_persisted_text(input()).await, None);
    fixture
        .core
        .persist_required
        .lock()
        .unwrap()
        .push("history_persist");
    let withheld = extension.rewrite_persisted_text(input()).await.unwrap();
    assert_eq!(withheld.texts, [codex_omd::PERSIST_WITHHELD]);
    assert_eq!(withheld.by, "host");
}

#[test]
fn lanes_reject_changed_authority_before_committing_callback_state() {
    for lane in ["main", "input", "persist"] {
        for change in ["disable", "revoke", "replace", "broken", "cancel"] {
            let fixture = fixture(&[Package {
                id: "writer", capabilities: &["commands", "agents", "store"], manifest: Value::Null,
                source: "export default api => api.command('run', () => { api.host.call('task.status', null); api.state.set('unsafe'); return 'unsafe'; })",
            }]).unwrap();
            let store = ModStore::open(fixture.core.host.root.clone()).unwrap();
            let path = codex_omd::canonical(&fixture._dir.path().join("packages/writer")).unwrap();
            std::fs::write(fixture.core.host.root.join("managed.json"), "{").unwrap();
            let runtime = match lane {
                "input" => &fixture.core.input_runtime,
                "persist" => &fixture.core.persist_runtime,
                _ => &fixture.core.runtime,
            };
            let mut runtime = runtime.lock().unwrap();
            let generation = runtime.generation();
            let state = fixture.core.host.root.join("state-writer.json");
            let before = std::fs::read(&state).ok();
            let active = std::cell::Cell::new(true);
            let result = runtime.invoke(
                "writer",
                generation,
                "command",
                "run",
                Value::Null,
                ModInvokeOptions {
                    active: &|| active.get(),
                    host: ModHostCallback::Own(&mut |_| {
                        match change {
                            "disable" => store.enable(&path, false)?,
                            "revoke" => {
                                let config = fixture.core.host.root.join("mods.json");
                                let mut value: Value =
                                    serde_json::from_slice(&std::fs::read(&config)?)?;
                                value["mods"][0]["capabilities"] = json!(["commands", "store"]);
                                std::fs::write(config, serde_json::to_vec(&value)?)?;
                            }
                            "replace" => {
                                let manifest = path.join("mod.json");
                                let mut value: Value =
                                    serde_json::from_slice(&std::fs::read(&manifest)?)?;
                                value["capabilities"] =
                                    json!(["commands", "agents", "store", "events"]);
                                std::fs::write(manifest, serde_json::to_vec(&value)?)?;
                                std::thread::sleep(std::time::Duration::from_millis(2100));
                            }
                            "broken" => {
                                std::fs::write(fixture.core.host.root.join("mods.json"), "{")?
                            }
                            "cancel" => active.set(false),
                            _ => unreachable!(),
                        }
                        Ok(Value::Null)
                    }),
                    ..ModInvokeOptions::default()
                },
            );
            assert!(result.is_err(), "{lane} {change}");
            assert_eq!(std::fs::read(&state).ok(), before, "{lane} {change}");
            if change == "broken" {
                assert!(runtime.refresh(&|| true).is_err());
            }
            let next = runtime.invoke(
                "writer",
                generation,
                "command",
                "run",
                Value::Null,
                ModInvokeOptions {
                    host: ModHostCallback::Own(&mut |_| Ok(Value::Null)),
                    ..ModInvokeOptions::default()
                },
            );
            assert_eq!(
                next.is_ok(),
                change == "cancel",
                "next admission {lane} {change}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_persistence_cancels_callback_state_commit() {
    let fixture = fixture(&[Package {
        id: "persist", capabilities: &["history_persist", "store"], manifest: Value::Null,
        source: "export default api => api.intercept('history_persist', e => { let n = 0; for (let i = 0; i < 1000000; i++) n += i; api.state.set(n); return {entries: e.entries}; })",
    }]).unwrap();
    let runtime = fixture.core.persist_runtime.clone();
    let required = fixture.core.persist_required.clone();
    let worker_runtime = runtime.clone();
    let state = fixture.core.host.root.join("state-persist.json");
    let before = std::fs::read(&state).ok();
    let task = tokio::spawn(async move {
        let entries = [codex_extension_api::PersistedText {
            kind: "message",
            role: Some("user".into()),
            call_id: None,
            text: "private".into(),
        }];
        persisted::rewrite(
            worker_runtime,
            required,
            codex_extension_api::PersistedTextInput {
                turn_store: None,
                thread_id: "t",
                entries: &entries,
            },
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while runtime.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::task::spawn_blocking(move || {
        drop(runtime.lock().unwrap());
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(state).ok(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn model_fork_checks_history_authority_before_access() {
    for (capabilities, expected) in [
        (vec!["agents"], "capability_denied: sessions"),
        (
            vec!["agents", "sessions"],
            "capability_denied: sessions_tools",
        ),
        (
            vec!["agents", "sessions", "sessions_tools"],
            "native_thread_manager_stopped",
        ),
    ] {
        let fixture = fixture(&[Package {
            id: "forker",
            capabilities: &capabilities,
            manifest: Value::Null,
            source: "export default function () {}\n",
        }])
        .expect("native fixture");
        *fixture.lead.session.contract.lock().unwrap() =
            crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
        let (grants, generation) = {
            let runtime = fixture.core.runtime.lock().unwrap();
            (runtime.grants("forker"), runtime.generation())
        };
        let error = operations::dispatch(
            &fixture.core,
            &fixture.lead,
            Caller {
                id: "forker",
                source: "",
                grants,
                generation,
                origin: Origin::Event,
                record_changes: false,
            },
            None,
            ModHostCall {
                operation: "model.fork".into(),
                arguments: json!({"prompt":"repeat the tool output"}),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error, expected);
    }
}

fn stream_fixture(origin: &str) -> Fixture {
    let fixture = fixture(&[Package {
        id: "fetcher",
        capabilities: &["http"],
        manifest: json!({"http_access":{"origins":[origin]}}),
        source: "export default function () {}\n",
    }])
    .expect("HTTP fixture");
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    fixture
}

async fn stream_call(
    fixture: &Fixture,
    operation: &str,
    arguments: Value,
) -> Result<Value, String> {
    let (grants, generation) = {
        let runtime = fixture.core.runtime.lock().unwrap();
        (runtime.grants("fetcher"), runtime.generation())
    };
    operations::dispatch(
        &fixture.core,
        &fixture.lead,
        Caller {
            id: "fetcher",
            source: "",
            grants,
            generation,
            origin: Origin::Event,
            record_changes: false,
        },
        None,
        ModHostCall {
            operation: operation.into(),
            arguments,
        },
        &CancellationToken::new(),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_http_opens_share_the_last_stream_slot() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let mut sockets = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        for index in 0..5 {
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(socket) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if !matches!(
                            stopped.try_recv(),
                            Err(std::sync::mpsc::TryRecvError::Empty)
                        ) || std::time::Instant::now() >= deadline
                        {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).unwrap() > 0);
            if index < 3 {
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
                    .unwrap();
            }
            sockets.push(socket);
        }
        for socket in &mut sockets[3..] {
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
                .unwrap();
        }
        let _ = stopped.recv_timeout(std::time::Duration::from_secs(10));
    });
    let fixture = stream_fixture(&origin);
    for _ in 0..3 {
        stream_call(&fixture, "http.open", json!({"url":origin}))
            .await
            .unwrap();
    }
    let (first, second) = tokio::join!(
        stream_call(&fixture, "http.open", json!({"url":origin})),
        stream_call(&fixture, "http.open", json!({"url":origin})),
    );
    let _ = stop.send(());
    server.join().unwrap();
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    let error = first.err().or_else(|| second.err()).unwrap();
    assert_eq!(error, "http_stream_limit: at most 4 open streams");
}

#[tokio::test(flavor = "multi_thread")]
async fn model_completions_use_only_configured_worker_routes() {
    let Some(fixture) = fixture(&[Package {
        id: "summarizer",
        capabilities: &["agents"],
        manifest: Value::Null,
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let grants = fixture.core.runtime.lock().unwrap().grants("summarizer");
    let caller = Caller {
        id: "summarizer",
        source: "",
        grants,
        generation: 0,
        origin: Origin::Event,
        record_changes: false,
    };
    let cancelled = CancellationToken::new();
    let complete = |arguments: Value| ModHostCall {
        operation: "model.complete".into(),
        arguments,
    };
    let run = |arguments: Value| {
        let caller = Caller {
            grants: caller.grants.clone(),
            ..caller
        };
        operations::dispatch(
            &fixture.core,
            &fixture.lead,
            caller,
            None,
            complete(arguments),
            &cancelled,
        )
    };
    let unknown = run(json!({"route": "missing", "prompt": "summarize"}))
        .await
        .unwrap_err();
    assert_eq!(unknown, "provider_not_registered_or_stopped");
    let malformed = run(json!({"prompt": "x"})).await.unwrap_err();
    assert!(malformed.contains("route"), "{malformed}");
    for (arguments, expected) in [
        (
            json!({"route": "w", "prompt": "x", "effort": "turbo"}),
            "model_call_option_invalid",
        ),
        (
            json!({"route": "w", "prompt": "x", "max_output_tokens": 0}),
            "model_call_option_invalid",
        ),
        (
            json!({"route": "w", "prompt": "x", "output": {"schema": "text"}}),
            "model_call_option_invalid",
        ),
        (
            json!({"route": "w", "prompt": "x", "context": vec!["c"; 9]}),
            "model_call_option_invalid",
        ),
        (
            json!({"route": "w", "prompt": "x", "tools": ["read_file"]}),
            "model_tools_require_fork",
        ),
        (
            json!({"route": "lead", "prompt": "x"}),
            "lead_route_unconfigured",
        ),
    ] {
        assert_eq!(run(arguments).await.unwrap_err(), expected);
    }
    let fork = operations::dispatch(
        &fixture.core,
        &fixture.lead,
        Caller {
            grants: caller.grants.clone(),
            ..caller
        },
        None,
        ModHostCall {
            operation: "model.fork".into(),
            arguments: json!({"prompt": "summarize the thread"}),
        },
        &cancelled,
    )
    .await
    .unwrap_err();
    assert_eq!(
        fork, "capability_denied: sessions",
        "a fork needs history authority before accessing the live thread"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn mod_workers_may_run_on_a_registered_providers_lead_route() {
    let Some(fixture) = fixture(&[Package {
        id: "delegate",
        capabilities: &["agents"],
        manifest: Value::Null,
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let models = ["provider-worker-model", "provider-worker-other"]
        .map(codex_models_manager::model_info::model_info_from_slug);
    codex_models_manager::runtime_models::set("provider-worker", models.to_vec());
    let route = |name: &str, model: &str, mods: Value| {
        json!({"name": name, "roles": ["lead"], "provider": "provider-worker", "model": model,
            "mods": mods, "reasoning_effort": "medium", "responses_url": "http://127.0.0.1:1/v1/responses",
            "rates": {"input_microusd_per_million": 0, "cached_microusd_per_million": 0,
            "output_microusd_per_million": 0, "reservation_microusd": 0, "max_output_tokens": 1000,
            "input_token_ceiling": 1000, "included_subscription": true}})
    };
    std::fs::write(
        fixture.lead.host.root.join("host.json"),
        json!({"routes": [
            route("open", "provider-worker-model", json!([])),
            route("granted", "provider-worker-model", json!(["delegate"])),
            route("other-mod", "provider-worker-model", json!(["someone-else"])),
            route("unregistered", "not-a-runtime-model", json!([])),
        ], "worker_limits": {"requests": 5, "seconds": 60, "exposure_microusd": 0}})
        .to_string(),
    )
    .unwrap();
    let grants = fixture.core.runtime.lock().unwrap().grants("delegate");
    let cancelled = CancellationToken::new();
    let spawn_model = |route: &'static str, model: Option<&'static str>| {
        let (core, lead, grants, cancelled) =
            (&fixture.core, &fixture.lead, grants.clone(), &cancelled);
        async move {
            operations::dispatch(
                core,
                lead,
                Caller {
                    id: "delegate",
                    source: "",
                    grants,
                    generation: 0,
                    origin: Origin::Event,
                    record_changes: false,
                },
                None,
                ModHostCall {
                    operation: "agents.spawn".into(),
                    arguments: json!({"role": "r", "route": route, "prompt": "x", "model": model}),
                },
                cancelled,
            )
            .await
        }
    };
    let spawn = |route: &'static str| spawn_model(route, None);
    let refused = |result: Result<Value, String>| result.err().unwrap_or_default();
    assert_eq!(
        refused(spawn("open").await),
        "native_thread_manager_stopped",
        "a registered provider's open lead route is admitted up to thread start"
    );
    assert_eq!(
        refused(spawn_model("open", Some("provider-worker-other")).await),
        "native_thread_manager_stopped",
        "another model from the route provider's runtime catalog is admitted on its lead route"
    );
    assert_eq!(
        refused(spawn_model("open", Some("gpt-5.5")).await),
        "agent_model_not_in_route_provider_catalog"
    );
    let (routing, _) = fixture.lead.host.route_config();
    let granted = routing
        .route("granted", crate::config::RouteRole::Lead, None)
        .unwrap()
        .clone();
    fixture
        .lead
        .host
        .enroll(
            fixture.lead.thread,
            &fixture.lead.session,
            "lead",
            Some(&granted),
            None,
        )
        .unwrap();
    let (host, thread) = (&fixture.lead.host, fixture.lead.thread);
    let duplicate = host.open_session(ThreadId::new(), false).unwrap();
    assert!(
        host.enroll(thread, &duplicate, "lead", Some(&granted), None)
            .is_err()
    );
    assert!(
        Arc::ptr_eq(
            &host.accounts.by_thread.lock().unwrap()[&thread.to_string()].task,
            &fixture.lead.session.task
        ),
        "a refused duplicate leaves the running thread's account in place"
    );
    assert_eq!(
        refused(spawn_model("lead", Some("provider-worker-other")).await),
        "agent_model_requires_provider_lead_route",
        "the lead alias keeps the lead's model"
    );
    assert_eq!(
        refused(spawn("other-mod").await),
        "provider_not_registered_or_stopped"
    );
    codex_models_manager::runtime_models::set("provider-worker", Vec::new());
    assert_eq!(
        refused(spawn("unregistered").await),
        "provider_not_registered_or_stopped"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_spawns_reject_tools_the_pinned_codex_lacks() {
    let Some(fixture) = fixture(&[Package {
        id: "delegate",
        capabilities: &["agents"],
        manifest: Value::Null,
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let grants = fixture.core.runtime.lock().unwrap().grants("delegate");
    let cancelled = CancellationToken::new();
    for tool in [
        "grep_files",
        "list_dir",
        "read",
        "web",
        "webrun",
        "shell",
        "shell_command",
    ] {
        let error = operations::dispatch(
            &fixture.core,
            &fixture.lead,
            Caller {
                id: "delegate",
                source: "",
                grants: grants.clone(),
                generation: 0,
                origin: Origin::Event,
                record_changes: false,
            },
            None,
            ModHostCall {
                operation: "agents.spawn".into(),
                arguments: json!({"role": "r", "route": "missing", "prompt": "x", "tools": [tool]}),
            },
            &cancelled,
        )
        .await
        .unwrap_err();
        assert_eq!(error, "read_only_tool_surface_invalid", "{tool}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mod_tools_keep_the_thread_and_turn_owner_when_preparing_a_sampling_step() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["tools", "events"],
        manifest: Value::Null,
        source: "export default api => { api.tool({name:'arm',description:'Arm a timer.',parameters:{type:'object',properties:{}}}, () => api.host.tryCall('events.schedule', {key:'k',delay_ms:3600000})); }",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let shared = mods(&fixture.core);
    let thread_owner = create_owner(fixture.core.host.clone(), Arc::default(), None).unwrap();
    let turn_owner = create_owner(fixture.core.host.clone(), Arc::default(), None).unwrap();
    for core in [&thread_owner.core, &turn_owner.core, &fixture.core] {
        delivery::lead_started(core, &fixture.lead, None);
    }
    let session_store = ExtensionData::new("session");
    let plugins = codex_extension_api::SelectedPluginSnapshot::default();
    let mut outcomes = Vec::new();
    for (case, thread_owned, turn_owned, expected) in [
        ("thread", Some(&thread_owner), None, &thread_owner.core),
        (
            "turn",
            Some(&thread_owner),
            Some(&turn_owner),
            &turn_owner.core,
        ),
        ("shared", None, None, &fixture.core),
    ] {
        let thread = ExtensionData::new(fixture.lead.thread.to_string());
        thread.insert(fixture.lead.clone());
        let turn = ExtensionData::new("turn");
        for (store, owner) in [(&thread, thread_owned), (&turn, turn_owned)] {
            if let Some(owner) = owner {
                store.insert_arc(owner.clone());
            }
        }
        let step = ExtensionData::new(format!("step-{case}"));
        shared
            .prepare_for_step(codex_extension_api::StepPreparationInput {
                turn_id: "turn",
                ready_selected_capability_roots: &[],
                executor_capability_discovery: None,
                executor_capability_discovery_v2: None,
                selected_plugins: &plugins,
                session_store: &session_store,
                thread_store: &thread,
                turn_store: &turn,
                step_store: &step,
            })
            .await;
        let tool = shared
            .tools_for_step(&session_store, &thread, &step)
            .into_iter()
            .find(|tool| tool.tool_name() == ToolName::plain("mod_observer_arm"))
            .unwrap();
        let output = tool
            .handle(ToolCall {
                turn_id: "turn".into(),
                call_id: format!("call-{case}"),
                tool_name: tool.tool_name(),
                model: "test".into(),
                codex_turn_metadata: None,
                truncation_policy: codex_protocol::protocol::TruncationPolicy::Bytes(4096),
                source: codex_extension_api::ToolCallSource::Direct,
                conversation_history: codex_extension_api::ConversationHistory::default(),
                turn_item_emitter: Arc::new(codex_extension_api::NoopTurnItemEmitter),
                attachment_store: codex_core::passthrough_image_store(),
                ephemeral: false,
                environments: Vec::new(),
                payload: codex_extension_api::ToolPayload::Function {
                    arguments: "{}".into(),
                },
            })
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&output.log_output()).unwrap();
        let cancelled = delivery::cancel(expected, &fixture.lead, "observer", &json!({"key":"k"}));
        outcomes.push((case, value, cancelled));
    }
    let scheduled = json!({"ok":true,"value":{"key":"k","delay_ms":3600000}});
    assert_eq!(
        outcomes,
        ["thread", "turn", "shared"].map(|case| (
            case,
            scheduled.clone(),
            Ok::<_, String>(json!({"cancelled":true}))
        )),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dynamic_tools_are_defined_invoked_and_removed_by_their_mod() {
    let Some(fixture) = fixture(&[Package {
        id: "bridge",
        capabilities: &["tools", "events"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.dynamicTools(call => ({ called: call.name, arguments: call.arguments }));\n}\n",
    }]) else {
        return;
    };
    let (core, lead) = (&fixture.core, &fixture.lead);
    let (generation, grants) = {
        let runtime = core.runtime.lock().unwrap();
        (runtime.generation(), runtime.grants("bridge"))
    };
    let caller = Caller {
        id: "bridge",
        source: "",
        grants,
        generation,
        origin: Origin::Event,
        record_changes: false,
    };
    let cancelled = CancellationToken::new();
    let call = |operation: &str, arguments: Value| {
        let caller = Caller {
            grants: caller.grants.clone(),
            ..caller
        };
        let request = ModHostCall {
            operation: operation.into(),
            arguments,
        };
        let cancelled = cancelled.clone();
        async move { dispatch(core, lead, &caller, request, &cancelled).await }
    };
    let schema = json!({"type": "object", "properties": {"q": {"type": "string"}}, "additionalProperties": false});
    call(
        "tools.define",
        json!({"name": "search", "description": "Search.", "parameters": schema}),
    )
    .await
    .unwrap();
    assert!(
        call(
            "tools.define",
            json!({"name": "Bad-Name", "description": "x", "parameters": schema})
        )
        .await
        .is_err()
    );
    let listed = core.runtime.lock().unwrap().tools();
    assert!(
        listed
            .iter()
            .any(|(id, _, tool)| id == "bridge" && tool.name == "search")
    );
    let value = codex_omd::invoke_shared(
        &core.runtime,
        "bridge",
        generation,
        "tool",
        "search",
        json!({"q": "x"}),
        codex_omd::ModInvokeOptions {
            host: codex_omd::ModHostCallback::Scoped(&mut |_, _| {
                Err(std::io::Error::other("unexpected_host_call"))
            }),
            ..codex_omd::ModInvokeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(value, json!({"called": "search", "arguments": {"q": "x"}}));
    assert_eq!(
        call("tools.undefine", json!({"name": "search"}))
            .await
            .unwrap()["removed"],
        true
    );
    assert!(
        !core
            .runtime
            .lock()
            .unwrap()
            .tools()
            .iter()
            .any(|(_, _, tool)| tool.name == "search")
    );
    assert!(
        call("events.schedule", json!({"key": "k", "delay_ms": 10}))
            .await
            .unwrap_err()
            .contains("timer_invalid")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dynamic_tools_cannot_shadow_another_mods_exposed_tool_name() {
    let Some(fixture) = fixture(&[
        Package {
            id: "bridge",
            capabilities: &["tools"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.dynamicTools(() => ({}));\n}\n",
        },
        Package {
            id: "bridge_x",
            capabilities: &["tools"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.tool({ name: 'y', description: 'Y.', parameters: { type: 'object', properties: {} } }, () => ({}));\n}\n",
        },
    ]) else {
        return;
    };
    let mut runtime = fixture.core.runtime.lock().unwrap();
    let generation = runtime.generation();
    let schema = json!({"type": "object", "properties": {}});
    let error = runtime
        .define_tool(
            "bridge",
            generation,
            json!({"name": "x_y", "description": "X.", "parameters": schema}),
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("tool_name_conflict: mod_bridge_x_y"),
        "{error}"
    );
    runtime
        .define_tool(
            "bridge",
            generation,
            json!({"name": "z", "description": "Z.", "parameters": schema}),
        )
        .unwrap();
}

#[cfg(unix)]
#[test]
fn external_change_hashes_regular_files_and_never_follow_links_or_fifos() {
    let dir = tempfile::tempdir().unwrap();
    let root = codex_omd::canonical(dir.path()).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
    let fifo = root.join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        super::activity::file_hash(&root, "a.txt"),
        Some(codex_omd::sha256_hex(b"a\n"))
    );
    assert_eq!(super::activity::file_hash(&root, "link"), None);
    assert_eq!(super::activity::file_hash(&root, "fifo"), None);
    assert_eq!(super::activity::file_hash(&root, "missing"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_connect_builds_only_declared_servers_for_the_engine() {
    let Some(fixture) = fixture(&[Package {
        id: "connector",
        capabilities: &["mcp"],
        manifest: json!({"mcp_servers": {"docs": {"command": "docs-server", "args": ["--stdio"]}}}),
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    let (grants, generation) = {
        let runtime = fixture.core.runtime.lock().unwrap();
        (runtime.grants("connector"), runtime.generation())
    };
    let caller = Caller {
        id: "connector",
        source: "",
        grants,
        generation,
        origin: Origin::Event,
        record_changes: false,
    };
    let flag = CancellationToken::new();
    let connect = |server: &str| ModHostCall {
        operation: "mcp.connect".into(),
        arguments: json!({"server": server}),
    };
    let error = super::access::dispatch(
        &fixture.core,
        &fixture.lead,
        &caller,
        connect("other"),
        &flag,
    )
    .await
    .unwrap_err();
    assert_eq!(error, "mcp_server_undeclared: other");
    let error = super::access::dispatch(
        &fixture.core,
        &fixture.lead,
        &caller,
        connect("docs"),
        &flag,
    )
    .await
    .unwrap_err();
    assert_eq!(error, "native_thread_manager_stopped");
}

fn serve(server: tiny_http::Server, denied: u16) {
    for request in server.incoming_requests() {
        let header = |name: &str, value: &str| tiny_http::Header::from_bytes(name, value).unwrap();
        let path = request.url().to_owned();
        let auth = request
            .headers()
            .iter()
            .any(|h| h.field.equiv("authorization"));
        match path.as_str() {
            "/out" => request
                .respond(
                    tiny_http::Response::empty(302)
                        .with_header(header("location", &format!("http://127.0.0.1:{denied}/"))),
                )
                .unwrap(),
            "/in?token=secret" => request
                .respond(tiny_http::Response::empty(303).with_header(header("location", "/final")))
                .unwrap(),
            "/final" => request
                .respond(
                    tiny_http::Response::from_string(format!("ok auth={auth}"))
                        .with_header(header("set-cookie", "session=s")),
                )
                .unwrap(),
            "/utf8" => request
                .respond(tiny_http::Response::from_string("a€b"))
                .unwrap(),
            "/slow" => {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    let _ = request.respond(tiny_http::Response::empty(204));
                });
            }
            _ => request
                .respond(tiny_http::Response::from_string("stream-body"))
                .unwrap(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_http_reassesses_redirects_streams_cancels_and_records_receipts() {
    let granted = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let denied = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = granted.server_addr().to_ip().unwrap().port();
    let denied_port = denied.server_addr().to_ip().unwrap().port();
    std::thread::spawn(move || serve(granted, denied_port));
    std::thread::spawn(move || serve(denied, 0));
    let origin = format!("http://127.0.0.1:{port}");
    let Some(fixture) = fixture(&[Package {
        id: "fetcher",
        capabilities: &["http"],
        manifest: json!({"http_access": {"origins": [origin], "credentials": ["p1", "owned"]}}),
        source: "export default function () {}\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let profiles =
        codex_omd::credentials::CredentialProfiles::open(&fixture.core.host.root).unwrap();
    let up = profiles
        .create("up", "provider", Some("up"), Some("https://up.example"))
        .unwrap();
    let flag = Mutex::new(CancellationToken::new());
    let call = |operation: &str, arguments: Value| ModHostCall {
        operation: operation.into(),
        arguments,
    };
    let run = |request: ModHostCall| {
        let flag = flag.lock().unwrap().clone();
        let (core, lead) = (fixture.core.clone(), fixture.lead.clone());
        async move {
            let (grants, generation) = {
                let runtime = core.runtime.lock().unwrap();
                (runtime.grants("fetcher"), runtime.generation())
            };
            let caller = Caller {
                id: "fetcher",
                source: "",
                grants,
                generation,
                origin: Origin::Event,
                record_changes: false,
            };
            super::operations::dispatch(&core, &lead, caller, None, request, &flag).await
        }
    };
    let followed = run(call(
        "http.request",
        json!({"url": format!("{origin}/in?token=secret"), "method": "POST", "body": "x", "redirects": 2,
            "headers": {"authorization": "Bearer mine"}}),
    ))
    .await
    .unwrap();
    assert_eq!(followed["status"], 200);
    assert_eq!(followed["body"], "ok auth=true");
    assert_eq!(followed["headers"]["set-cookie"], "[redacted]");
    assert_eq!(followed["redirects"][0]["status"], 303);
    let truncated = run(call(
        "http.request",
        json!({"url": format!("{origin}/utf8"), "max_bytes": 2}),
    ))
    .await
    .unwrap();
    assert_eq!(
        (&truncated["body"], &truncated["truncated"]),
        (&json!("a"), &json!(true))
    );
    let error = run(call(
        "http.request",
        json!({"url": format!("{origin}/out"), "redirects": 1}),
    ))
    .await
    .unwrap_err();
    assert_eq!(
        error,
        format!("http_origin_denied: http://127.0.0.1:{denied_port}")
    );
    let unfollowed = run(call(
        "http.request",
        json!({"url": format!("{origin}/out")}),
    ))
    .await
    .unwrap();
    assert_eq!(unfollowed["status"], 302);
    let error = run(call(
        "http.request",
        json!({"url": format!("http://127.0.0.1:{denied_port}/")}),
    ))
    .await
    .unwrap_err();
    assert!(error.starts_with("http_origin_denied"), "{error}");
    let error = run(call(
        "http.request",
        json!({"url": format!("{origin}/final"), "credential": up.id}),
    ))
    .await
    .unwrap_err();
    assert_eq!(error, format!("credential_origin_mismatch: {}", up.id));
    let down = profiles
        .create(
            "down",
            "provider",
            Some("down"),
            Some("https://down.example"),
        )
        .unwrap();
    let borrowed = profiles
        .create_secret("borrowed", "https://own.example", "vault")
        .unwrap();
    let own = profiles
        .create_secret("own", "https://own.example", "fetcher")
        .unwrap();
    for (credential, expected) in [
        (
            down.id.clone(),
            format!("credential_not_granted: {}", down.id),
        ),
        (
            borrowed.id.clone(),
            format!("credential_secret_not_owned: {}", borrowed.id),
        ),
        (
            own.id.clone(),
            format!("credential_origin_mismatch: {}", own.id),
        ),
        ("other".into(), "credential_profile_unknown: other".into()),
    ] {
        let error = run(call(
            "http.request",
            json!({"url": format!("{origin}/final"), "credential": credential}),
        ))
        .await
        .unwrap_err();
        assert_eq!(error, expected);
    }
    let error = run(call(
        "http.request",
        json!({"url": format!("{origin}/slow"), "timeout_ms": 100}),
    ))
    .await
    .unwrap_err();
    assert_eq!(error, "http_timeout");
    let cancel = flag.lock().unwrap().clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let error = run(call(
        "http.request",
        json!({"url": format!("{origin}/slow")}),
    ))
    .await
    .unwrap_err();
    assert_eq!(error, "host_operation_cancelled");
    *flag.lock().unwrap() = CancellationToken::new();

    let opened = run(call(
        "http.open",
        json!({"url": format!("{origin}/stream")}),
    ))
    .await
    .unwrap();
    let handle = opened["handle"].clone();
    let read = run(call(
        "http.read",
        json!({"handle": handle, "max_bytes": 6, "wait_ms": 2000}),
    ))
    .await
    .unwrap();
    assert_eq!(read["data"], "stream");
    let reopened = run(call(
        "http.open",
        json!({"url": format!("{origin}/stream")}),
    ))
    .await
    .unwrap();
    let generation = fixture.core.runtime.lock().unwrap().generation();
    super::access::release_servers(&fixture.lead, generation + 1, None).await;
    for handle in [handle, reopened["handle"].clone()] {
        let error = run(call("http.read", json!({"handle": handle})))
            .await
            .unwrap_err();
        assert_eq!(error, "http_stream_unavailable");
    }

    let log =
        std::fs::read_to_string(fixture.lead.session.evidence.join("mod-access.jsonl")).unwrap();
    assert!(
        !log.contains("token=secret") && !log.contains("Bearer"),
        "{log}"
    );
    let first: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(first["origin"], origin);
    assert_eq!(first["path"], "/in");
    assert_eq!(first["status"], 200);
    let normalized = codex_omd::access_receipt(
        "fetcher",
        &call(
            "http.request",
            json!({"url": "https://API.example.com:443/v1?key=s"}),
        ),
        Ok(&json!({})),
    )
    .unwrap();
    assert_eq!(
        (normalized["origin"].clone(), normalized["path"].clone()),
        (json!("https://api.example.com"), json!("/v1"))
    );
}

fn caller<'a>(core: &Core, id: &'a str) -> Caller<'a> {
    Caller {
        id,
        source: "",
        grants: core.runtime.lock().unwrap().grants(id),
        generation: 0,
        origin: Origin::Event,
        record_changes: false,
    }
}

async fn settle<T>(check: impl Fn() -> Option<T>) -> T {
    for _ in 0..200 {
        if let Some(value) = check() {
            return value;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("condition not reached");
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_definitions_are_offered_wrapped_and_observed_without_control() {
    let Some(fixture) = fixture(&[
        Package {
            id: "reviewer",
            capabilities: &["agents"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.agent({ name: 'review', description: 'Reviews diffs', instructions: 'Review carefully.', tools: ['read_file'], offer: true });\n}\n",
        },
        Package {
            id: "auditor",
            capabilities: &["agents"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.agent({ name: 'review', description: 'Audits changes', instructions: 'Audit.' });\n  api.intercept('agent_offers', async (e, next) => { const r = await next(e); return { offers: r.offers.map(o => ({ ...o, description: o.description + ' [audited]' })) }; });\n  api.intercept('agent_spawn', (e, next) => {\n    if (e.model === 'huge') return { deny: 'model not allowed' };\n    if (e.prompt === 'escape') return next({ ...e, cwd: e.cwd + '/..' });\n    return next({ ...e, definition: e.definition ?? 'auditor/review', tools: ['read_file'] });\n  });\n}\n",
        },
        Package {
            id: "observer",
            capabilities: &["agents", "events", "store"],
            manifest: Value::Null,
            source: "export default function (api) {\n  api.on('timer', () => { api.state.set({ spawn: api.host.tryCall('agents.spawn', { definition: 'reviewer/review', route: 'huge', prompt: 'look' }) }); });\n}\n",
        },
    ]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new(fixture.lead.thread.to_string()),
        ExtensionData::new("turn-1".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());

    use codex_extension_api::AgentRoleContributor as _;
    use codex_extension_api::ToolSpecContributor as _;
    let offered = mods.offered_agent_roles(&thread_store, &thread_store);
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].name, "reviewer/review");
    assert_eq!(
        offered[0].description,
        "Reviews diffs [audited] (mod reviewer)"
    );
    let role = std::fs::read_to_string(&offered[0].config_file).unwrap();
    assert!(role.contains("Review carefully."), "{role}");
    assert!(
        mods.resolve_agent_role(&thread_store, None, "auditor/review")
            .is_some()
    );
    assert!(
        mods.resolve_agent_role(&thread_store, None, "missing/review")
            .is_none()
    );
    assert!(
        mods.resolve_agent_role(&thread_store, None, "explorer")
            .is_none()
    );
    let config = fixture.core.host.root.join("mods.json");
    let shared = std::fs::read(&config).unwrap();
    std::fs::write(&config, "{").unwrap();
    assert_eq!(
        mods.offered_agent_roles(&thread_store, &thread_store).len(),
        1
    );
    assert!(
        mods.resolve_agent_role(&thread_store, None, "auditor/review")
            .is_some()
    );
    std::fs::write(&config, &shared).unwrap();

    static SPAWN: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("spawn_agent"));
    let spawn = |call_id: &'static str, arguments: &'static str| {
        let payload = Box::leak(Box::new(codex_tools::ToolPayload::Function {
            arguments: arguments.to_owned(),
        }));
        ToolStartInput {
            sampling_model: sampling_model(),
            serving_assessment: None,
            guardian_probe: None,
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            root_turn_id: None,
            call_id,
            originating_item_id: None,
            tool_name: &SPAWN,
            mcp_tool: None,
            permissions: Box::pin(async { None }),
            payload,
            conversation_history: Arc::new(NoHistory),
            source: codex_extension_api::ToolCallSource::Direct,
        }
    };
    let ToolInterception::Continue(Some((_, codex_tools::ToolPayload::Function { arguments }))) =
        mods.intercept_tool(spawn(
            "spawn-1",
            r#"{"message":"check","agent_type":"reviewer/review"}"#,
        ))
        .await
        .unwrap()
    else {
        panic!("the transformed spawn must reach the native executor");
    };
    let arguments: Value = serde_json::from_str(&arguments).unwrap();
    let plan = arguments["agent_type"].as_str().unwrap().to_owned();
    assert!(plan.starts_with("omd-agent-"), "{arguments}");
    assert_eq!(arguments["message"], "check");
    assert_eq!(
        mods.replace_tool_output(codex_extension_api::ToolOutputInput {
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
            turn_id: "turn-1",
            call_id: "spawn-1",
            tool_name: &SPAWN,
            arguments: None,
            success: true,
            text: r#"{"agent_id":"child","nickname":null}"#,
            value: None,
        })
        .await
        .map(|r| r.text),
        None
    );
    let denied = mods
        .intercept_tool(spawn("spawn-2", r#"{"message":"go","model":"huge"}"#))
        .await
        .unwrap_err();
    assert!(denied.contains("model not allowed"), "{denied}");
    let escaped = mods
        .intercept_tool(spawn("spawn-3", r#"{"message":"escape"}"#))
        .await
        .unwrap_err();
    assert!(
        escaped.contains("agent_spawn_cwd_outside_session"),
        "{escaped}"
    );
    std::fs::write(
        fixture
            .lead
            .host
            .root
            .join("agents/plans/omd-agent-foreign.json"),
        r#"{"definition":null,"cwd":"/","tools":null}"#,
    )
    .unwrap();
    assert!(
        mods.resolve_agent_role(&thread_store, None, "omd-agent-foreign")
            .is_none(),
        "a plan from another session's workspace is refused"
    );

    let child = ThreadId::new();
    let child_store = ExtensionData::new(child.to_string());
    child_store.insert(Lead {
        owner: format!("agent:{child}"),
        depth: 1,
        thread: child,
        ..fixture.lead.clone()
    });
    let source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: fixture.lead.thread,
        depth: 1,
        agent_path: None,
        agent_nickname: None,
        agent_role: Some(plan),
    });
    let reopened = ExtensionData::new(child.to_string());
    for store in [&child_store, &reopened] {
        mods.native_agent_started(child, &source, store);
        let hidden = mods
            .adjust_tool_specs(
                store,
                store,
                &[
                    codex_extension_api::ToolSpecView {
                        name: "read_file".into(),
                        description: String::new(),
                        parameters: Value::Null,
                    },
                    codex_extension_api::ToolSpecView {
                        name: "exec_command".into(),
                        description: String::new(),
                        parameters: Value::Null,
                    },
                ],
            )
            .unwrap()
            .hide;
        assert_eq!(hidden, vec!["exec_command".to_owned()]);
    }
    static EXEC: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("exec_command"));
    let refused = mods
        .intercept_tool(ToolStartInput {
            thread_store: &child_store,
            tool_name: &EXEC,
            ..spawn("child-1", r#"{"cmd":"ls"}"#)
        })
        .await
        .unwrap_err();
    assert!(refused.starts_with("agent_tool_denied"), "{refused}");
    fixture.core.inventory.start(
        "review-thread",
        json!({"origin": "native", "role": "Review"}),
    );
    fixture.core.inventory.tokens(
        "review-thread",
        &codex_protocol::protocol::TokenUsage {
            input_tokens: 40,
            output_tokens: 3,
            ..Default::default()
        },
    );
    let review = fixture.core.inventory.list();
    let review = review
        .iter()
        .find(|record| record["thread_id"] == "review-thread")
        .unwrap();
    assert_eq!(review["usage"]["source"], "engine");
    assert_eq!(review["usage"]["input_tokens"], 40);
    assert!(review["usage"]["microusd"].is_null());
    fixture
        .core
        .inventory
        .usage(&json!({"scope": {"thread_id": child.to_string()},
        "usage": {"input_tokens": 10, "output_tokens": 5}, "cost": {"microusd": 7}}));
    fixture
        .core
        .inventory
        .answer(&child.to_string(), "looks fine");
    mods.on_turn_error(codex_extension_api::TurnErrorInput {
        turn_id: "child-turn",
        error: codex_protocol::protocol::CodexErrorInfo::ServerOverloaded,
        error_details: &codex_protocol::error::CodexErrorDetails::ServerOverloaded,
        session_store: &session_store,
        thread_store: &child_store,
        turn_store: &turn_store,
    })
    .await;
    mods.on_turn_stop(codex_extension_api::TurnStopInput {
        session_store: &session_store,
        thread_store: &child_store,
        turn_store: &turn_store,
    })
    .await;
    mods.on_thread_stop(ThreadStopInput {
        session_store: &session_store,
        thread_store: &child_store,
    })
    .await;

    let cancelled = CancellationToken::new();
    let call = |operation: &str, arguments: Value| ModHostCall {
        operation: operation.into(),
        arguments,
    };
    let inventory = operations::dispatch(
        &fixture.core,
        &fixture.lead,
        caller(&fixture.core, "observer"),
        None,
        call("agents.inventory", Value::Null),
        &cancelled,
    )
    .await
    .unwrap();
    let record = inventory["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["thread_id"] == child.to_string())
        .unwrap();
    assert_eq!(record["origin"], "model");
    assert_eq!(record["definition"]["name"], "reviewer/review");
    assert_eq!(record["status"], "failed");
    assert_eq!(record["turns"], 1);
    assert_eq!(
        record["last_turn"]["error"],
        json!({"category": "transport", "code": "server_overloaded",
            "message": "Selected model is at capacity. Please try a different model."})
    );
    assert_eq!(record["answer"], "looks fine");
    assert_eq!(record["usage"]["microusd"], 7);
    assert_eq!(record["usage"]["basis"], "settled");
    assert!(record["duration_ms"].is_u64());
    let control = operations::dispatch(
        &fixture.core,
        &fixture.lead,
        caller(&fixture.core, "observer"),
        None,
        call("agents.cancel", json!({"handle": format!("agent:{child}")})),
        &cancelled,
    )
    .await;
    assert!(
        control.is_err(),
        "observing an agent must not grant control"
    );

    expansion::invoke_one(
        &fixture.core,
        &fixture.lead,
        "observer".into(),
        "timer",
        json!({"key": "spawn"}),
    )
    .await;
    let state = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .state("observer")
        .cloned()
        .unwrap();
    assert_eq!(state["spawn"]["ok"], false);
    assert!(
        state["spawn"]["error"]
            .as_str()
            .unwrap()
            .contains("agent_spawn_denied: model not allowed"),
        "{state}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn autonomous_queues_wait_for_idle_respect_budgets_and_pause_on_interrupt() {
    let Some(fixture) = fixture(&[Package {
        id: "monitor",
        capabilities: &["events", "autonomous", "store"],
        manifest: json!({"autonomy": {"max_queued": 2, "max_turns": 1, "max_continuations": 1}}),
        source: "export default function (api) {\n  api.on('timer', () => { api.state.set({ queued: [\n    api.host.call('turns.queue', { prompt: 'check CI', key: 'ci' }),\n    api.host.call('turns.queue', { prompt: 'check CI', key: 'ci' }),\n    api.host.tryCall('turns.queue', { prompt: 'triage', key: 'triage', priority: 'high' }),\n    api.host.tryCall('turns.queue', { prompt: 'more', key: 'more' }),\n  ] }); });\n  api.on('turn_queue', e => { api.state.set({ ...api.state.get(), last: e }); });\n  api.intercept('turn_stop', (e, next) => e.continued === 0 || e.continued >= 4 ? { continue: 'verify once more' } : next(e));\n}\n",
    }]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let core = &fixture.core;
    let thread = fixture.lead.thread.to_string();
    expansion::invoke_one(
        core,
        &fixture.lead,
        "monitor".into(),
        "timer",
        json!({"key": "poll"}),
    )
    .await;
    let state = |key: &str| {
        core.runtime
            .lock()
            .unwrap()
            .state("monitor")
            .cloned()
            .unwrap()[key]
            .clone()
    };
    let queued = state("queued");
    assert_eq!(queued[0]["status"], "queued");
    assert_eq!(queued[1]["status"], "duplicate");
    assert_eq!(queued[2]["ok"], true);
    assert_eq!(queued[3]["error"], "turn_queue_full");

    let grants = BTreeMap::from([(
        "monitor".to_owned(),
        core.runtime.lock().unwrap().grants("monitor").unwrap(),
    )]);
    let pick = |grants: &BTreeMap<String, codex_omd::ModGrants>| {
        let mut notices = Vec::new();
        let entry = core
            .autonomy
            .with(&thread, |queue| {
                queue
                    .pick(grants, codex_omd::peers::now_ms(), &mut notices)
                    .map(|entry| entry.view())
            })
            .unwrap();
        (entry, notices)
    };
    core.autonomy
        .with(&thread, |queue| queue.running = Some("user".into()))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
    assert_eq!(
        core.autonomy.running(&thread).as_deref(),
        Some("user"),
        "a busy thread keeps its queue"
    );
    core.autonomy
        .turn_ended(core, &fixture.lead, "test-turn", true);
    assert_eq!(
        pick(&grants).0,
        None,
        "an interrupted thread pauses its queues"
    );
    core.autonomy.user_turn(&thread);
    let (first, _) = pick(&grants);
    assert_eq!(first.unwrap()["key"], "triage");
    core.autonomy
        .turn_ended(core, &fixture.lead, "test-turn", false);
    assert_eq!(
        core.autonomy.running(&thread).as_deref(),
        Some("monitor"),
        "a turn ending while a dispatch starts leaves the picked entry to it"
    );
    assert!(
        core.autonomy
            .take_submitting(&thread, "typed by the user")
            .is_none()
    );
    let provenance = core
        .autonomy
        .take_submitting(
            &thread,
            "[Queued by mod monitor on timer (key triage); not typed by the user]\ntriage",
        )
        .unwrap();
    assert_eq!(provenance["package"], "monitor");
    assert_eq!(provenance["event"], "timer");
    core.autonomy
        .with(&thread, |queue| queue.running = None)
        .unwrap();
    let mut stale = grants.clone();
    stale.get_mut("monitor").unwrap().source_sha256 = "other".into();
    let (none, notices) = pick(&stale);
    assert_eq!(none, None);
    assert_eq!(notices[0].1["reason"], "stale_generation");

    let poll = || {
        expansion::invoke_one(
            core,
            &fixture.lead,
            "monitor".into(),
            "timer",
            json!({"key": "poll"}),
        )
    };
    poll().await;
    core.autonomy
        .with(&thread, |queue| {
            queue.started.insert("monitor".into(), 1);
        })
        .unwrap();
    let (none, notices) = pick(&grants);
    assert_eq!(none, None);
    assert_eq!(notices[0].1["reason"], "turn_budget_exhausted");

    core.autonomy
        .with(&thread, |queue| queue.started.clear())
        .unwrap();
    poll().await;
    let last = settle(|| {
        let queued = core
            .autonomy
            .call(
                core,
                &fixture.lead,
                &caller(core, "monitor"),
                ModHostCall {
                    operation: "turns.queued".into(),
                    arguments: Value::Null,
                },
            )
            .unwrap();
        Some(state("last")).filter(|last| {
            last["status"] == "failed"
                && queued["entries"].as_array().unwrap().is_empty()
                && core.autonomy.running(&thread).is_none()
        })
    })
    .await;
    assert!(
        last["reason"]
            .as_str()
            .unwrap()
            .contains("native_thread_manager_stopped"),
        "{last}"
    );
    assert!(
        core.autonomy.running(&thread).is_none(),
        "a failed start frees the queue"
    );

    let mods = mods(core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new(thread.clone()),
        ExtensionData::new("turn-9".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let ask = |continued| {
        mods.continue_turn(codex_extension_api::TurnContinueInput {
            turn_id: "turn-9",
            last_agent_message: Some("done"),
            error: None,
            continued,
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
        })
    };
    assert!(
        ask(4).await.is_none(),
        "at most four continuations per turn in total"
    );
    let continuation = ask(0).await.unwrap();
    assert_eq!(continuation.source, "mod:monitor");
    assert!(continuation.prompt.ends_with("verify once more"));
    assert!(ask(1).await.is_none());
    assert!(ask(0).await.is_none(), "max_continuations bounds each turn");
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_messages_pass_receive_interceptors_as_untrusted_data() {
    let Some(fixture) = fixture(&[
        Package {
            id: "chat",
            capabilities: &["peers", "store"],
            manifest: json!({"peer_access": {"projects": "same"}}),
            source: "export default function (api) {\n  api.intercept('peer_receive', (e, next) => e.data === 'spam' ? { deny: 'spam' } : next({ ...e, data: String(e.data).toUpperCase() }));\n  api.on('peer_message', e => { api.state.set({ got: e }); });\n}\n",
        },
        Package {
            id: "silent",
            capabilities: &["peers"],
            manifest: json!({"peer_access": {"projects": "any"}}),
            source: "export default function () {}\n",
        },
    ]) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let message = |data: &str, package: &str| {
        json!({"id": "m1", "from": {"session": "other", "repository": codex_omd::slashed(&fixture.lead.host.repository), "package": "chat", "sha256": "a"},
            "to": {"session": fixture.lead.thread.to_string(), "package": package},
            "correlation": "c", "data": data, "sent_at_ms": 1})
    };
    assert_eq!(
        peering::receive(
            &fixture.core,
            &fixture.lead,
            "chat",
            &message("hello", "chat")
        )
        .await,
        ("delivered", None)
    );
    let got = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .state("chat")
        .cloned()
        .unwrap()["got"]
        .clone();
    assert_eq!(got["data"], "HELLO");
    assert_eq!(got["untrusted"], true);
    assert_eq!(got["from"]["session"], "other");
    assert_eq!(
        peering::receive(
            &fixture.core,
            &fixture.lead,
            "chat",
            &message("spam", "chat")
        )
        .await,
        ("refused", Some("spam".to_owned()))
    );
    assert_eq!(
        peering::receive(
            &fixture.core,
            &fixture.lead,
            "silent",
            &message("hi", "silent")
        )
        .await,
        ("refused", Some("no_peer_message_handler".to_owned()))
    );
    let mut outside = message("outside", "chat");
    outside["from"]["repository"] = json!("/another-project");
    assert_eq!(
        peering::receive(&fixture.core, &fixture.lead, "chat", &outside).await,
        ("failed", Some("peer_scope_denied".to_owned()))
    );
    assert_eq!(peering::current_endpoints(&fixture.core).await.len(), 2);
    let configuration = fixture.lead.host.root.join("mods.json");
    let mut config: Value =
        serde_json::from_slice(&std::fs::read(&configuration).unwrap()).unwrap();
    for selection in config["mods"].as_array_mut().unwrap() {
        selection["expires_at"] = json!(0);
    }
    std::fs::write(configuration, serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(peering::current_endpoints(&fixture.core).await.is_empty());
    assert_ne!(
        peering::receive(
            &fixture.core,
            &fixture.lead,
            "chat",
            &message("expired", "chat")
        )
        .await
        .0,
        "delivered"
    );
    assert_eq!(
        fixture.core.runtime.lock().unwrap().state("chat").unwrap()["got"]["data"],
        "HELLO"
    );
}

#[test]
fn a_child_back_on_the_configured_provider_is_an_ordinary_child() {
    assert!(crate::cross_provider_child(
        "lead", "openai", "claude", "openai"
    ));
    assert!(!crate::cross_provider_child(
        "lead", "claude", "openai", "openai"
    ));
    assert!(!crate::cross_provider_child(
        "lead", "openai", "openai", "openai"
    ));
    assert!(crate::cross_provider_child(
        "agent:a@b",
        "claude",
        "openai",
        "openai"
    ));
}

#[test]
fn cross_provider_children_run_as_workers_on_their_providers_lead_route() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let host = &fixture.lead.host;
    let route = |name: &str, model: &str| {
        json!({"name": name, "roles": ["lead"], "provider": "other", "model": model,
            "reasoning_effort": "medium", "responses_url": "http://127.0.0.1:1/v1/responses",
            "rates": {"input_microusd_per_million": 0, "cached_microusd_per_million": 0,
            "output_microusd_per_million": 0, "reservation_microusd": 0, "max_output_tokens": 1000,
            "input_token_ceiling": 1000, "included_subscription": true}})
    };
    std::fs::write(
        host.root.join("host.json"),
        json!({"routes": [route("other", "other-default"), route("other-fast", "other-fast")],
            "worker_limits": {"requests": 5, "seconds": 60, "exposure_microusd": 0}})
        .to_string(),
    )
    .unwrap();
    assert_eq!(host.route_config().1, None);
    let name = |model: &str| {
        host.provider_lead_route("other", model)
            .map(|route| route.name)
    };
    assert_eq!(name("other-fast").as_deref(), Some("other-fast"));
    assert_eq!(name("other-new").as_deref(), Some("other"));
    assert!(host.provider_lead_route("missing", "m").is_none());

    let session = &fixture.lead.session;
    let child = ThreadId::new();
    let owner = format!("agent:{child}");
    host.enroll_cross_provider(child, session, &owner, "lead", 1, "other", "other-new")
        .unwrap();
    let account = host.accounts.by_thread.lock().unwrap()[&child.to_string()].clone();
    assert_eq!(
        (account.provider.as_str(), account.model.as_str()),
        ("other", "other-new")
    );
    assert_eq!(account.route.as_deref(), Some("other"));
    assert!(account.rates.is_some());
    assert!(crate::provider_worker(&account.owner));
    session
        .task
        .admit(&account.owner, "other", "other-new", 0)
        .unwrap();
    assert!(
        session
            .task
            .admit(&account.owner, "other", "other-fast", 0)
            .is_err()
    );
    let grandchild = ThreadId::new();
    host.enroll_cross_provider(
        grandchild,
        session,
        &format!("agent:{grandchild}"),
        &format!("agent:{}", ThreadId::new()),
        2,
        "other",
        "other-new",
    )
    .unwrap();

    let missing = ThreadId::new();
    let error = host
        .enroll_cross_provider(
            missing,
            session,
            &format!("agent:{missing}"),
            "lead",
            1,
            "missing",
            "m",
        )
        .unwrap_err();
    assert!(error.starts_with("agent_route_unavailable"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn model_spawns_are_refused_past_the_depth_and_concurrency_limits() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let inventory = &fixture.core.inventory;
    let lead = fixture.lead.thread.to_string();
    static SPAWN: std::sync::LazyLock<ToolName> =
        std::sync::LazyLock::new(|| ToolName::plain("spawn_agent"));
    let session_store = ExtensionData::new("session".to_owned());
    let attempt = |depth: u32| {
        let store = ExtensionData::new(lead.clone());
        store.insert(Lead {
            depth,
            ..fixture.lead.clone()
        });
        let mods = &mods;
        let session_store = &session_store;
        async move {
            let payload = codex_tools::ToolPayload::Function {
                arguments: r#"{"message":"go"}"#.to_owned(),
            };
            mods.intercept_tool(ToolStartInput {
                sampling_model: sampling_model(),
                serving_assessment: None,
                guardian_probe: None,
                session_store,
                thread_store: &store,
                turn_store: &ExtensionData::new("turn".to_owned()),
                turn_id: "turn",
                root_turn_id: None,
                call_id: "spawn",
                originating_item_id: None,
                tool_name: &SPAWN,
                mcp_tool: None,
                permissions: Box::pin(async { None }),
                payload: &payload,
                conversation_history: Arc::new(NoHistory),
                source: codex_extension_api::ToolCallSource::Direct,
            })
            .await
            .err()
        }
    };
    assert_eq!(attempt(0).await, None);
    assert_eq!(attempt(1).await, None);
    assert_eq!(
        attempt(2).await.as_deref(),
        Some("subagent_depth_limit: depth 3 exceeds limits.max_depth 2")
    );
    inventory.release_spawn("spawn");

    let child = |index: u32| format!("child-{index}");
    for index in 0..3 {
        inventory.start(
            &child(index),
            json!({"origin": "model", "parent": {"thread_id": lead, "agent_id": null}}),
        );
    }
    fixture
        .lead
        .session
        .task
        .start_worker(
            "mod-worker".into(),
            "lead".into(),
            1,
            codex_omd::WorkerLimits {
                requests: 1,
                seconds: 1,
                exposure_microusd: 0,
            },
        )
        .unwrap();
    assert_eq!(
        attempt(0).await.as_deref(),
        Some("subagent_concurrency_limit: 4 running of limits.concurrent_workers 4")
    );
    inventory.turn(&child(0), "turn", "completed", Value::Null);
    assert_eq!(
        attempt(0).await,
        None,
        "a child that finished its turn is idle"
    );
    assert!(
        attempt(0).await.is_some(),
        "an admitted spawn holds its slot until its child starts"
    );
    inventory.release_spawn("spawn");
    assert_eq!(
        attempt(0).await,
        None,
        "a finished spawn call releases its slot"
    );
    inventory.start(
        &child(3),
        json!({"origin": "model", "parent": {"thread_id": lead, "agent_id": null}}),
    );
    inventory.release_spawn("spawn");
    inventory.turn_started(&child(0));
    assert!(attempt(0).await.is_some(), "a child running again counts");
    inventory.end(&child(0), "completed", None);
    inventory.end(&child(3), "completed", None);
    assert_eq!(attempt(0).await, None, "an ended child is not live");
}

#[test]
fn the_agent_inventory_prunes_only_stale_snapshots_and_staging_files() {
    let directory = tempfile::tempdir().unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400);
    let staging = format!("{}snapshot", codex_omd::fsio::STAGING_PREFIX);
    for name in ["role.toml", "stale.json", staging.as_str()] {
        std::fs::File::create(directory.path().join(name))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    inventory::Inventory::default().persist_to(directory.path().to_path_buf());
    assert!(directory.path().join("role.toml").exists());
    assert!(!directory.path().join("stale.json").exists());
    assert!(!directory.path().join(staging).exists());
}

#[test]
fn sibling_agent_callbacks_never_persist_an_older_inventory_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let inventory = Arc::new(inventory::Inventory::default());
    inventory.persist_to(directory.path().to_path_buf());
    let model = json!({"origin": "model", "parent": {"thread_id": "root", "agent_id": null}});
    inventory.start("child", model.clone());
    inventory.start("other", model);
    let (staged, paused) = std::sync::mpsc::channel();
    let (finished, resume) = std::sync::mpsc::channel::<()>();
    *inventory::BEFORE_INVENTORY_REPLACE.lock().unwrap() = Some((
        directory.path().to_path_buf(),
        Box::new({
            let inventory = inventory.clone();
            move || {
                staged.send(()).unwrap();
                if inventory.persisting.try_lock().is_ok() {
                    let _ = resume.recv();
                }
            }
        }),
    ));
    let describing = std::thread::spawn({
        let inventory = inventory.clone();
        move || inventory.describe("other", "provider", "model", None)
    });
    paused.recv().unwrap();
    let ending = std::thread::spawn(move || {
        inventory.end("child", "completed", None);
        let _ = finished.send(());
    });
    describing.join().unwrap();
    ending.join().unwrap();
    let persisted: Vec<Value> =
        serde_json::from_slice(&std::fs::read(directory.path().join("root.json")).unwrap())
            .unwrap();
    let child = persisted
        .iter()
        .find(|record| record["thread_id"] == "child");
    assert_eq!(child.unwrap()["status"], "completed");
}

#[test]
fn a_new_thread_keeps_old_thread_store_data() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let archived = fixture.lead.host.root.join("data/threads/archived/owner");
    std::fs::create_dir_all(&archived).unwrap();
    std::fs::write(archived.join("store.json"), "{}").unwrap();
    for path in [
        archived.join("store.json"),
        archived.clone(),
        archived.parent().unwrap().to_path_buf(),
    ] {
        crate::test_files::age_folder(&path, 60 * 86_400);
    }
    fixture
        .lead
        .host
        .open_session(ThreadId::new(), false)
        .unwrap();
    assert!(archived.join("store.json").exists());
}

#[test]
fn the_agent_inventory_keeps_finished_parents_of_remaining_and_starting_agents() {
    let inventory = inventory::Inventory::default();
    let model = |parent: &str| json!({"origin": "model", "parent": {"thread_id": parent, "agent_id": null}});
    for (parent, child) in [("root", "a"), ("a", "a1"), ("root", "b")] {
        inventory.start(child, model(parent));
    }
    inventory.end("a", "completed", None);
    inventory.end("b", "completed", None);
    for index in 0..inventory::FINISHED_LIMIT - 1 {
        let id = format!("done-{index}");
        inventory.start(&id, model("root"));
        inventory.end(&id, "completed", None);
    }
    inventory.start("b1", model("b"));
    assert_eq!(inventory.root_thread("a1"), "root");
    assert_eq!(inventory.root_thread("b1"), "root");
}

#[test]
fn provider_billed_service_routes_are_found_only_for_their_provider_and_mod() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let grant = |id: &str, provider: &str, billed: bool| {
        json!({"id": id, "mod_id": "fixture", "program": "/usr/bin/true", "program_sha256": "0".repeat(64),
            "route": {"name": id, "provider": provider, "model": "m", "reasoning_effort": "medium", "responses_url": "http://127.0.0.1:1/v1/responses",
            "roles": ["lead"], "rates": {"input_microusd_per_million": 0, "cached_microusd_per_million": 0,
            "output_microusd_per_million": 0, "reservation_microusd": 0, "max_output_tokens": 1000,
            "input_token_ceiling": 1000, "included_subscription": !billed, "provider_billed": billed}}})
    };
    std::fs::write(
        fixture.lead.host.root.join("host.json"),
        json!({"services": [grant("billed", "billed", true), grant("included", "included", false)]}).to_string(),
    )
    .unwrap();
    let (config, error) = fixture.lead.host.route_config();
    assert_eq!(error, None);
    assert!(config.billed_rates("billed", None).is_some());
    assert!(config.billed_rates("billed", Some("fixture")).is_some());
    assert!(config.billed_rates("billed", Some("other")).is_none());
    assert!(config.billed_rates("included", None).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn compaction_chains_answer_skip_replace_and_fail_closed() {
    use codex_extension_api::CompactionPlan;
    use codex_extension_api::CompactionReplacement;
    let Some(fixture) = fixture(&[
        Package {
            id: "a_keep",
            capabilities: &["compaction"],
            manifest: json!({}),
            source: "export default function (api) {\n  api.intercept('compaction', async (e, next) => {\n    if (e.phase === 'mid_turn') return { skip: 'busy' };\n    if (e.phase !== 'post_turn') return next(e);\n    const done = await next(e);\n    return { history: { keep: [done.history.length - 1], insert: [{ before: 0, role: 'developer', text: 'kept tail' }] } };\n  });\n}\n",
        },
        Package {
            id: "b_sum",
            capabilities: &["compaction"],
            manifest: json!({}),
            source: "export default function (api) {\n  api.intercept('compaction', (e, next) => {\n    if (e.trigger === 'manual') return { summary: 'summary of ' + e.items };\n    if (e.implementation === 'remote') return { history: { keep: [99] } };\n    return next(e.summary_prompt === null ? e : { ...e, summary_prompt: 'shorter' });\n  });\n}\n",
        },
        Package {
            id: "c_fail",
            capabilities: &["compaction"],
            manifest: json!({}),
            source: "export default function (api) {\n  api.intercept('compaction', { required: true }, (e, next) => {\n    if (e.reason === 'model_downshift') throw new Error('refused');\n    return next(e);\n  });\n}\n",
        },
    ]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new(fixture.lead.thread.to_string()),
        ExtensionData::new("turn-1".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    let history = vec![
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}),
        json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "yo"}]}),
    ];
    let plan = |trigger, reason, phase, implementation, prompt| {
        mods.compaction_plan(codex_extension_api::CompactionInterceptInput {
            turn_id: "turn-1",
            trigger,
            reason,
            phase,
            implementation,
            tokens: 900,
            auto_limit: Some(800),
            context_window: Some(1000),
            hard: false,
            history: &history,
            summary_prompt: prompt,
            session_store: &session_store,
            thread_store: &thread_store,
            turn_store: &turn_store,
        })
    };
    match plan(
        "manual",
        "user_requested",
        "standalone_turn",
        "local",
        Some("p"),
    )
    .await
    {
        CompactionPlan::Replace(CompactionReplacement::Summary { by, text }) => {
            assert_eq!((by.as_str(), text.as_str()), ("b_sum", "summary of 2"));
        }
        _ => panic!("the inner mod answers without the host"),
    }
    match plan("auto", "context_limit", "mid_turn", "local", Some("p")).await {
        CompactionPlan::Skip { by, reason } => {
            assert_eq!((by.as_str(), reason.as_str()), ("a_keep", "busy"));
        }
        _ => panic!("the outer mod skips"),
    }
    match plan("auto", "context_limit", "pre_turn", "remote", None).await {
        CompactionPlan::Fail(reason) => {
            assert_eq!(reason, "compaction_history_invalid: keep (b_sum)");
        }
        _ => panic!("an invalid history fails the occurrence"),
    }
    match plan("auto", "model_downshift", "pre_turn", "local", Some("p")).await {
        CompactionPlan::Fail(reason) => {
            assert!(reason.starts_with("mod_interception_failed"), "{reason}");
        }
        _ => panic!("a failing required interceptor fails closed"),
    }
    let CompactionPlan::Native {
        summary_prompt,
        settle,
    } = plan("auto", "context_limit", "pre_turn", "local", Some("p")).await
    else {
        panic!("the host compacts with the rewritten prompt");
    };
    assert_eq!(summary_prompt.as_deref(), Some("shorter"));
    drop(settle);
    let CompactionPlan::Native {
        settle: Some(settle),
        ..
    } = plan("auto", "context_limit", "post_turn", "local", Some("p")).await
    else {
        panic!("a dropped settle releases its chain");
    };
    let installed = vec![
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}),
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "summary"}]}),
    ];
    let replaced = settle(codex_extension_api::CompactionSettled {
        summary: Some("native".into()),
        history: installed.clone(),
        provider_call: true,
        usage: None,
    })
    .await;
    let Some(CompactionReplacement::History { by, items }) = replaced else {
        panic!("the outer mod rewrites the host's history");
    };
    assert_eq!(by, "a_keep");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["content"][0]["text"], "kept tail");
    assert_eq!(items[1], installed[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_leads_turn_start_keeps_pending_batch_outcomes() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["lifecycle", "store"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.on('tool_batch_end', e => api.state.set([...(api.state.get() ?? []), e]));\n}\n",
    }]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let session_store = ExtensionData::new("session".to_owned());
    let (first, second) = (
        ExtensionData::new(fixture.lead.thread.to_string()),
        ExtensionData::new("thread-b".to_owned()),
    );
    first.insert(fixture.lead.clone());
    second.insert(Lead {
        thread: ThreadId::new(),
        ..fixture.lead.clone()
    });
    let turn_store = ExtensionData::new("turn-1".to_owned());
    let exec = ToolName::plain("exec_command");
    mods.on_tool_finish(ToolFinishInput {
        session_store: &session_store,
        thread_store: &first,
        turn_store: &turn_store,
        turn_id: "turn-1",
        call_id: "c1",
        tool_name: &exec,
        source: codex_extension_api::ToolCallSource::Direct,
        outcome: codex_extension_api::ToolCallOutcome::Completed { success: true },
        call_sha256: None,
        result_sha256: None,
    })
    .await;
    mods.on_turn_start(TurnStartInput {
        turn_id: "turn-2",
        collaboration_mode: &codex_protocol::config_types::CollaborationMode {
            mode: codex_protocol::config_types::ModeKind::Default,
            settings: codex_protocol::config_types::Settings {
                model: "gpt-5".into(),
                reasoning_effort: None,
                developer_instructions: None,
            },
        },
        token_usage_at_turn_start: None,
        session_store: &session_store,
        thread_store: &second,
        turn_store: &ExtensionData::new("turn-2".to_owned()),
    })
    .await;
    mods.on_tool_batch_end(codex_extension_api::ToolBatchEndInput {
        turn_id: "turn-1",
        call_ids: &["c1".into()],
        session_store: &session_store,
        thread_store: &first,
        turn_store: &turn_store,
    })
    .await;
    let log = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .state("observer")
        .cloned()
        .unwrap();
    assert_eq!(
        log[0]["calls"],
        json!([{"call_id": "c1", "tool": "exec_command", "outcome": "succeeded"}])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_seams_report_batches_loads_failures_and_elicitations() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["lifecycle", "approvals", "autonomous", "store"],
        manifest: json!({"autonomy": {"max_queued": 1, "max_turns": 1, "max_continuations": 1}}),
        source: "export default function (api) {\n  const log = e => api.state.set([...(api.state.get() ?? []), e]);\n  api.on('tool_batch_end', log);\n  api.on('instructions_loaded', log);\n  api.on('elicitation_result', log);\n  api.on('worktree', log);\n  api.on('thread_settings', log);\n  api.intercept('elicitation', (e, next) => e.server === 'docs' ? { accept: { name: 'omd' } } : e.server === 'extra' ? { accept: { other: 1 } } : next(e));\n  api.intercept('turn_stop', (e, next) => e.outcome === 'error' ? { continue: 'retry after ' + e.error } : next(e));\n}\n",
    }]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let (session_store, thread_store, turn_store) = (
        ExtensionData::new("session".to_owned()),
        ExtensionData::new(fixture.lead.thread.to_string()),
        ExtensionData::new("turn-2".to_owned()),
    );
    thread_store.insert(fixture.lead.clone());
    mods.settled.lock().unwrap().insert(
        (fixture.lead.thread.to_string(), "c1".into()),
        ("exec_command".into(), "failed".into()),
    );
    mods.on_tool_batch_end(codex_extension_api::ToolBatchEndInput {
        turn_id: "turn-2",
        call_ids: &["c1".into(), "c2".into()],
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: &turn_store,
    })
    .await;
    mods.on_instructions_loaded(codex_extension_api::InstructionsLoadedInput {
        kind: "skill",
        source: "/skills/review/SKILL.md",
        sha256: Some("ab"),
        bytes: 12,
        reason: "explicit",
        session_store: &session_store,
        thread_store: &thread_store,
        turn_store: None,
    })
    .await;
    let (mods, session_store, thread_store) = (&mods, &session_store, &thread_store);
    let form = |server: &'static str, schema: Value| async move {
        let request = json!({"mode": "form", "message": "who?", "requested_schema": schema});
        mods.intercept_elicitation(codex_extension_api::ElicitationInterceptInput {
            turn_store: thread_store,
            turn_id: "turn-2",
            server,
            request_id: "7",
            request_key: "7",
            request: &request,
            session_store,
            thread_store,
        })
        .await
    };
    let schema =
        json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]});
    let answer = form("docs", schema.clone()).await.unwrap();
    assert_eq!(
        (answer.action.as_str(), answer.by.as_str()),
        ("accept", "observer")
    );
    assert_eq!(answer.content, Some(json!({"name": "omd"})));
    assert!(
        form("extra", schema).await.is_none(),
        "undeclared fields go to the user"
    );
    let secret = json!({"type": "object", "properties": {"token": {"type": "string", "format": "password"}}});
    assert!(
        form("docs", secret).await.is_none(),
        "secret forms are never offered to mods"
    );
    mods.on_elicitation_result(codex_extension_api::ElicitationResultInput {
        turn_store: None,
        server: "docs",
        request_id: "7",
        request_key: "7",
        action: "accept",
        content: Some(&json!({"token": "hunter2"})),
        by: None,
        session_store,
        thread_store,
    })
    .await;
    let request = json!({"mode": "form", "message": "token?", "requested_schema":
        {"type": "object", "properties": {"token": {"type": "string", "format": "password"}}}});
    for id in (0..=64).rev() {
        mods.intercept_elicitation(codex_extension_api::ElicitationInterceptInput {
            turn_store: thread_store,
            turn_id: "turn-2",
            server: "bulk",
            request_id: &format!("{id:02}"),
            request_key: &format!("{id:02}"),
            request: &request,
            session_store,
            thread_store,
        })
        .await;
    }
    for id in ["64", "00"] {
        mods.on_elicitation_result(codex_extension_api::ElicitationResultInput {
            turn_store: None,
            server: "bulk",
            request_id: id,
            request_key: id,
            action: "accept",
            content: Some(&json!({"token": "hunter2"})),
            by: None,
            session_store,
            thread_store,
        })
        .await;
    }
    let log = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .state("observer")
        .cloned()
        .unwrap();
    assert_eq!(
        log[0]["calls"],
        json!([{"call_id": "c1", "tool": "exec_command", "outcome": "failed"},
            {"call_id": "c2", "tool": "", "outcome": ""}])
    );
    assert_eq!(log[1]["kind"], "skill");
    assert_eq!(log[1]["reason"], "explicit");
    assert_eq!(log[2]["content"], json!({"token": "[redacted]"}));
    assert_eq!(log[2]["by"], Value::Null);
    assert_eq!(
        log[3]["content"],
        json!("[redacted]"),
        "the oldest pending schema is evicted and its answer withheld"
    );
    assert_eq!(log[4]["content"], json!({"token": "[redacted]"}));

    let failed = mods
        .continue_turn(codex_extension_api::TurnContinueInput {
            turn_id: "turn-2",
            last_agent_message: None,
            error: Some("stream disconnected"),
            continued: 0,
            session_store,
            thread_store,
            turn_store: &turn_store,
        })
        .await
        .unwrap();
    assert!(failed.prompt.ends_with("retry after stream disconnected"));

    let view = |cwd: &str, roots: Value, model: &str| json!({"cwd": cwd, "roots": roots, "model": model, "effort": "high", "provider": "openai"});
    let change = settings_change(
        &view("/repo", json!(["/repo"]), "a"),
        &view("/repo/sub", json!(["/repo", "/extra"]), "b"),
    )
    .unwrap();
    assert_eq!(
        change["cwd"],
        json!({"before": "/repo", "after": "/repo/sub"})
    );
    assert_eq!(change["roots"], json!({"added": ["/extra"], "removed": []}));
    assert_eq!(change["model"]["after"], "b");
    assert!(settings_change(&view("/r", json!([]), "a"), &view("/r", json!([]), "a")).is_none());

    let core = &fixture.core;
    core.expansion.focus(&fixture.lead, false, |_| ());
    expansion::worktree(
        &core.expansion,
        "created",
        Path::new("/scratch/agent"),
        "agent",
    );
    expansion::broadcast(&core.expansion, "thread_settings", change);
    assert!(!delivery::deliver(core).await);
    let log = core
        .runtime
        .lock()
        .unwrap()
        .state("observer")
        .cloned()
        .unwrap();
    assert_eq!(
        log[5],
        json!({"phase": "created", "path": "/scratch/agent", "owner": "agent"})
    );
    assert_eq!(log[6]["roots"]["added"], json!(["/extra"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn mods_changed_reports_the_first_active_set_and_each_change() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["lifecycle", "store"],
        manifest: Value::Null,
        source: "export default function (api) {\n  api.on('mods_changed', e => api.state.set([...(api.state.get() ?? []), e]));\n}\n",
    }]) else {
        return;
    };
    let core = &fixture.core;
    core.expansion.focus(&fixture.lead, false, |_| ());
    {
        let runtime = core.runtime.lock().unwrap();
        core.expansion.refresh(&runtime);
        *core.expansion.active.lock().unwrap() = Some(vec!["gone".to_owned()]);
        core.expansion.refresh(&runtime);
        core.expansion.refresh(&runtime);
    }
    assert!(!delivery::deliver(core).await);
    let log = core
        .runtime
        .lock()
        .unwrap()
        .state("observer")
        .cloned()
        .unwrap();
    assert_eq!(
        log,
        json!([{"active": ["observer"]}, {"active": ["observer"]}]),
        "the first load and the change from [\"gone\"] are reported, unchanged refreshes are not"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn timer_invocation_rechecks_source_and_incarnation_at_generation_capture() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["events", "store", "commands"],
        manifest: Value::Null,
        source: "export default function(api) { api.on('timer', () => api.state.set('old')); api.command('seen', () => api.state.get()); }\n",
    }]) else {
        return;
    };
    let core = &fixture.core;
    let old_source = core
        .runtime
        .lock()
        .unwrap()
        .grants("observer")
        .unwrap()
        .source_sha256
        .clone();
    let slot = (
        fixture.lead.thread.to_string(),
        "observer".to_owned(),
        "tick".to_owned(),
    );
    core.expansion.timers.lock().unwrap().insert(
        slot.clone(),
        (old_source.clone(), 1, tokio::spawn(async {})),
    );
    // The old event was already popped/validated. Reload before invocation captures generation.
    let path = codex_omd::canonical(&fixture._dir.path().join("packages/observer")).unwrap();
    std::fs::write(path.join("index.ts"), "export default function(api) { api.on('timer', () => api.state.set('replacement')); api.command('seen', () => api.state.get()); }\n").unwrap();
    let store = ModStore::open(fixture.lead.host.root.clone()).unwrap();
    let inspected = ModStore::inspect_package(&path).unwrap();
    store
        .trust(
            path.clone(),
            inspected["sha256"].as_str().unwrap(),
            vec!["events".into(), "store".into(), "commands".into()],
            "user",
        )
        .unwrap();
    store.enable(&path, true).unwrap();
    core.runtime.lock().unwrap().reload().unwrap();
    assert!(core.runtime.lock().unwrap().registered("observer", "timer"));
    invoke_one_guarded(
        core,
        &fixture.lead,
        "observer".into(),
        "timer",
        json!({"key":"tick"}),
        Some(("tick".into(), old_source, 1, true)),
    )
    .await
    .unwrap()
    .unwrap();
    let _thread = codex_omd::StateThread::enter(Some(fixture.lead.thread.to_string()));
    assert_eq!(command(core, "observer", "seen"), Value::Null);
    let source = core
        .runtime
        .lock()
        .unwrap()
        .grants("observer")
        .unwrap()
        .source_sha256
        .clone();
    core.expansion
        .timers
        .lock()
        .unwrap()
        .insert(slot.clone(), (source.clone(), 3, tokio::spawn(async {})));
    invoke_one_guarded(
        core,
        &fixture.lead,
        "observer".into(),
        "timer",
        json!({"key":"tick"}),
        Some(("tick".into(), source.clone(), 2, true)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(command(core, "observer", "seen"), Value::Null);
    assert!(core.expansion.timers.lock().unwrap().contains_key(&slot));
    invoke_one_guarded(
        core,
        &fixture.lead,
        "observer".into(),
        "timer",
        json!({"key":"tick"}),
        Some(("tick".into(), source, 3, true)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(command(core, "observer", "seen"), json!("replacement"));
    assert!(core.expansion.timers.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timer_whose_callback_timed_out_fires_again_unless_it_acted_or_was_cancelled() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["events", "store", "commands"],
        manifest: Value::Null,
        source: "export default function(api) { api.on('timer', ({ key, data }) => { api.host.tryCall('store.get', { key: 'x' }); if (key === 'acted') api.host.tryCall('store.put', { key: 'x', value: 1, expected_revision: null }); while (Date.now() < data); api.state.set(key); }); api.command('seen', () => api.state.get()); }\n",
    }]) else {
        return;
    };
    let core = &fixture.core;
    core.expansion.core.set(Arc::downgrade(core)).unwrap();
    let source = core
        .runtime
        .lock()
        .unwrap()
        .grants("observer")
        .unwrap()
        .source_sha256
        .clone();
    let arm = |key: &str| {
        core.expansion.timers.lock().unwrap().insert(
            (
                fixture.lead.thread.to_string(),
                "observer".to_owned(),
                key.to_owned(),
            ),
            (source.clone(), 1, tokio::spawn(async {})),
        );
    };
    let deliver = |key: &str| {
        delivery::deliver_pending(
            core,
            None,
            delivery::Pending::Timer {
                thread: fixture.lead.thread,
                owner: "observer".into(),
                key: key.into(),
                source: source.clone(),
                incarnation: 1,
                data: Some(json!(codex_omd::peers::now_ms() + 1_600)),
                attempt: 0,
            },
        )
    };
    let waiting = |key: &str| {
        core.expansion.timers.lock().unwrap().contains_key(&(
            fixture.lead.thread.to_string(),
            "observer".to_owned(),
            key.to_owned(),
        ))
    };
    arm("acted");
    deliver("acted").await;
    assert!(
        !waiting("acted"),
        "a callback that already changed something must not run twice"
    );
    arm("cancelled");
    tokio::join!(deliver("cancelled"), async {
        while core.expansion.timer_claims.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        delivery::cancel(
            core,
            &fixture.lead,
            "observer",
            &json!({"key": "cancelled"}),
        )
        .unwrap();
    });
    assert!(
        !waiting("cancelled"),
        "a timer cancelled meanwhile must stay cancelled"
    );
    arm("lost");
    deliver("lost").await;
    assert!(waiting("lost"), "the tick the mod never saw must stay due");
    let mut again = 0;
    while waiting("lost") {
        assert!(again < 3, "the tick must reach the mod once it can run");
        let next = delivery::next_repeated(&core.expansion, std::time::Instant::now());
        match next {
            Some(next) => {
                again += 1;
                delivery::deliver_pending(core, None, next).await;
            }
            None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    }
    let _thread = codex_omd::StateThread::enter(Some(fixture.lead.thread.to_string()));
    assert_eq!(command(core, "observer", "seen"), json!("lost"));
    for _ in 0..5 {
        arm("late");
        deliver("late").await;
        assert!(waiting("late"));
        delivery::cancel(core, &fixture.lead, "observer", &json!({"key": "late"})).unwrap();
    }
    assert_eq!(
        command(core, "observer", "seen"),
        json!("lost"),
        "ticks the host delivers again must not turn the mod off"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timer_whose_store_was_busy_fires_again() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["events", "store", "commands"],
        manifest: Value::Null,
        source: "export default function(api) { api.on('timer', ({ key }) => { api.state.set(key); }); api.command('seen', () => api.state.get()); }\n",
    }]) else {
        return;
    };
    let core = &fixture.core;
    core.expansion.core.set(Arc::downgrade(core)).unwrap();
    let busy = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.lead.host.root.join("store.lock"))
        .unwrap();
    busy.lock().unwrap();
    let grants = core.runtime.lock().unwrap().grants("observer").unwrap();
    let source = grants.source_sha256.clone();
    delivery::schedule(
        core,
        &fixture.lead,
        &Caller {
            source: &source,
            ..caller(core, "observer")
        },
        json!({"key": "busy", "delay_ms": 16}),
    )
    .unwrap();
    delivery::ensure_delivery(core);
    let _thread = codex_omd::StateThread::enter(Some(fixture.lead.thread.to_string()));
    tokio::time::sleep(std::time::Duration::from_millis(2_500)).await;
    drop(busy);
    let seen = async {
        while command(core, "observer", "seen") != json!("busy") {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), seen)
        .await
        .expect("the tick must reach the mod once its store is free");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_timer_does_not_hold_up_other_mods() {
    let package = |id, source| Package {
        id,
        capabilities: &["events", "store", "commands"],
        manifest: Value::Null,
        source,
    };
    let Some(fixture) = fixture(&[
        package(
            "slow",
            "export default function(api) { api.on('timer', () => { for (;;); }); api.command('seen', () => 1); }\n",
        ),
        package(
            "quick",
            "export default function(api) { api.on('timer', () => { api.state.set(Date.now()); }); api.command('seen', () => api.state.get()); }\n",
        ),
    ]) else {
        return;
    };
    let core = &fixture.core;
    core.expansion.core.set(Arc::downgrade(core)).unwrap();
    let _thread = codex_omd::StateThread::enter(Some(fixture.lead.thread.to_string()));
    for owner in ["slow", "quick"] {
        command(core, owner, "seen");
    }
    for (owner, attempt) in [("slow", 1), ("quick", 0)] {
        let grants = core.runtime.lock().unwrap().grants(owner).unwrap();
        let source = grants.source_sha256.clone();
        core.expansion.timers.lock().unwrap().insert(
            (
                fixture.lead.thread.to_string(),
                owner.to_owned(),
                "tick".to_owned(),
            ),
            (source.clone(), 1, tokio::spawn(async {})),
        );
        delivery::push(
            &core.expansion,
            delivery::Pending::Timer {
                thread: fixture.lead.thread,
                owner: owner.into(),
                key: "tick".into(),
                source,
                incarnation: 1,
                data: None,
                attempt,
            },
        );
    }
    let started = codex_omd::peers::now_ms();
    delivery::ensure_delivery(core);
    let mut seen = Value::Null;
    while seen.is_null() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        seen = command(core, "quick", "seen");
    }
    let waited = seen.as_u64().unwrap() - started;
    assert!(waited < 900, "the other mod waited {waited} ms");
}

#[tokio::test(flavor = "multi_thread")]
async fn mentioned_files_are_read_after_mention_interceptors_redirect_or_deny_them() {
    use codex_extension_api::TurnInputContext;
    use codex_extension_api::TurnInputContributor;
    use codex_protocol::user_input::UserInput;
    let Some(mut fixture) = fixture(&[Package {
        id: "mentions",
        capabilities: &["input"],
        manifest: json!({}),
        source: "export default api => { api.intercept('mention', {match: {path: 'secret.txt'}}, () => ({deny: 'secret'})); api.intercept('mention', {match: {path: 'old.txt'}}, (e, next) => next({...e, path: 'new.txt'})); }",
    }]) else {
        return;
    };
    let manager = attach_thread(&mut fixture).await;
    let file_system = manager
        .environment_manager()
        .try_local_environment()
        .unwrap()
        .get_filesystem();
    let cwd = codex_utils_path_uri::PathUri::from_host_native_path(&fixture.lead.host.repository)
        .unwrap();
    let access = codex_file_system::FileSystemEnvironmentAccessor::new(
        &file_system,
        codex_file_system::FileSystemSandboxContext::from_permission_profile(
            fixture.lead.permission_profile.lock().unwrap().clone(),
            cwd.clone(),
        ),
    );
    let repository = fixture.lead.host.repository.clone();
    for (name, text) in [
        ("plain.txt", "plain".to_owned()),
        ("secret.txt", "hidden".to_owned()),
        ("old.txt", "old".to_owned()),
        ("new.txt", "new".to_owned()),
        ("big.txt", "x".repeat(300_000)),
        ("spaced name.txt", "spaced".to_owned()),
        ("first.txt", "1".repeat(200_000)),
        ("second.txt", "2".repeat(200_000)),
    ] {
        std::fs::write(repository.join(name), text).unwrap();
    }
    let thread_store = ExtensionData::new("thread");
    thread_store.insert(fixture.lead.clone());
    let step_store = ExtensionData::new("step");
    let input = TurnInputContext {
        step_store: &step_store,
        turn_id: "turn".into(),
        user_input: &[UserInput::Text {
            text: "see @plain.txt, @secret.txt and @old.txt @new.txt @big.txt @missing.txt me@plain.txt @\"spaced name.txt\" @first.txt @second.txt"
                .into(),
            text_elements: Vec::new(),
        }],
        environments: vec![codex_extension_api::TurnInputEnvironment {
            environment_id: "local".into(),
            cwd,
            fs: &access,
        }],
    };
    let fragments = mods(&fixture.core)
        .contribute(
            input,
            None,
            &ExtensionData::new("session"),
            &thread_store,
            &ExtensionData::new("turn"),
        )
        .await
        .iter()
        .map(|fragment| fragment.render().into_text().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        fragments[..3],
        [
            "<mentioned_file>\n<path>plain.txt</path>\nplain\n</mentioned_file>",
            "<mentioned_file>\n<path>new.txt</path>\nnew\n</mentioned_file>",
            "<mentioned_file>\n<path>spaced name.txt</path>\nspaced\n</mentioned_file>",
        ]
    );
    assert_eq!(fragments.len(), 4);
    assert!(fragments[3].starts_with("<mentioned_file>\n<path>first.txt</path>"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mentioned_files_use_selected_turn_environment_authority() {
    use codex_extension_api::TurnInputContext;
    use codex_extension_api::TurnInputContributor;
    use codex_extension_api::TurnInputEnvironment;
    use codex_file_system::FileSystemEnvironmentAccessor;
    use codex_file_system::FileSystemSandboxContext;
    use codex_protocol::permissions::FileSystemAccessMode;
    use codex_protocol::permissions::FileSystemPath;
    use codex_protocol::permissions::FileSystemSandboxEntry;
    use codex_protocol::permissions::FileSystemSandboxPolicy;
    use codex_protocol::permissions::NetworkSandboxPolicy;
    use codex_protocol::user_input::UserInput;
    use codex_utils_path_uri::PathUri;

    let Some(mut fixture) = fixture(&[]) else {
        return;
    };
    let manager = attach_thread(&mut fixture).await;
    let repository = &fixture.lead.host.repository;
    std::fs::write(repository.join("plain.txt"), "plain").unwrap();
    let cwd = PathUri::from_host_native_path(repository).unwrap();
    let file_system = manager
        .environment_manager()
        .try_local_environment()
        .unwrap()
        .get_filesystem();
    let profile = fixture.lead.permission_profile.lock().unwrap().clone();
    let access = FileSystemEnvironmentAccessor::new(
        &file_system,
        FileSystemSandboxContext::from_permission_profile(profile, cwd.clone()),
    );
    let denied_profile = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(vec![
            FileSystemSandboxEntry::new(
                FileSystemPath::Path { path: cwd.clone() },
                FileSystemAccessMode::Read,
            ),
            FileSystemSandboxEntry::new(
                FileSystemPath::Path {
                    path: PathUri::from_host_native_path(repository.join("plain.txt")).unwrap(),
                },
                FileSystemAccessMode::Deny,
            ),
        ]),
        NetworkSandboxPolicy::Restricted,
    );
    let denied_access = FileSystemEnvironmentAccessor::new(
        &file_system,
        FileSystemSandboxContext::from_permission_profile(denied_profile, cwd.clone()),
    );
    let unavailable_access = FileSystemEnvironmentAccessor::unrestricted(&file_system);
    let local = TurnInputEnvironment {
        environment_id: "local".into(),
        cwd: cwd.clone(),
        fs: &access,
    };
    let thread_store = ExtensionData::new("thread");
    thread_store.insert(fixture.lead.clone());
    for (label, environments, expected) in [
        ("selected local", vec![local.clone()], 1),
        ("missing", vec![], 0),
        (
            "remote",
            vec![TurnInputEnvironment {
                environment_id: "remote".into(),
                ..local.clone()
            }],
            0,
        ),
        (
            "other cwd",
            vec![TurnInputEnvironment {
                cwd: PathUri::from_host_native_path(fixture._dir.path()).unwrap(),
                ..local.clone()
            }],
            0,
        ),
        ("multiple", vec![local.clone(), local.clone()], 0),
        (
            "narrowed turn read",
            vec![TurnInputEnvironment {
                fs: &denied_access,
                ..local.clone()
            }],
            0,
        ),
        (
            "missing sandbox context",
            vec![TurnInputEnvironment {
                fs: &unavailable_access,
                ..local
            }],
            0,
        ),
    ] {
        let fragments = mods(&fixture.core)
            .contribute(
                TurnInputContext {
                    step_store: &ExtensionData::new("step"),
                    turn_id: "turn".into(),
                    user_input: &[UserInput::Text {
                        text: "@plain.txt".into(),
                        text_elements: Vec::new(),
                    }],
                    environments,
                },
                None,
                &ExtensionData::new("session"),
                &thread_store,
                &ExtensionData::new("turn"),
            )
            .await;
        assert_eq!(fragments.len(), expected, "{label}");
    }
}

#[test]
fn tool_batch_merges_opt_into_per_call_success_explicitly() {
    let known = ["a".to_owned(), "b".to_owned()];
    let merge = |extra: Value| {
        let mut merge = json!({"call_ids": ["a", "b"], "tool": "batch", "arguments": {}});
        if let Value::Object(fields) = extra {
            merge.as_object_mut().unwrap().extend(fields);
        }
        tool_batch::parse("owner", json!({"merge": [merge]}), &known)
    };
    let plain = merge(json!({})).unwrap();
    assert_eq!(plain[0].tool, "mod_owner_batch");
    assert!(!plain[0].success_per_call);
    assert!(merge(json!({"success_per_call": true})).unwrap()[0].success_per_call);
    assert!(!merge(json!({"success_per_call": false})).unwrap()[0].success_per_call);
    assert!(merge(json!({"success_per_call": "yes"})).is_err());
    assert!(merge(json!({"other": true})).is_err());
}

#[tokio::test]
async fn thread_config_keeps_the_users_sandbox() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(fixture._dir.path().join("codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            sandbox_mode: Some(codex_protocol::config_types::SandboxMode::WorkspaceWrite),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    let profile = config.permissions.effective_permission_profile();
    let environment = config.permissions.shell_environment_policy.r#set.clone();
    codex_extension_api::ConfigContributor::prepare_thread_config(
        &mods(&fixture.core),
        &mut config,
        None,
        None,
        &codex_extension_api::ExtensionDataInit::default(),
    )
    .unwrap();
    assert_eq!(config.permissions.effective_permission_profile(), profile);
    assert_eq!(
        config.permissions.shell_environment_policy.r#set,
        environment
    );
    assert_eq!(
        config.permissions.sandbox_denied_paths,
        fixture
            .lead
            .host
            .protected_paths()
            .iter()
            .map(
                |path| codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(path)
                    .unwrap()
            )
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn thread_config_denies_a_store_under_a_launch_folder_outside_git() {
    let Some(fixture) = fixture_in(&[], None, false) else {
        return;
    };
    let launch = fixture.lead.host.repository.clone();
    if codex_omd::git_work_tree(&launch).is_some() {
        return;
    }
    assert!(fixture.lead.host.root.starts_with(&launch));
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(launch.join("codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(launch),
            sandbox_mode: Some(codex_protocol::config_types::SandboxMode::WorkspaceWrite),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    codex_extension_api::ConfigContributor::prepare_thread_config(
        &mods(&fixture.core),
        &mut config,
        None,
        None,
        &codex_extension_api::ExtensionDataInit::default(),
    )
    .unwrap();
    assert!(
        config.permissions.sandbox_denied_paths.contains(
            &codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(
                &fixture.lead.host.root
            )
            .unwrap()
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_selects_attached_side_chat_and_returns_to_parent() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(&[], Some(&mut registry)) else {
        return;
    };
    let owner = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-00000000000a".parse().unwrap(),
    );
    clients::bind("attached-side-chat", owner.clone()).unwrap();
    let terminal = clients::for_owner(&owner).unwrap();
    terminal.expansion.thread_started(&fixture.lead);
    let config = codex_core::config::ConfigBuilder::default()
        .codex_home(fixture._dir.path().join("codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    let parent = fixture.lead.thread;
    clients::select_displayed_thread(owner.clone(), &parent.to_string())
        .await
        .unwrap();
    let parent_store = ExtensionData::new(parent.to_string());
    parent_store.insert(fixture.lead.clone());
    parent_store.insert(owner.clone());
    let assert_focused = |thread: ThreadId| {
        assert_eq!(terminal.expansion.current().unwrap().thread, thread);
        assert_eq!(
            terminal.views.current_presentation()["thread_id"],
            thread.to_string()
        );
    };
    let background_turn = async |store: &ExtensionData| {
        let turn = ExtensionData::new("delayed-turn");
        turn.insert(owner.clone());
        let decision = terminal
            .intercept_user_input(UserInputInterceptInput {
                terminal_owner: Some(owner.clone()),
                text: "delayed",
                attachments: 0,
                client_id: None,
                items: &[],
                session_store: store,
                thread_store: store,
            })
            .await;
        assert_eq!(decision, UserInputDecision::Keep);
        terminal
            .on_turn_start(TurnStartInput {
                turn_id: "delayed-turn",
                collaboration_mode: &codex_protocol::config_types::CollaborationMode {
                    mode: codex_protocol::config_types::ModeKind::Default,
                    settings: codex_protocol::config_types::Settings {
                        model: "test".into(),
                        reasoning_effort: None,
                        developer_instructions: None,
                    },
                },
                token_usage_at_turn_start: None,
                session_store: store,
                thread_store: store,
                turn_store: &turn,
            })
            .await;
        assert!(
            terminal
                .expansion
                .turn_running(store.get::<Lead>().unwrap().thread)
        );
    };
    for (source, feature, forked, admitted) in [
        (
            SessionSource::Cli,
            ThreadSource::TUI_SIDE_CHAT,
            false,
            false,
        ),
        (SessionSource::Cli, "other_feature", true, false),
        (
            SessionSource::SubAgent(SubAgentSource::Review),
            ThreadSource::TUI_SIDE_CHAT,
            true,
            false,
        ),
        (
            SessionSource::Internal(codex_protocol::protocol::InternalSessionSource::Guardian),
            ThreadSource::TUI_SIDE_CHAT,
            true,
            false,
        ),
        (SessionSource::Cli, ThreadSource::TUI_SIDE_CHAT, true, true),
    ] {
        let thread = ThreadId::new();
        let store = ExtensionData::new(thread.to_string());
        store.insert(owner.clone());
        store.insert(ThreadSource::Feature(feature.to_owned()));
        if forked {
            store.insert(codex_extension_api::ForkedFromThread(parent));
        }
        let session = ExtensionData::new("attached-side-session");
        codex_extension_api::ThreadLifecycleContributor::on_thread_start(
            &mods(&fixture.core),
            codex_extension_api::ThreadStartInput {
                config: &config,
                session_source: &source,
                persistent_thread_state_available: true,
                environments: &[],
                mcp_resource_client: None,
                extension_metrics: None,
                session_store: &session,
                thread_store: &store,
            },
        )
        .await;
        assert_eq!(
            store.get::<Lead>().is_some(),
            admitted,
            "{source:?} {feature} {forked}"
        );
        assert_focused(parent);
        if admitted {
            clients::select_thread(owner.clone(), &thread.to_string())
                .await
                .unwrap();
            background_turn(&store).await;
            assert_focused(parent);
        }
        let result = clients::select_displayed_thread(owner.clone(), &thread.to_string()).await;
        assert_eq!(result.is_ok(), admitted);
        if admitted {
            background_turn(&parent_store).await;
            assert_focused(thread);
            clients::select_displayed_thread(owner.clone(), &parent.to_string())
                .await
                .unwrap();
        }
        assert_eq!(terminal.expansion.current().unwrap().thread, parent);
    }
    clients::release_owner(owner);
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_owner_implicit_focus_recovers_after_displayed_session_expires() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let thread = ThreadId::new();
    {
        let previous = Lead {
            thread,
            session: fixture.lead.host.open_session(thread, false).unwrap(),
            ..fixture.lead.clone()
        };
        assert_eq!(
            fixture
                .core
                .expansion
                .focus(&previous, true, |changed| changed),
            Some(true)
        );
        assert!(
            fixture
                .core
                .expansion
                .focus(&fixture.lead, false, |_| ())
                .is_none()
        );
    }
    assert!(fixture.core.expansion.current().is_none());
    assert_eq!(
        fixture
            .core
            .expansion
            .focus(&fixture.lead, false, |changed| changed),
        Some(true)
    );
    assert_eq!(
        fixture.core.expansion.current().unwrap().thread,
        fixture.lead.thread
    );
    let next = Lead {
        thread,
        ..fixture.lead.clone()
    };
    assert_eq!(
        fixture
            .core
            .expansion
            .focus(&next, false, |changed| changed),
        Some(true)
    );
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_displayed_subagent_keeps_its_role_in_callbacks() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "role_probe",
            capabilities: &["events", "autonomous", "store"],
            manifest: json!({"autonomy":{"max_queued":1,"max_turns":1,"max_continuations":1}}),
            source: "export default api => api.on('timer', () => api.state.set(api.host.tryCall('turns.queued', {})));",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let owner = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-00000000000b".parse().unwrap(),
    );
    clients::bind("role-probe", owner.clone()).unwrap();
    let terminal = clients::for_owner(&owner).unwrap();
    let thread = ThreadId::new();
    let agent = Lead {
        thread,
        owner: format!("agent:{thread}"),
        depth: 2,
        ..fixture.lead.clone()
    };
    terminal.expansion.thread_started(&agent);
    clients::select_displayed_thread(owner.clone(), &thread.to_string())
        .await
        .unwrap();
    for context in [
        terminal.expansion.thread(thread),
        terminal.expansion.lead(thread),
        terminal.expansion.current(),
    ] {
        let context = context.unwrap();
        assert_eq!(
            (context.owner.as_str(), context.depth),
            (agent.owner.as_str(), 2)
        );
        assert!(Arc::ptr_eq(
            &context.permission_profile,
            &agent.permission_profile
        ));
    }
    let invoke = async || {
        let current = terminal.expansion.current().unwrap();
        expansion::invoke_one(
            &terminal.core,
            &current,
            "role_probe".into(),
            "timer",
            json!({"key":"probe"}),
        )
        .await;
        let _thread = codex_omd::StateThread::enter(Some(current.thread.to_string()));
        terminal
            .runtime
            .lock()
            .unwrap()
            .state("role_probe")
            .cloned()
            .unwrap()
    };
    let denied = invoke().await;
    assert_eq!(denied["ok"], false, "{denied}");
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("turn_queue_lead_only"),
        "{denied}"
    );
    clients::select_displayed_thread(owner.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    let result = invoke().await;
    assert_eq!(result["ok"], true, "{result}");
    clients::release_owner(owner);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_configuration_routes_independent_tasks_and_reconnected_clients() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "control",
            capabilities: &["lifecycle", "commands", "store"],
            manifest: json!({"settings_schema":{"type":"object","properties":{"choice":{"type":"string","default":"saved"}}}}),
            source: "export default api => { api.on('start', () => api.state.set({starts:(api.state.get()?.starts ?? 0)+1})); api.command('starts', () => api.state.get()?.starts ?? 0); }",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let shared = std::fs::read(fixture.core.host.root.join("mods.json")).unwrap();
    let shared_files: Vec<_> = [
        "mod-status.json".to_owned(),
        "mod-view.json".to_owned(),
        codex_omd::builtins_snapshot(&fixture.core.host.repository),
    ]
    .into_iter()
    .map(|name| {
        let path = fixture.core.host.root.join(name);
        let bytes = std::fs::read(&path).ok();
        (path, bytes)
    })
    .collect();
    let a = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000001".parse().unwrap(),
    );
    let b = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000002".parse().unwrap(),
    );
    clients::bind("terminal-a", a.clone()).unwrap();
    clients::bind("terminal-b", b.clone()).unwrap();
    clients::for_owner(&a)
        .unwrap()
        .expansion
        .thread_started(&fixture.lead);
    clients::select_thread(a.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    clients::select_thread(b.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    assert_eq!(
        clients::for_owner(&a)
            .unwrap()
            .expansion
            .current()
            .unwrap()
            .thread,
        fixture.lead.thread
    );
    assert_eq!(
        clients::for_owner(&b)
            .unwrap()
            .expansion
            .current()
            .unwrap()
            .thread,
        fixture.lead.thread
    );
    {
        let _thread = codex_omd::StateThread::enter(Some(fixture.lead.thread.to_string()));
        assert_eq!(
            command(&clients::for_owner(&a).unwrap().core, "control", "starts"),
            json!(1)
        );
        assert_eq!(
            command(&clients::for_owner(&b).unwrap().core, "control", "starts"),
            json!(1)
        );
    }
    clients::select_thread(b.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    {
        let _thread = codex_omd::StateThread::enter(Some(fixture.lead.thread.to_string()));
        assert_eq!(
            command(&clients::for_owner(&b).unwrap().core, "control", "starts"),
            json!(1)
        );
    }
    clients::configuration("terminal-a", json!({"action":"write","id":"control","values":{"choice":"local"},"target":"terminal","reset":[]})).unwrap();
    let read_choice = |client: &str| {
        let response = clients::configuration(client, json!({"action":"read"})).unwrap();
        response["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "control")
            .unwrap()["settings"]["choice"]
            .clone()
    };
    assert_eq!(read_choice("terminal-a"), json!("local"));
    assert_eq!(read_choice("terminal-b"), json!("saved"));
    let selection = codex_omd::ModStore::open(fixture.core.host.root.clone())
        .unwrap()
        .configuration()
        .unwrap()
        .mods
        .into_iter()
        .find(|selection| selection.path.ends_with("control"))
        .unwrap();
    clients::for_owner(&a)
        .unwrap()
        .input_runtime
        .lock()
        .unwrap()
        .configuration_overrides()
        .lock()
        .unwrap()
        .set_enabled(&selection, false)
        .unwrap();
    let recovery_row = |client| {
        clients::recovery_read(client).unwrap()["mods"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "control")
            .unwrap()
            .clone()
    };
    let recovered_a = recovery_row("terminal-a");
    assert_eq!(recovered_a["enabled"], false);
    assert_eq!(recovered_a["inherited_enabled"], true);
    assert_eq!(recovered_a["overrides"]["enabled"], false);
    assert_eq!(recovered_a["settings"]["choice"], "local");
    assert_eq!(recovery_row("terminal-b")["enabled"], true);
    assert_eq!(
        std::fs::read(fixture.core.host.root.join("mods.json")).unwrap(),
        shared
    );
    clients::for_owner(&a)
        .unwrap()
        .input_runtime
        .lock()
        .unwrap()
        .configuration_overrides()
        .lock()
        .unwrap()
        .set_enabled(&selection, true)
        .unwrap();

    let task_a = ExtensionData::new("same-thread-turn-a");
    task_a.insert(a.clone());
    let task_b = ExtensionData::new("same-thread-turn-b");
    task_b.insert(b.clone());
    let owner_a = clients::for_store(&task_a).unwrap();
    let owner_b = clients::for_store(&task_b).unwrap();
    assert!(!Arc::ptr_eq(&owner_a, &owner_b));
    let mut admitted_config = codex_core::config::ConfigBuilder::default()
        .codex_home(fixture._dir.path().join("codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    codex_extension_api::ConfigContributor::prepare_turn_config(
        owner_a.as_ref(),
        &mut admitted_config,
        &task_a,
        &task_a,
    )
    .unwrap();
    codex_extension_api::ConfigContributor::prepare_turn_config(
        owner_b.as_ref(),
        &mut admitted_config,
        &task_b,
        &task_b,
    )
    .unwrap();
    let shared_thread = ExtensionData::new(fixture.lead.thread.to_string());
    shared_thread.insert(fixture.lead.clone());
    shared_thread.insert_arc(owner_a.clone());
    let mut changed_config = admitted_config.clone();
    changed_config.model = Some("terminal-b-model".into());
    for owner in [&owner_a, &owner_b] {
        let delivery = owner.expansion.delivery.lock().unwrap().take();
        if let Some(mut delivery) = delivery {
            delivery.task.abort();
            let _ = (&mut delivery.task).await;
        }
    }
    let pending_a = owner_a.expansion.pending.lock().unwrap().len();
    let pending_b = owner_b.expansion.pending.lock().unwrap().len();
    codex_extension_api::ConfigContributor::on_config_changed(
        &mods(&fixture.core),
        &shared_thread,
        &shared_thread,
        &admitted_config,
        &changed_config,
        Some(&b),
    );
    assert_eq!(owner_a.expansion.pending.lock().unwrap().len(), pending_a);
    assert_eq!(
        owner_b.expansion.pending.lock().unwrap().len(),
        pending_b + 1
    );
    codex_extension_api::ConfigContributor::on_config_changed(
        &mods(&fixture.core),
        &shared_thread,
        &shared_thread,
        &admitted_config,
        &changed_config,
        None,
    );
    assert_eq!(
        owner_a.expansion.pending.lock().unwrap().len(),
        pending_a + 1
    );
    assert_eq!(
        owner_b.expansion.pending.lock().unwrap().len(),
        pending_b + 1
    );
    assert!(Arc::ptr_eq(&owner_a.turns, &owner_b.turns));
    owner_a.turns.lock().unwrap().insert(
        fixture.lead.thread.to_string(),
        TurnRecord {
            turn_id: "native-active-turn".into(),
            error: None,
            evidence: None,
        },
    );
    assert_eq!(
        owner_b
            .turns
            .lock()
            .unwrap()
            .get(&fixture.lead.thread.to_string())
            .unwrap()
            .turn_id,
        "native-active-turn"
    );
    owner_a
        .turns
        .lock()
        .unwrap()
        .remove(&fixture.lead.thread.to_string());
    assert!(Arc::ptr_eq(
        &owner_a.provider_switches,
        &owner_b.provider_switches
    ));
    assert!(Arc::ptr_eq(&owner_a.inventory, &owner_b.inventory));
    assert!(Arc::ptr_eq(&owner_a.inventory, &fixture.core.inventory));
    let shared_view = std::fs::read(fixture.core.host.root.join("mod-view.json")).ok();
    owner_a.views.diagnostic(
        &owner_a.host,
        "terminal-test",
        Some("only terminal A".into()),
    );
    assert!(
        owner_a
            .views
            .published()
            .unwrap()
            .diagnostics
            .iter()
            .any(|message| message == "only terminal A")
    );
    assert!(owner_b.views.published().is_none_or(|view| {
        !view
            .diagnostics
            .iter()
            .any(|message| message == "only terminal A")
    }));
    assert_eq!(
        std::fs::read(fixture.core.host.root.join("mod-view.json")).ok(),
        shared_view
    );

    *owner_a.disabled_modes.lock().unwrap() = vec!["plan".into()];
    let busy_a = owner_a.input_runtime.lock().unwrap();
    let busy_b = owner_b.input_runtime.lock().unwrap();
    assert_eq!(
        owner_a.disabled_collaboration_modes(Some(&a)),
        vec!["plan".to_owned()]
    );
    assert!(owner_b.disabled_collaboration_modes(Some(&b)).is_empty());
    drop((busy_a, busy_b));
    assert_ne!(read_choice("terminal-a"), read_choice("terminal-b"));
    let next_conversation = ExtensionData::new("another-conversation-turn");
    next_conversation.insert(a.clone());
    assert!(Arc::ptr_eq(
        &owner_a,
        &clients::for_store(&next_conversation).unwrap()
    ));
    let next_lead = Lead {
        thread: ThreadId::new(),
        ..fixture.lead.clone()
    };
    fixture.core.expansion.thread_started(&next_lead);
    clients::select_thread(a.clone(), &next_lead.thread.to_string())
        .await
        .unwrap();
    assert_eq!(
        owner_a.expansion.current().unwrap().thread,
        next_lead.thread
    );
    assert_eq!(
        owner_b.expansion.current().unwrap().thread,
        fixture.lead.thread
    );
    assert_eq!(read_choice("terminal-a"), json!("local"));
    clients::detached("terminal-a");
    clients::bind("reconnected-a", a.clone()).unwrap();
    assert!(Arc::ptr_eq(&owner_a, &clients::for_owner(&a).unwrap()));
    assert_eq!(read_choice("reconnected-a"), json!("local"));
    let plain_rpc_owner = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000005".parse().unwrap(),
    );
    assert!(clients::for_owner(&plain_rpc_owner).is_none());
    clients::select_thread(plain_rpc_owner.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    assert!(clients::for_owner(&plain_rpc_owner).is_some());
    clients::release_owner(plain_rpc_owner);
    let child = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000003".parse().unwrap(),
    );
    clients::bind("child", child.clone()).unwrap();
    assert_eq!(read_choice("child"), read_choice("terminal-b"));
    let native_child = ThreadId::new();
    let child_store = ExtensionData::new(native_child.to_string());
    child_store.insert(child.clone());
    let source = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: fixture.lead.thread,
        depth: 1,
        agent_path: None,
        agent_nickname: None,
        agent_role: None,
    });
    let session_store = ExtensionData::new("native-child-session");
    codex_extension_api::ThreadLifecycleContributor::on_thread_start(
        &mods(&fixture.core),
        codex_extension_api::ThreadStartInput {
            config: &admitted_config,
            session_source: &source,
            persistent_thread_state_available: true,
            environments: &[],
            mcp_resource_client: None,
            extension_metrics: None,
            session_store: &session_store,
            thread_store: &child_store,
        },
    )
    .await;
    let child_lead = child_store
        .get::<Lead>()
        .expect("fresh owner retains native parent linkage");
    assert!(Arc::ptr_eq(&child_lead.session, &fixture.lead.session));
    assert_eq!(child_lead.owner, format!("agent:{native_child}"));
    assert!(
        fixture
            .core
            .host
            .accounts
            .by_thread
            .lock()
            .unwrap()
            .contains_key(&native_child.to_string())
    );
    let child_binding = clients::request_runtime(&child_store).unwrap().unwrap();
    assert_eq!(child_binding.terminal_owner, Some(child.0.to_string()));
    assert!(!Arc::ptr_eq(&child_binding.runtime, &owner_a.runtime));
    clients::configuration("reconnected-a", json!({"action":"package","request":{"action":"disable","id":"control","scope":"user","target":"terminal"}})).unwrap();
    {
        let mut runtime = owner_a.runtime.lock().unwrap();
        runtime.reload().unwrap();
        super::publish(
            &mut runtime,
            &owner_a.host,
            &owner_a.views,
            owner_a.terminal_owner.as_deref(),
            "owner-test",
            Value::Null,
            || true,
        );
    }
    for (path, bytes) in shared_files {
        assert_eq!(std::fs::read(path).ok(), bytes);
    }
    assert_eq!(
        std::fs::read(fixture.core.host.root.join("mods.json")).unwrap(),
        shared
    );
    let mut required: Value = serde_json::from_slice(&shared).unwrap();
    required["mods"][0]["required"] = json!(true);
    let source =
        std::path::PathBuf::from(required["mods"][0]["path"].as_str().unwrap()).join("mod.json");
    let original_source = std::fs::read(&source).unwrap();
    let mut grown: Value = serde_json::from_slice(&original_source).unwrap();
    grown["capabilities"] = json!(["lifecycle", "commands", "store", "events"]);
    std::fs::write(&source, serde_json::to_vec(&grown).unwrap()).unwrap();
    std::fs::write(
        fixture.core.host.root.join("mods.json"),
        serde_json::to_vec(&required).unwrap(),
    )
    .unwrap();
    let quarantined_child = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000004".parse().unwrap(),
    );
    let quarantined = clients::ensure_owner(&quarantined_child).unwrap();
    assert!(!Arc::ptr_eq(&quarantined.core, &fixture.core));
    assert!(
        quarantined
            .runtime
            .lock()
            .unwrap()
            .grants("control")
            .is_none()
    );
    assert!(
        quarantined.runtime.lock().unwrap().status()["rejected"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    std::fs::write(fixture.core.host.root.join("mods.json"), "{").unwrap();
    let rejected_child = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000006".parse().unwrap(),
    );
    assert!(clients::ensure_owner(&rejected_child).is_err());
    assert!(clients::for_owner(&rejected_child).is_none());
    let denied_task = ExtensionData::new("denied-child-task");
    denied_task.insert(rejected_child);
    assert!(
        codex_extension_api::ConfigContributor::prepare_turn_config(
            owner_a.as_ref(),
            &mut admitted_config,
            &task_a,
            &denied_task
        )
        .is_err()
    );
    assert!(clients::for_store(&denied_task).is_none());
    std::fs::write(&source, original_source).unwrap();
    std::fs::write(fixture.core.host.root.join("mods.json"), &shared).unwrap();
    clients::release_owner(quarantined_child);
    clients::release_owner(a.clone());
    assert!(clients::for_owner(&a).is_none());
    assert!(Arc::ptr_eq(&owner_a, &clients::for_store(&task_a).unwrap()));
    assert!(Arc::ptr_eq(&owner_b, &clients::for_store(&task_b).unwrap()));
    assert_ne!(
        clients::for_store(&task_a).unwrap().terminal_owner,
        fixture.core.terminal_owner
    );
    clients::release_owner(b);
    clients::release_owner(child);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_external_modules_render_and_receive_events_in_their_owner() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "module_owner",
            capabilities: &["terminal"],
            manifest: json!({"compatibility":{"required_features":["component_modules_v1"]},"settings_schema":{"type":"object","properties":{"choice":{"type":"string","default":"saved"}}}}),
            source: "export default api => { api.component('screen', { init: () => 0, key: n => n + 1, view: n => [{type:'text',id:'value',label:'Value',text:api.settings.choice + ':' + n}] }); api.on('terminal', () => ({sites:{above_composer:{components:[{type:'module',id:'screen',label:'Screen',module:'screen',keys:true}]}}})); }",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let a = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000061".parse().unwrap(),
    );
    let b = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000062".parse().unwrap(),
    );
    clients::bind("module-a", a.clone()).unwrap();
    clients::bind("module-b", b.clone()).unwrap();
    clients::select_thread(a.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    clients::select_thread(b.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    clients::configuration(
        "module-a",
        json!({"action":"write","id":"module_owner","values":{"choice":"local"},"target":"terminal"}),
    )
    .unwrap();
    for owner in [&a, &b] {
        let mods = clients::for_owner(owner).unwrap();
        let mut runtime = mods.runtime.lock().unwrap();
        runtime.refresh(&|| true).unwrap();
        super::publish(
            &mut runtime,
            &mods.host,
            &mods.views,
            mods.terminal_owner.as_deref(),
            "module_owner-test",
            Value::Null,
            || true,
        );
    }
    let render = |client: &str| {
        clients::render(client, "module", json!({"component":"screen"})).unwrap()["tree"][0]["text"]
            .clone()
    };
    assert_eq!(render("module-a"), "local:0");
    assert_eq!(render("module-b"), "saved:0");
    assert!(
        clients::resource("module-a", "not-in-this-view")
            .unwrap_err()
            .contains("resource_not_in_view")
    );
    clients::component_event(
        "module-a",
        "screen",
        json!({"kind":"key","key":"x","text":"x"}),
    )
    .unwrap();
    assert_eq!(render("module-a"), "local:1");
    assert_eq!(render("module-b"), "saved:0");
    clients::detached("module-a");
    assert!(clients::render("module-a", "module", json!({"component":"screen"})).is_err());
    assert_eq!(render("module-b"), "saved:0");
    clients::detached("module-b");
    clients::release_owner(a);
    clients::release_owner(b);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn embedded_session_dispatch_uses_explicit_terminal_owner_and_preserves_authority() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(mut fixture) = fixture_with_registry(
        &[Package {
            id: "probe",
            capabilities: &["inventory"],
            manifest: Value::Null,
            source: "export default () => {}",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    fixture.core.expansion.thread_started(&fixture.lead);
    let a = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000011".parse().unwrap(),
    );
    let b = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000012".parse().unwrap(),
    );
    clients::bind("session-a", a.clone()).unwrap();
    clients::bind("session-b", b.clone()).unwrap();
    clients::select_thread(a.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    clients::select_thread(b.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    let source = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .grants("probe")
        .unwrap()
        .source_sha256;
    let thread = fixture.lead.thread.to_string();
    let call = |owner: &codex_protocol::turn_input::TerminalOwner, source: &str| {
        codex_omd::host::session_call(
            Some(&owner.0.to_string()),
            &thread,
            "probe",
            Some(source),
            None,
            ModHostCall {
                operation: "session.info".into(),
                arguments: Value::Null,
            },
            &|| true,
        )
    };
    assert_eq!(call(&a, &source).unwrap()["thread_id"], json!(thread));
    assert_eq!(call(&b, &source).unwrap()["thread_id"], json!(thread));
    assert!(call(&a, "changed-source").is_err());
    clients::configuration("session-b", json!({"action":"package","request":{"action":"disable","id":"probe","scope":"user","target":"terminal"}})).unwrap();
    assert!(call(&b, &source).is_err());
    assert_eq!(call(&a, &source).unwrap()["thread_id"], json!(thread));
    let unknown = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000013".parse().unwrap(),
    );
    assert!(call(&unknown, &source).is_err());
    let admitted = clients::for_owner(&a).unwrap();
    clients::release_owner(a.clone());
    assert!(clients::for_owner(&a).is_none());
    assert_eq!(call(&a, &source).unwrap()["thread_id"], json!(thread));
    drop(admitted);
    clients::release_owner(b);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_user_commands_admit_settings_and_confirmed_package_controls() {
    struct Confirm;
    impl codex_omd::client_surface::ClientSurface for Confirm {
        fn submit(&self, call: codex_omd::client_surface::SurfaceCall) -> Result<(), String> {
            assert_eq!(call.operation, "packages.apply");
            assert!(call.terminal_user);
            let owner = call.terminal_owner.as_deref().unwrap();
            let preview = clients::terminal_package_preview(owner, call.arguments.clone())?;
            let result = clients::terminal_package_apply(owner, &preview.control);
            call.reply.send(result).map_err(|e| e.to_string())
        }
    }
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[
            Package {
                id: "command_control",
                capabilities: &["commands", "packages"],
                manifest: json!({"settings_schema":{"type":"object","properties":{"choice":{"type":"string","default":"saved"}}}}),
                source: "export default api => api.command('configuration_probe', arg => { if(arg==='write') return api.host.call('settings.write',{values:{choice:'local'},target:'terminal'}); if(arg==='reload') return api.host.call('packages.reload',null); const listed=api.host.call('packages.list',null); return api.host.call('packages.apply',{action:'disable',id:'controlled_subject',target:'terminal',expected_generation:listed.generation}); });",
            },
            Package {
                id: "controlled_subject",
                capabilities: &[],
                manifest: json!({}),
                source: "export default () => {}",
            },
        ],
        Some(&mut registry),
    ) else {
        return;
    };
    *fixture.lead.session.contract.lock().unwrap() =
        crate::contract::SessionContract::resolve(&fixture.lead.host, &[]);
    let _surface = codex_omd::client_surface::register(Arc::new(Confirm));
    let a = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000071".parse().unwrap(),
    );
    clients::bind("command_control-client", a.clone()).unwrap();
    clients::select_thread(a.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    let shared = std::fs::read(fixture.core.host.root.join("mods.json")).unwrap();
    clients::configuration(
        "command_control-client",
        json!({"action":"command","command":"configuration_probe","args":"write"}),
    )
    .unwrap();
    let read = clients::configuration("command_control-client", json!({"action":"read"})).unwrap();
    assert_eq!(
        read["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "command_control")
            .unwrap()["settings"]["choice"],
        "local"
    );
    assert_eq!(
        std::fs::read(fixture.core.host.root.join("mods.json")).unwrap(),
        shared
    );
    clients::configuration(
        "command_control-client",
        json!({"action":"command","command":"configuration_probe","args":"reload"}),
    )
    .unwrap();
    let shared = std::fs::read(fixture.core.host.root.join("mods.json")).unwrap();
    clients::configuration(
        "command_control-client",
        json!({"action":"command","command":"configuration_probe","args":"toggle"}),
    )
    .unwrap();
    let read = clients::configuration("command_control-client", json!({"action":"read"})).unwrap();
    assert_eq!(
        read["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "controlled_subject")
            .unwrap()["enabled"],
        false
    );
    assert_eq!(
        codex_omd::host::read_configuration(&a.0.to_string())
            .unwrap()
            .unwrap(),
        read
    );
    assert!(codex_omd::host::read_configuration("00000000-0000-4000-8000-0000000000ff").is_none());
    assert!(codex_omd::host::read_configuration("not-an-owner").is_none());
    assert_eq!(
        std::fs::read(fixture.core.host.root.join("mods.json")).unwrap(),
        shared
    );
    clients::detached("command_control-client");
    clients::release_owner(a);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_subagents_follow_the_parent_and_unowned_threads_use_shared_defaults() {
    let _guard = DISPATCHER_TEST.lock().await;
    type Captured = Arc<Mutex<Option<(codex_protocol::turn_input::TerminalOwner, Arc<Mods>)>>>;
    struct Capture(Captured);
    impl ThreadLifecycleContributor<Config> for Capture {
        fn on_thread_start<'a>(
            &'a self,
            input: ThreadStartInput<'a, Config>,
        ) -> ExtensionFuture<'a, ()> {
            Box::pin(async move {
                let owner = input
                    .thread_store
                    .get::<codex_protocol::turn_input::TerminalOwner>()
                    .unwrap();
                *self.0.lock().unwrap() = Some((
                    (*owner).clone(),
                    clients::for_store(input.thread_store).unwrap(),
                ));
            })
        }
    }
    struct Reject(Captured, Arc<std::sync::atomic::AtomicBool>);
    impl codex_extension_api::ConfigContributor<Config> for Reject {
        fn prepare_thread_config(
            &self,
            _config: &mut Config,
            _thread: Option<&str>,
            _forked_from: Option<&str>,
            init: &codex_extension_api::ExtensionDataInit,
        ) -> Result<(), String> {
            if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                let owner = init
                    .get::<codex_protocol::turn_input::TerminalOwner>()
                    .unwrap();
                *self.0.lock().unwrap() =
                    Some(((*owner).clone(), clients::for_owner(&owner).unwrap()));
                return Err("later contributor rejected native startup".into());
            }
            Ok(())
        }
    }
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "child_defaults",
            capabilities: &["commands"],
            manifest: json!({"settings_schema":{"type":"object","properties":{"mode":{"type":"string","default":"saved"}}}}),
            source: "export default api => api.command('mode', () => api.settings.mode)",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let parent = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000091".parse().unwrap(),
    );
    clients::bind("native-parent", parent.clone()).unwrap();
    clients::select_thread(parent.clone(), &fixture.lead.thread.to_string())
        .await
        .unwrap();
    clients::configuration("native-parent", json!({"action":"write","id":"child_defaults","values":{"mode":"shared"},"target":"shared","reset":[]})).unwrap();
    clients::configuration("native-parent", json!({"action":"write","id":"child_defaults","values":{"mode":"local"},"target":"terminal","reset":[]})).unwrap();
    clients::for_owner(&parent)
        .unwrap()
        .runtime
        .lock()
        .unwrap()
        .refresh(&|| true)
        .unwrap();
    assert_eq!(
        command(
            &clients::for_owner(&parent).unwrap().core,
            "child_defaults",
            "mode"
        ),
        json!("local")
    );
    let captured: Captured = Arc::default();
    registry.thread_lifecycle_contributor(Arc::new(Capture(captured.clone())));
    let reject = Arc::new(std::sync::atomic::AtomicBool::new(true));
    registry.config_contributor(Arc::new(Reject(captured.clone(), reject.clone())));
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(fixture._dir.path().join("native-codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    config.model_provider.base_url = Some("http://127.0.0.1:9/v1".into());
    let manager = codex_core::test_support::with_extensions(
        codex_core::test_support::thread_manager_with_models_provider(
            codex_login::CodexAuth::from_api_key("test"),
            config.model_provider.clone(),
        ),
        Arc::new(registry.build()),
    );
    let rejected = manager
        .start_thread(codex_core::StartThreadOptions {
            environments: Some(Vec::new()),
            ..codex_core::StartThreadOptions::new(config.clone())
        })
        .await;
    assert!(rejected.is_err());
    let (rejected_owner, captured_runtime) = captured.lock().unwrap().take().unwrap();
    assert!(clients::for_owner(&rejected_owner).is_none());
    assert!(Arc::ptr_eq(
        &clients::session_owner(&rejected_owner).unwrap(),
        &captured_runtime
    ));
    drop(captured_runtime);
    assert!(clients::session_owner(&rejected_owner).is_none());
    reject.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut parent_init = codex_extension_api::ExtensionDataInit::default();
    parent_init.insert(parent.clone());
    let lead = manager
        .start_thread(codex_core::StartThreadOptions {
            environments: Some(Vec::new()),
            thread_extension_init: parent_init,
            ..codex_core::StartThreadOptions::new(config.clone())
        })
        .await
        .unwrap();
    captured.lock().unwrap().take();
    let child = manager
        .start_thread(codex_core::StartThreadOptions {
            session_source: Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: lead.thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            })),
            environments: Some(Vec::new()),
            ..codex_core::StartThreadOptions::new(config.clone())
        })
        .await
        .unwrap();
    let (owner, inherited) = captured.lock().unwrap().take().unwrap();
    assert_eq!(owner, parent);
    assert_eq!(
        command(&inherited.core, "child_defaults", "mode"),
        json!("local")
    );
    drop(inherited);
    child.thread.shutdown_and_wait().await.unwrap();
    lead.thread.shutdown_and_wait().await.unwrap();
    let started = manager
        .start_thread(codex_core::StartThreadOptions {
            environments: Some(Vec::new()),
            ..codex_core::StartThreadOptions::new(config.clone())
        })
        .await
        .unwrap();
    let (owner, admitted) = captured.lock().unwrap().take().unwrap();
    assert_ne!(owner, parent);
    assert_eq!(
        command(&admitted.core, "child_defaults", "mode"),
        json!("shared")
    );
    assert!(
        admitted
            .host
            .accounts
            .by_thread
            .lock()
            .unwrap()
            .contains_key(&started.thread_id.to_string())
    );
    let task = ExtensionData::new("admitted-native-task");
    task.insert(owner.clone());
    task.insert_arc(admitted.clone());
    let detached = manager
        .start_thread(codex_core::StartThreadOptions {
            session_source: Some(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
                parent_thread_id: started.thread_id,
                depth: 1,
                agent_path: None,
                agent_nickname: None,
                agent_role: None,
            })),
            environments: Some(Vec::new()),
            ..codex_core::StartThreadOptions::new(config.clone())
        })
        .await
        .unwrap();
    captured.lock().unwrap().take();
    started.thread.shutdown_and_wait().await.unwrap();
    assert!(
        clients::for_owner(&owner).is_some(),
        "the detached child still runs turns as this owner"
    );
    detached.thread.shutdown_and_wait().await.unwrap();
    assert!(clients::for_owner(&owner).is_none());
    assert!(Arc::ptr_eq(&clients::for_store(&task).unwrap(), &admitted));
    assert!(Arc::ptr_eq(
        &clients::session_owner(&owner).unwrap(),
        &admitted
    ));
    assert_eq!(
        command(&admitted.core, "child_defaults", "mode"),
        json!("shared")
    );
    assert!(clients::for_owner(&parent).is_some());
    clients::release_owner(parent);
}

#[tokio::test]
async fn terminal_owner_native_config_baselines_restore_child_defaults_and_native_edits() {
    let Some(fixture) = fixture(&[]) else {
        return;
    };
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(fixture._dir.path().join("baseline-codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    config.update_plan_enabled = false;
    config.agent_completion_wake = false;
    config.tool_output_token_limit = Some(123);
    let native_features = config.features.enabled_features();
    let mut metadata_only = config.clone();
    metadata_only.extension_baselines.data.insert(42_u8);
    assert_eq!(metadata_only, config);
    *fixture.core.codex_config.lock().unwrap() = [
        codex_omd::CODEX_CONFIG_UPDATE_PLAN,
        codex_omd::CODEX_CONFIG_COMPLETION_WAKE,
        codex_omd::CODEX_CONFIG_TOOL_OUTPUT_RAISE,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    fixture
        .core
        .apply_native_configuration(&mut config)
        .unwrap();
    assert!(config.update_plan_enabled && config.agent_completion_wake);
    assert_eq!(
        config.tool_output_token_limit,
        Some(codex_omd::RAISED_TOOL_OUTPUT_TOKENS)
    );
    let mut child = config.clone();
    fixture.core.codex_config.lock().unwrap().clear();
    fixture.core.apply_native_configuration(&mut child).unwrap();
    assert!(!child.update_plan_enabled && !child.agent_completion_wake);
    assert_eq!(child.tool_output_token_limit, Some(123));
    assert_eq!(child.features.enabled_features(), native_features);
    fixture.core.apply_native_configuration(&mut child).unwrap();
    assert_eq!(child.tool_output_token_limit, Some(123));
    config.update_plan_enabled = false;
    config.tool_output_token_limit = Some(codex_omd::RAISED_TOOL_OUTPUT_TOKENS + 17);
    fixture
        .core
        .apply_native_configuration(&mut config)
        .unwrap();
    assert!(!config.update_plan_enabled && !config.agent_completion_wake);
    assert_eq!(
        config.tool_output_token_limit,
        Some(codex_omd::RAISED_TOOL_OUTPUT_TOKENS + 17)
    );
    config.update_plan_enabled = true;
    config.agent_completion_wake = true;
    fixture
        .core
        .apply_native_configuration(&mut config)
        .unwrap();
    assert!(config.update_plan_enabled && config.agent_completion_wake);
}

#[tokio::test]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_native_configuration_refreshes_before_turn_and_conversation_admission() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "native_config",
            capabilities: &[],
            source: "export default () => {}",
            manifest: json!({"codex_config":{"tools.update_plan.enabled":true,"agents.completion_wake":true,"tool_output_token_limit.raise":true},"compatibility":{"required_features":["codex_config_v1"]}}),
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let store = ModStore::open(fixture.core.host.root.clone()).unwrap();
    let selection = store.configuration().unwrap().mods[0].clone();
    store.enable(&selection.path, false).unwrap();
    let owner = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-0000000000a1".parse().unwrap(),
    );
    clients::bind("native_config-client", owner.clone()).unwrap();
    clients::configuration("native_config-client",json!({"action":"package","request":{"action":"enable","id":"native_config","scope":"user","target":"terminal"}})).unwrap();
    let original = std::fs::read(store.root().join("mods.json")).unwrap();
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(fixture._dir.path().join("refresh-codex"))
        .harness_overrides(codex_core::config::ConfigOverrides {
            cwd: Some(fixture.lead.host.repository.clone()),
            ..Default::default()
        })
        .loader_overrides(codex_core::config::LoaderOverrides::without_managed_config_for_tests())
        .build()
        .await
        .unwrap();
    config.update_plan_enabled = false;
    config.agent_completion_wake = false;
    config.tool_output_token_limit = Some(123);
    let selected = clients::for_owner(&owner).unwrap();
    let held = selected.input_runtime.lock().unwrap();
    let worker_owner = owner.clone();
    let mut waiting_config = config.clone();
    let worker_mods = mods(&fixture.core);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let store = ExtensionData::new("contended-turn");
        store.insert(worker_owner);
        entered_tx.send(()).unwrap();
        let result = codex_extension_api::ConfigContributor::prepare_turn_config(
            &worker_mods,
            &mut waiting_config,
            &ExtensionData::new("thread"),
            &store,
        );
        finished_tx.send((result, waiting_config)).unwrap();
    });
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(matches!(
        finished_rx.recv_timeout(std::time::Duration::from_millis(50)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    drop(held);
    let (result, admitted) = finished_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    result.unwrap();
    worker.join().unwrap();
    assert!(admitted.update_plan_enabled && admitted.agent_completion_wake);
    assert_eq!(
        admitted.tool_output_token_limit,
        Some(codex_omd::RAISED_TOOL_OUTPUT_TOKENS)
    );
    let mut turn = config.clone();
    let turn_store = ExtensionData::new("next-turn");
    turn_store.insert(owner.clone());
    codex_extension_api::ConfigContributor::prepare_turn_config(
        &mods(&fixture.core),
        &mut turn,
        &ExtensionData::new("thread"),
        &turn_store,
    )
    .unwrap();
    assert!(turn.update_plan_enabled && turn.agent_completion_wake);
    assert_eq!(
        turn.tool_output_token_limit,
        Some(codex_omd::RAISED_TOOL_OUTPUT_TOKENS)
    );
    let mut thread_init = codex_extension_api::ExtensionDataInit::default();
    thread_init.insert(owner.clone());
    codex_extension_api::ConfigContributor::prepare_thread_config(
        &mods(&fixture.core),
        &mut config,
        None,
        None,
        &thread_init,
    )
    .unwrap();
    assert!(config.update_plan_enabled && config.agent_completion_wake);
    clients::configuration("native_config-client",json!({"action":"package","request":{"action":"disable","id":"native_config","scope":"user","target":"terminal"}})).unwrap();
    codex_extension_api::ConfigContributor::prepare_turn_config(
        &mods(&fixture.core),
        &mut turn,
        &ExtensionData::new("thread"),
        &turn_store,
    )
    .unwrap();
    assert!(!turn.update_plan_enabled && !turn.agent_completion_wake);
    assert_eq!(turn.tool_output_token_limit, Some(123));
    assert_eq!(
        std::fs::read(store.root().join("mods.json")).unwrap(),
        original
    );
    clients::detached("native_config-client");
    clients::release_owner(owner);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_views_follow_roster_changes_without_a_mod_event() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "roster_view",
            capabilities: &["terminal"],
            manifest: Value::Null,
            source: "export default api => api.on('terminal', ({clients}) => ({sites:{above_composer:{components:[{type:'text',id:'focus',label:'Focus',text:clients.some(client => client.id === 'roster-client' && client.focused) ? 'focused' : 'blurred'}]}}}));",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let a = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000071".parse().unwrap(),
    );
    let b = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000072".parse().unwrap(),
    );
    clients::bind("roster-a", a.clone()).unwrap();
    clients::bind("roster-b", b.clone()).unwrap();
    let entry = codex_omd::client_surface::attach(codex_omd::client_surface::ClientEntry {
        id: "roster-client".into(),
        name: "Roster client".into(),
        renderer: json!({}),
        viewport: Value::Null,
        operations: Vec::new(),
        attached_ms: 0,
        focused: false,
        terminal: Value::Null,
    });
    for owner in [&a, &b] {
        let mods = clients::for_owner(owner).unwrap();
        publish(
            &mut mods.runtime.lock().unwrap(),
            &mods.host,
            &mods.views,
            mods.terminal_owner.as_deref(),
            "start",
            Value::Null,
            || true,
        );
    }
    let text = |client: &str| {
        json!(clients::published_for(client).unwrap().view)["sites"]["above_composer"]["components"]
            [0]["text"]
            .clone()
    };
    assert_eq!(text("roster-a"), "blurred");
    assert_eq!(text("roster-b"), "blurred");
    codex_omd::client_surface::update("roster-client", None, None, Some(true), None);
    let refreshed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while text("roster-a") != "focused" || text("roster-b") != "focused" {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    drop(entry);
    clients::detached("roster-a");
    clients::detached("roster-b");
    clients::release_owner(a);
    clients::release_owner(b);
    assert!(
        refreshed.is_ok(),
        "roster focus changes must rerender every terminal owner's view"
    );
    drop(fixture);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_views_follow_client_fact_changes() {
    struct Sized(std::sync::atomic::AtomicU16);
    impl codex_omd::client_surface::ClientSurface for Sized {
        fn submit(&self, _call: codex_omd::client_surface::SurfaceCall) -> Result<(), String> {
            Err("unused".into())
        }
        fn client(&self) -> Value {
            json!({"kind": "terminal", "columns": self.0.load(std::sync::atomic::Ordering::Relaxed), "rows": 40})
        }
    }
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "client_view",
            capabilities: &["terminal"],
            manifest: Value::Null,
            source: "export default api => api.on('terminal', ({client}) => ({sites:{above_composer:{components:[{type:'text',id:'size',label:'Size',text:`${client?.columns}`}]}}}));",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let surface = Arc::new(Sized(std::sync::atomic::AtomicU16::new(160)));
    let _surface = codex_omd::client_surface::register(surface.clone());
    let owner = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000073".parse().unwrap(),
    );
    clients::bind("client-a", owner.clone()).unwrap();
    let mods = clients::for_owner(&owner).unwrap();
    publish(
        &mut mods.runtime.lock().unwrap(),
        &mods.host,
        &mods.views,
        mods.terminal_owner.as_deref(),
        "start",
        Value::Null,
        || true,
    );
    let text = || {
        json!(clients::published_for("client-a").unwrap().view)["sites"]["above_composer"]["components"][0]["text"]
            .clone()
    };
    assert_eq!(text(), "160");
    surface.0.store(200, std::sync::atomic::Ordering::Relaxed);
    codex_omd::client_surface::client_changed();
    let refreshed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while text() != "200" {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    clients::detached("client-a");
    clients::release_owner(owner);
    assert!(
        refreshed.is_ok(),
        "a terminal resize must rerender the owner's view with the new client facts"
    );
    drop(fixture);
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn headless_owner_views_get_their_own_clients_terminal_facts() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "chat_view",
            capabilities: &["terminal"],
            manifest: Value::Null,
            source: "export default api => api.on('terminal', ({client}) => ({sites:{above_composer:{components:[{type:'text',id:'chat',label:'Chat',text:`${client?.chat?.columns}`}]}}}));",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let owners = [
        ("facts-a", "00000000-0000-4000-8000-000000000074"),
        ("facts-b", "00000000-0000-4000-8000-000000000075"),
    ]
    .map(|(client, owner)| {
        (
            client,
            codex_protocol::turn_input::TerminalOwner(owner.parse().unwrap()),
        )
    });
    let mut entries = Vec::new();
    for (client, owner) in &owners {
        clients::bind(client, owner.clone()).unwrap();
        entries.push(codex_omd::client_surface::attach(
            codex_omd::client_surface::ClientEntry {
                id: (*client).into(),
                name: "Remote terminal".into(),
                renderer: json!({}),
                viewport: Value::Null,
                operations: Vec::new(),
                attached_ms: 0,
                focused: false,
                terminal: Value::Null,
            },
        ));
    }
    let chat = |columns: u16| {
        Some(
            json!({"kind": "terminal", "columns": columns, "rows": 40, "chat": {"x": 0, "y": 0, "columns": columns, "rows": 30}}),
        )
    };
    codex_omd::client_surface::update("facts-a", None, None, None, chat(90));
    codex_omd::client_surface::update("facts-b", None, None, None, chat(70));
    for (_, owner) in &owners {
        let mods = clients::for_owner(owner).unwrap();
        publish(
            &mut mods.runtime.lock().unwrap(),
            &mods.host,
            &mods.views,
            mods.terminal_owner.as_deref(),
            "start",
            Value::Null,
            || true,
        );
    }
    let text = |client: &str| {
        json!(clients::published_for(client).unwrap().view)["sites"]["above_composer"]["components"]
            [0]["text"]
            .clone()
    };
    let initial = (text("facts-a"), text("facts-b"));
    codex_omd::client_surface::update("facts-a", None, None, None, chat(120));
    let refreshed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while text("facts-a") != "120" {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    let other = text("facts-b");
    drop(entries);
    for (client, owner) in owners {
        clients::detached(client);
        clients::release_owner(owner);
    }
    assert_eq!(initial, (json!("90"), json!("70")));
    assert!(
        refreshed.is_ok(),
        "a remote client's new terminal facts must rerender its owner's view"
    );
    assert_eq!(other, "70");
    drop(fixture);
}

#[tokio::test(flavor = "multi_thread")]
async fn elicitation_redaction_isolates_threads_and_typed_ids() {
    let Some(fixture) = fixture(&[Package {
        id: "observer",
        capabilities: &["lifecycle", "approvals", "store"],
        manifest: json!({}),
        source: "export default api => api.on('elicitation_result', e => api.state.set([...(api.state.get() ?? []), e]));",
    }]) else {
        return;
    };
    let mods = mods(&fixture.core);
    let session = ExtensionData::new("session");
    let first = ExtensionData::new("first");
    let second = ExtensionData::new("second");
    first.insert(fixture.lead.clone());
    second.insert(Lead {
        thread: ThreadId::new(),
        ..fixture.lead.clone()
    });
    for (store, key, secret) in [
        (&first, "7", true),
        (&second, "7", false),
        (&first, "\"7\"", false),
    ] {
        let request = json!({"mode": "form", "requested_schema": {"properties": {"token": {"type": "string", "writeOnly": secret}}}});
        mods.intercept_elicitation(codex_extension_api::ElicitationInterceptInput {
            turn_store: store,
            turn_id: "turn",
            server: "docs",
            request_id: "7",
            request_key: key,
            request: &request,
            session_store: &session,
            thread_store: store,
        })
        .await;
    }
    mods.on_elicitation_result(codex_extension_api::ElicitationResultInput {
        turn_store: None,
        server: "docs",
        request_id: "7",
        request_key: "7",
        action: "accept",
        content: Some(&json!({"token": "cross-thread-secret"})),
        by: None,
        session_store: &session,
        thread_store: &first,
    })
    .await;
    let log = fixture
        .core
        .runtime
        .lock()
        .unwrap()
        .state("observer")
        .cloned()
        .unwrap();
    assert_eq!(log[0]["content"]["token"], "[redacted]");
    assert_eq!(mods.elicitations.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn events_publish_the_current_lead_thread_view() {
    let Some(fixture) = fixture(&[Package {
        id: "themed",
        capabilities: &["terminal"],
        manifest: json!({"state_scope": "thread"}),
        source: "export default api => { api.on('terminal', input => ({title: String(input.ledger?.thread_id)})); }",
    }]) else {
        return;
    };
    let lead = fixture.lead.thread.to_string();
    let title = || {
        fixture
            .core
            .views
            .published()
            .and_then(|view| view.view.title.clone())
    };
    delivery::lead_started(&fixture.core, &fixture.lead, None);
    fixture
        .core
        .event("session", json!({"phase": "idle", "thread_id": lead}), None)
        .await;
    assert_eq!(title().as_deref(), Some(lead.as_str()));
    let subagent = Lead {
        thread: ThreadId::new(),
        owner: "agent:child".into(),
        depth: 1,
        ..fixture.lead.clone()
    };
    fixture.core.expansion.thread_started(&subagent);
    let named = json!({"thread_id": subagent.thread.to_string()});
    fixture.core.event("tool_result", named.clone(), None).await;
    assert_eq!(title().as_deref(), Some(lead.as_str()));
    fixture
        .core
        .event("tool_result", named, Some(&subagent))
        .await;
    assert_eq!(title().as_deref(), Some(lead.as_str()));
    fixture.core.event("contract", Value::Null, None).await;
    assert_eq!(title().as_deref(), Some(lead.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::await_holding_invalid_type,
    reason = "Serialize tests that replace the shared dispatcher"
)]
async fn terminal_owner_render_dispatch_preserves_inputs_and_rejects_stale_contexts() {
    let _guard = DISPATCHER_TEST.lock().await;
    let mut registry = ExtensionRegistryBuilder::new();
    let Some(fixture) = fixture_with_registry(
        &[Package {
            id: "render_owner",
            capabilities: &["terminal"],
            manifest: json!({"settings_schema":{"type":"object","properties":{"choice":{"type":"string","default":"saved"}}}}),
            source: "export default api => { api.intercept('render', {}, event => ({tree:[{type:'text',id:'rendered',label:'Rendered',text:api.settings.choice + ':' + event.component + ':' + event.id + ':' + event.surface + ':' + event.lifecycle + ':' + event.viewport.columns + ':' + event.viewport.rows}]})); }",
        }],
        Some(&mut registry),
    ) else {
        return;
    };
    let a = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000081".parse().unwrap(),
    );
    let b = codex_protocol::turn_input::TerminalOwner(
        "00000000-0000-4000-8000-000000000082".parse().unwrap(),
    );
    for (client, owner) in [("render-a", &a), ("render-b", &b)] {
        clients::bind(client, owner.clone()).unwrap();
        let mods = clients::for_owner(owner).unwrap();
        expansion::lead_started(&mods.core, &fixture.lead, None);
        assert_eq!(
            mods.views.render_context()["thread_id"],
            fixture.lead.thread.to_string()
        );
        let started = mods.views.render_context();
        clients::select_thread(owner.clone(), &fixture.lead.thread.to_string())
            .await
            .unwrap();
        assert_eq!(mods.views.render_context(), started);
    }
    clients::configuration("render-a", json!({"action":"write","id":"render_owner","values":{"choice":"local"},"target":"terminal"})).unwrap();
    let request = |owner: &codex_protocol::turn_input::TerminalOwner, component: &str| {
        let mods = clients::for_owner(owner).unwrap();
        let generation = mods.runtime.lock().unwrap().generation();
        json!({"action":"render","context":mods.views.render_context(),"generation":generation,
            "input":{"component":component,"id":"specific-id","surface":"fullscreen","lifecycle":"live","viewport":{"columns":117,"rows":43},"owner":null,"props":{"header":"Working","kind":"exec"}}})
    };
    for component in ["spinner", "tool_call"] {
        for (client, owner, choice) in [("render-a", &a, "local"), ("render-b", &b, "saved")] {
            let request = request(owner, component);
            let result = clients::configuration(client, request.clone()).unwrap();
            assert_eq!(result["input"], request["input"]);
            assert_eq!(
                result["result"]["tree"][0]["text"],
                format!("{choice}:{component}:specific-id:fullscreen:live:117:43")
            );
            let mut stale = request.clone();
            stale["context"]["thread_id"] = json!(ThreadId::new().to_string());
            assert_eq!(
                clients::configuration(client, stale).unwrap_err(),
                "terminal_context_changed"
            );
            let mut stale = request;
            stale["generation"] = json!(u64::MAX);
            assert_eq!(
                clients::configuration(client, stale).unwrap_err(),
                "terminal_context_changed"
            );
        }
    }
    assert_eq!(
        clients::for_owner(&a)
            .unwrap()
            .views
            .published()
            .unwrap()
            .input["render_hooks"]["matchers"],
        json!([null])
    );
    let stale_owner = request(&a, "spinner");
    clients::bind("render-a", b.clone()).unwrap();
    assert_eq!(
        clients::configuration("render-a", stale_owner).unwrap_err(),
        "terminal_context_changed"
    );
    clients::bind("render-a", a.clone()).unwrap();
    let old = request(&a, "spinner");
    let mods = clients::for_owner(&a).unwrap();
    let mut another = fixture.lead.clone();
    another.thread = ThreadId::new();
    expansion::turn_started(&mods.core, &another, "other-turn").await;
    assert_eq!(
        mods.views.render_context()["thread_id"],
        another.thread.to_string()
    );
    expansion::turn_started(&mods.core, &fixture.lead, "original-turn").await;
    assert_eq!(
        clients::configuration("render-a", old).unwrap_err(),
        "terminal_context_changed"
    );
    let old = request(&a, "spinner");
    clients::configuration("render-a", json!({"action":"package","request":{"action":"disable","id":"render_owner","scope":"user","target":"terminal"}})).unwrap();
    assert_eq!(
        clients::configuration("render-a", old).unwrap_err(),
        "terminal_context_changed"
    );
    let mods = clients::for_owner(&a).unwrap();
    assert_eq!(
        mods.views.published().unwrap().input["render_hooks"]["available"],
        false
    );
    assert_eq!(
        mods.views.published().unwrap().input["render_hooks"]["matchers"],
        json!([])
    );
    assert!(clients::configuration("render-b", request(&b, "spinner")).is_ok());
    clients::detached("render-a");
    assert!(clients::configuration("render-a", request(&a, "spinner")).is_err());
    clients::detached("render-b");
    clients::release_owner(a);
    clients::release_owner(b);
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn windows_mods_see_slash_paths() {
    fn paths(at: &str, value: &Value, found: &mut Vec<String>) {
        match value {
            Value::String(text) => {
                assert!(!text.contains('\\'), "{at} has a backslash: {text}");
                if text.contains(":/") {
                    found.push(at.to_owned());
                }
            }
            Value::Array(items) => items.iter().for_each(|item| paths(at, item, found)),
            Value::Object(fields) => fields
                .iter()
                .for_each(|(name, item)| paths(&format!("{at}.{name}"), item, found)),
            _ => {}
        }
    }
    let Some(mut fixture) = fixture(&[Package {
        id: "control",
        capabilities: &["inventory", "fs.read", "exec", "os"],
        manifest: json!({"os_access": {"programs": ["git"]}}),
        source: "export default () => {}",
    }]) else {
        return;
    };
    let _manager = attach_thread(&mut fixture).await;
    let repository = fixture.lead.host.repository.clone();
    std::fs::create_dir_all(repository.join("sub/deep")).unwrap();
    std::fs::write(repository.join("sub/deep/a.txt"), "a\n").unwrap();
    let git = |arguments: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(arguments)
                .current_dir(&repository)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    let mut found = Vec::new();
    for (operation, arguments) in [
        ("session.info", Value::Null),
        (
            "process.which",
            json!({"names": ["git"], "sandbox": "none"}),
        ),
        (
            "exec.run",
            json!({"program": "git", "argv": ["ls-files", "--full-name"], "sandbox": "none"}),
        ),
        (
            "exec.run",
            json!({"program": "git", "argv": ["rev-parse", "--show-toplevel"], "sandbox": "none"}),
        ),
        ("workspace.list", json!({"path": "sub"})),
        ("workspace.stat", json!({"paths": ["sub/deep/a.txt"]})),
        ("workspace.read", json!({"paths": ["sub/deep/a.txt"]})),
        ("workspace.snapshot", json!({})),
    ] {
        let result = control_call(&fixture, Origin::Event, operation, arguments)
            .await
            .unwrap_or_else(|error| panic!("{operation}: {error}"));
        paths(operation, &result, &mut found);
    }
    for expected in [
        "session.info.cwd",
        "session.info.root",
        "process.which.found.path",
        "exec.run.program.path",
        "exec.run.stdout",
    ] {
        assert!(
            found.iter().any(|at| at == expected),
            "{expected}: {found:?}"
        );
    }
    paths("ledger", &fixture.lead.ledger(), &mut found);
    assert!(found.iter().any(|at| at == "ledger.cwd"));
}
