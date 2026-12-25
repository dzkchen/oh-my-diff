use super::*;
use serde_json::json;
use std::fs;

#[test]
fn user_data_selection_ignores_unrelated_packages_that_fail_inspection() {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::canonical(temp.path()).unwrap();
    let repo = base.join("repo");
    fs::create_dir(&repo).unwrap();
    let store = crate::ModStore::create(base.join("store")).unwrap();
    let mut sources = Vec::new();
    for id in ["owner", "unrelated"] {
        let package = base.join(id);
        fs::create_dir(&package).unwrap();
        fs::write(
            package.join("mod.json"),
            json!({
                "schema": 1, "id": id, "version": "1.0.0", "api": crate::MOD_API_VERSION,
                "state_version": 1, "capabilities": ["store"]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(package.join("index.ts"), "export default function () {}\n").unwrap();
        let source = crate::ModStore::inspect_package(&package).unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        store
            .trust(package.clone(), &source, vec!["store".into()], "user")
            .unwrap();
        store.enable(&package, true).unwrap();
        sources.push((package, source));
    }
    fs::write(
        sources[1].0.join("index.ts"),
        "export default () => null;\n",
    )
    .unwrap();
    let mut host = ScopedDataHost::with_store(
        store,
        repo,
        None,
        None,
        "owner".into(),
        "thread-a".into(),
        sources[0].1.clone(),
    )
    .unwrap();
    let evidence = host
        .call(
            "evidence.write",
            json!({"media_type": "text/plain", "content": "kept"}),
            || true,
        )
        .unwrap();
    assert!(
        host.call("evidence.read", json!({"reference": evidence}), || true)
            .unwrap()
            .to_string()
            .contains("kept")
    );
    let rival_manifest = sources[1].0.join("mod.json");
    let original = fs::read(&rival_manifest).unwrap();
    let mut rival: Value = serde_json::from_slice(&original).unwrap();
    rival["id"] = json!("owner");
    fs::write(&rival_manifest, serde_json::to_vec(&rival).unwrap()).unwrap();
    assert_eq!(
        host.call("evidence.read", json!({"reference": evidence}), || true)
            .unwrap_err()
            .to_string(),
        "data_source_not_selected"
    );
    fs::write(&rival_manifest, original).unwrap();
    assert!(
        host.call("evidence.read", json!({"reference": evidence}), || true)
            .is_ok()
    );
    fs::write(
        sources[0].0.join("index.ts"),
        "export default () => null;\n",
    )
    .unwrap();
    assert_eq!(
        host.call("evidence.read", json!({"reference": evidence}), || true)
            .unwrap_err()
            .to_string(),
        "data_source_not_selected"
    );
}
