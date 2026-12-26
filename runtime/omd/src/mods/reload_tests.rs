use super::*;

#[test]
fn glob_matches_any_run_of_characters() {
    for (pattern, text, expected) in [
        ("*", "", true),
        ("*", "anything", true),
        ("service:x/*", "service:x/read", true),
        ("service:x/*", "service:y/read", false),
        ("a*b*c", "abc", true),
        ("a*b*c", "a-b-b-c", true),
        ("a*b*c", "acb", false),
        ("a*a", "a", false),
        ("exact", "exact", true),
        ("exact", "exactly", false),
    ] {
        assert_eq!(glob(pattern, text), expected, "{pattern} vs {text}");
    }
}

#[test]
fn only_an_exact_rethrow_of_next_is_excused() {
    let frames = "\n    at handler (mod.js:1:1)\n    at async next (runner.js:2:2)";
    let downstream = "tool_result_unavailable: succeeded";
    assert!(rethrown(
        &format!("Error: {downstream}{frames}"),
        downstream
    ));
    assert!(!rethrown(
        &format!("Error: {downstream}: TypeError: x is undefined{frames}"),
        downstream
    ));
    assert!(!rethrown(&format!("Error: other{frames}"), downstream));
    assert!(!rethrown("Error: anything", ""));
}

#[test]
fn raw_frame_authority_poll_skips_reads_but_detects_rewrites() {
    let _pools = crate::mods::exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap().join("store");
    ModStore::create(root.clone()).unwrap();
    let mut host = ModHost::open(root.clone(), ModOpenOptions::default()).unwrap();
    let reads = store::READS.get();
    for _ in 0..100 {
        assert!(!host.refresh(&|| true).unwrap());
    }
    assert_eq!(store::READS.get(), reads);
    let path = root.join("mods.json");
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"invalid").unwrap();
    assert!(host.refresh(&|| true).is_err());
    assert!(host.refresh(&|| true).is_err());
    std::fs::write(&path, original).unwrap();
    assert!(!host.refresh(&|| true).unwrap());
    let moved = root.join("moved.json");
    std::fs::rename(&path, &moved).unwrap();
    crate::test_files::link_folder(&moved, &path);
    assert!(host.refresh(&|| true).is_err());
}

#[test]
fn callback_authority_rechecks_competing_user_packages() {
    let _pools = crate::mods::exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap();
    let store = ModStore::create(root.join("store")).unwrap();
    for id in ["owner", "other"] {
        let path = root.join(id);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("mod.json"), json!({"schema":1,"id":id,"version":"1.0.0","api":MOD_API_VERSION,"state_version":1,"capabilities":["commands"]}).to_string()).unwrap();
        std::fs::write(
            path.join("index.ts"),
            "export default api => api.command('hello', () => 'hi')",
        )
        .unwrap();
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
    }
    let mut host = ModHost::open(root.join("store"), ModOpenOptions::default()).unwrap();
    let loaded = host.loaded["owner"].clone();
    host.check_callback_authority(&loaded.package.id, &loaded.selection)
        .unwrap();
    let path = root.join("other/mod.json");
    let original = std::fs::read(&path).unwrap();
    let mut manifest: Value = serde_json::from_slice(&original).unwrap();
    manifest["id"] = json!("owner");
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(
        host.check_callback_authority(&loaded.package.id, &loaded.selection)
            .is_err()
    );
    std::fs::write(&path, b"invalid").unwrap();
    host.check_callback_authority(&loaded.package.id, &loaded.selection)
        .unwrap();
    std::fs::write(&path, original).unwrap();
    host.check_callback_authority(&loaded.package.id, &loaded.selection)
        .unwrap();
}

#[test]
fn callback_authority_checks_reuse_the_cached_authority() {
    let _pools = crate::mods::exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let base = crate::canonical(temp.path()).unwrap();
    let package = base.join("hello");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(package.join("mod.json"), serde_json::to_vec(&json!({"schema": 1, "id": "hello",
        "version": "1.0.0", "api": MOD_API_VERSION, "state_version": 1, "capabilities": ["commands"],
        "license": "Apache-2.0", "provenance": {"maintainer": "Fixture", "source": "fixture"}})).unwrap()).unwrap();
    std::fs::write(
        package.join("index.ts"),
        "export default api => api.command('hello', () => 'hi')",
    )
    .unwrap();
    let store = ModStore::create(base.join("store")).unwrap();
    let sha256 = ModStore::inspect_package(&package).unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    store
        .trust(package.clone(), &sha256, vec!["commands".into()], "project")
        .unwrap();
    store.enable(&package, true).unwrap();
    let mut host = ModHost::open(base.join("store"), ModOpenOptions::default()).unwrap();
    let loaded = host.loaded["hello"].clone();
    host.check_callback_authority(&loaded.package.id, &loaded.selection)
        .unwrap();
    let reads = store::READS.get();
    for _ in 0..100 {
        host.check_callback_authority(&loaded.package.id, &loaded.selection)
            .unwrap();
    }
    assert_eq!(store::READS.get(), reads);
    std::fs::write(package.join("index.ts"), "export default () => {}").unwrap();
    for verdict in host.callback_verdicts.values_mut() {
        verdict.0 -= VERDICT_REFRESH;
    }
    assert!(
        host.check_callback_authority(&loaded.package.id, &loaded.selection)
            .unwrap_err()
            .to_string()
            .contains("source_changed")
    );
}

#[test]
fn user_source_edits_keep_authority_and_reload_the_current_digest() {
    let _pools = crate::mods::exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let base = crate::canonical(temp.path()).unwrap();
    let package = base.join("hello");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(package.join("mod.json"), serde_json::to_vec(&json!({"schema": 1, "id": "hello",
        "version": "1.0.0", "api": MOD_API_VERSION, "state_version": 1, "capabilities": ["commands"],
        "license": "Apache-2.0", "provenance": {"maintainer": "Fixture", "source": "fixture"}})).unwrap()).unwrap();
    std::fs::write(
        package.join("index.ts"),
        "export default api => api.command('hello', () => 'hi')",
    )
    .unwrap();
    let store = ModStore::create(base.join("store")).unwrap();
    let sha256 = ModStore::inspect_package(&package).unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    store
        .trust(package.clone(), &sha256, vec!["commands".into()], "user")
        .unwrap();
    store.enable(&package, true).unwrap();
    let mut host = ModHost::open(base.join("store"), ModOpenOptions::default()).unwrap();
    let loaded = host.loaded["hello"].clone();
    host.check_callback_authority(&loaded.package.id, &loaded.selection)
        .unwrap();
    std::fs::write(package.join("index.ts"), "export default () => {}").unwrap();
    for verdict in host.callback_verdicts.values_mut() {
        verdict.0 -= VERDICT_REFRESH;
    }
    host.check_callback_authority(&loaded.package.id, &loaded.selection)
        .unwrap();
    let edited = ModStore::inspect_package(&package).unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(edited, sha256);
    let reopened = ModHost::open(base.join("store"), ModOpenOptions::default()).unwrap();
    assert_eq!(reopened.loaded["hello"].selection.sha256, edited);
    assert!(reopened.loaded["hello"].error.is_none());
    let elsewhere = tempfile::tempdir().unwrap();
    let unrelated = ModHost::open(
        base.join("store"),
        ModOpenOptions {
            repository: Some(elsewhere.path()),
            ..ModOpenOptions::default()
        },
    )
    .unwrap();
    assert!(unrelated.loaded["hello"].error.is_none());
    let pinned = ModHost::open(
        base.join("store"),
        ModOpenOptions {
            repository: Some(&base),
            ..ModOpenOptions::default()
        },
    )
    .unwrap();
    assert!(!pinned.loaded.contains_key("hello"));
    assert!(
        pinned
            .rejected
            .iter()
            .any(|rejection| rejection.reason.contains("source_changed"))
    );
}

#[test]
fn renders_rejected_by_a_pending_reload_keep_the_last_view_without_a_diagnostic() {
    let _pools = crate::mods::exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap().join("store");
    ModStore::create(root.clone()).unwrap();
    let mut host = ModHost::open(root, ModOpenOptions::default()).unwrap();
    let view = json!({"sites": {"sidebar": {"components": [{"type": "text", "id": "tree", "label": "Tree", "text": "src"}]}}});
    let first = host.compose_terminal(vec![("a".into(), Ok(view))], "terminal", None);
    assert_eq!(first.diagnostics, Vec::<String>::new());
    let composed = host.compose_terminal(
        vec![
            ("a".into(), Err(failure("callback_authority_changed"))),
            ("b".into(), Err(failure("broken"))),
        ],
        "terminal",
        None,
    );
    assert_eq!(composed.contributors, ["a"]);
    assert_eq!(composed.diagnostics, ["b: broken"]);
}

#[test]
fn a_mod_ui_allowlist_keeps_only_dialogs_from_unlisted_mods() {
    let _pools = crate::mods::exclusive_pools();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap().join("store");
    ModStore::create(root.clone()).unwrap();
    let mut host = ModHost::open(root, ModOpenOptions::default()).unwrap();
    host.ui_mods = Some(vec!["b".into()]);
    let text =
        |id: &str| json!({"components": [{"type": "text", "id": id, "label": id, "text": id}]});
    let view = |id: &str| json!({"status": [id], "placeholder": id, "sites": {"above_composer": text(&format!("{id}_above")), "below_composer": text(&format!("{id}_below")), "dialog": text(&format!("{id}_dialog")), "header": text(&format!("{id}_header"))}});
    let composed = host.compose_terminal(
        vec![("a".into(), Ok(view("a"))), ("b".into(), Ok(view("b")))],
        "terminal",
        None,
    );
    assert_eq!(composed.view.status, ["b"]);
    assert_eq!(composed.view.placeholder.as_deref(), Some("a"));
    assert_eq!(
        view::site_component_ids(&composed.view.sites),
        ["a_dialog", "b_above", "b_below", "b_header"]
            .map(String::from)
            .into_iter()
            .collect()
    );
}

#[test]
fn every_capability_has_a_consent_phrase() {
    for capability in MOD_CAPABILITIES {
        assert_ne!(capability_phrase(capability), *capability);
    }
}

#[test]
#[cfg(unix)]
fn store_root_and_session_records_are_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap().join("store");
    ModStore::create(root.clone()).unwrap();
    let peers = crate::peers::Peers::open(&root, "alpha", Path::new("/repo")).unwrap();
    peers.publish(&[]).unwrap();
    crate::consents::grant(&root, "thread", "owner", "digest", "id").unwrap();
    crate::turn_activity::TurnActivityLog::open(&root.join("turn-activity"), "thread")
        .unwrap()
        .append(&crate::turn_activity::ActivityRecord::Paused { at: "now".into() })
        .unwrap();
    for path in [
        "",
        "peers",
        "peers/sessions",
        "peers/sessions/alpha.lock",
        "peers/sessions/alpha.json",
        "consents",
        "turn-activity",
        "turn-activity/thread.jsonl",
    ] {
        let mode = std::fs::metadata(root.join(path))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "{path}: {mode:o}");
    }
}
