use super::*;

fn endpoint(package: &str, projects: &str) -> Endpoint {
    Endpoint {
        package: package.into(),
        sha256: "a".repeat(64),
        projects: projects.into(),
    }
}

fn inbox_file(store: &Path, session: &str) -> PathBuf {
    fs::read_dir(store.join("peers/inbox").join(session))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn sessions_exchange_messages_and_receipts_through_private_mailboxes() {
    let store = tempfile::tempdir().unwrap();
    let alpha = Peers::open(store.path(), "alpha", Path::new("/repo")).unwrap();
    let beta = Peers::open(store.path(), "beta", Path::new("/repo")).unwrap();
    let chat = endpoint("chat", "same");
    alpha.publish(std::slice::from_ref(&chat)).unwrap();
    beta.publish(std::slice::from_ref(&chat)).unwrap();
    assert_eq!(alpha.list(&chat, "chat").unwrap()[0]["session"], "beta");
    assert!(alpha.list(&chat, "other").unwrap().is_empty());

    let sent = alpha
        .send(
            &chat,
            "beta",
            "chat",
            json!({"text": "hi"}),
            Some("c1".into()),
            60_000,
        )
        .unwrap();
    assert_eq!(sent["status"], "queued");
    let inbox = store.path().join("peers/inbox/beta");
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&inbox).unwrap().permissions())
            & 0o077,
        0
    );
    let before = beta.stamp();
    let replay = fs::read(inbox_file(store.path(), "beta")).unwrap();
    let received = beta.receive().unwrap();
    assert!(fs::read_dir(&inbox).unwrap().next().is_none());
    assert_ne!(beta.stamp(), before);
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].message["from"]["session"], "alpha");
    assert_eq!(received[0].message["data"]["text"], "hi");
    beta.receipt(&received[0].message, "delivered", None)
        .unwrap();

    fs::create_dir_all(store.path().join("peers/inbox/beta")).unwrap();
    fs::write(store.path().join("peers/inbox/beta/replayed.json"), &replay).unwrap();
    assert!(beta.receive().unwrap().is_empty());
    assert_eq!(alpha.stamp(), None);
    let receipts = alpha.receipts().unwrap();
    assert!(alpha.stamp().is_some());
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].0, "chat");
    assert_eq!(receipts[0].1["status"], "delivered");
    assert_eq!(receipts[0].1["correlation"], "c1");
}

#[test]
fn expired_and_unreadable_messages_are_not_delivered() {
    let store = tempfile::tempdir().unwrap();
    let alpha = Peers::open(store.path(), "alpha", Path::new("/repo")).unwrap();
    let beta = Peers::open(store.path(), "beta", Path::new("/repo")).unwrap();
    let chat = endpoint("chat", "same");
    beta.publish(std::slice::from_ref(&chat)).unwrap();
    alpha
        .send(&chat, "beta", "chat", json!("original"), None, 60_000)
        .unwrap();
    let path = inbox_file(store.path(), "beta");
    let mut expired: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    fs::write(&path, b"{").unwrap();
    assert!(beta.receive().unwrap().is_empty());
    assert!(
        !path.exists(),
        "an unreadable message is dropped, not retried"
    );
    expired["expires_at_ms"] = json!(1);
    fs::write(&path, serde_json::to_vec(&expired).unwrap()).unwrap();
    assert!(beta.receive().unwrap().is_empty());
    let receipts = alpha.receipts().unwrap();
    assert_eq!(receipts[0].1["status"], "expired");
}

#[test]
fn closed_sessions_and_other_projects_are_refused() {
    let store = tempfile::tempdir().unwrap();
    let alpha = Peers::open(store.path(), "alpha", Path::new("/repo")).unwrap();
    let chat = endpoint("chat", "same");
    {
        let beta = Peers::open(store.path(), "beta", Path::new("/other")).unwrap();
        beta.publish(std::slice::from_ref(&chat)).unwrap();
        assert!(alpha.list(&chat, "chat").unwrap().is_empty());
        let error = alpha
            .send(&chat, "beta", "chat", json!(1), None, 60_000)
            .unwrap_err();
        assert_eq!(error.to_string(), "peer_scope_denied");
        let wide = endpoint("chat", "any");
        beta.publish(std::slice::from_ref(&wide)).unwrap();
        assert_eq!(alpha.list(&wide, "chat").unwrap().len(), 1);
        assert!(alpha.list(&chat, "chat").unwrap().is_empty());
    }
    let error = alpha
        .send(
            &endpoint("chat", "any"),
            "beta",
            "chat",
            json!(1),
            None,
            60_000,
        )
        .unwrap_err();
    assert!(error.to_string().starts_with("peer_closed"));
    assert!(Peers::open(store.path(), "alpha", Path::new("/repo")).is_err());
}

fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "peer process timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// One side of `two_processes_exchange_messages`; idle unless that test runs it.
#[test]
fn peer_process() {
    let (Ok(role), Ok(store)) = (
        std::env::var("OMD_PEER_ROLE"),
        std::env::var("OMD_PEER_STORE"),
    ) else {
        return;
    };
    let chat = endpoint("chat", "same");
    let peers = Peers::open(Path::new(&store), &role, Path::new("/repo")).unwrap();
    peers.publish(std::slice::from_ref(&chat)).unwrap();
    if role == "beta" {
        let message = until(|| peers.receive().unwrap().pop()).message;
        assert_eq!(message["from"]["session"], "alpha");
        assert_eq!(message["data"], "across processes");
        peers.receipt(&message, "delivered", None).unwrap();
        until(|| Path::new(&store).join("alpha.done").exists().then_some(()));
        return;
    }
    until(|| (!peers.list(&chat, "chat").unwrap().is_empty()).then_some(()));
    peers
        .send(
            &chat,
            "beta",
            "chat",
            json!("across processes"),
            None,
            60_000,
        )
        .unwrap();
    let receipt = until(|| peers.receipts().unwrap().pop()).1;
    assert_eq!(receipt["status"], "delivered");
    assert_eq!(receipt["by"]["session"], "beta");
    fs::write(Path::new(&store).join("alpha.done"), b"").unwrap();
}

#[test]
fn two_processes_exchange_messages() {
    let temp = tempfile::tempdir().unwrap();
    let store = crate::canonical(temp.path()).unwrap();
    let spawn = |role: &str| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "peers::tests::peer_process", "--nocapture"])
            .env("OMD_PEER_ROLE", role)
            .env("OMD_PEER_STORE", &store)
            .spawn()
            .unwrap()
    };
    let mut beta = spawn("beta");
    let mut alpha = spawn("alpha");
    assert!(alpha.wait().unwrap().success());
    assert!(beta.wait().unwrap().success());
}
