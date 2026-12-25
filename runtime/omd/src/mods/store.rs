use super::FileStamp;
use super::ModConfiguration;
use super::ModPackage;
use super::ModSelection;
use super::Result;
use super::failure;
use super::file_stamp;
use super::identifier;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;

pub(crate) type DataSelection = (u64, ModSelection, Option<Vec<(PathBuf, FileStamp)>>);
pub struct Trust {
    pub path: PathBuf,
    pub sha256: String,
    pub capabilities: Vec<String>,
    pub scope: String,
    pub secret_environment: Vec<String>,
    pub expires_at: Option<u64>,
}

pub(super) fn grant(selection: &Value) -> String {
    let pinned = selection["scope"] == "project";
    let mut grant = json!({"path": selection["path"], "sha256": if pinned { &selection["sha256"] } else { &Value::Null },
        "capabilities": selection["capabilities"], "scope": selection["scope"],
        "secret_environment": selection.get("secret_environment").unwrap_or(&json!([]))});
    if let Some(expires_at) = selection.get("expires_at").filter(|value| !value.is_null()) {
        grant["expires_at"] = expires_at.clone();
    }
    crate::canonical_json(&grant)
}

#[cfg(test)]
thread_local! { pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) struct VerifiedPackage {
    pub(super) files: Vec<(PathBuf, FileStamp)>,
    pub(super) package: ModPackage,
    pub(super) sha256: String,
    pub(super) source: String,
    pub(super) assets: BTreeMap<String, String>,
}

static VERIFIED_PACKAGES: LazyLock<Mutex<HashMap<PathBuf, Arc<VerifiedPackage>>>> =
    LazyLock::new(Default::default);

pub(super) fn read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    read_identified(path, limit).map(|(bytes, _)| bytes)
}

fn read_identified(path: &Path, limit: u64) -> Result<(Vec<u8>, FileStamp)> {
    #[cfg(test)]
    READS.set(READS.get() + 1);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(failure("regular_file_required"));
    }
    let mut bytes = Vec::with_capacity(metadata.len().saturating_add(1).min(limit + 1) as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        return Err(failure(format!("file_limit: {name} exceeds {limit} bytes")));
    }
    Ok((bytes, file_stamp(&metadata)))
}

pub(super) fn package_read(root: &Path, relative: &str, limit: u64) -> Result<Vec<u8>> {
    package_read_identified(root, relative, limit).map(|(bytes, _)| bytes)
}

fn package_read_identified(
    root: &Path,
    relative: &str,
    limit: u64,
) -> Result<(Vec<u8>, FileStamp)> {
    let path = root.join(relative);
    if !path
        .parent()
        .ok_or_else(|| failure("package_path_escape"))?
        .canonicalize()?
        .starts_with(root)
    {
        return Err(failure(format!("package_path_escape: {relative}")));
    }
    read_identified(&path, limit)
}

/// One copy of a mod per scope may be on; the resolver rejects both copies of a mod enabled twice.
pub(super) fn refuse_second_copy(
    config: &ModConfiguration,
    path: &Path,
    scope: &str,
    id: &str,
    enabled: &dyn Fn(&ModSelection) -> bool,
) -> Result<()> {
    match config.mods.iter().find(|other| {
        enabled(other)
            && other.path != path
            && other.scope == scope
            && package(&other.path).is_ok_and(|(manifest, _, _)| manifest.id == id)
    }) {
        Some(other) => Err(failure(format!(
            "mod_conflict: {id} is already on from {}; turn that copy off first",
            other.path.display()
        ))),
        None => Ok(()),
    }
}

pub(super) fn package(path: &Path) -> Result<(ModPackage, String, String)> {
    let (package, source, hash, _, _, _) = inspect_package(path, false, None)?;
    Ok((package, source, hash))
}

pub(super) fn package_lifecycle(
    path: &Path,
    event: &str,
) -> Result<(ModPackage, String, Option<Vec<u8>>)> {
    let (package, _, hash, _, _, script) = inspect_package(path, false, Some(event))?;
    Ok((package, hash, script))
}

pub(super) fn package_with_assets(
    path: &Path,
) -> Result<(ModPackage, String, String, BTreeMap<String, String>)> {
    let (package, source, hash, assets, _, _) = inspect_package(path, true, None)?;
    Ok((package, source, hash, assets))
}

pub(super) fn asset_map(assets: BTreeMap<String, String>) -> BTreeMap<String, Value> {
    assets
        .into_iter()
        .map(|(name, text)| {
            let sha256 = crate::sha256_hex(text.as_bytes());
            (name, serde_json::json!({"text": text, "sha256": sha256}))
        })
        .collect()
}

pub(super) fn verified_package(path: &Path) -> Result<(ModPackage, String)> {
    verified(path).map(|verified| identity(&verified))
}

fn identity(verified: &VerifiedPackage) -> (ModPackage, String) {
    (verified.package.clone(), verified.sha256.clone())
}

/// The package as last read, reread only when one of its files changed.
pub(super) fn verified(path: &Path) -> Result<Arc<VerifiedPackage>> {
    match reused_package(path) {
        Some(verified) => Ok(verified),
        None => inspect_verified(path),
    }
}

fn inspect_verified(path: &Path) -> Result<Arc<VerifiedPackage>> {
    let (package, source, sha256, assets, files, _) = inspect_package(path, true, None)?;
    let verified = Arc::new(VerifiedPackage {
        files,
        package,
        sha256,
        source,
        assets,
    });
    let mut cache = VERIFIED_PACKAGES.lock().map_err(failure)?;
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(path.to_owned(), verified.clone());
    Ok(verified)
}

fn reused_package(path: &Path) -> Option<Arc<VerifiedPackage>> {
    if !path.is_absolute() || path.canonicalize().ok()? != path {
        return None;
    }
    let verified = VERIFIED_PACKAGES.lock().ok()?.get(path).cloned()?;
    ModStore::stamps_unchanged(&verified.files).then_some(verified)
}

type InspectedPackage = (
    ModPackage,
    String,
    String,
    BTreeMap<String, String>,
    Vec<(PathBuf, FileStamp)>,
    Option<Vec<u8>>,
);

fn inspect_package(
    path: &Path,
    collect_assets: bool,
    lifecycle: Option<&str>,
) -> Result<InspectedPackage> {
    if !path.is_absolute() || path.canonicalize()? != path {
        return Err(failure("canonical_package_path_required"));
    }
    let manifest_path = path.join("mod.json");
    let (manifest, manifest_identity) = read_identified(&manifest_path, 8192)?;
    let mut files = vec![(manifest_path, manifest_identity)];
    let mut read_file = |relative: &str| {
        let (bytes, identity) = package_read_identified(path, relative, PACKAGE_FILE_LIMIT)?;
        files.push((path.join(relative), identity));
        Ok::<_, std::io::Error>(bytes)
    };
    let package = ModPackage::parse(&manifest)?;
    let source = read_file(&package.entrypoint)?;
    let mut hash = Sha256::new();
    let mut record = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    record(&manifest);
    record(package.entrypoint.as_bytes());
    record(&source);
    let mut captured = None;
    for (event, script) in &package.lifecycle {
        record(event.as_bytes());
        record(script.as_bytes());
        let content = read_file(script)?;
        record(&content);
        if lifecycle == Some(event.as_str()) {
            captured = Some(content);
        }
    }
    let mut assets = BTreeMap::new();
    let mut text = source.len();
    for asset in &package.assets {
        let content = read_file(asset)?;
        text += std::str::from_utf8(&content).map_or(0, str::len);
        if text > 1024 * 1024 {
            return Err(failure(format!("package_text_input_limit: {}", package.id)));
        }
        record(asset.as_bytes());
        record(&content);
        if collect_assets && let Ok(text) = String::from_utf8(content) {
            assets.insert(asset.clone(), text);
        }
    }
    Ok((
        package,
        String::from_utf8(source).map_err(failure)?,
        format!("{:x}", hash.finalize()),
        assets,
        files,
        captured,
    ))
}

pub struct ModStore {
    pub(super) root: PathBuf,
}

pub(super) const STATE_LIMIT: usize = 524_288;
pub(super) const PACKAGE_LOCK_LIMIT: usize = 524_288;
pub(super) const PACKAGE_FILE_LIMIT: u64 = 524_288;
const SECURITY_EVENTS: &str = "security-events.jsonl";
/// Kept out of `mods.json` so the previous release, which rejects unknown fields, still reads the store after a rollback.
pub(super) const CONFIGURATION_EPOCHS: &str = "configuration-epochs.json";
const SECURITY_EVENT_LIMIT: usize = 65_536;

#[derive(Clone, Debug)]
pub(super) enum StateLocation {
    Store { id: String, scope: String },
    Directory(PathBuf, String),
    Unavailable(&'static str),
}

pub(crate) fn lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::WOULDBLOCK) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(rustix::io::Errno::WOULDBLOCK) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "store_busy: another session is writing this data; try again",
                ));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn state_value(bytes: &[u8], version: u32) -> Result<Value> {
    let mut state: Value = serde_json::from_slice(bytes)?;
    if state["schema"] != super::MOD_STATE_STORAGE_SCHEMA_VERSION || state["version"] != version {
        return Err(failure(
            "state_migration_required: previous state preserved",
        ));
    }
    Ok(state["value"].take())
}

fn directory_state(directory: &Path, name: &str, version: u32) -> Result<Value> {
    match read(&directory.join(name), STATE_LIMIT as u64) {
        Ok(bytes) => state_value(&bytes, version),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(error),
    }
}

fn write_directory_state(
    directory: &Path,
    name: &str,
    version: u32,
    previous: &Value,
    value: &Value,
) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    if directory.canonicalize()? != directory {
        return Err(failure("state_directory_invalid"));
    }
    let _lock = lock(&directory.join(".lock"))?;
    if &directory_state(directory, name, version)? != previous {
        return Err(failure("state_conflict: reload before retry"));
    }
    crate::fsio::write_bytes(
        &directory.join(name),
        &stored_state(version, value)?,
        crate::fsio::Durability::Ordered,
    )
}

fn stored_state(version: u32, value: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(
        &json!({"schema": super::MOD_STATE_STORAGE_SCHEMA_VERSION, "version": version, "value": value}),
    )?;
    if bytes.len() > STATE_LIMIT {
        return Err(failure("state_limit"));
    }
    Ok(bytes)
}

/// Rewrites thread or checkout state stored at another version through `migrate`, keeping the previous file beside it; the handler runs unlocked and a concurrent change wins and is re-read.
pub(super) fn migrate_directory_state(
    directory: &Path,
    name: &str,
    version: u32,
    migrate: impl FnOnce(u64, Value) -> Result<Value>,
) -> Result<Value> {
    let path = directory.join(name);
    let bytes = read(&path, STATE_LIMIT as u64)?;
    let previous: Value = serde_json::from_slice(&bytes)?;
    let from = match previous["version"].as_u64() {
        Some(from)
            if previous["schema"] == super::MOD_STATE_STORAGE_SCHEMA_VERSION
                && from != u64::from(version) =>
        {
            from
        }
        _ => return state_value(&bytes, version),
    };
    let value = migrate(from, previous["value"].clone())?;
    let migrated = stored_state(version, &value)?;
    if directory.canonicalize()? != directory {
        return Err(failure("state_directory_invalid"));
    }
    let _lock = lock(&directory.join(".lock"))?;
    if read(&path, STATE_LIMIT as u64)? != bytes {
        return directory_state(directory, name, version);
    }
    crate::fsio::write_bytes(
        &directory.join(format!("{name}-backup-{}", crate::sha256_hex(&bytes))),
        &bytes,
        crate::fsio::Durability::Ordered,
    )?;
    crate::fsio::write_bytes(&path, &migrated, crate::fsio::Durability::Ordered)?;
    Ok(value)
}

pub(super) fn next_revision(revision: &mut u64) -> Result<()> {
    *revision = revision
        .checked_add(1)
        .ok_or_else(|| failure("revision_overflow"))?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static SELECTION_STATUS_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl ModStore {
    pub fn create(root: PathBuf) -> Result<Self> {
        std::fs::DirBuilder::new().mode(0o700).create(&root)?;
        let store = Self::open(root.canonicalize()?)?;
        let config = ModConfiguration {
            schema: 1,
            revision: 0,
            node: None,
            mods: Vec::new(),
        };
        store.write("mods.json", &serde_json::to_value(config)?)?;
        Ok(store)
    }

    /// Moves a corrupt store file aside; a reset `mods.json` keeps no mods selected and a reset `packages.lock.json` leaves its packages as plain trusted selections.
    pub fn reset(&self, name: &str) -> Result<PathBuf> {
        if !matches!(name, "mods.json" | "host.json" | "packages.lock.json") {
            return Err(failure("store_file_not_resettable"));
        }
        let path = self.root.join(name);
        if !path.try_exists()? {
            return Err(failure(format!(
                "store_file_absent: {} does not exist; nothing to reset",
                path.display()
            )));
        }
        let aside = (0u32..)
            .map(|copy| match copy {
                0 => self.root.join(format!("{name}.corrupt")),
                copy => self.root.join(format!("{name}.corrupt.{copy}")),
            })
            .find(|aside| !aside.exists())
            .ok_or_else(|| failure("store_file_not_resettable"))?;
        let empty = match name {
            "mods.json" => Some(serde_json::to_value(ModConfiguration {
                schema: 1,
                revision: 0,
                node: None,
                mods: Vec::new(),
            })?),
            _ => None,
        };
        std::fs::rename(&path, &aside)?;
        if let Some(config) = empty
            && let Err(error) = self.write(name, &config)
        {
            let _ = std::fs::rename(&aside, &path);
            return Err(error);
        }
        Ok(aside)
    }

    pub fn open(root: PathBuf) -> Result<Self> {
        if !root.is_absolute() || root.canonicalize()? != root || !root.is_dir() {
            return Err(failure("canonical_store_path_required"));
        }
        Ok(Self { root })
    }

    pub(super) fn lock(&self) -> Result<File> {
        lock(&self.root.join("store.lock"))
    }

    pub(super) fn transaction(&self) -> Result<File> {
        let lock = self.lock()?;
        self.recover_package_transaction()?;
        Ok(lock)
    }

    pub(super) fn write(&self, name: &str, value: &Value) -> Result<()> {
        let stripped;
        let value = if name == "mods.json" {
            stripped = self.write_epochs(value)?;
            &stripped
        } else {
            value
        };
        let bytes = serde_json::to_vec_pretty(value)?;
        self.write_staged(name, &bytes, || Ok(()))
    }

    fn write_epochs(&self, config: &Value) -> Result<Value> {
        let mut config = config.clone();
        let epochs: Vec<_> = config["mods"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(|selection| {
                let epoch = selection.as_object_mut()?.remove("configuration_epoch")?;
                Some(json!([selection["scope"], selection["path"], epoch]))
            })
            .collect();
        let bytes = serde_json::to_vec(&json!({"revision": config["revision"], "epochs": epochs}))?;
        if read(&self.root.join(CONFIGURATION_EPOCHS), 65_536)
            .ok()
            .as_deref()
            != Some(bytes.as_slice())
        {
            self.write_staged(CONFIGURATION_EPOCHS, &bytes, || Ok(()))?;
        }
        Ok(config)
    }

    pub(super) fn write_staged(
        &self,
        name: &str,
        bytes: &[u8],
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let state = name.starts_with("state-");
        let limit = match name {
            "packages.lock.json" => PACKAGE_LOCK_LIMIT,
            "package-transaction.json" => 1_048_576,
            _ if state => STATE_LIMIT,
            _ => 65_536,
        };
        if bytes.len() > limit {
            return Err(failure("state_or_configuration_limit"));
        }
        // Mod state commits often and needs crash consistency, not durability; configuration and locks stay durable.
        let durability = if state {
            crate::fsio::Durability::Ordered
        } else {
            crate::fsio::Durability::Durable
        };
        crate::fsio::write_bytes_before(&self.root.join(name), bytes, durability, commit)
    }

    pub fn configuration(&self) -> Result<ModConfiguration> {
        let path = self.root.join("mods.json");
        ModConfiguration::parse(&read(&path, 65_536)?, &path)
    }

    pub(super) fn record_security_event(&self, event: &str, detail: Value) -> Result<()> {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(failure)?
            .as_secs();
        let mut entry = json!({"at": at, "event": event});
        if let (Some(entry), Value::Object(detail)) = (entry.as_object_mut(), detail) {
            entry.extend(detail);
        }
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        let mut bytes = self.security_event_bytes()?;
        if bytes.len() + line.len() > SECURITY_EVENT_LIMIT {
            let start = bytes.len() / 2;
            let keep = bytes[start..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |offset| start + offset + 1);
            bytes.drain(..keep);
        }
        bytes.extend_from_slice(&line);
        self.write_staged(SECURITY_EVENTS, &bytes, || Ok(()))
    }

    pub fn security_events(&self) -> Result<Vec<Value>> {
        self.security_event_bytes()?
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).map_err(Into::into))
            .collect()
    }

    fn security_event_bytes(&self) -> Result<Vec<u8>> {
        match read(
            &self.root.join(SECURITY_EVENTS),
            SECURITY_EVENT_LIMIT as u64,
        ) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    pub fn selection_status(&self) -> Result<Value> {
        #[cfg(test)]
        SELECTION_STATUS_READS.with(|reads| reads.set(reads.get() + 1));
        let configuration = self.configuration()?;
        let lock = self.package_lock()?;
        self.selection_status_inspected_in(&configuration, &lock, None)
    }

    /// Stamps of the store files a package listing reads.
    pub fn listing_stamp(&self) -> Value {
        let stamps = [
            self.root.join("mods.json"),
            self.root.join("packages.lock.json"),
            self.root.join("package-transaction.json"),
        ]
        .iter()
        .map(|path| super::configuration_stamp(path))
        .collect::<Vec<_>>();
        json!([self.root, stamps])
    }

    pub fn package_stamps<'a>(
        paths: impl IntoIterator<Item = &'a Path>,
    ) -> Option<Vec<(PathBuf, FileStamp)>> {
        let verified = VERIFIED_PACKAGES.lock().ok()?;
        paths
            .into_iter()
            .map(|path| verified.get(path).map(|package| package.files.clone()))
            .collect::<Option<Vec<_>>>()
            .map(|files| files.concat())
    }

    pub fn stamps_unchanged(stamps: &[(PathBuf, FileStamp)]) -> bool {
        stamps
            .iter()
            .all(|(file, expected)| super::configuration_stamp(file) == Some(*expected))
    }

    pub fn verify_selections(&self) -> Result<()> {
        for selection in self.configuration()?.mods {
            let _ = verified_package(&selection.path);
        }
        Ok(())
    }

    pub(crate) fn data_selection(&self, owner: &str, source_sha256: &str) -> Result<DataSelection> {
        let configuration = self.configuration()?;
        let mut stamps = Some(Vec::new());
        let selection = super::ModHost::select(
            &configuration.mods,
            true,
            &mut Vec::new(),
            |path| match verified(path) {
                Ok(snapshot) => {
                    if let Some(stamps) = &mut stamps {
                        stamps.extend(snapshot.files.clone());
                    }
                    Ok((
                        snapshot.package.clone(),
                        String::new(),
                        snapshot.sha256.clone(),
                    ))
                }
                Err(error) => {
                    stamps = None;
                    Err(error)
                }
            },
        )?
        .remove(owner)
        .map(|(selection, _, _)| selection)
        .filter(|selection| selection.sha256 == source_sha256 && selection.authority_current())
        .ok_or_else(|| failure("data_source_not_selected"))?;
        let stamps = stamps.filter(|stamps| Self::stamps_unchanged(stamps));
        Ok((configuration.revision, selection, stamps))
    }

    pub(crate) fn selection_status_inspected_in(
        &self,
        configuration: &ModConfiguration,
        lock: &crate::ModPackageLock,
        mut manifests: Option<&mut Vec<Value>>,
    ) -> Result<Value> {
        let entries = &configuration.mods;
        let mut selections: Vec<Value> = Vec::new();
        let mut valid = Vec::new();
        let mut inspections = entries
            .iter()
            .map(|selection| {
                reused_package(&selection.path).map(|verified| Ok(identity(&verified)))
            })
            .collect::<Vec<_>>();
        let misses = (0..entries.len())
            .filter(|index| inspections[*index].is_none())
            .collect::<Vec<_>>();
        let inspect = |index: usize| {
            (
                index,
                inspect_verified(&entries[index].path).map(|verified| identity(&verified)),
            )
        };
        let inspected = if misses.len() > 4 {
            let next = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                let workers = (0..misses.len().min(8))
                    .map(|_| {
                        scope.spawn(|| {
                            let mut inspected = Vec::new();
                            loop {
                                let next = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(index) = misses.get(next) else {
                                    break;
                                };
                                inspected.push(inspect(*index));
                            }
                            inspected
                        })
                    })
                    .collect::<Vec<_>>();
                workers
                    .into_iter()
                    .flat_map(|worker| {
                        worker
                            .join()
                            .unwrap_or_else(|error| std::panic::resume_unwind(error))
                    })
                    .collect::<Vec<_>>()
            })
        } else {
            misses.into_iter().map(inspect).collect()
        };
        for (index, result) in inspected {
            inspections[index] = Some(result);
        }
        for (selection, inspected) in entries.iter().zip(inspections.into_iter().flatten()) {
            let mut settings_origin = BTreeMap::new();
            let mut settings_file = Value::Null;
            let mut file_settings = BTreeMap::new();
            let mut sha256 = selection.sha256.clone();
            let (mut id, error, environment) = match inspected {
                Ok((manifest, integrity)) => {
                    if sha256 != integrity && !selection.pins_source() {
                        sha256.clone_from(&integrity);
                    }
                    if let Some(manifests) = manifests.as_mut() {
                        manifests.push(json!({
                            "api": manifest.api,
                            "version": manifest.version,
                            "description": manifest.description,
                            "settings_schema": manifest.settings_schema,
                            "provenance": manifest.provenance,
                            "contributes": manifest.contributes,
                        }));
                    }
                    let defaults = manifest
                        .settings_schema
                        .as_ref()
                        .and_then(|schema| schema["properties"].as_object())
                        .into_iter()
                        .flatten()
                        .filter(|(_, property)| property.get("default").is_some())
                        .map(|(key, _)| key);
                    let file;
                    (file, file_settings) = self.settings_file(&manifest, selection);
                    settings_file = json!(file);
                    for key in selection
                        .settings
                        .keys()
                        .chain(file_settings.keys())
                        .chain(defaults)
                    {
                        let origin = if file_settings.contains_key(key) {
                            "file"
                        } else if !selection.settings.contains_key(key) {
                            "default"
                        } else {
                            "user"
                        };
                        settings_origin.insert(key.clone(), origin);
                    }
                    let error = super::selection_verdict(selection, &manifest, &integrity)
                        .err()
                        .map(|error| error.to_string());
                    (Some(manifest.id), error, manifest.exec_environment)
                }
                Err(error) => {
                    if let Some(manifests) = manifests.as_mut() {
                        manifests.push(Value::Null);
                    }
                    (None, Some(error.to_string()), Vec::new())
                }
            };
            if id.is_none() {
                id = lock
                    .packages
                    .values()
                    .find(|item| item.path == selection.path && item.scope == selection.scope)
                    .map(|item| item.id.clone());
            }
            let packaged = id
                .as_ref()
                .and_then(|id| lock.packages.get(id))
                .is_some_and(|item| item.path == selection.path && item.scope == selection.scope);
            if selection.enabled
                && error.is_none()
                && let Some(id) = &id
            {
                valid.push((selections.len(), id.clone()));
            }
            selections.push(json!({
                "id": id,
                "path": selection.path,
                "scope": selection.scope,
                "selected": selection.enabled,
                "required": selection.required,
                "packaged": packaged,
                "settings_origin": settings_origin,
                "settings_file": settings_file,
                "file_settings": file_settings,
                "sha256": sha256,
                "capabilities": selection.capabilities,
                "exec_environment": environment,
                "secret_environment": selection.secret_environment,
                "expires_at": selection.expires_at,
                "authority_current": selection.authority_current(),
                "settings_keys": selection.settings.keys().collect::<Vec<_>>(),
                "settings_sha256": crate::sha256_hex(&serde_json::to_vec(&selection.settings)?),
                "error": error,
                "effective": false,
                "reason": if selection.enabled { "pending_runtime_validation" } else { "disabled" },
            }));
        }
        let ranked = super::precedence(
            &valid
                .iter()
                .map(|(index, id)| (id.as_str(), &entries[*index]))
                .collect::<Vec<_>>(),
        );
        for ((index, _), loss) in valid.iter().zip(ranked) {
            selections[*index]["effective"] = json!(loss.is_none());
            selections[*index]["reason"] = json!(match &loss {
                Some(reason) => reason.split(':').next().unwrap_or_default(),
                None => "selected",
            });
        }
        Ok(json!({
            "revision": configuration.revision,
            "precedence": "valid enabled project selection over user; runtime conflicts can still reject activation",
            "selections": selections,
            "packaged": lock.packages.keys().collect::<Vec<_>>(),
        }))
    }

    pub fn inspect_package(path: &Path) -> Result<Value> {
        let (manifest, _, sha256) = package(path)?;
        Ok(json!({"manifest": manifest, "sha256": sha256, "path": path}))
    }

    pub fn trust(
        &self,
        path: PathBuf,
        sha256: &str,
        capabilities: Vec<String>,
        scope: &str,
    ) -> Result<()> {
        self.trust_with_secrets(path, sha256, capabilities, scope, Vec::new())
    }

    pub fn trust_with_secrets(
        &self,
        path: PathBuf,
        sha256: &str,
        capabilities: Vec<String>,
        scope: &str,
        secret_environment: Vec<String>,
    ) -> Result<()> {
        self.trust_all(vec![Trust {
            path,
            sha256: sha256.to_owned(),
            capabilities,
            scope: scope.to_owned(),
            secret_environment,
            expires_at: None,
        }])
    }

    pub fn trust_all(&self, packages: Vec<Trust>) -> Result<()> {
        let _lock = self.transaction()?;
        let mut config = self.configuration()?;
        let mut trusted = BTreeSet::new();
        for Trust {
            path,
            sha256,
            capabilities,
            scope,
            secret_environment,
            expires_at,
        } in packages
        {
            if !super::MOD_SCOPES.contains(&scope.as_str()) {
                return Err(failure("unsupported_scope: user or project"));
            }
            let (package, _, actual) = package(&path)?;
            if sha256 != actual {
                return Err(failure("trust_digest_mismatch"));
            }
            if capabilities != package.capabilities {
                return Err(failure("explicit_exact_capability_grant_required"));
            }
            super::check_secret_environment(&package, &secret_environment)?;
            let (settings, required) = config
                .mods
                .iter()
                .find(|m| m.path == path)
                .map(|m| (m.settings.clone(), m.required))
                .unwrap_or_default();
            super::validate_stored_settings(&package, &settings)?;
            config.mods.retain(|m| m.path != path);
            trusted.insert(path.clone());
            config.mods.push(ModSelection {
                configuration_epoch: config
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| failure("revision_overflow"))?,
                path,
                sha256: actual,
                enabled: false,
                capabilities,
                settings,
                scope,
                secret_environment: package.secret_environment(),
                expires_at,
                required,
            });
        }
        next_revision(&mut config.revision)?;
        let event = json!({"selections": config.mods.iter()
            .filter(|selection| trusted.contains(&selection.path))
            .map(|selection| json!({"path": selection.path, "sha256": selection.sha256,
                "capabilities": selection.capabilities, "scope": selection.scope,
                "expires_at": selection.expires_at}))
            .collect::<Vec<_>>()});
        self.write("mods.json", &serde_json::to_value(config)?)?;
        let _ = self.record_security_event("trust", event);
        Ok(())
    }

    pub fn revoke(&self, target: &str) -> Result<()> {
        let _lock = self.transaction()?;
        let mut lock = self.read_package_lock().unwrap_or_default();
        let managed = lock.packages.get_mut(target).map(|package| {
            package.enabled = false;
            package.trust = Default::default();
            (package.path.clone(), package.scope.clone())
        });
        let mut config = self.configuration()?;
        let mut revoked = Vec::new();
        let epoch = config
            .revision
            .checked_add(1)
            .ok_or_else(|| failure("revision_overflow"))?;
        for selection in &mut config.mods {
            if managed
                .as_ref()
                .is_some_and(|(path, scope)| &selection.path == path && &selection.scope == scope)
                || selection.path == Path::new(target)
                || package(&selection.path).is_ok_and(|(manifest, _, _)| manifest.id == target)
            {
                selection.enabled = false;
                selection.capabilities.clear();
                selection.secret_environment.clear();
                selection.expires_at = Some(0);
                selection.configuration_epoch = epoch;
                revoked.push(json!({"path": selection.path, "scope": selection.scope}));
            }
        }
        if revoked.is_empty() {
            return Err(failure("package_not_trusted"));
        }
        next_revision(&mut config.revision)?;
        let event = json!({"mod": target, "selections": revoked});
        if managed.is_some() {
            next_revision(&mut lock.revision)?;
            self.commit_package_transaction(lock, config, &[], "revoke", event)?;
            Ok(())
        } else {
            self.write("mods.json", &serde_json::to_value(config)?)?;
            let _ = self.record_security_event("revoke", event);
            Ok(())
        }
    }

    pub fn enable(&self, path: &Path, enabled: bool) -> Result<()> {
        let _lock = self.transaction()?;
        if self
            .read_package_lock()?
            .packages
            .values()
            .any(|package| package.path == path)
        {
            return Err(failure(if enabled {
                "managed_package_activation_requires_package_plan"
            } else {
                "managed_package_disable_requires_package_disable"
            }));
        }
        let mut config = self.configuration()?;
        let Some(index) = config.mods.iter().position(|m| m.path == path) else {
            return Err(failure("package_not_trusted"));
        };
        if enabled {
            let selection = &config.mods[index];
            let (manifest, _, hash) = package(path)?;
            if !selection.authority_current() {
                return Err(failure(format!(
                    "grant_expired: {}: approve it again with omd mods update {}",
                    manifest.id, manifest.id
                )));
            }
            if !selection.source_current(&hash) {
                return Err(failure(format!(
                    "source_changed: {}: review it again with omd mods update {}",
                    manifest.id, manifest.id
                )));
            }
            if manifest
                .capabilities
                .iter()
                .any(|capability| !selection.capabilities.contains(capability))
            {
                return Err(failure(format!(
                    "capability_denied: {}: approve it again with omd mods update {}",
                    manifest.id, manifest.id
                )));
            }
            self.check_service_providers(&manifest, path, &|selection| selection.enabled)?;
            refuse_second_copy(
                &config,
                path,
                &selection.scope,
                &manifest.id,
                &|selection| selection.enabled,
            )?;
        }
        config.mods[index].enabled = enabled;
        next_revision(&mut config.revision)?;
        self.write("mods.json", &serde_json::to_value(config)?)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn require(&self, path: &Path) -> Result<()> {
        let _lock = self.transaction()?;
        let mut config = self.configuration()?;
        let selection = config
            .mods
            .iter_mut()
            .find(|m| m.path == path)
            .ok_or_else(|| failure("package_not_trusted"))?;
        selection.required = true;
        next_revision(&mut config.revision)?;
        self.write("mods.json", &serde_json::to_value(config)?)
    }

    pub(super) fn check_service_providers(
        &self,
        package: &ModPackage,
        path: &Path,
        enabled: &dyn Fn(&ModSelection) -> bool,
    ) -> Result<()> {
        let selections = self.configuration()?.mods;
        for import in package
            .services
            .imports
            .iter()
            .filter(|import| !import.optional)
        {
            let providers = selections
                .iter()
                .filter(|selection| selection.path != path)
                .filter_map(|selection| {
                    let (manifest, _, _) = super::store::package(&selection.path).ok()?;
                    manifest
                        .services
                        .exports
                        .iter()
                        .any(|export| export.name == import.name)
                        .then(|| {
                            let cyclic = manifest.services.imports.iter().any(|import| {
                                package
                                    .services
                                    .exports
                                    .iter()
                                    .any(|export| export.name == import.name)
                            });
                            (manifest.id, enabled(selection) || cyclic)
                        })
                })
                .collect::<Vec<_>>();
            // A cyclic provider is left to activation, which reports the dependency cycle.
            if providers.iter().any(|(_, ready)| *ready) {
                continue;
            }
            let names = providers.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
            return Err(failure(if names.is_empty() {
                format!(
                    "service_provider_missing: {} needs the {} service and no installed mod provides it",
                    package.id, import.name
                )
            } else {
                format!(
                    "service_provider_missing: {} needs the {} service; enable {} first",
                    package.id,
                    import.name,
                    names.join(" or ")
                )
            }));
        }
        Ok(())
    }

    pub fn reload(&self) -> Result<()> {
        let _lock = self.transaction()?;
        let mut config = self.configuration()?;
        next_revision(&mut config.revision)?;
        let revision = config.revision;
        self.write("mods.json", &serde_json::to_value(config)?)?;
        drop(_lock);
        super::reset_ui_states(&self.root, revision);
        Ok(())
    }

    pub(super) fn state_name(id: &str, scope: &str) -> String {
        match scope {
            "project" => format!("state-{id}.project.json"),
            _ => format!("state-{id}.json"),
        }
    }

    pub(super) fn state(&self, id: &str, scope: &str, version: u32) -> Result<Value> {
        if !identifier(id) {
            return Err(failure("invalid_mod_id"));
        }
        let bytes = match read(
            &self.root.join(Self::state_name(id, scope)),
            STATE_LIMIT as u64,
        ) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
            Err(e) => return Err(e),
        };
        state_value(&bytes, version)
    }

    pub(super) fn state_file(&self, location: &StateLocation) -> Option<PathBuf> {
        match location {
            StateLocation::Store { id, scope } => Some(self.root.join(Self::state_name(id, scope))),
            StateLocation::Directory(directory, name) => Some(directory.join(name)),
            StateLocation::Unavailable(_) => None,
        }
    }

    pub(super) fn scoped_state(&self, location: &StateLocation, version: u32) -> Result<Value> {
        match location {
            StateLocation::Store { id, scope } => self.state(id, scope, version),
            StateLocation::Directory(directory, name) => directory_state(directory, name, version),
            StateLocation::Unavailable(_) => Ok(Value::Null),
        }
    }

    pub(super) fn write_scoped_state(
        &self,
        location: &StateLocation,
        version: u32,
        previous: &Value,
        value: &Value,
    ) -> Result<()> {
        match location {
            StateLocation::Store { id, scope } => {
                self.write_state(id, scope, version, previous, value)
            }
            StateLocation::Directory(directory, name) => {
                write_directory_state(directory, name, version, previous, value)
            }
            StateLocation::Unavailable(reason) => Err(failure(*reason)),
        }
    }

    pub(super) fn write_state(
        &self,
        id: &str,
        scope: &str,
        version: u32,
        previous: &Value,
        value: &Value,
    ) -> Result<()> {
        let _lock = self.transaction()?;
        if &self.state(id, scope, version)? != previous {
            return Err(failure("state_conflict: reload before retry"));
        }
        self.write(
            &Self::state_name(id, scope),
            &json!({"schema": super::MOD_STATE_STORAGE_SCHEMA_VERSION, "version": version, "value": value}),
        )
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;

    #[test]
    fn reset_reports_a_missing_file_and_keeps_earlier_copies() {
        let temp = tempfile::tempdir().unwrap();
        let store = ModStore::open(temp.path().canonicalize().unwrap()).unwrap();
        let lock = store.root().join("packages.lock.json");
        let error = store.reset("packages.lock.json").unwrap_err().to_string();
        assert!(error.starts_with("store_file_absent: "), "{error}");
        for (copy, text) in ["first", "second"].into_iter().enumerate() {
            std::fs::write(&lock, text).unwrap();
            let aside = store.reset("packages.lock.json").unwrap();
            let expected = if copy == 0 {
                "packages.lock.json.corrupt".to_owned()
            } else {
                format!("packages.lock.json.corrupt.{copy}")
            };
            assert_eq!(aside, store.root().join(expected));
        }
        assert_eq!(
            std::fs::read_to_string(store.root().join("packages.lock.json.corrupt")).unwrap(),
            "first"
        );
        assert_eq!(
            std::fs::read_to_string(store.root().join("packages.lock.json.corrupt.1")).unwrap(),
            "second"
        );
    }
}

#[cfg(test)]
mod digest_framing_tests {
    use super::*;

    #[test]
    fn binary_asset_boundaries_have_distinct_digests() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        std::fs::write(path.join("mod.json"), serde_json::to_vec(&json!({"schema":1,"id":"framing","version":"1.0.0","api":crate::MOD_API_VERSION,"state_version":1,"capabilities":[],"assets":["a.json","b.json"]})).unwrap()).unwrap();
        std::fs::write(path.join("index.ts"), "export default () => {}").unwrap();
        std::fs::write(path.join("a.json"), b"x\0b.json\0y").unwrap();
        std::fs::write(path.join("b.json"), b"z").unwrap();
        let first = inspect_package(&path, false, None).unwrap().2;
        std::fs::write(path.join("a.json"), b"x").unwrap();
        std::fs::write(path.join("b.json"), b"y\0b.json\0z").unwrap();
        assert_ne!(first, inspect_package(&path, false, None).unwrap().2);
    }
}
