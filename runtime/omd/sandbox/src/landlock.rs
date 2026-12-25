use std::collections::BTreeSet;
use std::ffi::CString;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;

const CREATE_RULESET_VERSION: u32 = 1;
const RULE_PATH_BENEATH: libc::c_int = 1;

pub(crate) const EXECUTE: u64 = 1 << 0;
pub(crate) const WRITE_FILE: u64 = 1 << 1;
pub(crate) const READ_FILE: u64 = 1 << 2;
pub(crate) const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_CHAR: u64 = 1 << 6;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_FIFO: u64 = 1 << 10;
const MAKE_BLOCK: u64 = 1 << 11;
const MAKE_SYM: u64 = 1 << 12;
const REFER: u64 = 1 << 13;
pub(crate) const TRUNCATE: u64 = 1 << 14;
pub(crate) const IOCTL_DEV: u64 = 1 << 15;
const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;

pub(crate) const NET_BIND_TCP: u64 = 1 << 0;
pub(crate) const NET_CONNECT_TCP: u64 = 1 << 1;
pub(crate) const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
pub(crate) const SCOPE_SIGNAL: u64 = 1 << 1;

pub(crate) const READ: u64 = EXECUTE | READ_FILE | READ_DIR;
pub(crate) const WRITE: u64 = READ
    | WRITE_FILE
    | REMOVE_DIR
    | REMOVE_FILE
    | MAKE_CHAR
    | MAKE_DIR
    | MAKE_REG
    | MAKE_SOCK
    | MAKE_FIFO
    | MAKE_BLOCK
    | MAKE_SYM
    | REFER
    | TRUNCATE;
pub(crate) const DEVICE: u64 = READ_FILE | WRITE_FILE | IOCTL_DEV;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

pub fn abi() -> Result<u32, String> {
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    if version >= 1 {
        return Ok(version as u32);
    }
    Err(match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOSYS) => "sandbox_unavailable: this kernel has no Landlock (Linux 5.13 or later with CONFIG_SECURITY_LANDLOCK)".into(),
        Some(libc::EOPNOTSUPP) => "sandbox_unavailable: Landlock is disabled; add landlock to the kernel's lsm= boot parameter".into(),
        _ => format!("sandbox_unavailable: Landlock probe failed: {}", std::io::Error::last_os_error()),
    })
}

pub(crate) fn handled_fs(abi: u32) -> u64 {
    let mut rights = (1 << 13) - 1;
    if abi >= 2 {
        rights |= REFER;
    }
    if abi >= 3 {
        rights |= TRUNCATE;
    }
    if abi >= 5 {
        rights |= IOCTL_DEV;
    }
    rights
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub path: PathBuf,
    pub access: u64,
}

pub(crate) struct Carve {
    protected: BTreeSet<PathBuf>,
    read_only: BTreeSet<PathBuf>,
}

fn forms(paths: &[PathBuf]) -> BTreeSet<PathBuf> {
    paths
        .iter()
        .filter(|path| path.is_absolute())
        .flat_map(|path| {
            let linked = path
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .zip(path.file_name())
                .map(|(parent, name)| parent.join(name));
            std::iter::once(path.clone())
                .chain(path.canonicalize().ok())
                .chain(linked)
        })
        .collect()
}

impl Carve {
    pub(crate) fn new(protected: &[PathBuf], read_only: &[PathBuf]) -> Self {
        Self {
            protected: forms(protected),
            read_only: forms(read_only),
        }
    }

    fn below(set: &BTreeSet<PathBuf>, path: &Path) -> bool {
        set.iter()
            .any(|carved| carved != path && carved.starts_with(path))
    }
}

pub(crate) fn compile(roots: &[(PathBuf, u64)], carve: &Carve) -> Vec<Rule> {
    let mut rules = Vec::new();
    for (root, access) in roots {
        let Ok(root) = root.canonicalize() else {
            continue;
        };
        grant(&mut rules, &root, *access, carve, 0);
    }
    rules
}

fn grant(rules: &mut Vec<Rule>, path: &Path, access: u64, carve: &Carve, depth: usize) {
    if carve.protected.contains(path) || depth > 64 {
        return;
    }
    let access = if access & WRITE_FILE != 0 && carve.read_only.contains(path) {
        READ
    } else {
        access
    };
    let split = Carve::below(&carve.protected, path)
        || (access & WRITE_FILE != 0 && Carve::below(&carve.read_only, path));
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    if !split || !metadata.is_dir() {
        let access = if metadata.is_dir() {
            access
        } else {
            access & FILE_RIGHTS
        };
        rules.push(Rule {
            path: path.to_path_buf(),
            access,
        });
        return;
    }
    rules.push(Rule {
        path: path.to_path_buf(),
        access: READ_DIR,
    });
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    let mut children: Vec<_> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    children.sort();
    for child in children {
        grant(rules, &child, access, carve, depth + 1);
    }
}

pub(crate) struct Ruleset(OwnedFd);

impl Ruleset {
    pub(crate) fn new(abi: u32, rules: &[Rule], net: bool, scoped: u64) -> Result<Self, String> {
        let handled = handled_fs(abi);
        let attr = RulesetAttr {
            handled_access_fs: handled,
            handled_access_net: if net && abi >= 4 {
                NET_BIND_TCP | NET_CONNECT_TCP
            } else {
                0
            },
            scoped: if abi >= 6 { scoped } else { 0 },
        };
        let size = if abi >= 6 {
            std::mem::size_of::<RulesetAttr>()
        } else if abi >= 4 {
            16
        } else {
            8
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                size,
                0u32,
            )
        };
        if fd < 0 {
            return Err(format!(
                "sandbox_unavailable: landlock_create_ruleset: {}",
                std::io::Error::last_os_error()
            ));
        }
        let ruleset = Self(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        for rule in rules {
            let access = rule.access & handled;
            if access == 0 {
                continue;
            }
            let path = CString::new(rule.path.as_os_str().as_bytes())
                .map_err(|_| "sandbox_policy_invalid: path contains NUL".to_owned())?;
            let fd = unsafe {
                libc::open(
                    path.as_ptr(),
                    libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if fd < 0 {
                continue;
            }
            let parent = unsafe { OwnedFd::from_raw_fd(fd) };
            let beneath = PathBeneathAttr {
                allowed_access: access,
                parent_fd: parent.as_raw_fd(),
            };
            let added = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset.0.as_raw_fd(),
                    RULE_PATH_BENEATH,
                    &beneath as *const PathBeneathAttr,
                    0u32,
                )
            };
            if added < 0 {
                return Err(format!(
                    "sandbox_policy_invalid: landlock_add_rule {}: {}",
                    rule.path.display(),
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(ruleset)
    }

    pub(crate) fn restrict_self(&self) -> Result<(), String> {
        let restricted =
            unsafe { libc::syscall(libc::SYS_landlock_restrict_self, self.0.as_raw_fd(), 0u32) };
        if restricted < 0 {
            return Err(format!(
                "sandbox_unavailable: landlock_restrict_self: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}
