use crate::{ModInstallRequest, ModPackageSource, ModPackageTrust, ModStore};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[derive(Clone, Debug, PartialEq)]
pub struct PackageControl {
    pub scope: String,
    pub action: String,
    pub target: String,
    pub id: String,
    request: Option<ModInstallRequest>,
    confirmation: Option<String>,
    selection: Option<Selection>,
    generation: u64,
    enable: bool,
    pub(crate) owner_revision: Option<(u64, u64, Value)>,
}

impl PackageControl {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn scope(&self) -> Option<&str> {
        self.request
            .as_ref()
            .map(|request| request.scope.as_str())
            .or_else(|| {
                self.selection
                    .as_ref()
                    .map(|selection| selection.scope.as_str())
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Selection {
    path: PathBuf,
    scope: String,
    sha256: String,
    capabilities: Vec<String>,
    enabled: bool,
    secret_environment: Vec<String>,
    exec_environment: Value,
    authority_current: bool,
}

pub struct PackagePreview {
    pub public: Value,
    pub control: PackageControl,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    #[serde(default)]
    target: Option<String>,
    action: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    source: Option<Value>,
    #[serde(default)]
    reference: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    index: Option<PathBuf>,
    #[serde(default = "user")]
    scope: String,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    enable: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexArguments {
    #[serde(default)]
    index: Option<PathBuf>,
    #[serde(default)]
    query: String,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub fn index(store: &ModStore, arguments: Value) -> io::Result<Value> {
    let arguments: IndexArguments = serde_json::from_value(arguments)
        .map_err(|error| failure(format!("package_arguments_invalid: {error}")))?;
    let path = arguments
        .index
        .or_else(|| store.package_index())
        .ok_or_else(|| {
            failure("package_index_unavailable: install from npm:, git+ or a folder instead")
        })?;
    let start = arguments
        .cursor
        .map(|cursor| cursor.parse::<usize>())
        .transpose()
        .map_err(|_| failure("package_arguments_invalid: cursor"))?
        .unwrap_or(0);
    let limit = arguments.limit.unwrap_or(200);
    if !(1..=200).contains(&limit) {
        return Err(failure("package_arguments_invalid: limit must be 1-200"));
    }
    store.package_index_entries(&path, &arguments.query, start, limit)
}

pub fn target<'a>(target: Option<&'a str>, action: &str) -> &'a str {
    target.unwrap_or(if matches!(action, "reset" | "save-defaults") {
        "terminal"
    } else {
        "shared"
    })
}

pub fn confirmation_optional(preview: &Value) -> bool {
    preview["identity_warning"].is_null()
        && match preview["action"].as_str() {
            Some("disable") => true,
            Some("enable") => preview["grants_added"]
                .as_array()
                .is_some_and(Vec::is_empty),
            _ => false,
        }
}

pub fn grant_phrases(capabilities: &[String]) -> Vec<Value> {
    let mut phrases = capabilities
        .iter()
        .map(|capability| {
            let risky = crate::AUTHORITY_CAPABILITIES.contains(&capability.as_str());
            json!({"capability": capability, "phrase": crate::capability_phrase(capability), "risky": risky})
        })
        .collect::<Vec<_>>();
    phrases.sort_by_key(|phrase| phrase["risky"] != true);
    phrases
}

fn user() -> String {
    "user".into()
}

fn failure(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn generation(store: &ModStore) -> io::Result<u64> {
    Ok(store.configuration()?.revision)
}

fn source_kind(source: &ModPackageSource) -> &'static str {
    match source {
        ModPackageSource::Local { .. } => "local",
        ModPackageSource::Repository { .. } => "repository",
        ModPackageSource::Package { .. } => "package",
        ModPackageSource::Npm { .. } => "npm",
    }
}

struct Selections {
    lock: crate::ModPackageLock,
    configuration: crate::ModConfiguration,
    status: Value,
    manifests: Vec<Value>,
    listing: Option<Mutex<Option<(Value, Value)>>>,
}

type Listed = (Value, Vec<(PathBuf, crate::FileStamp)>, Arc<Selections>);

static LISTED: Mutex<Option<Listed>> = Mutex::new(None);

const LISTING_RUNTIME_FIELDS: [&str; 7] = [
    "id",
    "scope",
    "sha256",
    "error",
    "version",
    "api",
    "capabilities",
];

/// The store side of a listing, reused while the store files and every package file are unchanged.
fn selections(
    store: &ModStore,
    key: Value,
    load: impl FnOnce() -> io::Result<(crate::ModPackageLock, crate::ModConfiguration)>,
) -> io::Result<Arc<Selections>> {
    let listed = LISTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some((cached, stamps, selections)) = listed
        && key == cached
        && ModStore::stamps_unchanged(&stamps)
    {
        return Ok(selections);
    }
    let (lock, configuration) = load()?;
    let stamps = ModStore::package_stamps(
        configuration
            .mods
            .iter()
            .map(|selection| selection.path.as_path()),
    );
    let mut manifests = Vec::new();
    let status =
        store.selection_status_inspected_in(&configuration, &lock, Some(&mut manifests))?;
    let selections = Arc::new(Selections {
        lock,
        configuration,
        status,
        manifests,
        listing: stamps.as_ref().map(|_| Mutex::default()),
    });
    if let Some(stamps) = stamps {
        *LISTED.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((key, stamps, selections.clone()));
    }
    Ok(selections)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    fields: Vec<String>,
}

pub fn list_fields(
    store: &ModStore,
    runtime: Option<&Value>,
    arguments: Value,
    repository: Option<&Path>,
    terminal_owner: Option<&str>,
) -> io::Result<Value> {
    let fields = match arguments {
        Value::Null => None,
        arguments => Some(
            serde_json::from_value::<ListArguments>(arguments)
                .map_err(|error| failure(format!("package_arguments_invalid: {error}")))?
                .fields,
        ),
    };
    let mut listed = list(store, runtime)?;
    if fields
        .as_ref()
        .is_none_or(|fields| fields.iter().any(|field| field == "settings_schema"))
    {
        listed = with_route_choices(store.root(), listed, repository, terminal_owner);
    }
    project_fields(
        listed,
        fields.map_or(Value::Null, |fields| json!({"fields":fields})),
    )
}

pub fn project_fields(mut listed: Value, arguments: Value) -> io::Result<Value> {
    let fields = match arguments {
        Value::Null => return Ok(listed),
        arguments => {
            serde_json::from_value::<ListArguments>(arguments)
                .map_err(|error| failure(format!("package_arguments_invalid: {error}")))?
                .fields
        }
    };
    if let Some(packages) = listed["packages"].as_array_mut() {
        for package in packages.iter_mut().filter_map(Value::as_object_mut) {
            package.retain(|key, _| fields.iter().any(|field| field == key));
        }
    }
    Ok(listed)
}

pub fn list(store: &ModStore, runtime: Option<&Value>) -> io::Result<Value> {
    let selections = selections(store, store.listing_stamp(), || {
        Ok((store.package_lock()?, store.configuration()?))
    })?;
    list_selected(&selections, runtime)
}

pub(crate) fn owned_list(
    store: &ModStore,
    runtime: &Value,
    repository: &Path,
    terminal_owner: Option<&str>,
    key: Value,
    config: &crate::ModConfiguration,
    lock: &crate::ModPackageLock,
) -> io::Result<(Value, Value)> {
    let selections = selections(store, key, || Ok((lock.clone(), config.clone())))?;
    let listed = list_selected(&selections, Some(runtime))?;
    Ok((
        with_route_choices(store.root(), listed, Some(repository), terminal_owner),
        selections.status.clone(),
    ))
}

fn list_selected(selections: &Selections, runtime: Option<&Value>) -> io::Result<Value> {
    let Some(cache) = &selections.listing else {
        return listing(selections, runtime);
    };
    let read = listing_key(runtime);
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((key, listed)) = &*cache
        && *key == read
    {
        return Ok(listed.clone());
    }
    let listed = listing(selections, runtime)?;
    *cache = Some((read, listed.clone()));
    Ok(listed)
}

type ConnectedModels = fn(Option<&str>, &str, &str) -> bool;

static CONNECTED: OnceLock<ConnectedModels> = OnceLock::new();

pub fn set_connected_models(connected: ConnectedModels) {
    let _ = CONNECTED.set(connected);
}

/// Read per call since `host.json` and plan grants change outside the listing cache; without a repository plan routes are always offered.
fn with_route_choices(
    root: &Path,
    mut listed: Value,
    repository: Option<&Path>,
    terminal_owner: Option<&str>,
) -> Value {
    let here = repository.map(|repository| {
        Value::from(crate::sha256_hex(repository.as_os_str().as_encoded_bytes()))
    });
    let mut routes: Option<Vec<Value>> = None;
    for package in listed["packages"].as_array_mut().into_iter().flatten() {
        let id = package["id"].clone();
        let mut choices = package
            .get_mut("settings_schema")
            .and_then(|schema| schema.get_mut("properties"))
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|properties| properties.values_mut())
            .filter(|property| property["choices"] == "routes")
            .peekable();
        if choices.peek().is_none() {
            continue;
        }
        let routes = routes.get_or_insert_with(|| {
            std::fs::read(root.join("host.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|config| config["routes"].as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .filter(|route| here.as_ref().is_none_or(|here| granted(route, here)))
                .collect()
        });
        let open = |route: &&Value| {
            route["mods"]
                .as_array()
                .is_none_or(|mods| mods.is_empty() || mods.contains(&id))
        };
        let role = |route: &Value, role: &str| {
            route["roles"]
                .as_array()
                .is_some_and(|roles| roles.contains(&json!(role)))
        };
        let connected = |route: &&Value| {
            role(route, "lead")
                && !role(route, "worker")
                && CONNECTED.get().is_some_and(|connected| {
                    connected(
                        terminal_owner,
                        route["provider"].as_str().unwrap_or_default(),
                        route["model"].as_str().unwrap_or_default(),
                    )
                })
        };
        let names: Vec<Value> = routes
            .iter()
            .filter(|route| role(route, "worker"))
            .chain(routes.iter().filter(connected))
            .filter(open)
            .filter_map(|route| route["name"].as_str().map(Value::from))
            .collect();
        for property in choices {
            property["enum"] = Value::from(names.clone());
        }
    }
    listed
}

fn granted(route: &Value, repository: &Value) -> bool {
    let Some(path) = route["grant"]["path"].as_str() else {
        return true;
    };
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_none_or(|grant| {
            grant["repositories"]
                .as_array()
                .is_none_or(|repositories| repositories.contains(repository))
        })
}

pub fn listing_key(runtime: Option<&Value>) -> Value {
    runtime.map_or(Value::Null, |runtime| {
        let fields = |key: &str, names: &[&str]| -> Vec<Vec<Value>> {
            let items = runtime[key].as_array().into_iter().flatten();
            items
                .map(|item| names.iter().map(|name| item[*name].clone()).collect())
                .collect()
        };
        json!([
            fields("mods", &LISTING_RUNTIME_FIELDS),
            fields("rejected", &["path", "reason"]),
            runtime["reload_error"],
        ])
    })
}

fn listing(selections: &Selections, runtime: Option<&Value>) -> io::Result<Value> {
    let Selections {
        lock,
        configuration,
        status,
        manifests,
        ..
    } = selections;
    let generation = configuration.revision;
    let selections = status["selections"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let configured = &configuration.mods;
    let runtime_list = |key: &str| {
        runtime
            .and_then(|runtime| runtime[key].as_array())
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let (loaded, rejected) = (runtime_list("mods"), runtime_list("rejected"));
    let empty_settings = Default::default();
    let mut packages: Vec<Value> = selections
        .iter()
        .enumerate()
        .map(|(index, selection)| {
            let id = selection["id"].as_str().unwrap_or("unreadable_mod");
            let locked = lock
                .packages
                .get(id)
                .filter(|_| selection["packaged"] == true);
            let manifest = &manifests[index];
            let api = manifest["api"]
                .as_str()
                .or(locked.map(|package| package.api.as_str()))
                .unwrap_or_default();
            let wanted = selection["effective"] == true;
            let enabled = selection["selected"] == true;
            let running = loaded.iter().find(|item| {
                item["id"] == selection["id"]
                    && item["scope"] == selection["scope"]
                    && item["sha256"] == selection["sha256"]
            });
            let expired = (selection["authority_current"] == false)
                .then(|| format!("grant_expired: {id}: approve it again with omd mods update {id}"));
            let failed = expired
                .as_deref()
                .or(selection["error"].as_str())
                .or_else(|| {
                enabled
                    .then(|| {
                        running.and_then(|item| item["error"].as_str()).or_else(|| {
                            rejected
                                .iter()
                                .find(|item| item["path"] == selection["path"])
                                .and_then(|item| item["reason"].as_str())
                        })
                    })
                    .flatten()
            });
            json!({
                "id": id,
                "kind": "mod",
                "version": manifest["version"].as_str().or(locked.map(|package| package.version.as_str())).unwrap_or_default(),
                "description": manifest["description"],
                "scope": selection["scope"],
                "path": selection["path"],
                "source": locked.map_or("selection", |package| source_kind(&package.source)),
                "blocked": locked.and_then(|package| lock.blocked_reason(&package.id, &package.version, &package.integrity)),
                "installed": true,
                "enabled": enabled,
                "required": selection["required"],
                "effective": if runtime.is_some() { running.is_some_and(|item| item["error"].is_null()) } else { wanted },
                "pending": (runtime.is_some() && wanted != running.is_some()).then_some("reload"),
                "failed": failed,
                "needs_approval": failed.is_some_and(|failed| failed.starts_with("grant_expired") || !enabled && failed.starts_with("capability_denied")),
                "api": api,
                "compatible": crate::SUPPORTED_MOD_APIS.iter().any(|(version, _, _)| *version == api),
                "grants": selection["capabilities"],
                "settings_schema": manifest["settings_schema"],
                "maintainer": manifest["provenance"]["maintainer"],
                "contributes": serde_json::from_value::<crate::ModContributes>(manifest["contributes"].clone()).unwrap_or_default(),
                "settings": crate::effective_settings(
                    manifest.get("settings_schema"),
                    &configured
                        .iter()
                        .find(|item| selection["path"].as_str() == item.path.to_str())
                        .map(|item| &item.settings)
                        .unwrap_or(&empty_settings)
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .chain(
                            selection["file_settings"]
                                .as_object()
                                .into_iter()
                                .flatten()
                                .map(|(key, value)| (key.clone(), value.clone())),
                        )
                        .collect(),
                ),
                "conflicts": selection["reason"]
                    .as_str()
                    .filter(|reason| reason.contains("conflict"))
                    .map(|reason| vec![reason.to_owned()])
                    .unwrap_or_default(),
            })
        })
        .collect();
    packages.extend(
        loaded
            .iter()
            .filter(|item| {
                !selections.iter().any(|selection| {
                    selection["id"] == item["id"] && selection["scope"] == item["scope"]
                })
            })
            .map(|item| {
                json!({
                    "id": item["id"], "kind": "mod", "version": item["version"], "description": null,
                    "scope": item["scope"], "path": null, "source": "selection", "installed": false,
                    "enabled": false, "effective": item["error"].is_null(), "pending": "reload",
                    "failed": item["error"], "api": item["api"], "compatible": true,
                    "grants": item["capabilities"], "conflicts": [], "maintainer": null,
                    "contributes": crate::ModContributes::default(),
                })
            }),
    );
    Ok(json!({
        "packages": packages,
        "generation": generation,
        "reload_error": runtime.map_or(Value::Null, |runtime| runtime["reload_error"].clone()),
    }))
}

pub fn preview(store: &ModStore, arguments: Value) -> io::Result<PackagePreview> {
    let arguments: Arguments = serde_json::from_value(arguments)
        .map_err(|error| failure(format!("package_arguments_invalid: {error}")))?;
    let target = target(arguments.target.as_deref(), &arguments.action).to_owned();
    if !["terminal", "shared"].contains(&target.as_str())
        || matches!(arguments.action.as_str(), "reset" | "save-defaults") && target == "shared"
    {
        return Err(failure("configuration_target_invalid"));
    }
    if arguments.enable && arguments.action != "install" {
        return Err(failure("package_arguments_invalid: enable is for install"));
    }
    let generation = generation(store)?;
    if arguments
        .expected_generation
        .is_some_and(|expected| expected != generation)
    {
        return Err(failure("package_state_changed: list again"));
    }
    let lock = store.package_lock()?;
    let locked = |id: &Option<String>| {
        let id = id
            .as_deref()
            .ok_or_else(|| failure("package_id_required"))?;
        lock.packages
            .get(id)
            .cloned()
            .ok_or_else(|| failure(format!("package_not_installed: {id}")))
    };
    let mut codex_config = Value::Null;
    let (id, request, plan, selection, added) = match arguments.action.as_str() {
        "install" => {
            let index = arguments.index.clone().or_else(|| store.package_index());
            let mut digest = None;
            let source = match (&arguments.source, &arguments.reference) {
                (Some(source), None) if source["kind"] == "plugin" => {
                    #[derive(Deserialize)]
                    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
                    enum Source {
                        Plugin {
                            plugin: String,
                            marketplace: Option<String>,
                        },
                    }
                    let Source::Plugin {
                        plugin,
                        marketplace,
                    } = serde_json::from_value(source.clone())
                        .map_err(|error| failure(format!("package_arguments_invalid: {error}")))?;
                    let codex_home = crate::host::codex_home()
                        .ok_or_else(|| failure("plugin_component_not_installed: no Codex home"))?;
                    let (path, sha256) = crate::plugin_component::resolve(
                        &codex_home,
                        &plugin,
                        marketplace.as_deref(),
                    )?;
                    digest = Some(sha256);
                    ModPackageSource::Local { path }
                }
                (Some(source), None) => serde_json::from_value(source.clone())
                    .map_err(|error| failure(format!("package_arguments_invalid: {error}")))?,
                (None, Some(reference)) => ModPackageSource::parse(reference, index.clone())?,
                _ => {
                    return Err(failure(
                        "package_source_required: give a source or a reference",
                    ));
                }
            };
            let source = match arguments.version.as_deref() {
                Some(version) if !version.is_empty() => source.with_version(version)?,
                _ => source,
            };
            let (request, mut plan) =
                requested(store, source, index, arguments.scope.clone(), false)?;
            if digest.is_some_and(|digest| {
                !plan
                    .packages
                    .iter()
                    .any(|package| package.id == plan.root && package.integrity == digest)
            }) {
                return Err(failure("plugin_component_hash_mismatch"));
            }
            if arguments.enable {
                plan.changes["enabled"] = json!(true);
            }
            (plan.root.clone(), Some(request), Some(plan), None, None)
        }
        "update" => {
            let package = locked(&arguments.id)?;
            let index = arguments.index.clone().or_else(|| {
                std::iter::once(&package.source)
                    .chain(
                        package
                            .dependencies
                            .iter()
                            .filter_map(|dependency| lock.packages.get(&dependency.id))
                            .map(|dependency| &dependency.source),
                    )
                    .find_map(|source| match source {
                        ModPackageSource::Package { index, .. } => Some(index.clone()),
                        _ => None,
                    })
            });
            let revoked = package
                .capabilities
                .iter()
                .any(|capability| !package.trust.capabilities.contains(capability))
                || store.selection_status()?["selections"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|item| {
                        item["id"] == package.id.as_str()
                            && item["scope"] == package.scope.as_str()
                            && item["packaged"] == true
                            && item["authority_current"] == false
                    });
            let (request, plan) = requested(
                store,
                if revoked {
                    package.source.clone()
                } else {
                    package.source.updatable()
                },
                index,
                package.scope.clone(),
                revoked,
            )
            .map_err(|error| failure(format!("package_update_unavailable: {error}")))?;
            (package.id, Some(request), Some(plan), None, None)
        }
        "remove" => {
            let package = locked(&arguments.id)?;
            let plan = store.package_uninstall_plan(&package.id)?;
            (package.id, None, Some(plan), None, None)
        }
        "rollback" => {
            let package = locked(&arguments.id)?;
            let plan = store.package_rollback_plan(&package.id)?;
            (package.id, None, Some(plan), None, None)
        }
        "enable" | "disable" | "reset" | "save-defaults" => match selected(store, &arguments) {
            Ok((id, current)) => {
                let added = if arguments.action == "enable" {
                    current.capabilities.clone()
                } else {
                    Vec::new()
                };
                (id, None, None, Some(current), Some(added))
            }
            Err(_) => (locked(&arguments.id)?.id, None, None, None, None),
        },
        "trust" => {
            let (id, current) = selected(store, &arguments)?;
            let inspected = ModStore::inspect_package(&current.path)?;
            let sha256 = inspected["sha256"].as_str().unwrap_or_default().to_owned();
            let exec_environment: Vec<String> =
                serde_json::from_value(inspected["manifest"]["exec_environment"].clone())
                    .unwrap_or_default();
            let secret_environment: Vec<String> = exec_environment
                .into_iter()
                .filter(|name| crate::host::secret_like(name))
                .collect();
            let capabilities: Vec<String> =
                serde_json::from_value(inspected["manifest"]["capabilities"].clone())?;
            if sha256 == current.sha256
                && current.authority_current
                && secret_environment
                    .iter()
                    .all(|name| current.secret_environment.contains(name))
                && capabilities
                    .iter()
                    .all(|capability| current.capabilities.contains(capability))
            {
                return Err(failure("package_source_unchanged"));
            }
            let added = capabilities
                .iter()
                .filter(|capability| !current.capabilities.contains(capability))
                .cloned()
                .collect();
            codex_config = inspected["manifest"]["codex_config"].clone();
            let trusted = Selection {
                sha256,
                capabilities,
                exec_environment: inspected["manifest"]["exec_environment"].clone(),
                secret_environment,
                ..current
            };
            (id, None, None, Some(trusted), Some(added))
        }
        other => return Err(failure(format!("package_action_invalid: {other}"))),
    };
    let grants_added = added.unwrap_or_else(|| {
        managed_grants(
            &lock,
            &id,
            &request,
            arguments.action == "enable" || arguments.enable,
        )
    });
    let changes = match (&plan, &selection) {
        (Some(plan), _) => plan.changes.clone(),
        (None, Some(selection)) if arguments.action == "trust" => {
            json!({"sha256": selection.sha256, "enabled": selection.enabled,
                "exec_environment": selection.exec_environment,
                "secret_environment": selection.secret_environment, "codex_config": codex_config})
        }
        _ if arguments.action == "reset" => json!({"reset":true}),
        _ if arguments.action == "save-defaults" => json!({"save_defaults":true}),
        _ => json!({"enabled": arguments.action == "enable"}),
    };
    let collisions = store
        .configuration()?
        .mods
        .iter()
        .filter_map(|entry| {
            let inspected = ModStore::inspect_package(&entry.path).ok()?;
            (inspected["manifest"]["id"].as_str() == Some(id.as_str())
                && entry.scope != arguments.scope)
                .then(|| entry.path.display().to_string())
        })
        .collect::<Vec<_>>();
    let identity_warning = if collisions.is_empty() {
        Value::Null
    } else {
        json!(format!(
            "Mod ID {id} is already installed at {}. Mods with this ID share storage and owned credential authority; a project-scoped copy takes precedence over a user-scoped copy.",
            collisions.join(", ")
        ))
    };
    let public = json!({
        "identity_warning": identity_warning,
        "action": arguments.action,
        "id": id,
        "changes": changes,
        "phrases": grant_phrases(&grants_added),
        "grants_added": grants_added,
    });
    Ok(PackagePreview {
        public,
        control: PackageControl {
            scope: arguments.scope,
            target,
            action: arguments.action,
            id,
            request,
            confirmation: plan.map(|plan| plan.confirmation),
            selection,
            generation,
            enable: arguments.enable,
            owner_revision: None,
        },
    })
}

fn managed_grants(
    lock: &crate::ModPackageLock,
    id: &str,
    request: &Option<ModInstallRequest>,
    enabling: bool,
) -> Vec<String> {
    let grants: BTreeMap<String, Vec<String>> = match (request, lock.packages.get(id)) {
        (Some(request), _) => request
            .trust
            .packages
            .iter()
            .map(|(package, grant)| (package.clone(), grant.capabilities.clone()))
            .collect(),
        (None, Some(package)) => {
            BTreeMap::from([(id.to_owned(), package.trust.capabilities.clone())])
        }
        (None, None) => BTreeMap::new(),
    };
    grants
        .iter()
        .flat_map(|(package, capabilities)| {
            let previous = lock
                .packages
                .get(package)
                .map(|p| p.trust.capabilities.clone())
                .unwrap_or_default();
            capabilities
                .iter()
                .filter(move |grant| !previous.contains(grant) || enabling)
                .map(move |grant| {
                    if package == id {
                        grant.clone()
                    } else {
                        format!("{package}:{grant}")
                    }
                })
        })
        .collect()
}

fn selected(store: &ModStore, arguments: &Arguments) -> io::Result<(String, Selection)> {
    let id = arguments
        .id
        .clone()
        .ok_or_else(|| failure("package_id_required"))?;
    let status = store.selection_status()?;
    let selection = status["selections"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| {
            item["id"] == id.as_str()
                && item["scope"] == arguments.scope.as_str()
                && (item["packaged"] != true
                    || arguments.action == "trust" && item["authority_current"] == false)
        })
        .ok_or_else(|| failure(format!("package_not_installed: {id}")))?;
    let current = Selection {
        path: PathBuf::from(selection["path"].as_str().unwrap_or_default()),
        scope: arguments.scope.clone(),
        sha256: selection["sha256"].as_str().unwrap_or_default().to_owned(),
        capabilities: serde_json::from_value(selection["capabilities"].clone())?,
        enabled: selection["selected"] == true,
        secret_environment: serde_json::from_value(selection["secret_environment"].clone())
            .unwrap_or_default(),
        exec_environment: selection["exec_environment"].clone(),
        authority_current: selection["authority_current"] != false,
    };
    Ok((id, current))
}

fn requested(
    store: &ModStore,
    source: ModPackageSource,
    index: Option<PathBuf>,
    scope: String,
    offline: bool,
) -> io::Result<(ModInstallRequest, crate::ModPackagePlan)> {
    let mut request = ModInstallRequest {
        action: None,
        offline: offline || matches!(source, ModPackageSource::Local { .. }),
        source,
        index,
        scope,
        trust: ModPackageTrust::default(),
        settings: BTreeMap::new(),
    };
    request.trust.packages = store
        .package_requirements(request.clone())?
        .packages
        .into_iter()
        .map(|package| (package.id, package.trust))
        .collect();
    let plan = store.package_plan(request.clone())?;
    Ok((request, plan))
}

pub fn validate_generation(store: &ModStore, control: &PackageControl) -> io::Result<()> {
    if generation(store)? != control.generation {
        return Err(failure("package_state_changed: preview again"));
    }
    Ok(())
}

pub fn apply(store: &ModStore, control: &PackageControl) -> io::Result<Value> {
    if control.target == "terminal"
        && ["enable", "disable", "reset", "save-defaults"].contains(&control.action.as_str())
    {
        return Err(failure("terminal_configuration_unavailable"));
    }
    if generation(store)? != control.generation {
        return Err(failure("package_state_changed: preview again"));
    }
    let confirmation = || {
        control
            .confirmation
            .as_deref()
            .ok_or_else(|| failure("package_confirmation_missing"))
    };
    match (
        control.action.as_str(),
        &control.request,
        &control.selection,
    ) {
        ("install" | "update", Some(request), None) => {
            store.package_apply(request.clone(), confirmation()?)?;
            if control.enable
                && let Err(error) = store.package_enable(&control.id)
            {
                return Ok(
                    json!({"status": "applied", "generation": generation(store)?,
                    "enabled": false, "reason": error.to_string()}),
                );
            }
        }
        ("remove", None, None) => {
            store.package_uninstall(&control.id, confirmation()?)?;
        }
        ("rollback", None, None) => {
            store.package_rollback(&control.id, confirmation()?)?;
        }
        ("enable", None, None) => {
            store.package_enable(&control.id)?;
        }
        ("disable", None, None) => {
            store.package_disable(&control.id)?;
        }
        ("enable" | "disable", None, Some(selection)) => {
            store.enable(&selection.path, control.action == "enable")?;
        }
        ("trust", None, Some(selection)) => {
            store.trust_with_secrets(
                selection.path.clone(),
                &selection.sha256,
                selection.capabilities.clone(),
                &selection.scope,
                selection.secret_environment.clone(),
            )?;
            if selection.enabled {
                store.enable(&selection.path, true)?;
            }
        }
        _ => return Err(failure("package_action_invalid")),
    }
    Ok(json!({"status": "applied", "generation": generation(store)?}))
}

/// Forces every selection to revalidate at the serving session's next safe boundary.
pub fn reload(store: &ModStore) -> io::Result<Value> {
    store.reload()?;
    let status = store.selection_status()?;
    let failed = status["selections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["selected"] == true && !item["error"].is_null())
        .filter_map(|item| item["id"].as_str().or(item["path"].as_str()))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    Ok(json!({"generation": generation(store)?, "failed": failed, "applies": "next_boundary"}))
}

#[cfg(test)]
#[path = "package_controls_tests.rs"]
mod tests;
