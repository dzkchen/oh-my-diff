use serde::Deserialize;
use serde::Serialize;
use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod landlock;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod seccomp;
#[cfg(target_os = "linux")]
mod supervisor;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

pub const HELPER: &str = "omd-sandbox";
pub const BOUNDARY_ENV: &str = "OMD_SANDBOX_BOUNDARY";

pub fn container_boundary() -> bool {
    cfg!(not(windows)) && std::env::var(BOUNDARY_ENV).is_ok_and(|value| value == "container")
}

/// One line on how mod processes are sandboxed on this machine, or `None` where this helper is not used.
pub fn status() -> Option<String> {
    if !cfg!(any(target_os = "linux", windows)) {
        return None;
    }
    if container_boundary() {
        return Some(format!(
            "container boundary ({BOUNDARY_ENV}=container): mod processes run without OMD confinement"
        ));
    }
    static STATUS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    Some(
        STATUS
            .get_or_init(|| match helper() {
                Ok(helper) => std::process::Command::new(helper)
                    .arg("--status")
                    .output()
                    .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                    .unwrap_or_else(|error| format!("unavailable: {error}")),
                Err(error) => error,
            })
            .clone(),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    #[default]
    None,
    Unix,
    All,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub confine_files: bool,
    #[serde(default)]
    pub full_read: bool,
    #[serde(default)]
    pub read: Vec<PathBuf>,
    #[serde(default)]
    pub write: Vec<PathBuf>,
    #[serde(default)]
    pub read_only: Vec<PathBuf>,
    #[serde(default)]
    pub protected: Vec<PathBuf>,
    #[serde(default)]
    pub network: Network,
    #[serde(default)]
    pub loopback: bool,
    #[serde(default)]
    pub unix_sockets: Vec<PathBuf>,
    #[serde(default)]
    pub abi: Option<u32>,
    #[serde(default)]
    pub container_boundary: bool,
    #[serde(default)]
    pub directories: Vec<PathBuf>,
    #[serde(default)]
    pub locks: Option<PathBuf>,
}

impl Policy {
    pub fn wrap(&self, helper: &Path, argv: Vec<String>) -> Result<Vec<String>, String> {
        if argv.is_empty() {
            return Err("exec_command_empty".into());
        }
        let policy = serde_json::to_string(self).map_err(|error| error.to_string())?;
        #[cfg(windows)]
        let policy = windows::policy_arguments(policy, &argv)?;
        #[cfg(not(windows))]
        let policy = ["--policy".to_owned(), policy];
        Ok([helper.display().to_string()]
            .into_iter()
            .chain(policy)
            .chain(["--".to_owned()])
            .chain(argv)
            .collect())
    }
}

/// A root-owned copy that an AppArmor profile may let create user namespaces.
pub const SYSTEM_HELPER: &str = "/usr/local/libexec/oh-my-diff/omd-sandbox";

pub fn helper() -> Result<PathBuf, String> {
    static HELPER_PATH: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    HELPER_PATH
        .get_or_init(|| {
            let release = release_helper()?;
            if cfg!(windows) {
                return Ok(release);
            }
            let system = Path::new(SYSTEM_HELPER);
            let same = std::fs::read(system)
                .ok()
                .is_some_and(|bytes| std::fs::read(&release).ok() == Some(bytes));
            Ok(if same { system.to_path_buf() } else { release })
        })
        .clone()
}

fn release_helper() -> Result<PathBuf, String> {
    let host = std::env::current_exe()
        .and_then(|path| {
            if cfg!(windows) {
                Ok(path)
            } else {
                path.canonicalize()
            }
        })
        .map_err(|error| format!("sandbox_unavailable: {error}"))?;
    let name = format!("{HELPER}{}", std::env::consts::EXE_SUFFIX);
    let helper = host.with_file_name(&name);
    if helper.is_file() {
        return Ok(helper);
    }
    let parent = host
        .parent()
        .and_then(Path::parent)
        .map(|dir| dir.join(&name));
    parent.filter(|path| path.is_file()).ok_or_else(|| {
        format!(
            "sandbox_unavailable: {HELPER} is missing beside {}",
            host.display()
        )
    })
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn probe() -> Result<u32, String> {
    Err("sandbox_unavailable: Landlock sandboxes exist only on Linux".into())
}
