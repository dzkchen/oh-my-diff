#![allow(dead_code, clippy::unwrap_used)]

use std::path::Path;

/// Links `link` to a folder: a junction on Windows, where making a symbolic link needs a privilege.
pub fn link_folder(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(backslashed(link))
            .arg(backslashed(target))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(windows)]
fn backslashed(path: &Path) -> String {
    path.display().to_string().replace('/', "\\")
}

/// Makes a folder look last changed `seconds` ago.
pub fn age_folder(folder: &Path, seconds: u64) {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    let changed = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
    options.open(folder).unwrap().set_modified(changed).unwrap();
}

/// Removes such a link and leaves its target alone.
pub fn unlink_folder(link: &Path) {
    #[cfg(unix)]
    std::fs::remove_file(link).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(link).unwrap();
}

/// Lets or stops new files in a folder, to make a write into it fail.
pub fn set_writable(folder: &Path, writable: bool) {
    #[cfg(unix)]
    set_mode(folder, if writable { 0o700 } else { 0o500 });
    #[cfg(windows)]
    set_denied(folder, "WD", !writable);
}

/// Lets or stops reading a file's contents or listing a folder.
pub fn set_readable(path: &Path, readable: bool) {
    #[cfg(unix)]
    set_mode(path, if readable { 0o700 } else { 0o200 });
    #[cfg(windows)]
    set_denied(path, "RD", !readable);
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(windows)]
fn set_denied(path: &Path, right: &str, denied: bool) {
    let mut command = std::process::Command::new("icacls");
    command.arg(path);
    if denied {
        command.arg("/deny").arg(format!("*S-1-1-0:({right})"));
    } else {
        command.args(["/remove:d", "*S-1-1-0"]);
    }
    assert!(command.output().unwrap().status.success());
}
