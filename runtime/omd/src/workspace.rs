use crate::platform::Access;
use crate::platform::Directory;
use crate::platform::FileStatus;
use crate::platform::component_ok;
use crate::platform::portable;
use crate::platform::private_dir;
use crate::platform::spelled;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::io::Write;
use std::io::{self};
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct File {
    /// The contents, or the link text of a symlink.
    pub bytes: Vec<u8>,
    pub executable: bool,
    pub symlink: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub files: BTreeMap<String, File>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRename {
    pub old: String,
    pub new: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransaction {
    pub expected: BTreeMap<String, Option<Fingerprint>>,
    #[serde(default)]
    pub writes: BTreeMap<String, String>,
    #[serde(default)]
    pub deletes: Vec<String>,
    #[serde(default)]
    pub renames: Vec<WorkspaceRename>,
    #[serde(default)]
    pub backup: bool,
    #[serde(skip)]
    pub byte_writes: BTreeMap<String, Vec<u8>>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Fingerprint {
    Hash(String),
    Stat { size: u64, mtime_ms: u64 },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkspaceTransactionResult {
    pub files: BTreeMap<String, Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<serde_json::Value>,
}

pub type BackupSink<'a> =
    dyn Fn(&BTreeMap<&str, Option<&[u8]>>) -> io::Result<serde_json::Value> + 'a;

fn fingerprint_matches(
    expected: Option<&Fingerprint>,
    entry: &Option<(Vec<u8>, Access)>,
    metadata: Option<(u64, u64)>,
) -> bool {
    match (expected, entry) {
        (None, None) => true,
        (Some(Fingerprint::Hash(hash)), Some((bytes, _))) => *hash == crate::sha256_hex(bytes),
        (Some(Fingerprint::Stat { size, mtime_ms }), Some(_)) => {
            metadata == Some((*size, *mtime_ms))
        }
        _ => false,
    }
}

fn stat_fingerprint(root: &Path, name: &str) -> io::Result<Option<(u64, u64)>> {
    let path = safe_path(root, name)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(Some((
            metadata.len(),
            metadata
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis() as u64,
        ))),
        Ok(_) => Err(invalid("workspace path is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct WorkspaceIndex {
    pub files: BTreeMap<String, String>,
    unreadable: BTreeSet<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct WorkspaceChange {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn hardlink(name: &str) -> io::Error {
    invalid(format!(
        "workspace hardlink rejected: {name} shares its contents with another file; replace it with a separate copy"
    ))
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::FileTooLarge, "snapshot size limit")
}

type Changed = (u64, i64, i64, u128);

fn changed(status: &FileStatus) -> Changed {
    let (_, id, size, _, _, seconds, nanoseconds) = status.stamp;
    (size, seconds, nanoseconds, id)
}

fn identity(status: &FileStatus) -> Vec<u8> {
    format!("identity:{:?}", changed(status)).into_bytes()
}

fn raced(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, message)
}

fn read_version(
    root: &Path,
    name: &str,
    max_bytes: usize,
) -> io::Result<Option<(Vec<u8>, Access)>> {
    safe_path(root, name)?;
    let directory = Directory::open(root)?;
    match directory.read(name) {
        Ok(mut input) => {
            let status = FileStatus::of(&input)?;
            if !status.is_file() {
                return Err(invalid("workspace path is not a regular file"));
            }
            if status.links != 1 {
                return Err(hardlink(name));
            }
            if status.size() > max_bytes as u64 {
                return Err(invalid("workspace file exceeds limit"));
            }
            let mut bytes = Vec::new();
            Read::take(&mut input, max_bytes as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > max_bytes {
                return Err(invalid("workspace file exceeds limit"));
            }
            if FileStatus::of(&input)? != status {
                return Err(invalid(format!(
                    "workspace file changed during read: {name}"
                )));
            }
            Ok(Some((bytes, Access::of(&input)?)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_version(root: &Path, name: &str, bytes: &[u8], access: &Access) -> io::Result<()> {
    safe_path(root, name)?;
    let (parent, target) = Directory::open(root)?.parent(name)?;
    let temporary = OsString::from(format!(
        ".{}.omd-transaction-{}-{}",
        target.to_string_lossy(),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos(),
    ));
    let mut output = parent.create(&temporary)?;
    let result = (|| {
        output.write_all(bytes)?;
        access.apply(&output)?;
        output.sync_all()?;
        parent.replace(&output, &temporary, &target)
    })();
    if result.is_err() {
        let _ = parent.remove(&temporary);
    }
    result
}

impl WorkspaceTransaction {
    pub fn apply(
        &self,
        repository: &Path,
        active: impl Fn() -> bool,
    ) -> io::Result<WorkspaceTransactionResult> {
        self.apply_with_backup(repository, active, None)
    }

    pub fn apply_with_backup(
        &self,
        repository: &Path,
        active: impl Fn() -> bool,
        backup: Option<&BackupSink<'_>>,
    ) -> io::Result<WorkspaceTransactionResult> {
        if !repository.is_absolute() || crate::canonical(repository)? != repository {
            return Err(invalid("repository must be canonical"));
        }
        if self.backup && backup.is_none() {
            return Err(invalid("transaction backup unavailable"));
        }
        let writes = self
            .writes
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_bytes()))
            .chain(
                self.byte_writes
                    .iter()
                    .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
            )
            .collect::<BTreeMap<_, _>>();
        if writes.len() != self.writes.len() + self.byte_writes.len() {
            return Err(invalid("duplicate write"));
        }
        let deletes = self
            .deletes
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if deletes.len() != self.deletes.len()
            || deletes.iter().any(|name| writes.contains_key(*name))
        {
            return Err(invalid("duplicate or overlapping delete"));
        }
        let mut affected = writes.keys().copied().collect::<BTreeSet<_>>();
        affected.extend(deletes.iter().copied());
        let mut rename_sources = BTreeSet::new();
        let mut rename_destinations = BTreeSet::new();
        for rename in &self.renames {
            if rename.old == rename.new
                || !rename_sources.insert(rename.old.as_str())
                || !rename_destinations.insert(rename.new.as_str())
            {
                return Err(invalid("duplicate or overlapping rename"));
            }
            affected.insert(rename.old.as_str());
            affected.insert(rename.new.as_str());
        }
        if affected.is_empty()
            || affected.len() > 128
            || affected.len() != self.expected.len()
            || affected
                .iter()
                .any(|name| !self.expected.contains_key(*name))
            || writes.values().map(|bytes| bytes.len()).sum::<usize>() > 4 * 1024 * 1024
            || rename_sources
                .iter()
                .any(|name| rename_destinations.contains(*name) || deletes.contains(*name))
            || rename_destinations
                .iter()
                .any(|name| writes.contains_key(*name) || deletes.contains(*name))
        {
            return Err(invalid("transaction scope or size invalid"));
        }
        let mut before = BTreeMap::new();
        let mut observed_bytes = 0_usize;
        for name in &affected {
            if !active() {
                return Err(invalid("transaction cancelled"));
            }
            let entry = read_version(repository, name, 4 * 1024 * 1024)?;
            observed_bytes =
                observed_bytes.saturating_add(entry.as_ref().map_or(0, |(bytes, _)| bytes.len()));
            if observed_bytes > 4 * 1024 * 1024 {
                return Err(invalid("transaction source bytes exceed limit"));
            }
            let expected = self.expected.get(*name).and_then(Option::as_ref);
            if !fingerprint_matches(expected, &entry, stat_fingerprint(repository, name)?) {
                return Err(invalid(format!("stale expected version for {name}")));
            }
            before.insert(*name, entry);
        }
        for name in &deletes {
            if before.get(*name).is_none_or(Option::is_none) {
                return Err(invalid("delete target must exist"));
            }
        }
        let backup = match backup.filter(|_| self.backup) {
            Some(sink) => Some(sink(
                &before
                    .iter()
                    .map(|(name, entry)| (*name, entry.as_ref().map(|(bytes, _)| bytes.as_slice())))
                    .collect(),
            )?),
            None => None,
        };
        let current_hash = |name: &str| -> io::Result<Option<String>> {
            Ok(read_version(repository, name, 4 * 1024 * 1024)?
                .as_ref()
                .map(|(bytes, _)| crate::sha256_hex(bytes)))
        };
        let before_hash = |name: &str| {
            before
                .get(name)
                .and_then(Option::as_ref)
                .map(|(bytes, _)| crate::sha256_hex(bytes))
        };
        for rename in &self.renames {
            if before.get(rename.old.as_str()).is_none_or(Option::is_none)
                || before.get(rename.new.as_str()).is_some_and(Option::is_some)
            {
                return Err(invalid(
                    "rename source must exist and destination must be absent",
                ));
            }
        }
        let mut applied = BTreeMap::new();
        let result = (|| -> io::Result<()> {
            for (name, bytes) in &writes {
                if !active() {
                    return Err(invalid("transaction cancelled"));
                }
                let current = read_version(repository, name, 4 * 1024 * 1024)?;
                if current.as_ref().map(|(bytes, _)| crate::sha256_hex(bytes)) != before_hash(name)
                {
                    return Err(invalid("workspace changed before write"));
                }
                let access = current
                    .map(|(_, access)| access)
                    .unwrap_or_else(|| Access::new_file(false));
                write_version(repository, name, bytes, &access)?;
                applied.insert(*name, Some(crate::sha256_hex(bytes)));
            }
            for name in &deletes {
                if !active() {
                    return Err(invalid("transaction cancelled"));
                }
                if current_hash(name)? != before_hash(name) {
                    return Err(invalid("workspace changed before delete"));
                }
                let (parent, target) = Directory::open(repository)?.parent(name)?;
                parent.remove(&target)?;
                applied.insert(*name, None);
            }
            for rename in &self.renames {
                if !active() {
                    return Err(invalid("transaction cancelled"));
                }
                safe_path(repository, &rename.old)?;
                safe_path(repository, &rename.new)?;
                let directory = Directory::open(repository)?;
                let (old_parent, old_name) = directory.parent(&rename.old)?;
                let (new_parent, new_name) = directory.parent(&rename.new)?;
                let expected_old = applied
                    .get(rename.old.as_str())
                    .cloned()
                    .unwrap_or_else(|| before_hash(&rename.old));
                if read_version(repository, &rename.old, 4 * 1024 * 1024)?
                    .as_ref()
                    .map(|(bytes, _)| crate::sha256_hex(bytes))
                    != expected_old
                    || read_version(repository, &rename.new, 4 * 1024 * 1024)?.is_some()
                {
                    return Err(invalid("workspace changed before rename"));
                }
                old_parent.rename_new(&old_name, &new_parent, &new_name)?;
                applied.insert(rename.old.as_str(), None);
                applied.insert(rename.new.as_str(), expected_old);
            }
            Ok(())
        })();
        if let Err(error) = result {
            for (name, expected_after) in &applied {
                let current = read_version(repository, name, 4 * 1024 * 1024)?
                    .as_ref()
                    .map(|(bytes, _)| crate::sha256_hex(bytes));
                if &current != expected_after {
                    return Err(invalid(format!(
                        "transaction failed: {error}; rollback conflict at {name}"
                    )));
                }
            }
            for name in applied.keys() {
                match &before[name] {
                    None => {
                        safe_path(repository, name)?;
                        let (parent, target) = Directory::open(repository)?.parent(name)?;
                        if read_version(repository, name, 4 * 1024 * 1024)?.is_some() {
                            parent.remove(&target)?;
                        }
                    }
                    Some((bytes, access)) => {
                        write_version(repository, name, bytes, access)?;
                    }
                }
            }
            return Err(error);
        }
        let mut files = BTreeMap::new();
        for name in &affected {
            files.insert(
                (*name).to_owned(),
                read_version(repository, name, 4 * 1024 * 1024)?
                    .as_ref()
                    .map(|(bytes, _)| crate::sha256_hex(bytes)),
            );
        }
        Ok(WorkspaceTransactionResult { files, backup })
    }
}

type Walked = (
    Result<ignore::DirEntry, ignore::Error>,
    Option<io::Result<FileStatus>>,
);

fn indexed_name(repository: &Path, path: &Path) -> Option<String> {
    portable(path.strip_prefix(repository).ok()?).filter(|name| !name.contains('\\'))
}

fn walk(repository: &Path, builder: &mut ignore::WalkBuilder, max_files: usize) -> Vec<Walked> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let files = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get().min(8));
    builder.threads(threads).build_parallel().run(|| {
        let sender = sender.clone();
        let files = &files;
        Box::new(move |entry| {
            let status = entry
                .as_ref()
                .ok()
                .map(|entry| FileStatus::at(entry.path()));
            let file = matches!((&entry, &status), (Ok(entry), Some(Ok(status)))
                if status.is_file() && indexed_name(repository, entry.path()).is_some());
            let _ = sender.send((entry, status));
            if file && files.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= max_files {
                return ignore::WalkState::Quit;
            }
            ignore::WalkState::Continue
        })
    });
    drop(sender);
    receiver.into_iter().collect()
}

fn walk_error_path(error: &ignore::Error) -> Option<&Path> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path),
        ignore::Error::WithDepth { err, .. } => walk_error_path(err),
        _ => None,
    }
}

impl WorkspaceIndex {
    /// Callers waiting on one repository share a capture, but only one that started after they asked.
    pub fn shared(repository: &Path) -> SharedIndex {
        let asked = std::time::Instant::now();
        let slot = CAPTURES
            .lock()
            .map_err(|_| "workspace_capture_poisoned")?
            .entry(repository.to_path_buf())
            .or_default()
            .clone();
        let mut latest = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (started, index) = match latest.take() {
            Some((started, index)) if started > asked => (started, index),
            _ => (
                std::time::Instant::now(),
                Self::capture(repository, INDEX_FILES, INDEX_BYTES)
                    .map(std::sync::Arc::new)
                    .map_err(|error| error.to_string()),
            ),
        };
        if std::sync::Arc::strong_count(&slot) > 2 {
            *latest = Some((started, index.clone()));
        }
        index
    }

    pub fn capture(repository: &Path, max_files: usize, max_bytes: usize) -> io::Result<Self> {
        if !repository.is_absolute() || crate::canonical(repository)? != repository {
            return Err(invalid("repository must be canonical"));
        }
        let cached = HASHES
            .lock()
            .ok()
            .and_then(|hashes| hashes.get(repository).cloned())
            .unwrap_or_default();
        let settled = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |now| now.as_secs() as i64 - 2);
        let mut found = Vec::new();
        let mut bytes = 0_usize;
        let mut builder = ignore::WalkBuilder::new(repository);
        builder
            .hidden(false)
            .git_global(false)
            .require_git(false)
            .follow_links(false)
            .filter_entry(|entry| {
                entry.depth() == 0
                    || !entry.file_name().eq_ignore_ascii_case(".git")
                        && entry.file_name() != ".omd"
            });
        let gone = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
        let mut unreadable = BTreeSet::new();
        let mut denied = |path: &Path, error: &io::Error| {
            let inside = path
                .strip_prefix(repository)
                .ok()
                .filter(|name| !name.as_os_str().is_empty());
            let skipped = error.kind() == io::ErrorKind::PermissionDenied && inside.is_some();
            if skipped {
                unreadable.extend(inside.and_then(portable));
            }
            skipped
        };
        for (entry, status) in walk(repository, &mut builder, max_files) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.io_error().is_some_and(gone) => continue,
                Err(error)
                    if walk_error_path(&error)
                        .zip(error.io_error())
                        .is_some_and(|(path, error)| denied(path, error)) =>
                {
                    continue;
                }
                Err(error) => return Err(io::Error::other(error)),
            };
            let path = entry.path();
            let status = match status {
                Some(Ok(status)) => status,
                Some(Err(error)) if gone(&error) || denied(path, &error) => continue,
                Some(Err(error)) => return Err(error),
                None => continue,
            };
            if status.is_file() {
                let Some(name) = indexed_name(repository, path) else {
                    continue;
                };
                bytes = bytes.saturating_add(status.size() as usize);
                if found.len() >= max_files || bytes > max_bytes {
                    return Err(invalid("workspace index exceeds bounds"));
                }
                found.push((name, status));
            }
        }
        let mut stamped = BTreeMap::new();
        let mut files = BTreeMap::new();
        for (name, status) in found {
            let stamp = changed(&status);
            let hash = match cached.get(&name) {
                Some((seen, hash)) if *seen == stamp => hash.clone(),
                // A hardlink may share an inode with a file outside the repository, so only its identity is observed.
                _ if status.links != 1 => crate::sha256_hex(identity(&status)),
                _ => match read_version(repository, &name, max_bytes) {
                    Ok(Some((content, _))) => crate::sha256_hex(&content),
                    Ok(None) => continue,
                    Err(_) => crate::sha256_hex(identity(&status)),
                },
            };
            if stamp.1 < settled {
                stamped.insert(name.clone(), (stamp, hash.clone()));
            }
            files.insert(name, hash);
        }
        if let Ok(mut hashes) = HASHES.lock() {
            hashes.insert(repository.to_path_buf(), std::sync::Arc::new(stamped));
        }
        Ok(Self { files, unreadable })
    }

    pub fn changed(&self, after: &Self) -> Vec<WorkspaceChange> {
        let unseen = |path: &str| {
            self.unreadable
                .iter()
                .chain(&after.unreadable)
                .any(|hidden| Path::new(path).starts_with(hidden))
        };
        self.files
            .keys()
            .chain(after.files.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|path| {
                let before_hash = self.files.get(path).cloned();
                let after_hash = after.files.get(path).cloned();
                (before_hash != after_hash && !unseen(path)).then(|| WorkspaceChange {
                    path: path.clone(),
                    before: before_hash,
                    after: after_hash,
                })
            })
            .collect()
    }
}

pub const INDEX_FILES: usize = 20_000;
pub const INDEX_BYTES: usize = 128 * 1024 * 1024;
const RECORDED_CHANGES: usize = 64;

pub struct RecordedChange {
    pub source: &'static str,
    pub changes: Result<Vec<WorkspaceChange>, String>,
}

static OBSERVED: std::sync::Mutex<BTreeSet<PathBuf>> = std::sync::Mutex::new(BTreeSet::new());
type Stamped = BTreeMap<String, (Changed, String)>;
/// Content hashes keyed by size, ctime and inode, so unchanged files are not reread.
static HASHES: std::sync::Mutex<BTreeMap<PathBuf, std::sync::Arc<Stamped>>> =
    std::sync::Mutex::new(BTreeMap::new());
pub type SharedIndex = Result<std::sync::Arc<WorkspaceIndex>, String>;
type Capture = std::sync::Arc<std::sync::Mutex<Option<(std::time::Instant, SharedIndex)>>>;
static CAPTURES: std::sync::Mutex<BTreeMap<PathBuf, Capture>> =
    std::sync::Mutex::new(BTreeMap::new());
static RECORDED: std::sync::Mutex<BTreeMap<PathBuf, Vec<RecordedChange>>> =
    std::sync::Mutex::new(BTreeMap::new());

pub fn observe_workspace_changes(repository: &Path, observed: bool) {
    if let Ok(mut repositories) = OBSERVED.lock() {
        if observed {
            repositories.insert(repository.to_path_buf());
        } else {
            repositories.remove(repository);
        }
    }
}

pub fn git_work_tree(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The folder below `.omd` that holds a session's isolated worktrees.
pub fn session_scratch(repository: &Path, thread: &str) -> PathBuf {
    repository.join(".omd").join(format!("session-{thread}"))
}

/// Whether `path` lies in a [`session_scratch`], where the lead's commands can change a worktree's Git settings.
pub fn in_session_scratch(path: &Path) -> bool {
    let names: Vec<_> = path.iter().map(|name| name.to_string_lossy()).collect();
    names
        .windows(2)
        .any(|pair| pair[0] == ".omd" && pair[1].starts_with("session-"))
}

pub fn agent_writable(path: &Path, launch: &Path) -> bool {
    path.starts_with(git_work_tree(launch).as_deref().unwrap_or(launch))
}

pub fn workspace_scoped(launch: &Path) -> bool {
    let home = crate::home().and_then(|home| crate::canonical(&home).ok());
    scoped_under(launch, home.as_deref())
}

fn scoped_under(launch: &Path, home: Option<&Path>) -> bool {
    git_work_tree(launch).is_some()
        || (launch.parent().is_some() && !home.is_some_and(|home| home.starts_with(launch)))
}

pub fn workspace_refused(operation: &str, arguments: &serde_json::Value, launch: &Path) -> bool {
    operation.starts_with("workspace.")
        && !(arguments.get("root").is_some()
            && matches!(
                operation,
                "workspace.read" | "workspace.list" | "workspace.stat" | "workspace.transaction"
            ))
        && !workspace_scoped(launch)
}

pub fn inside_repository(path: &Path, launch: &Path) -> bool {
    path.starts_with(launch) && git_work_tree(launch).is_some()
}

pub fn change_baseline(repository: &Path) -> Option<SharedIndex> {
    (OBSERVED
        .lock()
        .is_ok_and(|repositories| repositories.contains(repository))
        && workspace_scoped(repository))
    .then(|| WorkspaceIndex::shared(repository))
}

pub fn record_workspace_change(repository: &Path, source: &'static str, before: SharedIndex) {
    let changes = before
        .and_then(|before| WorkspaceIndex::shared(repository).map(|after| before.changed(&after)));
    if changes.as_ref().is_ok_and(Vec::is_empty) {
        return;
    }
    if let Ok(mut recorded) = RECORDED.lock() {
        let queue = recorded.entry(repository.to_path_buf()).or_default();
        if queue.len() < RECORDED_CHANGES {
            queue.push(RecordedChange { source, changes });
        } else {
            *queue = vec![RecordedChange {
                source: "rescan",
                changes: Err("workspace_change_queue_limit".into()),
            }];
        }
    }
}

pub fn take_workspace_changes(repository: &Path) -> Vec<RecordedChange> {
    RECORDED
        .lock()
        .ok()
        .and_then(|mut recorded| recorded.remove(repository))
        .unwrap_or_default()
}

fn safe_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    checked_path(root, name, false)
}

fn checked_path(root: &Path, name: &str, link: bool) -> io::Result<PathBuf> {
    let path = Path::new(name);
    if name.is_empty()
        || name.len() > 4096
        || name.contains('\\')
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(value) if !value.to_string_lossy().eq_ignore_ascii_case(".git")))
        || path.to_string_lossy() != name
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || !component_ok(part))
    {
        return Err(invalid("unsafe snapshot path"));
    }
    let mut resolved = root.to_path_buf();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        resolved.push(part);
        match fs::symlink_metadata(&resolved) {
            Ok(metadata)
                if metadata.file_type().is_symlink() && !(link && parts.peek().is_none()) =>
            {
                return Err(invalid("snapshot symlink rejected"));
            }
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    spelled(resolved)
}

pub fn workspace_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    safe_path(root, name)
}

pub fn tree_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    checked_path(root, name, true)
}

pub(crate) fn private_path(
    root: &Path,
    components: &[&str],
    invalid: &'static str,
) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in components {
        path.push(component);
        match private_dir(&path, false) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(io::Error::other(invalid));
        }
    }
    Ok(path)
}

pub(crate) fn open_contained(root: &Path, name: &str) -> io::Result<fs::File> {
    Directory::open(&crate::canonical(root)?)?.read(name)
}

const EXECUTABLE: u8 = 1;
const SYMLINK: u8 = 2;
const GITLINK: u8 = 3;

fn frame(digest: &mut Sha256, name: &str, kind: u8, contents: &[u8]) {
    digest.update((name.len() as u64).to_le_bytes());
    digest.update(name.as_bytes());
    digest.update([kind]);
    digest.update(contents);
}

impl File {
    fn kind(&self) -> u8 {
        if self.symlink {
            SYMLINK
        } else {
            u8::from(self.executable) * EXECUTABLE
        }
    }
}

/// `Contents` rejects symlinks and hardlinks; `Tree` records a symlink's link text, never following it; `Digest`
/// also reads a hardlinked file, or one past `max_bytes`, by identity only.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    Contents,
    Tree,
    Digest,
}

/// Reads each existing path once, within `max_bytes` of names and contents, and fails if any changes meanwhile.
fn visit(
    root: &Path,
    paths: &BTreeSet<String>,
    max_bytes: usize,
    visit: Visit,
    mut read: impl FnMut(&str, &mut dyn Read, u8) -> io::Result<usize>,
) -> io::Result<()> {
    let root = crate::canonical(root)?;
    let directory = Directory::open(&root)?;
    let mut observed = BTreeMap::new();
    let mut remaining = max_bytes;
    for name in paths {
        let path = checked_path(&root, name, visit != Visit::Contents)?;
        let status = match FileStatus::at(&path) {
            Ok(status) => status,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                observed.insert(name.clone(), None);
                continue;
            }
            Err(error) => return Err(error),
        };
        let raced = || raced(format!("source changed during snapshot: {name}"));
        let count = if status.is_symlink() {
            if visit == Visit::Contents {
                return Err(invalid("snapshot symlink rejected"));
            }
            let (parent, leaf) = directory.parent(name)?;
            let count = read(name, &mut parent.read_link(&leaf)?.as_slice(), SYMLINK)?;
            if FileStatus::at(&path)? != status {
                return Err(raced());
            }
            count
        } else if status.is_file() {
            let mut input = directory.read(name)?;
            if FileStatus::of(&input)? != status {
                return Err(raced());
            }
            let hardlinked = status.links != 1;
            let identify = visit == Visit::Digest;
            if hardlinked && !identify {
                return Err(hardlink(name));
            }
            let kind = u8::from(status.executable()) * EXECUTABLE;
            let count = if hardlinked || (identify && status.size() > remaining as u64) {
                read(name, &mut identity(&status).as_slice(), kind)?;
                0
            } else {
                read(
                    name,
                    &mut (&mut input).take(remaining.saturating_add(1) as u64),
                    kind,
                )?
            };
            if FileStatus::of(&input)? != status || FileStatus::at(&path)? != status {
                return Err(raced());
            }
            count
        } else {
            observed.insert(name.clone(), Some(status));
            continue;
        };
        let cost = count
            .checked_add(name.len())
            .ok_or_else(|| invalid("snapshot size overflow"))?;
        remaining = match remaining.checked_sub(cost) {
            Some(remaining) => remaining,
            None if visit == Visit::Digest => 0,
            None => return Err(too_large()),
        };
        observed.insert(name.clone(), Some(status));
    }
    for (name, before) in observed {
        match (before, FileStatus::at(&root.join(&name))) {
            (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => (),
            (Some(before), Ok(current)) if before == current => (),
            _ => return Err(raced("source tree changed during snapshot".into())),
        }
    }
    Ok(())
}

impl Snapshot {
    pub fn capture(root: &Path, paths: &BTreeSet<String>, max_bytes: usize) -> io::Result<Self> {
        Self::collect(root, paths, max_bytes, Visit::Contents)
    }

    pub fn capture_tree(
        root: &Path,
        paths: &BTreeSet<String>,
        max_bytes: usize,
    ) -> io::Result<Self> {
        Self::collect(root, paths, max_bytes, Visit::Tree)
    }

    fn collect(
        root: &Path,
        paths: &BTreeSet<String>,
        max_bytes: usize,
        kind: Visit,
    ) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        visit(root, paths, max_bytes, kind, |name, input, kind| {
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes)?;
            let read = bytes.len();
            let (executable, symlink) = (kind == EXECUTABLE, kind == SYMLINK);
            files.insert(
                name.to_owned(),
                File {
                    bytes,
                    executable,
                    symlink,
                },
            );
            Ok(read)
        })?;
        Ok(Self { files })
    }

    /// Same digest as `capture_tree(...).hash()` where that succeeds, streamed; hardlinked files and files past
    /// `max_bytes` contribute only their identity.
    pub fn digest(root: &Path, paths: &BTreeSet<String>, max_bytes: usize) -> io::Result<String> {
        let mut digest = Sha256::new();
        visit(
            root,
            paths,
            max_bytes,
            Visit::Digest,
            |name, input, kind| {
                let mut contents = Sha256::new();
                let mut buffer = [0; 64 * 1024];
                let mut read = 0;
                loop {
                    let count = input.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    contents.update(&buffer[..count]);
                    read += count;
                }
                frame(&mut digest, name, kind, &contents.finalize());
                Ok(read)
            },
        )?;
        Ok(format!("{:x}", digest.finalize()))
    }

    pub fn hash(&self) -> String {
        let mut digest = Sha256::new();
        for (name, file) in &self.files {
            frame(&mut digest, name, file.kind(), &Sha256::digest(&file.bytes));
        }
        format!("{:x}", digest.finalize())
    }

    pub fn write_new(&self, root: &Path, max_bytes: usize) -> io::Result<()> {
        let mut total = 0usize;
        for (name, file) in &self.files {
            safe_path(root, name)?;
            total = total
                .checked_add(name.len())
                .and_then(|total| total.checked_add(file.bytes.len()))
                .ok_or_else(|| invalid("snapshot size overflow"))?;
            if total > max_bytes {
                return Err(too_large());
            }
            if Path::new(name)
                .ancestors()
                .skip(1)
                .any(|parent| self.files.contains_key(parent.to_string_lossy().as_ref()))
            {
                return Err(invalid("snapshot file/directory collision"));
            }
        }
        let parent = crate::canonical(
            root.parent()
                .ok_or_else(|| invalid("missing snapshot parent"))?,
        )?;
        let name = root
            .file_name()
            .ok_or_else(|| invalid("missing snapshot directory"))?;
        let directory = Directory::open(&parent)?.create_directory(name)?;
        for (name, file) in &self.files {
            let (parents, leaf) = name.rsplit_once('/').unwrap_or(("", name));
            let mut nested = None;
            for part in parents.split('/').filter(|part| !part.is_empty()) {
                let parent = nested.as_ref().unwrap_or(&directory);
                nested = Some(match parent.create_directory(part.as_ref()) {
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        parent.child(part.as_ref())?
                    }
                    created => created?,
                });
            }
            let parent = nested.as_ref().unwrap_or(&directory);
            if file.symlink {
                parent.symlink(&file.bytes, leaf.as_ref())?;
                continue;
            }
            let mut output = parent.create(leaf.as_ref())?;
            output.write_all(&file.bytes)?;
            output.sync_all()?;
            Access::new_file(file.executable).apply(&output)?;
        }
        if Self::capture_tree(root, &self.files.keys().cloned().collect(), max_bytes)? != *self {
            return Err(invalid(
                "snapshot destination changed during materialization",
            ));
        }
        Ok(())
    }

    pub fn changed_paths(&self, candidate: &Self) -> BTreeSet<String> {
        self.files
            .keys()
            .chain(candidate.files.keys())
            .filter(|name| self.files.get(*name) != candidate.files.get(*name))
            .cloned()
            .collect()
    }

    pub fn merge_candidate(&self, candidate: &Self, current: &Self) -> io::Result<Self> {
        let changed = self.changed_paths(candidate);
        for name in &changed {
            if self.files.get(name) != current.files.get(name) {
                return Err(invalid(format!("intervening edit conflicts: {name}")));
            }
        }
        let mut merged = current.clone();
        for name in changed {
            match candidate.files.get(&name) {
                Some(file) => {
                    merged.files.insert(name, file.clone());
                }
                None => {
                    merged.files.remove(&name);
                }
            }
        }
        for name in merged.files.keys() {
            if Path::new(name)
                .ancestors()
                .skip(1)
                .any(|parent| merged.files.contains_key(parent.to_string_lossy().as_ref()))
            {
                return Err(invalid("intervening file/directory conflict"));
            }
        }
        Ok(merged)
    }
}

pub fn tracked_paths(
    root: &Path,
    approved_untracked: &BTreeSet<String>,
) -> io::Result<BTreeSet<String>> {
    Ok(tracked_entries(root, approved_untracked)?.0)
}

fn tracked_entries(
    root: &Path,
    approved_untracked: &BTreeSet<String>,
) -> io::Result<(BTreeSet<String>, BTreeMap<String, String>)> {
    let output = git(root)?
        .args(["ls-files", "--cached", "--stage", "-z"])
        .output()?;
    if !output.status.success() {
        return Err(invalid("cannot enumerate tracked source"));
    }
    let mut paths = approved_untracked.clone();
    let mut submodules = BTreeMap::new();
    for entry in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let entry = std::str::from_utf8(entry).map_err(|_| invalid("non-UTF8 tracked path"))?;
        let (stage, path) = entry
            .split_once('\t')
            .ok_or_else(|| invalid("malformed tracked entry"))?;
        match stage.split(' ').collect::<Vec<_>>()[..] {
            ["160000", commit, ..] => {
                submodules.insert(path.to_owned(), commit.to_owned());
            }
            _ => {
                paths.insert(path.to_owned());
            }
        }
    }
    Ok((paths, submodules))
}

pub fn capture_tracked(
    root: &Path,
    approved_untracked: &BTreeSet<String>,
    max_bytes: usize,
) -> io::Result<Snapshot> {
    tracked(root, approved_untracked, |paths, _| {
        Snapshot::capture_tree(root, paths, max_bytes)
    })
}

/// The `capture_tracked` digest with each submodule's recorded commit, or `None` when the tracked paths are not `readable`.
pub fn hash_tracked(
    root: &Path,
    approved_untracked: &BTreeSet<String>,
    max_bytes: usize,
    readable: impl Fn(&BTreeSet<String>) -> bool,
) -> io::Result<Option<String>> {
    tracked(root, approved_untracked, |paths, submodules| {
        if !readable(paths) {
            return Ok(None);
        }
        let mut digest = Snapshot::digest(root, paths, max_bytes)?;
        if !submodules.is_empty() {
            let mut combined = Sha256::new();
            combined.update(digest.as_bytes());
            for (name, commit) in submodules {
                frame(&mut combined, name, GITLINK, commit.as_bytes());
            }
            digest = format!("{:x}", combined.finalize());
        }
        Ok(Some(digest))
    })
}

fn tracked<T>(
    root: &Path,
    approved_untracked: &BTreeSet<String>,
    mut capture: impl FnMut(&BTreeSet<String>, &BTreeMap<String, String>) -> io::Result<T>,
) -> io::Result<T> {
    let mut attempt = 0;
    loop {
        let entries = tracked_entries(root, approved_untracked)?;
        let result = capture(&entries.0, &entries.1).and_then(|captured| {
            if tracked_entries(root, approved_untracked)? == entries {
                Ok(captured)
            } else {
                Err(raced("tracked path set changed during snapshot".into()))
            }
        });
        match result {
            Err(error) if error.kind() == io::ErrorKind::Interrupted && attempt < 2 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

fn git(root: &Path) -> io::Result<Command> {
    let mut command = crate::platform::system_command("git")?;
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            crate::platform::NO_HOOKS,
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(crate::platform::GIT_OPTIONS)
        .arg("-C")
        .arg(root);
    Ok(command)
}

/// Git only runs in `staging`, which sandboxed commands can't change. They may write to `directory`, and settings planted
/// there would run as the host.
pub fn create_worktree(
    snapshot: &Snapshot,
    directory: &Path,
    staging: &Path,
    max_bytes: usize,
) -> io::Result<PathBuf> {
    let staging = crate::platform::private_tempdir("worktree-", staging)?;
    let depot = crate::canonical(staging.path())?.join("depot");
    let metadata = depot.join(".git");
    snapshot.write_new(&depot, max_bytes)?;
    let run = |folder: &Path, arguments: &[&str]| {
        if git(folder)?.args(arguments).output()?.status.success() {
            Ok(())
        } else {
            Err(invalid("isolated worktree preparation failed"))
        }
    };
    run(&depot, &["init", "--quiet", "--template="])?;
    fs::create_dir_all(metadata.join("info"))?;
    fs::write(
        metadata.join("info/attributes"),
        "* -text -filter -ident -working-tree-encoding -eol\n",
    )?;
    run(&depot, &["add", "--all", "--force"])?;
    run(
        &depot,
        &[
            "-c",
            "user.name=Oh My Diff",
            "-c",
            "user.email=omd@localhost",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "Isolated task input",
        ],
    )?;
    run(
        &depot,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            "--no-checkout",
            "../worker",
            "HEAD",
        ],
    )?;
    run(&depot.with_file_name("worker"), &["read-tree", "HEAD"])?;

    fs::create_dir(directory)?;
    let directory = crate::canonical(directory)?;
    let worker = directory.join("worker");
    snapshot.write_new(&worker, max_bytes)?;
    let git_path = |path: PathBuf| {
        path.to_str()
            .map(|path| path.replace(std::path::MAIN_SEPARATOR, "/"))
            .ok_or_else(|| invalid("non-UTF8 workspace"))
    };
    let link = git_path(worker.join(".git"))?;
    fs::write(metadata.join("worktrees/worker/gitdir"), link + "\n")?;
    let target = Directory::open(&directory)?;
    copy_directory(
        &metadata,
        &target
            .create_directory("depot".as_ref())?
            .create_directory(".git".as_ref())?,
    )?;
    let link = git_path(directory.join("depot/.git/worktrees/worker"))?;
    writeln!(
        target.child("worker".as_ref())?.create(".git".as_ref())?,
        "gitdir: {link}"
    )?;
    Ok(worker)
}

fn copy_directory(source: &Path, target: &Directory) -> io::Result<()> {
    for entry in fs::read_dir(source)? {
        let (entry, name) = entry.map(|entry| (entry.path(), entry.file_name()))?;
        if entry.is_dir() {
            copy_directory(&entry, &target.create_directory(&name)?)?;
        } else {
            io::copy(&mut fs::File::open(&entry)?, &mut target.create(&name)?)?;
        }
    }
    Ok(())
}

pub fn cleanup_owned_directory(parent: &Path, directory: &Path) -> io::Result<()> {
    if !directory.exists() {
        return Ok(());
    }
    let parent = crate::canonical(parent)?;
    let directory_parent = crate::canonical(
        directory
            .parent()
            .ok_or_else(|| invalid("owned directory parent missing"))?,
    )?;
    if directory_parent != parent
        || directory.file_name().is_none()
        || fs::symlink_metadata(directory)?.file_type().is_symlink()
    {
        return Err(invalid("cleanup target is not a direct owned directory"));
    }
    fs::remove_dir_all(directory)
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    use crate::test_files::set_readable;
    use std::cell::Cell;

    #[test]
    fn workspaces_outside_git_are_scoped_unless_they_hold_home() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        assert!(!scoped_under(Path::new("/"), None));
        assert!(!scoped_under(&root, Some(&root)));
        assert!(!scoped_under(&root, Some(&root.join("me"))));
        assert!(scoped_under(&root.join("project"), Some(&root.join("me"))));
        fs::create_dir(root.join(".git")).unwrap();
        assert!(scoped_under(&root, Some(&root.join("me"))));
    }

    #[test]
    fn waiting_callers_share_one_capture_and_a_later_caller_gets_a_new_one() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        let slot = CAPTURES
            .lock()
            .unwrap()
            .entry(root.clone())
            .or_default()
            .clone();
        let running = slot.lock().unwrap();
        let mut waiting = Vec::new();
        for _ in 0..3 {
            let root = root.clone();
            waiting.push(std::thread::spawn(move || {
                WorkspaceIndex::shared(&root).unwrap()
            }));
        }
        while std::sync::Arc::strong_count(&slot) < 5 {
            std::thread::yield_now();
        }
        drop(running);
        let shared: Vec<_> = waiting
            .into_iter()
            .map(|caller| caller.join().unwrap())
            .collect();
        assert!(
            shared
                .iter()
                .all(|index| std::sync::Arc::ptr_eq(index, &shared[0]))
        );
        fs::write(root.join("b.txt"), "two\n").unwrap();
        let later = WorkspaceIndex::shared(&root).unwrap();
        assert_eq!(shared[0].changed(&later).len(), 1);
    }

    #[test]
    fn workspace_index_rehashes_same_size_edits() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        fs::write(root.join("a.txt"), "two\n").unwrap();
        let after = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        assert_eq!(after.files["a.txt"], crate::sha256_hex(b"two\n"));
        assert_eq!(before.changed(&after).len(), 1);
    }

    #[test]
    fn streamed_digest_matches_the_captured_snapshot_and_its_limit() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("b.sh"), "two\n").unwrap();
        #[cfg(unix)]
        crate::test_files::set_mode(&root.join("b.sh"), 0o755);
        let paths = BTreeSet::from(["a.txt".into(), "b.sh".into(), "gone".into()]);
        let digest = Snapshot::digest(&root, &paths, 64).unwrap();
        assert_eq!(digest, Snapshot::capture(&root, &paths, 64).unwrap().hash());
        #[cfg(unix)]
        {
            crate::test_files::set_mode(&root.join("b.sh"), 0o644);
            assert_ne!(Snapshot::digest(&root, &paths, 64).unwrap(), digest);
        }
        assert_ne!(
            Snapshot::digest(&root, &paths, 1).unwrap(),
            Snapshot::digest(&root, &paths, 64).unwrap()
        );
    }

    #[test]
    fn workspace_index_follows_the_repository_ignore_rules() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        let names = [
            "build/x.rs",
            ".cache/note.md",
            "out/y.txt",
            ".git/HEAD",
            ".omd/state",
        ];
        for name in names {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), "one\n").unwrap();
        }
        fs::write(root.join(".gitignore"), "out/\n").unwrap();
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        for name in names {
            fs::write(root.join(name), "two\n").unwrap();
        }
        let after = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        let changed: Vec<_> = before
            .changed(&after)
            .into_iter()
            .map(|change| change.path)
            .collect();
        assert_eq!(changed, [".cache/note.md", "build/x.rs"]);
    }

    #[test]
    fn workspace_index_skips_git_files_and_names_it_cannot_address() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        for name in [".git", "sub/.git", "sub/.GIT", "sub/.omd", "sub/a.txt"] {
            fs::write(root.join(name), "gitdir: elsewhere\n").unwrap();
        }
        #[cfg(unix)]
        fs::write(root.join("sub/a\\b.txt"), "one\n").unwrap();
        #[cfg(target_os = "linux")]
        fs::write(
            root.join(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"\xff.txt")),
            "one\n",
        )
        .unwrap();
        let index = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        assert_eq!(index.files.keys().collect::<Vec<_>>(), ["sub/a.txt"]);
        assert!(WorkspaceIndex::capture(&root, 0, 1024).is_err());
    }

    #[test]
    fn workspace_index_skips_unreadable_directories_without_reporting_deletions() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        for name in ["listed", "locked"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("a.txt"), "one\n").unwrap();
        }
        fs::write(root.join("b.txt"), "one\n").unwrap();
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        fs::write(root.join("b.txt"), "two\n").unwrap();
        #[cfg(unix)]
        crate::test_files::set_mode(&root.join("listed"), 0o400);
        set_readable(&root.join("locked"), false);
        let after = WorkspaceIndex::capture(&root, 16, 1024);
        set_readable(&root.join("listed"), true);
        set_readable(&root.join("locked"), true);
        let after = after.unwrap();
        for changes in [before.changed(&after), after.changed(&before)] {
            let paths: Vec<_> = changes.into_iter().map(|change| change.path).collect();
            assert_eq!(paths, ["b.txt"]);
        }
    }

    #[test]
    fn workspace_index_tracks_an_unreadable_file_by_identity() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        let path = root.join("locked.txt");
        fs::write(&path, "one\n").unwrap();
        set_readable(&path, false);
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        fs::write(&path, "longer\n").unwrap();
        let after = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        assert_eq!(before.changed(&after).len(), 1);
    }

    #[test]
    fn hardlinked_files_are_tracked_by_identity_and_never_read() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::hard_link(root.join("a.txt"), root.join("b.txt")).unwrap();
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        assert_ne!(before.files["b.txt"], crate::sha256_hex(b"one\n"));
        fs::write(root.join("b.txt"), "two\n").unwrap();
        let after = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        assert_eq!(before.changed(&after).len(), 2);
        let paths = BTreeSet::from(["a.txt".into()]);
        let error = Snapshot::capture(&root, &paths, 64)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("workspace hardlink rejected: a.txt "),
            "{error}"
        );
        let digest = Snapshot::digest(&root, &paths, 64).unwrap();
        fs::write(root.join("b.txt"), "three\n").unwrap();
        assert_ne!(Snapshot::digest(&root, &paths, 64).unwrap(), digest);
        fs::write(root.join("b.txt"), "two\n").unwrap();
        let transaction = WorkspaceTransaction {
            expected: BTreeMap::from([(
                "a.txt".into(),
                Some(Fingerprint::Hash(crate::sha256_hex(b"one\n"))),
            )]),
            writes: BTreeMap::from([("a.txt".into(), "two\n".into())]),
            ..Default::default()
        };
        let error = transaction.apply(&root, || true).unwrap_err().to_string();
        assert!(
            error.starts_with("workspace hardlink rejected: a.txt "),
            "{error}"
        );
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "two\n");
    }

    #[test]
    fn tracked_trees_keep_symlinks_and_submodules_and_digest_past_the_budget() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        let run = |args: &[&str]| {
            assert!(
                git(&root)
                    .unwrap()
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        run(&["init", "-q"]);
        fs::write(root.join("AGENTS.md"), "rules\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
        #[cfg(windows)]
        fs::write(root.join("CLAUDE.md"), "AGENTS.md").unwrap();
        fs::write(root.join("large"), vec![b'x'; 256]).unwrap();
        run(&["add", "."]);
        let submodule = |commit: &str| {
            run(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{commit},vendor"),
            ])
        };
        submodule(&"1".repeat(40));
        let approved = BTreeSet::new();
        let snapshot = capture_tracked(&root, &approved, 1024).unwrap();
        assert_eq!(
            snapshot.files.keys().collect::<Vec<_>>(),
            ["AGENTS.md", "CLAUDE.md", "large"]
        );
        assert_eq!(snapshot.files["CLAUDE.md"].symlink, cfg!(unix));
        assert_eq!(snapshot.files["CLAUDE.md"].bytes, b"AGENTS.md");
        let link = BTreeSet::from(["CLAUDE.md".into()]);
        assert_eq!(Snapshot::capture(&root, &link, 1024).is_err(), cfg!(unix));
        let output = tempfile::tempdir().unwrap();
        let worker =
            create_worktree(&snapshot, &output.path().join("agent"), output.path(), 1024).unwrap();
        assert_eq!(fs::read(worker.join("AGENTS.md")).unwrap(), b"rules\n");
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(worker.join("CLAUDE.md")).unwrap(),
            Path::new("AGENTS.md")
        );
        let digest = hash_tracked(&root, &approved, 1024, |_| true).unwrap();
        assert!(capture_tracked(&root, &approved, 64).is_err());
        assert!(
            hash_tracked(&root, &approved, 64, |_| true)
                .unwrap()
                .is_some()
        );
        submodule(&"2".repeat(40));
        assert_ne!(
            hash_tracked(&root, &approved, 1024, |_| true).unwrap(),
            digest
        );
    }

    #[test]
    fn transaction_renames_and_updates_exact_scope() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("old.ts"), "export const value = 1;\n").unwrap();
        fs::write(root.join("barrel.ts"), "export * from './old';\n").unwrap();
        let transaction = WorkspaceTransaction {
            expected: BTreeMap::from([
                (
                    "old.ts".into(),
                    Some(Fingerprint::Hash(crate::sha256_hex(
                        b"export const value = 1;\n",
                    ))),
                ),
                ("new.ts".into(), None),
                (
                    "barrel.ts".into(),
                    Some(Fingerprint::Hash(crate::sha256_hex(
                        b"export * from './old';\n",
                    ))),
                ),
            ]),
            writes: BTreeMap::from([("barrel.ts".into(), "export * from './new';\n".into())]),
            renames: vec![WorkspaceRename {
                old: "old.ts".into(),
                new: "new.ts".into(),
            }],
            ..Default::default()
        };
        let result = transaction.apply(&root, || true).unwrap();
        assert!(!root.join("old.ts").exists());
        assert_eq!(
            fs::read_to_string(root.join("new.ts")).unwrap(),
            "export const value = 1;\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("barrel.ts")).unwrap(),
            "export * from './new';\n"
        );
        assert_eq!(result.files["old.ts"], None);
        assert_eq!(
            result.files["new.ts"],
            Some(crate::sha256_hex(b"export const value = 1;\n"))
        );
    }

    #[test]
    fn transaction_rejects_stale_versions_without_writing() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("file.py"), "changed\n").unwrap();
        let transaction = WorkspaceTransaction {
            expected: BTreeMap::from([(
                "file.py".into(),
                Some(Fingerprint::Hash(crate::sha256_hex(b"old\n"))),
            )]),
            writes: BTreeMap::from([("file.py".into(), "new\n".into())]),
            renames: Vec::new(),
            ..Default::default()
        };
        assert!(
            transaction
                .apply(&root, || true)
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        assert_eq!(
            fs::read_to_string(root.join("file.py")).unwrap(),
            "changed\n"
        );
    }

    #[test]
    fn transaction_rolls_back_after_cancellation() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("a.py"), "a\n").unwrap();
        fs::write(root.join("b.py"), "b\n").unwrap();
        let transaction = WorkspaceTransaction {
            expected: BTreeMap::from([
                (
                    "a.py".into(),
                    Some(Fingerprint::Hash(crate::sha256_hex(b"a\n"))),
                ),
                (
                    "b.py".into(),
                    Some(Fingerprint::Hash(crate::sha256_hex(b"b\n"))),
                ),
            ]),
            writes: BTreeMap::from([
                ("a.py".into(), "new a\n".into()),
                ("b.py".into(), "new b\n".into()),
            ]),
            renames: Vec::new(),
            ..Default::default()
        };
        let calls = Cell::new(0);
        assert!(
            transaction
                .apply(&root, || {
                    calls.set(calls.get() + 1);
                    calls.get() < 4
                })
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        assert_eq!(fs::read_to_string(root.join("a.py")).unwrap(), "a\n");
        assert_eq!(fs::read_to_string(root.join("b.py")).unwrap(), "b\n");
    }

    #[test]
    fn transaction_rejects_symlinks_and_git_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("outside"), "safe").unwrap();
        crate::test_files::link_folder(&root.join("outside"), &root.join("link"));
        for name in ["link", ".git/config"] {
            let transaction = WorkspaceTransaction {
                expected: BTreeMap::from([(name.into(), None)]),
                writes: BTreeMap::from([(name.into(), "bad".into())]),
                renames: Vec::new(),
                ..Default::default()
            };
            assert!(transaction.apply(&root, || true).is_err());
        }
        assert_eq!(fs::read_to_string(root.join("outside")).unwrap(), "safe");
    }

    #[test]
    fn transaction_mixes_text_and_binary_writes_with_delete_and_backup() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        fs::write(root.join("keep.txt"), "keep\n").unwrap();
        fs::write(root.join("drop.txt"), "drop\n").unwrap();
        let (size, mtime_ms) = stat_fingerprint(&root, "drop.txt").unwrap().unwrap();
        let saved = std::cell::RefCell::new(BTreeMap::new());
        let sink = |files: &BTreeMap<&str, Option<&[u8]>>| {
            *saved.borrow_mut() = files
                .iter()
                .map(|(name, bytes)| ((*name).to_owned(), bytes.map(<[u8]>::to_vec)))
                .collect();
            Ok(serde_json::json!({"backup": "ok"}))
        };
        let transaction = WorkspaceTransaction {
            expected: BTreeMap::from([
                (
                    "drop.txt".into(),
                    Some(Fingerprint::Stat { size, mtime_ms }),
                ),
                (
                    "keep.txt".into(),
                    Some(Fingerprint::Hash(crate::sha256_hex(b"keep\n"))),
                ),
                ("binary.bin".into(), None),
            ]),
            writes: BTreeMap::from([("keep.txt".into(), "kept\n".into())]),
            byte_writes: BTreeMap::from([("binary.bin".into(), vec![0, 255, 128])]),
            deletes: vec!["drop.txt".into()],
            backup: true,
            ..Default::default()
        };
        let result = transaction
            .apply_with_backup(&root, || true, Some(&sink))
            .unwrap();
        assert!(!root.join("drop.txt").exists());
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "kept\n");
        assert_eq!(fs::read(root.join("binary.bin")).unwrap(), [0, 255, 128]);
        assert_eq!(
            result.files["binary.bin"],
            Some(crate::sha256_hex([0, 255, 128]))
        );
        assert_eq!(result.files["drop.txt"], None);
        assert_eq!(result.backup, Some(serde_json::json!({"backup": "ok"})));
        assert_eq!(saved.borrow()["drop.txt"], Some(b"drop\n".to_vec()));
        assert_eq!(saved.borrow()["keep.txt"], Some(b"keep\n".to_vec()));
        assert_eq!(saved.borrow()["binary.bin"], None);
        let stale = WorkspaceTransaction {
            expected: BTreeMap::from([(
                "keep.txt".into(),
                Some(Fingerprint::Stat {
                    size: 1,
                    mtime_ms: 1,
                }),
            )]),
            deletes: vec!["keep.txt".into()],
            ..Default::default()
        };
        assert!(
            stale
                .apply(&root, || true)
                .unwrap_err()
                .to_string()
                .contains("stale")
        );
        let missing_sink = WorkspaceTransaction {
            expected: BTreeMap::from([(
                "keep.txt".into(),
                Some(Fingerprint::Hash(crate::sha256_hex(b"kept\n"))),
            )]),
            deletes: vec!["keep.txt".into()],
            backup: true,
            ..Default::default()
        };
        assert!(missing_sink.apply(&root, || true).is_err());
        assert!(root.join("keep.txt").exists());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// A spare drive letter that leads to a folder.
    struct Drive(String);

    impl Drive {
        fn to(folder: &Path) -> Option<Self> {
            ('G'..='Z')
                .map(|letter| format!("{letter}:"))
                .find(|name| {
                    !Path::new(&format!("{name}\\")).exists()
                        && Command::new("subst")
                            .arg(name)
                            .arg(folder)
                            .status()
                            .is_ok_and(|status| status.success())
                })
                .map(Self)
        }
    }

    impl Drop for Drive {
        fn drop(&mut self) {
            let _ = Command::new("subst").args([&self.0, "/d"]).status();
        }
    }

    /// `where` fails when it can't find its arguments, so a hook that is a copy of it fails the command that ran it.
    #[test]
    fn windows_host_git_ignores_planted_hooks() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::canonical(directory.path()).unwrap();
        let run =
            |command: &mut Command| command.stdin(std::process::Stdio::null()).output().unwrap();
        for arguments in [
            vec!["init", "--quiet", "--initial-branch=main"],
            vec![
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            let output = run(git(&root).unwrap().args(arguments));
            assert!(output.status.success(), "{output:?}");
        }
        let hook =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/where.exe");
        let nul = PathBuf::from(format!(r"\\?\{}\NUL", root.display()));
        for folder in [root.join(".git/hooks"), nul, root.join("dev/null")] {
            fs::create_dir_all(&folder).unwrap();
            fs::copy(&hook, folder.join("post-checkout.exe")).unwrap();
        }
        fs::copy(&hook, root.join("dev/null/reference-transaction.exe")).unwrap();
        let drive = Drive::to(&root).unwrap();
        let drive = PathBuf::from(format!("{}\\", drive.0));
        let works = |folder: &Path, setting: Option<&str>, arguments: [&str; 3]| {
            let mut command = git(folder).unwrap();
            if let Some(setting) = setting {
                command.args(["-c", setting]);
            }
            run(command.args(arguments)).status.success()
        };
        let switch = |setting| works(&root, setting, ["checkout", "--quiet", "--detach"]);
        let branch = |setting| works(&drive, setting, ["update-ref", "refs/heads/new", "HEAD"]);
        assert!(
            !switch(Some("core.hooksPath=.git/hooks")),
            "the planted hook never runs"
        );
        assert!(
            !switch(Some("core.hooksPath=NUL")),
            "the hook in the folder named NUL never runs"
        );
        assert!(
            !branch(Some("core.hooksPath=/dev/null")),
            "the hook in the drive's dev\\null never runs"
        );
        assert!(switch(None) && branch(None), "a planted hook ran");
    }
}
