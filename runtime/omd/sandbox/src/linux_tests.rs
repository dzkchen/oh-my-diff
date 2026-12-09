use super::*;
use crate::landlock::READ;
use crate::landlock::READ_DIR;
use crate::landlock::WRITE;
use std::path::Path;

fn access(rules: &[PathRule], path: &Path) -> Option<u64> {
    rules
        .iter()
        .find(|rule| rule.path == path)
        .map(|rule| rule.access)
}

#[test]
fn protected_paths_split_their_ancestors_and_refuse_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("a/b/secret")).unwrap();
    std::fs::create_dir_all(root.join("a/b/sibling")).unwrap();
    std::fs::create_dir_all(root.join("a/c")).unwrap();
    std::fs::write(root.join("a/b/file"), "x").unwrap();
    std::os::unix::fs::symlink(root.join("a/b/secret"), root.join("a/link")).unwrap();
    let rules = landlock::compile(
        &[(root.clone(), READ)],
        &Carve::new(&[root.join("a/b/secret")], &[]),
    );
    assert_eq!(access(&rules, &root), Some(READ_DIR));
    assert_eq!(access(&rules, &root.join("a")), Some(READ_DIR));
    assert_eq!(access(&rules, &root.join("a/b")), Some(READ_DIR));
    assert_eq!(access(&rules, &root.join("a/b/sibling")), Some(READ));
    assert_eq!(access(&rules, &root.join("a/c")), Some(READ));
    assert!(access(&rules, &root.join("a/b/file")).is_some());
    assert_eq!(access(&rules, &root.join("a/b/secret")), None);
    assert_eq!(access(&rules, &root.join("a/link")), None);
}

#[test]
fn a_missing_entry_directly_in_a_write_root_keeps_its_own_name() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let names = |path: &Path| -> Vec<std::ffi::OsString> {
        missing_chain(path, std::slice::from_ref(&root))
            .into_iter()
            .map(PathBuf::into_os_string)
            .collect()
    };
    assert_eq!(
        names(&root.join(".npmrc")),
        [root.join(".npmrc").into_os_string()]
    );
    assert_eq!(
        names(&root.join(".config/gh")),
        [
            root.join(".config").into_os_string(),
            root.join(".config/gh").into_os_string()
        ]
    );
}

#[test]
fn lock_names_stay_the_same_across_builds() {
    assert_eq!(
        lock_name(Path::new("/home/user/.codex")),
        "4fe4e5d3e4feab6f.lock"
    );
}

#[test]
fn read_only_paths_inside_write_roots_keep_reads_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".git/objects")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let rules = landlock::compile(
        &[(root.clone(), WRITE)],
        &Carve::new(&[], &[root.join(".git")]),
    );
    assert_eq!(access(&rules, &root), Some(READ_DIR));
    assert_eq!(access(&rules, &root.join(".git")), Some(READ));
    assert_eq!(access(&rules, &root.join("src")), Some(WRITE));
}

#[test]
fn each_abi_fills_its_own_gaps() {
    let has = |abi, nr: i64| {
        filter_rules(
            abi,
            &Policy {
                network: Network::All,
                confine_files: true,
                ..Policy::default()
            },
            false,
        )
        .iter()
        .any(|rule| rule.nr == nr && rule.tests.is_empty())
    };
    assert!(has(2, libc::SYS_truncate));
    assert!(!has(3, libc::SYS_truncate));
    let narrowed = |abi| {
        filter_rules(
            abi,
            &Policy {
                network: Network::All,
                confine_files: true,
                ..Policy::default()
            },
            false,
        )
        .iter()
        .any(|rule| rule.nr == libc::SYS_ioctl && rule.tests.len() > 1)
    };
    assert!(narrowed(4));
    assert!(!narrowed(5));
    assert!(has(6, libc::SYS_ptrace) && has(6, libc::SYS_keyctl) && has(6, libc::SYS_mount));
    let network = |mode| {
        filter_rules(
            6,
            &Policy {
                network: mode,
                ..Policy::default()
            },
            false,
        )
        .iter()
        .any(|rule| rule.nr == libc::SYS_connect)
    };
    assert!(network(Network::None));
    assert!(!network(Network::Unix) && !network(Network::All));
    let notified = |abi, loopback| {
        let policy = Policy {
            confine_files: true,
            loopback,
            ..Policy::default()
        };
        let rules = filter_rules(abi, &policy, false);
        let notify = |nr| {
            rules
                .iter()
                .any(|rule| rule.nr == nr && rule.action == RET_USER_NOTIF)
        };
        (notify(libc::SYS_connect), notify(libc::SYS_kill))
    };
    assert_eq!(notified(6, false), (false, false));
    assert_eq!(notified(6, true), (true, false));
    assert_eq!(notified(5, false), (false, true));
    let unconfined = filter_rules(
        2,
        &Policy {
            network: Network::All,
            ..Policy::default()
        },
        false,
    );
    assert!(!unconfined.iter().any(|rule| rule.nr == libc::SYS_truncate));
}
