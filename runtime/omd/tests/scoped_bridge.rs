#![allow(clippy::unwrap_used, clippy::expect_used)]

use codex_omd::ModHostCallback;
use codex_omd::ModInvokeOptions;
use codex_omd::ModOpenOptions;
use codex_omd::data_store::{DataStore, Origin, StoreProvenance};
use codex_omd::scoped_data::{ScopedDataHost, ScopedDataHosts};
use codex_omd::{ModHost, ModStore};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

#[path = "support/files.rs"]
mod files;

fn dispatch(
    data: &mut ScopedDataHost,
    stored: &DataStore<'_>,
    repo: &Path,
    operation: &str,
    arguments: Value,
    readable: bool,
) -> std::io::Result<Value> {
    match operation {
        "workspace.read" if readable => {
            let bytes = fs::read(repo.join("fact.txt"))?;
            Ok(
                json!({"files":{"fact.txt":{"text":String::from_utf8(bytes.clone()).unwrap(),"sha256":codex_omd::sha256_hex(&bytes)}}}),
            )
        }
        "workspace.read" => Err(std::io::Error::other("workspace_read_denied")),
        operation if operation.starts_with("store.") => stored.call(operation, arguments),
        _ => data.call(operation, arguments, || true),
    }
}

#[test]
fn independent_component_uses_scoped_data_context_and_cli_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let root = codex_omd::canonical(temp.path()).unwrap();
    let repo = root.join("repo");
    let home = root.join("home");
    let plugin = root.join("plugin");
    let component = plugin.join("component");
    for path in [
        &repo,
        &home.join("sessions"),
        &plugin.join(".codex-plugin"),
        &component,
    ] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(repo.join("fact.txt"), "A scoped fact.\n").unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../mods/examples/scoped_data");
    for file in ["index.ts", "mod.json"] {
        fs::copy(source.join(file), component.join(file)).unwrap();
    }
    let store_path = root.join("store");
    let store = ModStore::create(store_path.clone()).unwrap();
    let inspected = ModStore::inspect_package(&component).unwrap();
    let hash = inspected["sha256"].as_str().unwrap();
    fs::write(
        plugin.join(".codex-plugin/omd.json"),
        json!({"schema":1,"component":"component","sha256":hash}).to_string(),
    )
    .unwrap();
    assert_eq!(
        codex_omd::plugin_component::inspect(&plugin).unwrap()["package"]["sha256"],
        hash
    );
    store
        .trust(
            component.clone(),
            hash,
            serde_json::from_value(inspected["manifest"]["capabilities"].clone()).unwrap(),
            "user",
        )
        .unwrap();
    store.enable(&component, true).unwrap();
    let mut host = ModHost::open(store_path.clone(), ModOpenOptions::default()).unwrap();
    assert_eq!(host.commands().len(), 4, "{}", host.status());
    let mut data = ScopedDataHost::new(
        store_path.clone(),
        repo.clone(),
        Some(home.join("sessions")),
        None,
        "example_scoped_data".into(),
        "user-command".into(),
        hash.to_owned(),
    )
    .unwrap();
    let repository_key = codex_omd::sha256_hex(repo.as_os_str().as_encoded_bytes());
    let stored = DataStore {
        root: &store_path,
        repository_key: &repository_key,
        owner: "example_scoped_data",
        provenance: StoreProvenance {
            r#mod: "example_scoped_data".into(),
            source_sha256: hash.to_owned(),
            thread_id: Some("user-command".into()),
            origin: Origin::UserCommand,
            at: 1,
        },
    };
    let generation = host.generation();
    let retained = host
        .invoke(
            "example_scoped_data",
            generation,
            "command",
            "retain",
            Value::Null,
            ModInvokeOptions {
                host: ModHostCallback::Own(&mut |call| {
                    dispatch(
                        &mut data,
                        &stored,
                        &repo,
                        &call.operation,
                        call.arguments,
                        true,
                    )
                }),
                ..ModInvokeOptions::default()
            },
        )
        .unwrap();
    assert_eq!(retained["revision"], 1);
    let frozen = host
        .invoke(
            "example_scoped_data",
            generation,
            "command",
            "freeze",
            Value::Null,
            ModInvokeOptions {
                host: ModHostCallback::Own(&mut |call| {
                    dispatch(
                        &mut data,
                        &stored,
                        &repo,
                        &call.operation,
                        call.arguments,
                        true,
                    )
                }),
                ..ModInvokeOptions::default()
            },
        )
        .unwrap();
    assert_eq!(frozen["sha256"].as_str().unwrap().len(), 64);
    let context = host
        .invoke(
            "example_scoped_data",
            generation,
            "context",
            "",
            json!({}),
            ModInvokeOptions {
                host: ModHostCallback::Own(&mut |call| {
                    dispatch(
                        &mut data,
                        &stored,
                        &repo,
                        &call.operation,
                        call.arguments,
                        true,
                    )
                }),
                ..ModInvokeOptions::default()
            },
        )
        .unwrap();
    assert!(context["text"].as_str().unwrap().contains("A scoped fact."));
    let snapshot = json!({"reference":codex_omd::sha256_hex(b"snapshot"),"sha256":codex_omd::sha256_hex(b"snapshot")});
    let worker = host.invoke("example_scoped_data", generation, "tool", "worker", json!({}), ModInvokeOptions { host: ModHostCallback::Own(&mut |call| match call.operation.as_str() {
            "workspace.snapshot" => Ok(json!({"snapshot":snapshot,"candidate_sha256":snapshot["sha256"]})),
            "routes.list" => Ok(json!([{"name":"reviewer","roles":["worker"],"available":true}])),
            "agents.spawn" => {
                assert_eq!(call.arguments["workspace"], "read_only");
                assert_eq!(call.arguments["snapshot"], snapshot);
                Ok(json!({"handle":"fixture-worker","route":"reviewer","permissions":"read_only"}))
            }
            "agents.wait" => {
                assert_eq!(call.arguments["consume"], true);
                Ok(json!({"status":"completed","text":"A scoped fact.","consumed":true,
                    "evidence":{"reference":"native-thread:fixture-worker","sha256":codex_omd::sha256_hex(b"A scoped fact.")}}))
            }
            _ => dispatch(&mut data, &stored, &repo, &call.operation, call.arguments, true),
        }), ..ModInvokeOptions::default() }).unwrap();
    assert_eq!(worker["worker"]["status"], "completed");
    let mut denied_calls = Vec::new();
    let denied = host.invoke(
        "example_scoped_data",
        generation,
        "command",
        "retain",
        Value::Null,
        ModInvokeOptions {
            host: ModHostCallback::Own(&mut |call| {
                denied_calls.push(call.operation.clone());
                dispatch(
                    &mut data,
                    &stored,
                    &repo,
                    &call.operation,
                    call.arguments,
                    false,
                )
            }),
            ..ModInvokeOptions::default()
        },
    );
    assert!(denied.is_err());
    assert_eq!(denied_calls, ["workspace.read"]);
    drop(host);
    let mut resumed = ModHost::open(store_path.clone(), ModOpenOptions::default()).unwrap();
    let mut data = ScopedDataHost::new(
        store_path.clone(),
        repo.clone(),
        Some(home.join("sessions")),
        None,
        "example_scoped_data".into(),
        "user-command".into(),
        hash.to_owned(),
    )
    .unwrap();
    let context = resumed
        .invoke(
            "example_scoped_data",
            resumed.generation(),
            "context",
            "",
            json!({}),
            ModInvokeOptions {
                host: ModHostCallback::Own(&mut |call| {
                    dispatch(
                        &mut data,
                        &stored,
                        &repo,
                        &call.operation,
                        call.arguments,
                        true,
                    )
                }),
                ..ModInvokeOptions::default()
            },
        )
        .unwrap();
    assert!(context["text"].as_str().unwrap().contains("fixture-fact"));
    if cfg!(windows) {
        // The rest lists sessions, which Windows refuses.
        return;
    }
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_omd"))
            .args([
                "example-sessions",
                "--repo",
                repo.to_str().unwrap(),
                "--store",
                store_path.to_str().unwrap(),
                "--home",
                home.to_str().unwrap(),
            ])
            .output()
            .unwrap()
    };
    let output = run();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["sessions"], json!([]));
    store.enable(&component, false).unwrap();
    assert!(
        data.call("evidence.read", json!({"reference":frozen}), || true)
            .is_err()
    );
    assert!(!run().status.success());
    store.enable(&component, true).unwrap();
    let bound = data.binding.generation;
    let listing = json!({"limit": 1});
    let mut listed = 0;
    let mut bytes = 0;
    while bytes <= 1_048_576 {
        let page = data
            .call("sessions.list", listing.clone(), || true)
            .unwrap();
        bytes += serde_json::to_vec(&page).unwrap().len();
        listed += 1;
    }
    assert!(listed > 1 && data.binding.generation > bound);
    let mut hosts = ScopedDataHosts::new(
        store_path.clone(),
        repo.clone(),
        Some(home.join("sessions")),
        None,
        "user-command".into(),
    );
    let owner = "example_scoped_data";
    hosts
        .call(owner, hash, "sessions.list", listing.clone(), || true)
        .unwrap();
    let stale = "0".repeat(64);
    let error = hosts
        .call(owner, &stale, "sessions.list", listing.clone(), || true)
        .unwrap_err();
    assert_eq!(error.to_string(), "data_source_not_selected");
    hosts
        .call(owner, hash, "sessions.list", listing, || true)
        .unwrap();
    let mut changed_selection = ScopedDataHost::new(
        store_path.clone(),
        repo.clone(),
        Some(home.join("sessions")),
        None,
        "example_scoped_data".into(),
        "user-command".into(),
        hash.to_owned(),
    )
    .unwrap();
    assert!(
        changed_selection
            .call("evidence.read", json!({"reference":frozen}), || true)
            .is_err()
    );
    fs::write(component.join("index.ts"), "changed").unwrap();
    assert!(codex_omd::plugin_component::inspect(&plugin).is_err());
    fs::remove_dir_all(&component).unwrap();
    files::link_folder(&repo, &component);
    assert!(codex_omd::plugin_component::inspect(&plugin).is_err());
}

#[test]
fn installed_plugin_components_list_and_install_enabled_in_one_apply() {
    let temp = tempfile::tempdir().unwrap();
    let home = codex_omd::canonical(temp.path()).unwrap().join("codex");
    let plugin = home.join("plugins/cache/market/demo/1.2.0");
    fs::create_dir_all(plugin.join(".codex-plugin")).unwrap();
    fs::create_dir_all(plugin.join("mod")).unwrap();
    fs::create_dir_all(home.join("plugins/cache/market/plain/1.0.0")).unwrap();
    fs::write(
        home.join("config.toml"),
        "[plugins.\"demo@market\"]\nenabled = true\n[plugins.\"plain@market\"]\nenabled = true\n",
    )
    .unwrap();
    fs::write(
        plugin.join("mod/mod.json"),
        json!({"schema": 1, "id": "plugin_demo", "version": "1.0.0", "api": codex_omd::MOD_API_VERSION,
            "entrypoint": "main.ts", "state_version": 1, "description": "Demo", "license": "MIT",
            "provenance": {"maintainer": "Demo Author", "source": "demo"}, "capabilities": ["commands"],
            "contributes": {"commands": [{"name": "demo", "description": "Run the demo"}]}})
        .to_string(),
    )
    .unwrap();
    fs::write(plugin.join("mod/main.ts"), "export default () => {}\n").unwrap();
    let hash = ModStore::inspect_package(&plugin.join("mod")).unwrap()["sha256"].clone();
    fs::write(
        plugin.join(".codex-plugin/omd.json"),
        json!({"schema": 1, "component": "mod", "sha256": hash}).to_string(),
    )
    .unwrap();
    let store = ModStore::create(temp.path().join("store")).unwrap();
    let component = json!({"plugin": "demo", "marketplace": "market", "version": "1.2.0",
        "id": "plugin_demo", "description": "Demo", "sha256": hash, "error": null});
    let listed = |installed: bool| {
        let mut expected = component.clone();
        expected["installed"] = json!(installed);
        expected["enabled"] = json!(installed);
        assert_eq!(
            codex_omd::plugin_component::components(&store, &home).unwrap(),
            json!({"components": [expected]})
        );
    };
    listed(false);
    unsafe { std::env::set_var("CODEX_HOME", &home) };
    let install = codex_omd::package_controls::preview(
        &store,
        json!({"action": "install", "source": {"kind": "plugin", "plugin": "demo"}, "enable": true}),
    )
    .unwrap();
    assert_eq!(
        (&install.public["id"], &install.public["changes"]["enabled"]),
        (&json!("plugin_demo"), &json!(true))
    );
    codex_omd::package_controls::apply(&store, &install.control).unwrap();
    listed(true);
    let package = &codex_omd::package_controls::list(&store, None).unwrap()["packages"][0];
    assert_eq!(
        (
            &package["enabled"],
            &package["maintainer"],
            &package["contributes"]["commands"][0]["name"]
        ),
        (&json!(true), &json!("Demo Author"), &json!("demo"))
    );
    fs::write(
        home.join("config.toml"),
        "[plugins.\"demo@market\"]\nenabled = false\n",
    )
    .unwrap();
    assert_eq!(
        codex_omd::plugin_component::components(&store, &home).unwrap(),
        json!({"components": []})
    );
    fs::remove_dir_all(&plugin).unwrap();
    let package = &codex_omd::package_controls::list(&store, None).unwrap()["packages"][0];
    assert_eq!(
        (&package["enabled"], &package["failed"]),
        (&json!(true), &Value::Null)
    );
}
