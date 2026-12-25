use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Policy = Option<Arc<BTreeMap<String, Option<PathBuf>>>>;
type Stamp = Vec<Option<crate::FileStamp>>;

static CACHE: Mutex<BTreeMap<(PathBuf, PathBuf), (Stamp, Policy)>> = Mutex::new(BTreeMap::new());

fn stamp(database: &Path) -> Stamp {
    ["", "-wal"]
        .into_iter()
        .map(|suffix| {
            let mut path = database.as_os_str().to_owned();
            path.push(suffix);
            Some(crate::FileStatus::followed(Path::new(&path)).ok()?.stamp)
        })
        .collect()
}

pub(crate) fn permitted(
    root: &Path,
    repository: &Path,
    configured_database: Option<&Path>,
    active: &dyn Fn() -> bool,
) -> io::Result<Policy> {
    let sqlite = crate::platform::SQLITE
        .ok_or_else(|| io::Error::other("session_policy_backend_unavailable"))?;
    let home = root
        .parent()
        .ok_or_else(|| io::Error::other("session_home_missing"))?;
    let database = match configured_database {
        Some(database) => database.to_path_buf(),
        None => crate::sessions::state_database(home),
    };
    if !database.try_exists()? {
        let directory = database
            .parent()
            .ok_or_else(|| io::Error::other("session_home_missing"))?;
        let entries = match directory.read_dir() {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        for entry in entries {
            if !active() {
                return Err(io::Error::other("session_read_cancelled"));
            }
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(|name| {
                name.strip_prefix("state_")
                    .and_then(|name| name.strip_suffix(".sqlite"))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
            }) && !entry.file_type()?.is_dir()
            {
                return Err(io::Error::other("session_policy_unavailable"));
            }
        }
        return Ok(None);
    }
    if crate::canonical(&database)? != database || !std::fs::symlink_metadata(&database)?.is_file()
    {
        return Err(io::Error::other("session_policy_scope_invalid"));
    }
    if !active() {
        return Err(io::Error::other("session_read_cancelled"));
    }
    let key = (database.clone(), repository.to_path_buf());
    let stamped = stamp(&database);
    let cached = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .filter(|(cached, _)| *cached == stamped)
        .map(|(_, policy)| policy.clone());
    if let Some(policy) = cached {
        return Ok(policy);
    }
    let policy = query(sqlite, root, repository, &database, active)?;
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= 32 && !cache.contains_key(&key) {
        cache.pop_first();
    }
    cache.insert(key, (stamped, policy.clone()));
    Ok(policy)
}

fn query(
    sqlite: &str,
    root: &Path,
    repository: &Path,
    database: &Path,
    active: &dyn Fn() -> bool,
) -> io::Result<Policy> {
    let hex: String = repository
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let sql = format!(
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; SELECT id,memory_mode,rollout_path FROM threads WHERE cwd=CAST(X'{hex}' AS TEXT) ORDER BY id LIMIT 4097;"
    );
    let mut child = Command::new(sqlite)
        .args([
            "-batch",
            "-json",
            "-init",
            "/dev/null",
            "-cmd",
            ".timeout 100",
        ])
        .arg(database)
        .arg(sql)
        .env_clear()
        .env("HOME", "/nonexistent")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| io::Error::other("session_policy_backend_unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("session_policy_pipe_unavailable"))?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(1_048_577)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = loop {
        if !active() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break Err(io::Error::other("session_policy_cancelled_or_timed_out"));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other("session_policy_unavailable"))
                };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(error);
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| io::Error::other("session_policy_reader_failed"))??;
    result?;
    if bytes.len() > 1_048_576 {
        return Err(io::Error::other("session_policy_limit"));
    }
    if bytes.is_empty() {
        return Ok(Some(Arc::new(BTreeMap::new())));
    }
    let rows: Vec<Value> = serde_json::from_slice(&bytes)?;
    if rows.len() > 4096 {
        return Err(io::Error::other("session_policy_limit"));
    }
    let mut allowed = BTreeMap::new();
    for row in rows {
        let id = row["id"]
            .as_str()
            .filter(|id| crate::resource_data::token(id))
            .ok_or_else(|| io::Error::other("session_policy_identity_invalid"))?;
        if row["memory_mode"] == "enabled" {
            allowed.insert(
                id.to_owned(),
                row["rollout_path"].as_str().map(PathBuf::from),
            );
        }
    }
    Ok(Some(Arc::new(allowed)))
}
