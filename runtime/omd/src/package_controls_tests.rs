use super::*;

fn fixture_package(
    root: &std::path::Path,
    id: &str,
    capabilities: &[&str],
    dependencies: Value,
) -> PathBuf {
    let path = root.join(id);
    std::fs::create_dir_all(&path).unwrap();
    let manifest = json!({
        "schema": 1, "id": id, "version": "1.0.0", "api": crate::MOD_API_VERSION, "entrypoint": "main.ts",
        "state_version": 1, "license": "Apache-2.0", "provenance": {"maintainer": "Fixture Author", "source": "fixture"},
        "capabilities": capabilities, "dependencies": dependencies,
    });
    std::fs::write(
        path.join("mod.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(path.join("main.ts"), "export default () => {}\n").unwrap();
    crate::canonical(&path).unwrap()
}

fn setup() -> (tempfile::TempDir, ModStore, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap();
    let store = ModStore::create(root.join("store")).unwrap();
    (temp, store, root)
}

#[test]
fn package_listing_status_matches_full_status_for_failed_loaded_and_rejected_packages() {
    let _pools = crate::mods::exclusive_pools();
    let (_temp, store, root) = setup();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    for (dir, id, scope) in [
        (&root, "shared", "user"),
        (&project, "shared", "project"),
        (&root, "fault", "user"),
    ] {
        let path = fixture_package(dir, id, &[], json!([]));
        if id == "fault" {
            let manifest = path.join("mod.json");
            let mut value: Value =
                serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
            value["requires"] = json!(["unavailable"]);
            std::fs::write(manifest, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        let inspected = ModStore::inspect_package(&path).unwrap();
        store
            .trust(
                path.clone(),
                inspected["sha256"].as_str().unwrap(),
                Vec::new(),
                scope,
            )
            .unwrap();
        store.enable(&path, true).unwrap();
    }
    let host =
        crate::ModHost::open(store.root().to_owned(), crate::ModOpenOptions::default()).unwrap();
    let full = host.status();
    assert!(
        full["mods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "shared" && row["error"].is_null())
    );
    assert!(
        full["mods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "fault" && row["error"].is_string())
    );
    assert!(
        full["rejected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "shared" && row["scope"] == "user")
    );
    let reduced = host.listing_status();
    assert_eq!(listing_key(Some(&reduced)), listing_key(Some(&full)));
    assert_eq!(
        list(&store, Some(&reduced)).unwrap(),
        list(&store, Some(&full)).unwrap()
    );
}

#[test]
fn install_enable_disable_and_remove_through_previewed_controls() {
    let (_temp, store, root) = setup();
    let path = fixture_package(&root, "sample_mod", &["commands"], json!([]));
    let install = preview(
        &store,
        json!({"action": "install", "source": {"kind": "local", "path": path}}),
    )
    .unwrap();
    assert!(install.public["identity_warning"].is_null());
    assert_eq!(
        (
            install.public["id"].as_str(),
            install.public["grants_added"].clone()
        ),
        (Some("sample_mod"), json!(["commands"]))
    );
    assert!(install.public.get("confirmation").is_none());
    assert!(
        !install
            .public
            .to_string()
            .contains(install.control.confirmation.as_deref().unwrap())
    );
    assert_eq!(
        apply(&store, &install.control).unwrap()["status"],
        "applied"
    );

    let listed = list(&store, None).unwrap();
    let package = &listed["packages"][0];
    assert_eq!(
        (
            package["id"].as_str(),
            package["enabled"].as_bool(),
            package["compatible"].as_bool()
        ),
        (Some("sample_mod"), Some(false), Some(true))
    );
    let generation = listed["generation"].as_u64().unwrap();
    assert_eq!(
        list_fields(&store, None, Value::Null, None, None).unwrap(),
        listed
    );
    let narrow = list_fields(
        &store,
        None,
        json!({"fields": ["id", "enabled"]}),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        (narrow["packages"].clone(), narrow["generation"].as_u64()),
        (
            json!([{"id": "sample_mod", "enabled": false}]),
            Some(generation)
        )
    );
    for invalid in [
        json!({}),
        json!({"fields": "id"}),
        json!({"fields": [], "page": 1}),
    ] {
        assert!(list_fields(&store, None, invalid, None, None).is_err());
    }

    let enable = preview(
        &store,
        json!({"action": "enable", "id": "sample_mod", "expected_generation": generation}),
    )
    .unwrap();
    assert_eq!(enable.control.target, "shared");
    apply(&store, &enable.control).unwrap();
    assert_eq!(list(&store, None).unwrap()["packages"][0]["enabled"], true);

    let disable = preview(&store, json!({"action": "disable", "id": "sample_mod"})).unwrap();
    let reset = preview(&store, json!({"action": "reset", "id": "sample_mod"})).unwrap();
    assert_eq!(reset.control.target, "terminal");
    apply(&store, &disable.control).unwrap();
    assert_eq!(list(&store, None).unwrap()["packages"][0]["enabled"], false);

    let remove = preview(&store, json!({"action": "remove", "id": "sample_mod"})).unwrap();
    apply(&store, &remove.control).unwrap();
    assert_eq!(list(&store, None).unwrap()["packages"], json!([]));
}

#[test]
fn installing_turned_on_lists_every_grant_and_reports_an_enable_failure() {
    let (_temp, store, root) = setup();
    let path = fixture_package(&root, "sample_mod", &["commands"], json!([]));
    let install = |enable: bool| {
        preview(
            &store,
            json!({"action": "install", "source": {"kind": "local", "path": path}, "enable": enable}),
        )
        .unwrap()
    };
    apply(&store, &install(false).control).unwrap();
    assert_eq!(install(false).public["grants_added"], json!([]));
    assert_eq!(install(true).public["grants_added"], json!(["commands"]));

    let manifest = path.join("mod.json");
    let mut value: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    value["services"] = json!({"imports": [{"name": "shared.absent", "version": "^1.0.0"}]});
    value["capabilities"] = json!(["commands", "services"]);
    std::fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();
    let applied = apply(&store, &install(true).control).unwrap();
    assert_eq!(
        (&applied["status"], &applied["enabled"]),
        (&json!("applied"), &json!(false))
    );
    assert!(applied["reason"].is_string());
    assert_eq!(list(&store, None).unwrap()["packages"][0]["enabled"], false);
}

#[test]
fn stale_previews_and_invalid_requests_are_refused() {
    let (_temp, store, root) = setup();
    let path = fixture_package(&root, "sample_mod", &["commands"], json!([]));
    let install = preview(
        &store,
        json!({"action": "install", "source": {"kind": "local", "path": path}}),
    )
    .unwrap();
    let again = preview(
        &store,
        json!({"action": "install", "source": {"kind": "local", "path": path}}),
    )
    .unwrap();
    apply(&store, &install.control).unwrap();
    assert!(
        apply(&store, &again.control)
            .unwrap_err()
            .to_string()
            .starts_with("package_state_changed")
    );
    assert!(
        preview(
            &store,
            json!({"action": "enable", "target": "shared", "id": "sample_mod", "expected_generation": 0})
        )
        .is_err()
    );
    assert!(
        preview(
            &store,
            json!({"action": "enable", "target": "shared", "id": "missing"})
        )
        .is_err()
    );
    assert!(preview(&store, json!({"action": "explode", "id": "sample_mod"})).is_err());
    assert!(preview(&store, json!({"action": "install"})).is_err());
    assert!(
        preview(
            &store,
            json!({"action": "install", "source": {"kind": "repository", "repository": "x"}})
        )
        .is_err()
    );
}

#[test]
fn dependency_trees_preview_every_grant_and_install_as_confirmed() {
    let (_temp, store, root) = setup();
    let library = fixture_package(&root, "library_mod", &["store"], json!([]));
    let integrity = ModStore::inspect_package(&library).unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let index = root.join("index.json");
    std::fs::write(
        &index,
        serde_json::to_vec(&json!({"schema": 1, "packages": {"library_mod": [
            {"version": "1.0.0", "source": {"kind": "local", "path": library}, "integrity": integrity}]}}))
        .unwrap(),
    )
    .unwrap();
    let dependent = fixture_package(
        &root,
        "dependent_mod",
        &["commands"],
        json!([{"id": "library_mod", "version": "^1.0.0"}]),
    );
    let request = json!({"action": "install", "source": {"kind": "local", "path": dependent}, "index": index});
    let preview = preview(&store, request).unwrap();
    assert_eq!(preview.public["id"], "dependent_mod");
    assert_eq!(
        preview.public["grants_added"],
        json!(["commands", "library_mod:store"])
    );
    apply(&store, &preview.control).unwrap();
    let installed = list(&store, None).unwrap();
    assert_eq!(installed["packages"].as_array().unwrap().len(), 2);
    fixture_package(
        &root,
        "dependent_mod",
        &["commands", "network"],
        json!([{"id": "library_mod", "version": "^1.0.0"}]),
    );
    let update =
        super::preview(&store, json!({"action": "update", "id": "dependent_mod"})).unwrap();
    assert_eq!(update.public["grants_added"], json!(["network"]));
    apply(&store, &update.control).unwrap();
}

#[test]
fn trusted_selections_toggle_retrust_and_report_session_state() {
    let (_temp, store, root) = setup();
    let path = fixture_package(&root, "author_mod", &["commands"], json!([]));
    let sha256 = |path: &PathBuf| {
        ModStore::inspect_package(path).unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    store
        .trust(
            path.clone(),
            &sha256(&path),
            vec!["commands".into()],
            "user",
        )
        .unwrap();
    let enable = preview(
        &store,
        json!({"action": "enable", "target": "shared", "id": "author_mod"}),
    )
    .unwrap();
    assert_eq!(enable.public["grants_added"], json!(["commands"]));
    apply(&store, &enable.control).unwrap();
    let idle = json!({"mods": [], "rejected": [], "reload_error": null});
    let package = list(&store, Some(&idle)).unwrap()["packages"][0].clone();
    assert_eq!(
        (
            &package["source"],
            &package["effective"],
            &package["pending"]
        ),
        (&json!("selection"), &json!(false), &json!("reload"))
    );

    fixture_package(&root, "author_mod", &["commands", "store"], json!([]));
    assert!(
        list(&store, None).unwrap()["packages"][0]["failed"]
            .as_str()
            .unwrap()
            .starts_with("capability_denied")
    );
    let trust = preview(&store, json!({"action": "trust", "id": "author_mod"})).unwrap();
    assert_eq!(trust.public["grants_added"], json!(["store"]));
    apply(&store, &trust.control).unwrap();
    let running = json!({"mods": [{"id": "author_mod", "scope": "user", "sha256": sha256(&path),
        "error": null}], "rejected": [], "reload_error": null});
    let package = list(&store, Some(&running)).unwrap()["packages"][0].clone();
    assert_eq!(
        (
            &package["enabled"],
            &package["effective"],
            &package["pending"],
            &package["failed"]
        ),
        (&json!(true), &json!(true), &Value::Null, &Value::Null)
    );

    let copy = root.join("managed_copy");
    std::fs::create_dir(&copy).unwrap();
    for name in ["mod.json", "main.ts"] {
        std::fs::copy(path.join(name), copy.join(name)).unwrap();
    }
    let install = preview(
        &store,
        json!({"action": "install", "source": {"kind": "local", "path": crate::canonical(&copy).unwrap()}, "scope": "project"}),
    )
    .unwrap();
    apply(&store, &install.control).unwrap();
    let disable = preview(
        &store,
        json!({"action": "disable", "target": "shared", "id": "author_mod"}),
    )
    .unwrap();
    apply(&store, &disable.control).unwrap();
    assert!(
        list(&store, None).unwrap()["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|package| package["scope"] == "user"
                && package["source"] == "selection"
                && package["enabled"] == false)
    );
    let enable = preview(
        &store,
        json!({"action": "enable", "target": "shared", "id": "author_mod"}),
    )
    .unwrap();
    apply(&store, &enable.control).unwrap();

    let before = list(&store, None).unwrap()["generation"].as_u64().unwrap();
    assert!(reload(&store).unwrap()["generation"].as_u64().unwrap() > before);
    let disable = preview(
        &store,
        json!({"action": "disable", "target": "shared", "id": "author_mod"}),
    )
    .unwrap();
    apply(&store, &disable.control).unwrap();
    assert_eq!(
        list(&store, Some(&running)).unwrap()["packages"][0]["pending"],
        "reload"
    );
}

#[test]
fn listing_offers_host_routes_and_marks_required_selections() {
    let (_temp, store, root) = setup();
    let path = fixture_package(&root, "routed_mod", &["commands"], json!([]));
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(path.join("mod.json")).unwrap()).unwrap();
    let setting = json!({"type": "string", "title": "Route", "description": "Where it runs", "choices": "routes"});
    manifest["settings_schema"] = json!({"type": "object", "properties": {"route": setting}});
    std::fs::write(path.join("mod.json"), manifest.to_string()).unwrap();
    let sha256 = ModStore::inspect_package(&path).unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    store
        .trust(path.clone(), &sha256, vec!["commands".into()], "user")
        .unwrap();
    store.require(&path).unwrap();
    let repository = root.join("repo");
    let grant = |name: &str, listed: &Path| {
        let path = root.join(format!("{name}.json"));
        let hash = crate::sha256_hex(listed.as_os_str().as_encoded_bytes());
        std::fs::write(&path, json!({"repositories": [hash]}).to_string()).unwrap();
        json!({"name": name, "roles": ["worker"], "mods": ["routed_mod"], "grant": {"path": path}})
    };
    std::fs::write(
        store.root().join("host.json"),
        json!({"routes": [{"name": "open", "roles": ["worker"]}, {"name": "lead", "roles": ["lead"]},
            {"name": "scoped", "roles": ["worker"], "mods": ["routed_mod"]},
            {"name": "other", "roles": ["worker"], "mods": ["another_mod"]},
            grant("plan-here", &repository), grant("plan-elsewhere", &root.join("elsewhere"))]})
        .to_string(),
    )
    .unwrap();
    let listed = list_fields(&store, None, Value::Null, Some(&repository), None).unwrap();
    let package = &listed["packages"][0];
    assert_eq!(package["required"], true);
    assert_eq!(
        package["settings_schema"]["properties"]["route"],
        json!({"type": "string", "title": "Route", "description": "Where it runs", "choices": "routes",
            "enum": ["open", "scoped", "plan-here"]})
    );

    manifest["settings_schema"]["properties"]["route"] =
        json!({"type": "number", "choices": "routes"});
    std::fs::write(path.join("mod.json"), manifest.to_string()).unwrap();
    assert!(
        ModStore::inspect_package(&path)
            .unwrap_err()
            .to_string()
            .contains("invalid_setting_choices")
    );
}

#[test]
fn route_choices_add_connected_provider_lead_routes_that_workers_accept() {
    set_connected_models(|_terminal_owner, provider, model| {
        provider == "fixture-provider" && model == "fixture-live"
    });
    let (_temp, store, root) = setup();
    let path = fixture_package(&root, "routed_mod", &["commands"], json!([]));
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(path.join("mod.json")).unwrap()).unwrap();
    manifest["settings_schema"] =
        json!({"type": "object", "properties": {"route": {"type": "string", "choices": "routes"}}});
    std::fs::write(path.join("mod.json"), manifest.to_string()).unwrap();
    let sha256 = ModStore::inspect_package(&path).unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    store
        .trust(path.clone(), &sha256, vec!["commands".into()], "user")
        .unwrap();
    store.require(&path).unwrap();
    let repository = root.join("repo");
    let revoked = root.join("revoked.json");
    std::fs::write(&revoked, json!({"repositories": []}).to_string()).unwrap();
    let lead = |name: &str, model: &str, extra: Value| {
        let mut route = json!({"name": name, "provider": "fixture-provider", "model": model, "roles": ["lead"]});
        route
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        route
    };
    std::fs::write(
        store.root().join("host.json"),
        json!({"routes": [
            {"name": "worker", "roles": ["worker"]},
            lead("connected", "fixture-live", json!({})),
            lead("connected-mine", "fixture-live", json!({"mods": ["routed_mod"]})),
            lead("connected-theirs", "fixture-live", json!({"mods": ["another_mod"]})),
            lead("connected-revoked", "fixture-live", json!({"grant": {"path": revoked}})),
            lead("disconnected", "fixture-gone", json!({})),
            lead("both-roles", "fixture-live", json!({"roles": ["lead", "worker"], "mods": ["another_mod"]})),
            {"name": "other-provider", "provider": "elsewhere", "model": "fixture-live", "roles": ["lead"]}]})
        .to_string(),
    )
    .unwrap();
    let listed = list_fields(&store, None, Value::Null, Some(&repository), None).unwrap();
    assert_eq!(
        listed["packages"][0]["settings_schema"]["properties"]["route"]["enum"],
        json!(["worker", "connected", "connected-mine"])
    );
}

#[test]
fn index_pages_follow_the_cursor_to_the_last_entry() {
    let (_temp, store, root) = setup();
    let library = fixture_package(&root, "library_mod", &["store"], json!([]));
    let index = root.join("index.json");
    let packages = (0..5)
        .map(|n| {
            (
                format!("mod_{n}"),
                json!([{"version": "1.0.0", "source": {"kind": "local", "path": library}, "integrity": "0".repeat(64)}]),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    std::fs::write(
        &index,
        serde_json::to_vec(&json!({"schema": 1, "packages": packages})).unwrap(),
    )
    .unwrap();
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let page = super::index(
            &store,
            json!({"index": index, "limit": 2, "cursor": cursor}),
        )
        .unwrap();
        assert_eq!(page["total"], 5);
        ids.extend(
            page["packages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["id"].clone()),
        );
        cursor = page["cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(ids, ["mod_0", "mod_1", "mod_2", "mod_3", "mod_4"]);
    let error = super::index(&store, json!({"index": index, "limit": 0})).unwrap_err();
    assert!(
        error.to_string().contains("package_arguments_invalid"),
        "{error}"
    );
}

#[test]
fn same_id_project_selection_warns_about_shared_authority() {
    let (_temp, store, root) = setup();
    for (base, scope) in [(&root, "user"), (&root.join("project"), "project")] {
        let path = fixture_package(base, "same_id", &["commands"], json!([]));
        let digest = ModStore::inspect_package(&path).unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        store
            .trust(path, &digest, vec!["commands".into()], scope)
            .unwrap();
    }
    let preview = preview(
        &store,
        json!({"action":"enable","id":"same_id","scope":"project"}),
    )
    .unwrap();
    assert!(
        preview.public["identity_warning"]
            .as_str()
            .unwrap()
            .contains("share storage and owned credential authority")
    );
}

#[test]
fn listing_reports_maintainer_and_contributes_of_off_packages() {
    let (_temp, store, root) = setup();
    let plain = fixture_package(&root, "plain_mod", &["commands"], json!([]));
    let path = fixture_package(&root, "contributing_mod", &["commands"], json!([]));
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(path.join("mod.json")).unwrap()).unwrap();
    let contributes = json!({"commands": [{"name": "review-all", "description": "Review every file"}],
        "keys": [{"key": "ctrl+r", "description": "Open the review"}]});
    for (value, accepted) in [
        (
            json!({"commands": [{"name": "/review", "description": "Review"}]}),
            false,
        ),
        (
            json!({"keys": [{"key": "ctrl+r", "description": ""}]}),
            false,
        ),
        (json!({"keys": [], "panes": []}), false),
        (contributes.clone(), true),
    ] {
        manifest["contributes"] = value;
        std::fs::write(path.join("mod.json"), manifest.to_string()).unwrap();
        let previewed = preview(
            &store,
            json!({"action": "install", "source": {"kind": "local", "path": path}}),
        );
        assert_eq!(previewed.is_ok(), accepted, "{manifest}");
        if let Ok(previewed) = previewed {
            apply(&store, &previewed.control).unwrap();
        }
    }
    let install = preview(
        &store,
        json!({"action": "install", "source": {"kind": "local", "path": plain}}),
    )
    .unwrap();
    apply(&store, &install.control).unwrap();
    let listed = list_fields(
        &store,
        None,
        json!({"fields": ["id", "enabled", "maintainer", "contributes"]}),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        listed["packages"],
        json!([
            {"id": "contributing_mod", "enabled": false, "maintainer": "Fixture Author", "contributes": contributes},
            {"id": "plain_mod", "enabled": false, "maintainer": "Fixture Author", "contributes": {"commands": [], "keys": []}},
        ])
    );
}
