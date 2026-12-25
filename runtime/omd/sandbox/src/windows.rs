use sha2::Digest;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::ERROR_COMMITMENT_LIMIT;
use windows_sys::Win32::Foundation::ERROR_NO_SYSTEM_RESOURCES;
use windows_sys::Win32::Foundation::ERROR_NOT_ENOUGH_MEMORY;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Windows allows 32,767 characters, and quoting can double what an argument takes.
const COMMAND_LINE: usize = 30_000;

/// Asks the helper once whether this Windows has process containers; a failure is asked again.
pub fn probe() -> Result<u32, String> {
    static AVAILABLE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if AVAILABLE.get().is_some() {
        return Ok(1);
    }
    let output = std::process::Command::new(crate::helper()?)
        .arg("--status")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| {
            spawn_refused(&error).unwrap_or_else(|| format!("sandbox_unavailable: {error}"))
        })?;
    if !output.status.success() {
        let report = String::from_utf8_lossy(&output.stdout);
        return Err(if report.starts_with("sandbox_") {
            report.trim().to_owned()
        } else {
            format!(
                "sandbox_unavailable: its helper stopped with {}",
                output.status
            )
        });
    }
    AVAILABLE.get_or_init(|| ());
    Ok(1)
}

/// Windows opens sockets only to a program that may also look up names, or to one its other services stay open to.
pub const LOOPBACK_UNAVAILABLE: &str =
    "exec_network_unavailable: Windows can't limit a program to this computer's network";

pub const MEMORY_LOW: &str =
    "sandbox_memory_low: Windows is out of memory, so nothing was started; try again";

/// The error for a program that couldn't start because memory ran out, which says nothing about the sandbox.
pub fn spawn_refused(error: &std::io::Error) -> Option<String> {
    let memory = [
        ERROR_NOT_ENOUGH_MEMORY,
        ERROR_NO_SYSTEM_RESOURCES,
        ERROR_COMMITMENT_LIMIT,
    ];
    let code = error.raw_os_error()?;
    memory
        .iter()
        .any(|known| *known as i32 == code)
        .then(|| MEMORY_LOW.to_owned())
}

/// A policy that doesn't fit the command line goes into a file, which the helper checks against its digest and removes.
pub(crate) fn policy_arguments(policy: String, argv: &[String]) -> Result<Vec<String>, String> {
    let quoted = |text: &str| text.encode_utf16().count() + text.matches(['"', '\\']).count() + 3;
    let length = argv.iter().map(|argument| quoted(argument)).sum::<usize>() + quoted(&policy);
    if length < COMMAND_LINE {
        return Ok(vec!["--policy".into(), policy]);
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "omd-policy-{}-{}.json",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut file| file.write_all(policy.as_bytes()));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&path);
        return Err(format!("sandbox_policy_unavailable: {error}"));
    }
    Ok(vec![
        "--policy-file".into(),
        path.display().to_string(),
        digest(policy.as_bytes()),
    ])
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}
