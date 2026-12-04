use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const PAGE_BYTES: usize = 65_536;
pub const SNAPSHOT_BYTES: usize = 262_144;
pub(crate) const RESOURCE_RECORDS: usize = 1024;
pub(crate) const RESOURCE_BYTES: u64 = 64 * 1024 * 1024;

fn word(value: &str, extra: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || b"-_".contains(&byte) || extra.contains(&byte)
        })
}

pub fn token(value: &str) -> bool {
    word(value, b"")
}

pub fn dotted_token(value: &str) -> bool {
    word(value, b".")
}

pub fn redact(text: &str) -> String {
    let mut private_key = false;
    text.split_inclusive('\n')
        .map(|segment| {
            let line = segment.strip_suffix('\n').unwrap_or(segment);
            let line = line.strip_suffix('\r').unwrap_or(line);
            let lower = line.to_ascii_lowercase();
            let begins_key = lower.contains("-----begin") && lower.contains("private key-----");
            let ends_key = lower.contains("-----end") && lower.contains("private key-----");
            private_key |= begins_key;
            let sensitive = private_key
                || [
                    "authorization:",
                    "authorization=",
                    "bearer ",
                    "api_key",
                    "api-key",
                    "apikey",
                    "access_token",
                    "refresh_token",
                    "client_secret",
                    "password=",
                    "password:",
                    "password\":",
                    "secret=",
                    "secret:",
                ]
                .iter()
                .any(|needle| lower.contains(needle))
                || ["sk-", "ghp_", "gho_", "github_pat_", "xoxb-", "xoxp-"]
                    .iter()
                    .any(|prefix| {
                        lower.match_indices(prefix).any(|(offset, _)| {
                            offset == 0 || !lower.as_bytes()[offset - 1].is_ascii_alphanumeric()
                        })
                    })
                || assigns_secret(line)
                || line.match_indices("AKIA").any(|(offset, _)| {
                    (offset == 0 || !line.as_bytes()[offset - 1].is_ascii_alphanumeric())
                        && line.as_bytes()[offset + 4..]
                            .iter()
                            .take_while(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
                            .count()
                            >= 16
                })
                || line.match_indices("://").any(|(offset, _)| {
                    let authority = line[offset + 3..]
                        .split(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
                        .next()
                        .unwrap_or_default();
                    authority
                        .find('@')
                        .is_some_and(|at| authority[..at].contains(':'))
                });
            if ends_key {
                private_key = false;
            }
            if sensitive {
                format!("[redacted]{}", &segment[line.len()..])
            } else {
                segment.to_owned()
            }
        })
        .collect()
}

/// `NAME=value`, `NAME: value` or `"name": value` where a segment of the name reads as a secret.
fn assigns_secret(line: &str) -> bool {
    line.match_indices(['=', ':']).any(|(offset, _)| {
        let before = line[..offset].trim_end().trim_end_matches(['"', '\'']);
        let start = before.len()
            - before
                .bytes()
                .rev()
                .take_while(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(byte))
                .count();
        let value = line[offset + 1..]
            .trim_start()
            .trim_start_matches(['"', '\'', '=']);
        !value.is_empty() && secret_name(&before[start..])
    })
}

/// Whether a `_`, `-`, `.` or camelCase segment of a field or variable name reads as a secret.
pub fn secret_name(name: &str) -> bool {
    let mut segments = vec![String::new()];
    let mut previous_lower = false;
    for character in name.chars() {
        if matches!(character, '_' | '-' | '.')
            || (previous_lower && character.is_ascii_uppercase())
        {
            segments.push(String::new());
        }
        previous_lower = character.is_ascii_lowercase() || character.is_ascii_digit();
        if !matches!(character, '_' | '-' | '.')
            && let Some(segment) = segments.last_mut()
        {
            segment.push(character.to_ascii_lowercase());
        }
    }
    segments.iter().enumerate().any(|(index, segment)| {
        [
            "token",
            "secret",
            "password",
            "passwd",
            "apikey",
            "authorization",
        ]
        .iter()
        .any(|word| segment.ends_with(word))
            || segment == "pwd"
            || segment.starts_with("credential")
            || (segment == "key"
                && index > 0
                && [
                    "api", "access", "private", "secret", "signing", "client", "master",
                ]
                .contains(&segments[index - 1].as_str()))
    })
}

pub fn contains_secret(text: &str) -> bool {
    redact(text).lines().any(|line| line == "[redacted]")
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ResourceBinding {
    pub repository: String,
    pub owner: String,
    pub thread: String,
    pub generation: u64,
    pub source_sha256: String,
}

impl ResourceBinding {
    pub fn validate(&self) -> io::Result<()> {
        if !crate::is_sha256_hex(&self.source_sha256)
            || !crate::is_sha256_hex(&self.repository)
            || !token(&self.owner)
            || !token(&self.thread)
        {
            return Err(io::Error::other("resource_binding_invalid"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceRef {
    pub reference: String,
    pub sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredResource {
    binding: ResourceBinding,
    kind: String,
    payload: Value,
}

pub(crate) fn lock(directory: &Path) -> io::Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(directory.join(".resources.lock"))?;
    let Some(budget) = LOCK_BUDGET.get() else {
        lock.lock()?;
        return Ok(lock);
    };
    let deadline = std::time::Instant::now() + budget;
    let mut backoff = std::time::Duration::from_millis(1);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::Error(error)) => return Err(error),
            Err(fs::TryLockError::WouldBlock) => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return Err(io::Error::other("resource_store_busy"));
                }
                std::thread::sleep(backoff.min(left));
                backoff = (backoff * 2).min(std::time::Duration::from_millis(20));
            }
        }
    }
}

thread_local! {
    static LOCK_BUDGET: std::cell::Cell<Option<std::time::Duration>> = const { std::cell::Cell::new(None) };
}

pub fn within_lock_budget<T>(budget: std::time::Duration, work: impl FnOnce() -> T) -> T {
    let previous = LOCK_BUDGET.replace(Some(budget));
    let result = work();
    LOCK_BUDGET.set(previous);
    result
}

pub(crate) fn write_fresh(path: &Path, bytes: &[u8]) -> io::Result<()> {
    crate::fsio::write_if_changed(path, bytes)?;
    fs::OpenOptions::new()
        .write(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?
        .set_modified(std::time::SystemTime::now())
}

fn record_usage(directory: &Path) -> io::Result<(usize, u64)> {
    let (mut records, mut total) = (0, 0u64);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            return Err(io::Error::other("resource_directory_invalid"));
        }
        if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            records += 1;
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok((records, total))
}

pub struct ResourceStore<'a> {
    pub root: &'a Path,
    pub binding: &'a ResourceBinding,
}

impl ResourceStore<'_> {
    pub(crate) fn directory(&self) -> io::Result<PathBuf> {
        self.binding.validate()?;
        if self.root.canonicalize()? != self.root || !fs::symlink_metadata(self.root)?.is_dir() {
            return Err(io::Error::other("resource_root_invalid"));
        }
        let path = crate::workspace::private_path(
            self.root,
            &["resources", &self.binding.repository, &self.binding.owner],
            "resource_directory_invalid",
        )?;
        if path.canonicalize()? != path {
            return Err(io::Error::other("resource_directory_invalid"));
        }
        Ok(path)
    }

    pub fn save(&self, kind: &str, payload: Value) -> io::Result<ResourceRef> {
        if !token(kind) {
            return Err(io::Error::other("resource_kind_invalid"));
        }
        let value = StoredResource {
            binding: self.binding.clone(),
            kind: kind.to_owned(),
            payload,
        };
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() > SNAPSHOT_BYTES {
            return Err(io::Error::other("resource_snapshot_limit"));
        }
        let sha256 = crate::sha256_hex(&bytes);
        let name = format!("{sha256}.json");
        let directory = self.directory()?;
        let path = directory.join(&name);
        let _lock = lock(&directory)?;
        if !path.try_exists()? {
            let over = |(records, total): (usize, u64)| {
                records >= RESOURCE_RECORDS
                    || total.saturating_add(bytes.len() as u64) > RESOURCE_BYTES
            };
            if over(record_usage(&directory)?) && {
                self.compact()?;
                over(record_usage(&directory)?)
            } {
                return Err(io::Error::other("resource_store_quota"));
            }
        }
        write_fresh(&path, &bytes)?;
        Ok(ResourceRef {
            reference: sha256.clone(),
            sha256,
        })
    }

    pub(crate) fn record(&self, kind: &str, payload: Value) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&StoredResource {
            binding: self.binding.clone(),
            kind: kind.to_owned(),
            payload,
        })?)
    }

    pub fn load(&self, reference: &ResourceRef, kind: &str) -> io::Result<Value> {
        if reference.reference != reference.sha256 || !crate::is_sha256_hex(&reference.sha256) {
            return Err(io::Error::other("resource_reference_invalid"));
        }
        let name = format!("{}.json", reference.reference);
        let mut directory = self.directory()?;
        if !directory.join(&name).try_exists()? {
            directory = self.rotating_directory()?;
        }
        let snapshot =
            crate::Snapshot::capture(&directory, &BTreeSet::from([name.clone()]), SNAPSHOT_BYTES)?;
        let bytes = &snapshot
            .files
            .get(&name)
            .ok_or_else(|| io::Error::other("resource_unavailable"))?
            .bytes;
        if crate::sha256_hex(bytes) != reference.sha256 {
            return Err(io::Error::other("resource_integrity_failed"));
        }
        let value: StoredResource = serde_json::from_slice(bytes)?;
        let package_asset = value.binding.thread == "package"
            && value.binding.generation == 0
            && value.binding.repository == self.binding.repository
            && value.binding.owner == self.binding.owner
            && value.binding.source_sha256 == self.binding.source_sha256;
        if (value.binding != *self.binding && !package_asset) || value.kind != kind {
            return Err(io::Error::other("resource_scope_mismatch"));
        }
        Ok(value.payload)
    }

    pub fn page(
        &self,
        reference: &ResourceRef,
        kind: &str,
        cursor: usize,
        max_bytes: usize,
    ) -> io::Result<Value> {
        if !(1..=PAGE_BYTES).contains(&max_bytes) {
            return Err(io::Error::other("resource_page_limit"));
        }
        let loaded = self.load(reference, kind)?;
        let (window, start, total) = match loaded.get("blob") {
            Some(Value::String(digest)) => self.blob_window(digest, cursor, max_bytes)?,
            Some(_) => return Err(io::Error::other("blob_reference_invalid")),
            None => {
                let text = serde_json::to_vec(&loaded)?;
                let total = text.len();
                (text, 0, total)
            }
        };
        let boundary = |at: usize| at == total || (window[at - start] as i8) >= -64;
        if cursor > total || !boundary(cursor) {
            return Err(io::Error::other("resource_cursor_invalid"));
        }
        let mut end = cursor.saturating_add(max_bytes).min(total);
        while !boundary(end) {
            end -= 1;
        }
        if end == cursor && end < total {
            return Err(io::Error::other("resource_page_too_small"));
        }
        let text = std::str::from_utf8(&window[cursor - start..end - start])
            .map_err(|_| io::Error::other("blob_integrity_failed"))?;
        Ok(
            json!({"reference":reference,"text":text,"cursor":(end<total).then_some(end),"bytes":total}),
        )
    }
}
