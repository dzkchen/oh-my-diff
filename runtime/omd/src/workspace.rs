use rustix::fs::AtFlags;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::RenameFlags;
use rustix::fs::mkdirat;
use rustix::fs::open;
use rustix::fs::openat;
use rustix::fs::renameat_with;
use rustix::fs::unlinkat;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::io::Write;
use std::io::{self};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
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
    entry: &Option<(Vec<u8>, fs::Permissions)>,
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

fn identity(metadata: &fs::Metadata) -> Vec<u8> {
    let stamp = (
        metadata.len(),
        metadata.ctime(),
        metadata.ctime_nsec(),
        metadata.ino(),
    );
    format!("identity:{stamp:?}").into_bytes()
}

fn raced(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, message)
}

fn read_version(
    root: &Path,
    name: &str,
    max_bytes: usize,
) -> io::Result<Option<(Vec<u8>, fs::Permissions)>> {
    safe_path(root, name)?;
    let directory = open_directory(root)?;
    match open_source(&directory, name) {
        Ok(mut input) => {
            let metadata = input.metadata()?;
            if !metadata.is_file() {
                return Err(invalid("workspace path is not a regular file"));
            }
            if metadata.nlink() != 1 {
                return Err(hardlink(name));
            }
            if metadata.len() > max_bytes as u64 {
                return Err(invalid("workspace file exceeds limit"));
            }
            let mut bytes = Vec::new();
            Read::take(&mut input, max_bytes as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > max_bytes {
                return Err(invalid("workspace file exceeds limit"));
            }
            let after = input.metadata()?;
            if !same_file(&metadata, &after)? {
                return Err(invalid(format!(
                    "workspace file changed during read: {name}"
                )));
            }
            Ok(Some((bytes, metadata.permissions())))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_version(
    root: &Path,
    name: &str,
    bytes: &[u8],
    permissions: &fs::Permissions,
) -> io::Result<()> {
    safe_path(root, name)?;
    let (parent, target) = open_parent(root, name)?;
    let temporary = format!(
        ".{}.omd-transaction-{}-{}",
        target.to_string_lossy(),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos(),
    );
    let mut output = fs::File::from(openat(
        &parent,
        temporary.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?);
    let result = (|| {
        output.write_all(bytes)?;
        output.set_permissions(permissions.clone())?;
        output.sync_all()?;
        rustix::fs::renameat(&parent, temporary.as_str(), &parent, &target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(&parent, temporary.as_str(), AtFlags::empty());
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
        if !repository.is_absolute() || repository.canonicalize()? != repository {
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
                let permissions = current
                    .as_ref()
                    .map(|(_, permissions)| permissions.clone())
                    .unwrap_or_else(|| fs::Permissions::from_mode(0o644));
                write_version(repository, name, bytes, &permissions)?;
                applied.insert(*name, Some(crate::sha256_hex(bytes)));
            }
            for name in &deletes {
                if !active() {
                    return Err(invalid("transaction cancelled"));
                }
                if current_hash(name)? != before_hash(name) {
                    return Err(invalid("workspace changed before delete"));
                }
                let (parent, target) = open_parent(repository, name)?;
                unlinkat(&parent, &target, AtFlags::empty())?;
                applied.insert(*name, None);
            }
            for rename in &self.renames {
                if !active() {
                    return Err(invalid("transaction cancelled"));
                }
                safe_path(repository, &rename.old)?;
                safe_path(repository, &rename.new)?;
                let (old_parent, old_name) = open_parent(repository, &rename.old)?;
                let (new_parent, new_name) = open_parent(repository, &rename.new)?;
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
                rename_exclusive(&old_parent, &old_name, &new_parent, &new_name)?;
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
                        let (parent, target) = open_parent(repository, name)?;
                        if read_version(repository, name, 4 * 1024 * 1024)?.is_some() {
                            unlinkat(&parent, &target, AtFlags::empty())?;
                        }
                    }
                    Some((bytes, permissions)) => {
                        write_version(repository, name, bytes, permissions)?;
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
    Option<io::Result<fs::Metadata>>,
);

fn indexed_name<'a>(repository: &Path, path: &'a Path) -> Option<&'a str> {
    let name = path.strip_prefix(repository).ok()?.to_str()?;
    (!name.contains('\\')).then_some(name)
}

fn walk(repository: &Path, builder: &mut ignore::WalkBuilder, max_files: usize) -> Vec<Walked> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let files = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get().min(8));
    builder.threads(threads).build_parallel().run(|| {
        let sender = sender.clone();
        let files = &files;
        Box::new(move |entry| {
            let metadata = entry
                .as_ref()
                .ok()
                .map(|entry| fs::symlink_metadata(entry.path()));
            let file = matches!((&entry, &metadata), (Ok(entry), Some(Ok(metadata)))
                if metadata.is_file() && indexed_name(repository, entry.path()).is_some());
            let _ = sender.send((entry, metadata));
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
        if !repository.is_absolute() || repository.canonicalize()? != repository {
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
                unreadable.extend(inside.and_then(Path::to_str).map(str::to_owned));
            }
            skipped
        };
        for (entry, metadata) in walk(repository, &mut builder, max_files) {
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
            let metadata = match metadata {
                Some(Ok(metadata)) => metadata,
                Some(Err(error)) if gone(&error) || denied(path, &error) => continue,
                Some(Err(error)) => return Err(error),
                None => continue,
            };
            if metadata.is_file() {
                let Some(name) = indexed_name(repository, path) else {
                    continue;
                };
                bytes = bytes.saturating_add(metadata.len() as usize);
                if found.len() >= max_files || bytes > max_bytes {
                    return Err(invalid("workspace index exceeds bounds"));
                }
                found.push((name.to_owned(), metadata));
            }
        }
        let mut stamped = BTreeMap::new();
        let mut files = BTreeMap::new();
        for (name, metadata) in found {
            let stamp = (
                metadata.len(),
                metadata.ctime(),
                metadata.ctime_nsec(),
                metadata.ino(),
            );
            let hash = match cached.get(&name) {
                Some((seen, hash)) if *seen == stamp => hash.clone(),
                // A hardlink may share an inode with a file outside the repository, so only its identity is observed.
                _ if metadata.nlink() != 1 => crate::sha256_hex(identity(&metadata)),
                _ => match read_version(repository, &name, max_bytes) {
                    Ok(Some((content, _))) => crate::sha256_hex(&content),
                    Ok(None) => continue,
                    Err(_) => crate::sha256_hex(identity(&metadata)),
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
type Stamped = BTreeMap<String, ((u64, i64, i64, u64), String)>;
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

pub fn agent_writable(path: &Path, launch: &Path) -> bool {
    path.starts_with(git_work_tree(launch).as_deref().unwrap_or(launch))
}

pub fn workspace_scoped(launch: &Path) -> bool {
    let home = std::env::var_os("HOME").and_then(|home| Path::new(&home).canonicalize().ok());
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
        || name.split('/').any(|part| part.is_empty() || part == ".")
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
    Ok(resolved)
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
        match fs::DirBuilder::new().mode(0o700).create(&path) {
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
    open_source(&open_directory(&root.canonicalize()?)?, name)
}

fn open_directory(path: &Path) -> io::Result<fs::File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = fs::File::from(open("/", flags, Mode::empty())?);
    for component in path.components() {
        if let Component::Normal(name) = component {
            directory = fs::File::from(openat(&directory, name, flags, Mode::empty())?);
        }
    }
    Ok(directory)
}

/// Renames onto an absent target; where the filesystem has no exclusive rename, the caller's absence check stands in.
pub(crate) fn rename_exclusive<D: std::os::fd::AsFd + Copy, P: rustix::path::Arg + Copy>(
    old_dir: D,
    old: P,
    new_dir: D,
    new: P,
) -> io::Result<()> {
    match renameat_with(old_dir, old, new_dir, new, RenameFlags::NOREPLACE) {
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOTSUP | rustix::io::Errno::NOSYS) => {
            Ok(rustix::fs::renameat(old_dir, old, new_dir, new)?)
        }
        result => Ok(result?),
    }
}

fn open_parent(root: &Path, name: &str) -> io::Result<(fs::File, std::ffi::OsString)> {
    let mut directory = open_directory(root)?;
    let mut parts = Path::new(name).components().peekable();
    while let Some(Component::Normal(part)) = parts.next() {
        if parts.peek().is_none() {
            return Ok((directory, part.to_os_string()));
        }
        directory = fs::File::from(openat(
            &directory,
            part,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
    }
    Err(invalid("workspace parent missing"))
}

fn open_source(root: &fs::File, name: &str) -> io::Result<fs::File> {
    let mut directory = root.try_clone()?;
    let mut parts = Path::new(name).components().peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        let flags = OFlags::RDONLY
            | OFlags::NOFOLLOW
            | OFlags::CLOEXEC
            | if parts.peek().is_some() {
                OFlags::DIRECTORY
            } else {
                OFlags::NONBLOCK
            };
        directory = fs::File::from(openat(&directory, name, flags, Mode::empty())?);
    }
    Ok(directory)
}

fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> io::Result<bool> {
    Ok(before.is_file() && same_entry(before, after)?)
}

fn same_entry(before: &fs::Metadata, after: &fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(before.file_type() == after.file_type()
        && before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.len() == after.len()
        && before.modified()? == after.modified()?
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
        && before.mode() == after.mode())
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
    let root = root.canonicalize()?;
    let directory = open_directory(&root)?;
    let mut observed = BTreeMap::new();
    let mut remaining = max_bytes;
    for name in paths {
        let path = checked_path(&root, name, visit != Visit::Contents)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                observed.insert(name.clone(), None);
                continue;
            }
            Err(error) => return Err(error),
        };
        let changed = || raced(format!("source changed during snapshot: {name}"));
        let count = if metadata.file_type().is_symlink() {
            if visit == Visit::Contents {
                return Err(invalid("snapshot symlink rejected"));
            }
            let (parent, leaf) = open_parent(&root, name)?;
            let link = rustix::fs::readlinkat(&parent, leaf.as_os_str(), Vec::new())?;
            let count = read(name, &mut link.as_bytes(), SYMLINK)?;
            if !same_entry(&metadata, &fs::symlink_metadata(&path)?)? {
                return Err(changed());
            }
            count
        } else if metadata.is_file() {
            let mut input = open_source(&directory, name)?;
            if !same_file(&metadata, &input.metadata()?)? {
                return Err(changed());
            }
            let hardlinked = metadata.nlink() != 1;
            let identify = visit == Visit::Digest;
            if hardlinked && !identify {
                return Err(hardlink(name));
            }
            let kind = u8::from(metadata.permissions().mode() & 0o111 != 0) * EXECUTABLE;
            let count = if hardlinked || (identify && metadata.len() > remaining as u64) {
                read(name, &mut identity(&metadata).as_slice(), kind)?;
                0
            } else {
                read(
                    name,
                    &mut (&mut input).take(remaining.saturating_add(1) as u64),
                    kind,
                )?
            };
            if !same_file(&metadata, &input.metadata()?)?
                || !same_file(&metadata, &fs::symlink_metadata(&path)?)?
            {
                return Err(changed());
            }
            count
        } else {
            observed.insert(name.clone(), Some(metadata));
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
        observed.insert(name.clone(), Some(metadata));
    }
    for (name, before) in observed {
        match (before, fs::symlink_metadata(root.join(&name))) {
            (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => (),
            (Some(before), Ok(current)) if same_entry(&before, &current)? => (),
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
        let parent = root
            .parent()
            .ok_or_else(|| invalid("missing snapshot parent"))?
            .canonicalize()?;
        let parent = open_directory(&parent)?;
        let name = root
            .file_name()
            .ok_or_else(|| invalid("missing snapshot directory"))?;
        mkdirat(&parent, name, Mode::from_raw_mode(0o700))?;
        let directory = fs::File::from(openat(
            &parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        for (name, file) in &self.files {
            let mut parent = directory.try_clone()?;
            let mut parts = Path::new(name).components().peekable();
            while let Some(Component::Normal(name)) = parts.next() {
                if parts.peek().is_some() {
                    match mkdirat(&parent, name, Mode::from_raw_mode(0o700)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                        Err(error) => return Err(error.into()),
                    }
                    parent = fs::File::from(openat(
                        &parent,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )?);
                } else if file.symlink {
                    use std::os::unix::ffi::OsStrExt;
                    rustix::fs::symlinkat(std::ffi::OsStr::from_bytes(&file.bytes), &parent, name)?;
                } else {
                    parent = fs::File::from(openat(
                        &parent,
                        name,
                        OFlags::WRONLY
                            | OFlags::CREATE
                            | OFlags::EXCL
                            | OFlags::NOFOLLOW
                            | OFlags::CLOEXEC,
                        Mode::from_raw_mode(0o600),
                    )?);
                }
            }
            if file.symlink {
                continue;
            }
            let mut output = parent;
            output.write_all(&file.bytes)?;
            output.sync_all()?;
            {
                use std::os::unix::fs::PermissionsExt;
                output.set_permissions(fs::Permissions::from_mode(if file.executable {
                    0o755
                } else {
                    0o644
                }))?;
            }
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
    let output = git(root)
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

fn git(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgsign=false",
            "-C",
        ])
        .arg(root);
    command
}

pub fn create_worktree(
    snapshot: &Snapshot,
    directory: &Path,
    max_bytes: usize,
) -> io::Result<PathBuf> {
    fs::create_dir(directory)?;
    let directory = directory.canonicalize()?;
    let depot = directory.join("depot");
    snapshot.write_new(&depot, max_bytes)?;
    let worker = directory.join("worker");
    for arguments in [
        vec!["init", "--quiet"],
        vec!["add", "--all", "--force"],
        vec![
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
        vec![
            "worktree",
            "add",
            "--quiet",
            "--detach",
            worker
                .to_str()
                .ok_or_else(|| invalid("non-UTF8 workspace"))?,
            "HEAD",
        ],
    ] {
        let output = git(&depot).args(arguments).output()?;
        if !output.status.success() {
            return Err(invalid(
                "isolated worktree preparation failed; retained depot for diagnosis",
            ));
        }
        if !depot.join(".git/info/attributes").exists() {
            fs::write(
                depot.join(".git/info/attributes"),
                "* -text -filter -ident -working-tree-encoding -eol\n",
            )?;
        }
    }
    let paths = snapshot.files.keys().cloned().collect();
    if Snapshot::capture_tree(&worker, &paths, max_bytes)? != *snapshot {
        return Err(invalid("worktree bytes differ from captured input"));
    }
    Ok(worker)
}

pub fn cleanup_owned_directory(parent: &Path, directory: &Path) -> io::Result<()> {
    if !directory.exists() {
        return Ok(());
    }
    let parent = parent.canonicalize()?;
    let directory_parent = directory
        .parent()
        .ok_or_else(|| invalid("owned directory parent missing"))?
        .canonicalize()?;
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
    use std::cell::Cell;

    #[test]
    fn workspaces_outside_git_are_scoped_unless_they_hold_home() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        assert!(!scoped_under(Path::new("/"), None));
        assert!(!scoped_under(&root, Some(&root)));
        assert!(!scoped_under(&root, Some(&root.join("me"))));
        assert!(scoped_under(&root.join("project"), Some(&root.join("me"))));
        fs::create_dir(root.join(".git")).unwrap();
        assert!(scoped_under(&root, Some(&root.join("me"))));
    }

    #[test]
    fn workspace_index_keeps_its_hash_cache_when_a_capture_fails() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        WorkspaceIndex::capture(&root, 1, 1024).unwrap();
        fs::write(root.join("b.txt"), "two\n").unwrap();
        assert!(WorkspaceIndex::capture(&root, 1, 1024).is_err());
        assert!(HASHES.lock().unwrap().contains_key(&root));
    }

    #[test]
    fn waiting_callers_share_one_capture_and_a_later_caller_gets_a_new_one() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        let slot = CAPTURES
            .lock()
            .unwrap()
            .entry(root.clone())
            .or_default()
            .clone();
        let running = slot.lock().unwrap();
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || WorkspaceIndex::shared(&root).unwrap())
            })
            .collect();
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
        let root = directory.path().canonicalize().unwrap();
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
        let root = directory.path().canonicalize().unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("b.sh"), "two\n").unwrap();
        fs::set_permissions(root.join("b.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let paths = BTreeSet::from(["a.txt".into(), "b.sh".into(), "gone".into()]);
        let digest = Snapshot::digest(&root, &paths, 64).unwrap();
        assert_eq!(digest, Snapshot::capture(&root, &paths, 64).unwrap().hash());
        fs::set_permissions(root.join("b.sh"), fs::Permissions::from_mode(0o644)).unwrap();
        assert_ne!(Snapshot::digest(&root, &paths, 64).unwrap(), digest);
        assert_ne!(
            Snapshot::digest(&root, &paths, 1).unwrap(),
            Snapshot::digest(&root, &paths, 64).unwrap()
        );
    }

    #[test]
    fn workspace_index_follows_the_repository_ignore_rules() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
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
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        for name in [
            ".git",
            "sub/.git",
            "sub/.GIT",
            "sub/.omd",
            "sub/a\\b.txt",
            "sub/a.txt",
        ] {
            fs::write(root.join(name), "gitdir: elsewhere\n").unwrap();
        }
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
        let root = directory.path().canonicalize().unwrap();
        for name in ["listed", "locked"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("a.txt"), "one\n").unwrap();
        }
        fs::write(root.join("b.txt"), "one\n").unwrap();
        let mode = |name: &str, mode| {
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(mode)).unwrap()
        };
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        fs::write(root.join("b.txt"), "two\n").unwrap();
        mode("listed", 0o400);
        mode("locked", 0);
        let after = WorkspaceIndex::capture(&root, 16, 1024);
        mode("listed", 0o700);
        mode("locked", 0o700);
        let after = after.unwrap();
        for changes in [before.changed(&after), after.changed(&before)] {
            let paths: Vec<_> = changes.into_iter().map(|change| change.path).collect();
            assert_eq!(paths, ["b.txt"]);
        }
    }

    #[test]
    fn workspace_index_tracks_an_unreadable_file_by_identity() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let path = root.join("locked.txt");
        fs::write(&path, "one\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o200)).unwrap();
        let before = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        fs::write(&path, "longer\n").unwrap();
        let after = WorkspaceIndex::capture(&root, 16, 1024).unwrap();
        assert_eq!(before.changed(&after).len(), 1);
    }

    #[test]
    fn hardlinked_files_are_tracked_by_identity_and_never_read() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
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
        let root = directory.path().canonicalize().unwrap();
        let run = |args: &[&str]| assert!(git(&root).args(args).output().unwrap().status.success());
        run(&["init", "-q"]);
        fs::write(root.join("AGENTS.md"), "rules\n").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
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
        assert!(snapshot.files["CLAUDE.md"].symlink);
        assert_eq!(snapshot.files["CLAUDE.md"].bytes, b"AGENTS.md");
        let link = BTreeSet::from(["CLAUDE.md".into()]);
        assert!(Snapshot::capture(&root, &link, 1024).is_err());
        let output = tempfile::tempdir().unwrap();
        let worker = create_worktree(&snapshot, &output.path().join("agent"), 1024).unwrap();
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
        let root = directory.path().canonicalize().unwrap();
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
        let root = directory.path().canonicalize().unwrap();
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
        let root = directory.path().canonicalize().unwrap();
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
        let root = directory.path().canonicalize().unwrap();
        fs::write(root.join("outside"), "safe").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("link")).unwrap();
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
        let root = directory.path().canonicalize().unwrap();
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
