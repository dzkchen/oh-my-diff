use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct Lease {
    files: Vec<File>,
}

impl Drop for Lease {
    /// Closing isn't enough: a process another thread is starting shares the open files until it executes its program.
    fn drop(&mut self) {
        for file in &self.files {
            let _ = file.unlock();
        }
    }
}

fn unavailable() -> io::Error {
    io::Error::other("workspace_ownership_unavailable")
}

fn owned(metadata: &fs::Metadata) -> bool {
    metadata.uid() == rustix::process::geteuid().as_raw()
        && metadata.permissions().mode() & 0o077 == 0
}

#[cfg(target_os = "macos")]
fn user_directory() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0_u8; libc::PATH_MAX as usize];
    // SAFETY: the pointer covers `buffer.len()` writable bytes.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if length == 0 || length > buffer.len() {
        return None;
    }
    buffer.truncate(length - 1);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
}

#[cfg(not(target_os = "macos"))]
fn user_directory() -> Option<PathBuf> {
    let uid = rustix::process::geteuid().as_raw();
    Some(PathBuf::from(format!("/run/user/{uid}")))
}

/// Where leases live; the first must work, the rest are best effort. Never read from the environment: every session of a
/// user must agree on them. `/tmp` serves systems without a per-user directory and outlives one removed at logout.
fn roots() -> Vec<PathBuf> {
    user_directory()
        .and_then(|path| crate::canonical(&path).ok())
        .filter(|path| fs::metadata(path).is_ok_and(|metadata| owned(&metadata)))
        .into_iter()
        .chain([crate::canonical(&PathBuf::from("/tmp")).unwrap_or_else(|_| PathBuf::from("/tmp"))])
        .collect()
}

fn name() -> String {
    format!(
        "codex-workspace-leases-{}",
        rustix::process::geteuid().as_raw()
    )
}

/// The lease directories to protect. One this user can't own holds no leases and is left out.
pub fn directories() -> Vec<PathBuf> {
    usable(&roots())
}

fn usable(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|root| {
            crate::workspace::private_path(root, &[&name()], "workspace_ownership_unavailable").ok()
        })
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|metadata| owned(&metadata)))
        .collect()
}

fn identity(path: &Path, exclusive: bool) -> io::Result<(PathBuf, String)> {
    let path = crate::canonical(path)?;
    let root = crate::workspace::git_work_tree(&path).unwrap_or(path);
    let metadata = fs::metadata(&root)?;
    let created = metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|time| time.as_nanos());
    if exclusive && created.is_none() {
        return Err(unavailable());
    }
    let key =
        crate::sha256_hex(format!("{}:{}:{created:?}", metadata.dev(), metadata.ino()).as_bytes());
    Ok((root, key))
}

fn lock(root: &Path, key: &str, exclusive: bool) -> io::Result<File> {
    let directory = if exclusive {
        root.join(name())
    } else {
        crate::workspace::private_path(root, &[&name()], "workspace_ownership_unavailable")?
    };
    let directory = File::from(
        rustix::fs::open(
            &directory,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|_| unavailable())?,
    );
    if !owned(&directory.metadata()?) {
        return Err(unavailable());
    }
    let mut flags =
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC;
    if !exclusive {
        flags |= rustix::fs::OFlags::CREATE;
    }
    let file = File::from(
        rustix::fs::openat(
            &directory,
            key,
            flags,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .map_err(|_| unavailable())?,
    );
    let metadata = file.metadata()?;
    if !metadata.is_file() || !owned(&metadata) || metadata.nlink() != 1 {
        return Err(unavailable());
    }
    if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    }
    .map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, "workspace_in_use"),
        TryLockError::Error(_) => unavailable(),
    })?;
    Ok(file)
}

fn acquire(roots: &[PathBuf], path: &Path, exclusive: bool) -> io::Result<Lease> {
    let (_, key) = identity(path, exclusive)?;
    let (root, others) = roots.split_first().ok_or_else(unavailable)?;
    let mut lease = Lease {
        files: vec![lock(root, &key, exclusive)?],
    };
    for other in others {
        match lock(other, &key, exclusive) {
            Ok(file) => lease.files.push(file),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(error),
            Err(_) => (),
        }
    }
    Ok(lease)
}

/// Fails with `WouldBlock` while another process holds the workspace exclusively; any other error means leases are unavailable.
pub fn shared(path: &Path) -> io::Result<Lease> {
    acquire(&roots(), path, false)
}
pub fn exclusive(path: &Path) -> io::Result<Lease> {
    acquire(&roots(), path, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_child() {
        let Some(path) = std::env::var_os("LEASE_TEST_PATH") else {
            return;
        };
        let lease = exclusive(Path::new(&path));
        assert_eq!(
            lease.is_ok(),
            std::env::var_os("LEASE_TEST_ALLOWED").is_some()
        );
    }

    #[test]
    fn workspace_leases_exclude_other_processes_and_release_on_drop() {
        let root = tempfile::tempdir().unwrap();
        assert!(exclusive(root.path()).is_err());
        let lease = shared(root.path()).unwrap();
        let child = |allowed: bool| {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "workspace_lease::tests::lease_child"])
                .env("LEASE_TEST_PATH", root.path())
                .env_remove("LEASE_TEST_ALLOWED");
            if allowed {
                command.env("LEASE_TEST_ALLOWED", "1");
            }
            assert!(command.output().unwrap().status.success());
        };
        child(false);
        let other = shared(root.path()).unwrap();
        drop(lease);
        child(false);
        drop(other);
        child(true);
        let exclusive = exclusive(root.path()).unwrap();
        assert!(shared(root.path()).is_err());
        drop(exclusive);
        assert!(shared(root.path()).is_ok());
    }

    #[test]
    fn an_unusable_directory_is_not_reported_as_in_use() {
        let (root, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let roots = [root.path().to_path_buf()];
        let directory = root.path().join(name());
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(usable(&roots).is_empty());
        for exclusive in [false, true] {
            let error = acquire(&roots, workspace.path(), exclusive).err().unwrap();
            assert_eq!(error.to_string(), "workspace_ownership_unavailable");
            assert_ne!(error.kind(), io::ErrorKind::WouldBlock);
        }
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let _shared = acquire(&roots, workspace.path(), false).unwrap();
        let error = acquire(&roots, workspace.path(), true).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn a_planted_symlink_is_not_protected() {
        let (root, target) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::os::unix::fs::symlink(target.path(), root.path().join(name())).unwrap();
        assert!(usable(&[root.path().to_path_buf()]).is_empty());
        assert!(usable(&[target.path().join("missing")]).is_empty());
    }

    #[test]
    fn an_exclusive_lease_honors_leases_in_the_fallback_directory() {
        let (user, fallback, workspace) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let roots = [user.path().to_path_buf(), fallback.path().to_path_buf()];
        drop(acquire(&roots, workspace.path(), false).unwrap());
        let earlier = acquire(&roots[1..], workspace.path(), false).unwrap();
        assert!(acquire(&roots, workspace.path(), true).is_err());
        drop(earlier);
        assert!(acquire(&roots, workspace.path(), true).is_ok());
    }

    #[test]
    fn a_dropped_lease_is_released_while_a_starting_process_still_holds_its_files() {
        let (root, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let roots = [root.path().to_path_buf()];
        let lease = acquire(&roots, workspace.path(), false).unwrap();
        // A forked child shares the open file until it executes its program.
        let _inherited = lease.files[0].try_clone().unwrap();
        drop(lease);
        assert!(acquire(&roots, workspace.path(), true).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn leases_live_in_the_users_own_directory() {
        assert_eq!(roots().len(), 2);
        assert!(!directories()[0].starts_with("/private/tmp"));
    }
}
