mod admission;
pub mod app_routes;
mod blob_store;
mod builtins;
pub mod client_surface;
pub mod consents;
pub mod contract_cli;
mod contract_document;
pub mod credentials;
pub mod data_store;
pub mod drafts;
pub mod event_bus;
pub mod frame_metrics;
pub mod fsio;
pub mod history;
pub mod host;
pub mod mod_limits;
mod mode;
pub mod model_request;
mod mods;
mod owner;
pub mod package_controls;
pub mod peers;
pub mod plan_routes;
mod platform;
pub mod power;
pub mod process_raster;
pub mod program_trust;
pub mod resource_data;
pub mod route_writes;
pub mod scoped_data;
pub mod sessions;
#[cfg(test)]
#[path = "../tests/support/files.rs"]
mod test_files;
pub mod tool_schema;
pub mod turn_activity;
pub mod watch_filter;
mod workspace;
#[cfg_attr(windows, path = "workspace_lease_windows.rs")]
pub mod workspace_lease;

pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

fn sorted_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries = map.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(key, _)| *key);
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key.clone(), sorted_json(value)))
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(sorted_json).collect())
        }
        _ => value.clone(),
    }
}

// Key order otherwise follows serde_json's per-build preserve_order feature.
pub fn canonical_json(value: &serde_json::Value) -> String {
    sorted_json(value).to_string()
}

pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub use admission::Admission;
pub use admission::Attempt;
pub use admission::Limits;
pub use admission::Task;
pub use admission::TaskCostCapture;
pub use admission::VersionMarker;
pub use admission::WorkerLimits;
pub use builtins::BuiltinControls;
pub use builtins::BuiltinSnapshot;
pub use builtins::PROTECTED_COMMANDS;
pub use builtins::builtins_snapshot;
pub use codex_omd_sandbox::status as sandbox_status;
pub use contract_document::ContractDocument;
pub use contract_document::ContractRequirement;
pub use contract_document::ContractResolution;
pub use contract_document::ContractSelection;
pub use contract_document::FindingLedger;
pub use contract_document::FindingLedgerEntry;
pub use contract_document::Gate;
pub use contract_document::PROJECT_CONTRACT_SELECTION;
pub use contract_document::Producer;
pub use contract_document::ProducerKind;
pub use contract_document::Receipt;
pub use contract_document::ReceiptFinding;
pub use contract_document::ReceiptOutcome;
pub use contract_document::ReceiptProducer;
pub use contract_document::USER_CONTRACT_SELECTION;
pub use contract_document::apply_finding_receipt;
pub use contract_document::contract_confirmation;
pub use contract_document::replay_finding_receipts;
pub use contract_document::resolve_contract;
pub use credentials::url_origin;
pub use mode::MOD_STORE_ENV;
pub use mode::MODE_ENV;
pub use mode::RuntimeMode;
pub use mode::effective_mode;
pub use mode::working_folder;
pub use owner::PolicyOwner;
#[cfg(windows)]
pub use platform::Child;
#[cfg(windows)]
pub use platform::Directory;
pub use platform::FileKind;
pub use platform::FileStamp;
pub use platform::FileStatus;
pub use platform::HOME_NAMES;
#[cfg(windows)]
pub use platform::Pipe;
pub use platform::SANDBOX_ENVIRONMENT;
pub use platform::TEMPORARY_NAMES;
#[cfg(windows)]
pub use platform::Tree;
pub use platform::canonical;
pub use platform::create_private;
pub use platform::file_stamp;
pub use platform::home;
pub use platform::launch_refused;
pub use platform::open_no_follow;
pub use platform::portable;
pub use platform::private_dir;
pub use platform::private_tempdir;
#[cfg(windows)]
pub use platform::process_gone;
pub use platform::program_names;
pub use platform::random;
pub use platform::remove_scratch;
pub use platform::shell_quote;
pub use platform::slashed;
#[cfg(windows)]
pub use platform::spawn_owned;
#[cfg(windows)]
pub use platform::startable;
#[cfg(windows)]
pub use platform::system_command;
pub use platform::system_configuration;
#[cfg(windows)]
pub use platform::system_roots;
pub use platform::terminal;
pub use workspace::File;
pub use workspace::Fingerprint;
pub use workspace::SharedIndex;
pub use workspace::Snapshot;
pub use workspace::WorkspaceChange;
pub use workspace::WorkspaceIndex;
pub use workspace::WorkspaceTransaction;
pub use workspace::agent_writable;
pub use workspace::capture_tracked;
pub use workspace::change_baseline;
pub use workspace::cleanup_owned_directory;
pub use workspace::create_worktree;
pub use workspace::git_work_tree;
pub use workspace::hash_tracked;
pub use workspace::in_session_scratch;
pub use workspace::inside_repository;
pub use workspace::observe_workspace_changes;
pub use workspace::record_workspace_change;
pub use workspace::session_scratch;
pub use workspace::take_workspace_changes;
pub use workspace::tracked_paths;
pub use workspace::tree_path;
pub use workspace::workspace_path;
pub use workspace::workspace_refused;

pub use mods::AUTHORITY_CAPABILITIES;
pub use mods::CODEX_CONFIG_COMPLETION_WAKE;
pub use mods::CODEX_CONFIG_TOOL_OUTPUT_RAISE;
pub use mods::CODEX_CONFIG_UPDATE_PLAN;
pub use mods::CODEX_HOST_RELEASE;
pub use mods::ConfigurationOverrides;
pub use mods::ConfigurationStamp;
pub use mods::MOD_API_VERSION;
pub use mods::MOD_CALLBACK_TOTAL_BUDGET_MS;
pub use mods::MOD_HOST_FEATURES;
pub use mods::MOD_HOST_OPERATIONS;
pub use mods::MOD_PACKAGE_SCHEMA_VERSION;
pub use mods::MOD_RENDER_COMPONENTS;
pub use mods::MOD_STATE_STORAGE_SCHEMA_VERSION;
pub use mods::MOD_TEXT_BYTES;
pub use mods::ModActivity;
pub use mods::ModAgentDefinition;
pub use mods::ModAnchor;
pub use mods::ModApprovalScope;
pub use mods::ModBorder;
pub use mods::ModBoxBorder;
pub use mods::ModBoxStyle;
pub use mods::ModChain;
pub use mods::ModColor;
pub use mods::ModCommand;
pub use mods::ModCommandAction;
pub use mods::ModCommandOutcome;
pub use mods::ModComponent;
pub use mods::ModComponentAction;
pub use mods::ModComposerWhen;
pub(crate) use mods::ModConfiguration;
pub use mods::ModContributes;
pub use mods::ModDensity;
pub use mods::ModDirection;
pub use mods::ModFind;
pub use mods::ModFsAccess;
pub use mods::ModFsRoot;
pub use mods::ModGrants;
pub use mods::ModHost;
pub use mods::ModHostCall;
pub use mods::ModHostCallback;
pub use mods::ModHttpAccess;
pub use mods::ModIcons;
pub use mods::ModInstallRequest;
pub use mods::ModInvokeOptions;
pub use mods::ModKeyAction;
pub use mods::ModKeyContext;
pub use mods::ModKeys;
pub use mods::ModLayout;
pub use mods::ModOpenOptions;
pub use mods::ModOsAccess;
pub use mods::ModOverlay;
pub use mods::ModOverlayClip;
pub use mods::ModPackage;
pub use mods::ModPackageGrant;
pub use mods::ModPackageLock;
pub(crate) use mods::ModPackagePlan;
pub use mods::ModPackageSource;
pub use mods::ModPackageTrust;
pub use mods::ModPaint;
pub use mods::ModPanel;
pub use mods::ModRange;
pub use mods::ModRegion;
pub use mods::ModRenderSite;
pub use mods::ModScreenAnchor;
pub use mods::ModSelectOption;
pub use mods::ModSelection;
pub use mods::ModSidebarSide;
pub use mods::ModSpacing;
pub use mods::ModSpan;
pub use mods::ModSplit;
pub use mods::ModStore;
pub use mods::ModStyle;
pub use mods::ModSubscriptions;
pub use mods::ModSurfacePaint;
pub use mods::ModTerminalView;
pub use mods::ModTone;
pub use mods::ModTool;
pub use mods::ModView;
pub use mods::ModViewConflict;
pub use mods::ModViewPatch;
pub use mods::ModViewSnapshot;
pub use mods::OMD_HOST_RELEASE;
pub use mods::PERSIST_WITHHELD;
pub use mods::RAISED_TOOL_OUTPUT_TOKENS;
pub(crate) use mods::SUPPORTED_MOD_APIS;
pub use mods::SendPolicy;
pub use mods::StateThread;
pub use mods::TOOL_OUTPUT_BYTES;
pub use mods::Trust;
pub use mods::access_receipt;
pub use mods::activation_failures;
pub use mods::authority_exposure;
pub use mods::capability_phrase;
pub use mods::client_component_unmount;
pub use mods::component_detach;
pub use mods::component_events;
pub use mods::component_ids_of;
pub use mods::component_shared;
pub use mods::component_unmount;
pub use mods::compose_rows;
pub use mods::configuration_stamps;
pub use mods::continue_operation;
pub use mods::effective_settings;
pub use mods::event_shared;
pub use mods::install_profile;
pub use mods::intercept_shared;
pub use mods::interceptor_may_match;
pub use mods::invoke_shared;
pub use mods::mod_command_reference;
pub(crate) use mods::mod_component_id;
pub use mods::mod_counts;
pub use mods::mod_key_name;
pub use mods::mod_ui_allowlist;
pub use mods::observe_shared;
pub use mods::owned_command;
pub use mods::persist_texts;
pub use mods::read_only_call;
pub use mods::render_shared;
pub use mods::take_turned_off;
pub use mods::terminal_configuration_owner;
pub use mods::terminal_shared;
pub use mods::unintercepted_configuration;
pub use mods::write_settings;
pub use mods::write_settings_shared;

pub mod turn_evidence;

pub mod plugin_component;

mod session_policy;

pub use mods::release_disposable_runners;

/// Prints one CLI result; a closed reader ends the output quietly.
pub fn print_output(text: &str) {
    use std::io::Write;
    if let Err(error) = writeln!(std::io::stdout().lock(), "{text}")
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
