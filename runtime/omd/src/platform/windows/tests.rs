use super::access::Descriptor;
use super::directory::Directory;
use super::files::SHARE_ALL;
use super::folders::homes_with;
use super::names::terminated;
use crate::fsio::Durability;
use crate::fsio::write_bytes;
use crate::test_files::link_folder;
use crate::test_files::unlink_folder;
use std::ffi::OsStr;
use std::fs;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::Authorization::SDDL_REVISION_1;
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;

fn root() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::canonical(temp.path()).unwrap();
    (temp, root)
}

/// Starts this test binary as another process that plays `role`, and waits until it is ready.
fn other_process(role: &str, path: &Path) -> (Child, BufReader<std::process::ChildStdout>) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("platform::windows::tests::other_process_role")
        .env("OMD_TEST_ROLE", role)
        .env("OMD_TEST_PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while line.trim() != "ready" {
        line.clear();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "{role} never started"
        );
    }
    (child, output)
}

/// Runs only as the child process of the tests below.
#[test]
fn other_process_role() {
    let Some(role) = std::env::var_os("OMD_TEST_ROLE") else {
        return;
    };
    let path = PathBuf::from(std::env::var_os("OMD_TEST_PATH").unwrap());
    let until_told = || {
        println!("\nready");
        std::io::stdin().read_exact(&mut [0]).unwrap();
    };
    match role.to_str().unwrap() {
        "holds" => {
            let mut file = fs::File::open(&path).unwrap();
            until_told();
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            println!("read {text}");
        }
        "locks" => {
            let file = crate::platform::open_lock(&path).unwrap();
            file.lock().unwrap();
            until_told();
        }
        "excludes" => {
            let _file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .unwrap();
            until_told();
        }
        "polls" => {
            println!("\nready");
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let told = stop.clone();
            std::thread::spawn(move || {
                let _ = std::io::stdin().read_exact(&mut [0]);
                told.store(true, Ordering::Release);
            });
            let mut reads = 0;
            while !stop.load(Ordering::Acquire) {
                let bytes = fs::read(&path).unwrap();
                assert!(whole(&bytes), "half a file of {} bytes", bytes.len());
                reads += 1;
            }
            println!("polled {reads}");
        }
        role => panic!("{role}"),
    }
}

fn whole(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|first| {
        bytes.len() == usize::from(*first - b'a' + 1) * 100_000
            && bytes.iter().all(|byte| byte == first)
    })
}

fn tell(child: &mut Child) {
    child.stdin.take().unwrap().write_all(b"x").unwrap();
}

#[test]
fn store_write_replaces_open_file() {
    let (_temp, root) = root();
    let path = root.join("store.json");
    write_bytes(&path, b"old", Durability::Durable).unwrap();
    let (mut reader, mut output) = other_process("holds", &path);
    let _here = fs::File::open(&path).unwrap();
    write_bytes(&path, b"new", Durability::Durable).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new");
    tell(&mut reader);
    let mut rest = String::new();
    output.read_to_string(&mut rest).unwrap();
    assert!(rest.contains("read old"), "{rest}");
    assert!(reader.wait().unwrap().success());

    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    write_bytes(&path, &vec![b'a'; 100_000], Durability::Ordered).unwrap();

    let (mut reader, mut output) = other_process("polls", &path);
    for round in 0..300_u32 {
        let letter = b'a' + (round % 4) as u8;
        let bytes = vec![letter; usize::from(letter - b'a' + 1) * 100_000];
        write_bytes(&path, &bytes, Durability::Volatile).unwrap();
    }
    tell(&mut reader);
    let mut rest = String::new();
    output.read_to_string(&mut rest).unwrap();
    assert!(reader.wait().unwrap().success(), "{rest}");
    let polled = rest
        .lines()
        .find_map(|line| line.strip_prefix("polled ")?.parse::<u32>().ok())
        .unwrap();
    assert!(polled > 20, "only {polled} reads");
    assert_eq!(
        fs::read_dir(&root).unwrap().count(),
        1,
        "a staged file stayed"
    );
}

#[test]
fn a_file_held_without_delete_sharing_is_reported_and_kept() {
    let (_temp, root) = root();
    let path = root.join("store.json");
    write_bytes(&path, b"old", Durability::Ordered).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_ALL & !windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE)
        .open(&path)
        .unwrap();
    assert!(write_bytes(&path, b"new", Durability::Ordered).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"old");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        write_bytes(&path, b"new", Durability::Ordered).unwrap();
    });
    assert_eq!(fs::read(&path).unwrap(), b"new");
}

#[test]
fn windows_store_lock_waits_for_other_process() {
    let (_temp, root) = root();
    crate::ModStore::create(root.join("store")).unwrap();
    let path = root.join("store").join("store.lock");
    for role in ["locks", "excludes"] {
        let (mut holder, _output) = other_process(role, &path);
        let started = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                tell(&mut holder);
            });
            drop(crate::mods::store_lock(&path).unwrap());
        });
        assert!(started.elapsed() >= Duration::from_millis(450), "{role}");
        assert!(holder.wait().unwrap().success());

        let (mut holder, _output) = other_process(role, &path);
        let started = Instant::now();
        assert!(crate::mods::store_lock(&path).is_err(), "{role}");
        assert!(started.elapsed() >= Duration::from_millis(1_900), "{role}");
        assert!(started.elapsed() < Duration::from_secs(4), "{role}");
        tell(&mut holder);
        holder.wait().unwrap();
    }
}

#[test]
fn junctions_are_never_followed() {
    let (_temp, root) = root();
    let inside = root.join("inside");
    fs::create_dir_all(inside.join("folder/deep")).unwrap();
    fs::write(inside.join("folder/deep/file"), "inside").unwrap();
    let outside = root.join("outside");
    fs::create_dir_all(outside.join("deep")).unwrap();
    fs::write(outside.join("deep/file"), "outside").unwrap();
    let read = |directory: &Directory, name: &str| {
        let mut text = String::new();
        directory
            .read(name)
            .and_then(|mut file| file.read_to_string(&mut text))
            .map(|_| text)
    };
    let directory = Directory::open(&inside).unwrap();
    assert_eq!(read(&directory, "folder/deep/file").unwrap(), "inside");

    link_folder(&outside, &inside.join("link"));
    link_folder(&inside, &root.join("whole"));
    for name in ["link/deep/file", "link/deep", "link"] {
        assert!(read(&directory, name).is_err(), "{name}");
    }
    assert!(directory.parent("link/new").is_err());
    assert!(directory.child(OsStr::new("link")).is_err());
    assert!(Directory::open(&root.join("whole")).is_err());
    assert!(Directory::open(&root.join("whole/folder")).is_err());
    for path in [
        "whole/folder/deep/file",
        "whole/missing",
        "inside/link/deep",
    ] {
        assert!(super::files::spelled(root.join(path)).is_err(), "{path}");
    }

    let folder = inside.join("folder");
    let aside = inside.join("aside");
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Acquire) {
                if fs::rename(&folder, &aside).is_ok() {
                    link_folder(&outside, &folder);
                    std::thread::yield_now();
                    unlink_folder(&folder);
                    while fs::rename(&aside, &folder).is_err() {
                        std::thread::yield_now();
                    }
                }
            }
        });
        let started = Instant::now();
        let (mut good, mut refused, mut written) = (0, 0, 0);
        while started.elapsed() < Duration::from_secs(4) {
            match read(&directory, "folder/deep/file") {
                Ok(text) => {
                    assert_eq!(text, "inside");
                    good += 1;
                }
                Err(_) => refused += 1,
            }
            if let Ok((parent, name)) = directory.parent("folder/deep/planted")
                && let Ok(file) = parent.create(&name)
            {
                drop(file);
                written += 1;
                let _ = parent.remove(&name);
            }
            assert!(!outside.join("deep/planted").exists());
        }
        stop.store(true, Ordering::Release);
        assert!(
            good > 0 && refused > 0 && written > 0,
            "{good} {refused} {written}"
        );
    });
}

#[test]
fn protected_paths_exist_without_home() {
    // SAFETY: every test has its own process, and this one starts no thread.
    unsafe {
        for name in [
            "HOME",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "CODEX_HOME",
        ] {
            std::env::remove_var(name);
        }
    }
    let home = crate::home().unwrap();
    assert!(home.is_absolute() && home.is_dir());
    let protected = crate::host::protected_paths(&[]).unwrap();
    for path in [
        home.join(".codex"),
        home.join(".ssh"),
        home.join(".npmrc"),
        home.join(r"AppData\Roaming\Microsoft\Protect"),
        home.join(r"AppData\Local\Microsoft\Credentials"),
        home.join(r"AppData\Local\Google\Chrome\User Data"),
    ] {
        assert!(protected.contains(&path), "{}", path.display());
    }

    let other = tempfile::tempdir().unwrap();
    // SAFETY: as above.
    unsafe { std::env::set_var("HOME", other.path()) };
    let protected = crate::host::protected_paths(&[]).unwrap();
    let elsewhere = crate::canonical(other.path()).unwrap();
    for home in [&home, &elsewhere] {
        assert!(protected.contains(&home.join(".ssh")), "{}", home.display());
    }

    let error = homes_with(None).unwrap_err();
    assert!(error.starts_with("home_unavailable: "), "{error}");
}

/// The access list as text, with the user's own id written as USER.
fn access_list(path: &Path) -> String {
    let file = fs::OpenOptions::new()
        .access_mode(windows_sys::Win32::Storage::FileSystem::READ_CONTROL)
        .share_mode(SHARE_ALL)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap();
    let descriptor = Descriptor::of(&file).unwrap();
    let mut text = std::ptr::null_mut();
    // SAFETY: the descriptor is valid, and success returns a string that is freed here.
    let text = unsafe {
        assert_ne!(
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.pointer(),
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                std::ptr::null_mut(),
            ),
            0
        );
        let length = (0..).take_while(|index| *text.add(*index) != 0).count();
        let copy = String::from_utf16(std::slice::from_raw_parts(text, length)).unwrap();
        LocalFree(text.cast());
        copy
    };
    let user = super::access::user_sid().unwrap();
    if user.ends_with("-500") {
        // The built-in administrator has an alias.
        return text.replace(";LA)", ";USER)");
    }
    text.replace(user, "USER")
}

/// A folder everyone may use, whose files and folders inherit that.
fn shared_folder(path: &Path) {
    let name = terminated(path).unwrap();
    let list = terminated("D:P(A;OICI;FA;;;WD)").unwrap();
    // SAFETY: the strings end in a NUL and the descriptor is freed after its last use.
    unsafe {
        let mut descriptor = std::ptr::null_mut();
        assert_ne!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                list.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            ),
            0
        );
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        assert_ne!(CreateDirectoryW(name.as_ptr(), &attributes), 0);
        LocalFree(descriptor);
    }
}

#[test]
fn private_files_are_private() {
    let (_temp, root) = root();
    let shared = root.join("shared");
    shared_folder(&shared);
    fs::write(shared.join("control"), "").unwrap();
    assert!(access_list(&shared.join("control")).contains("WD"));

    let store = shared.join("store");
    crate::ModStore::create(store.clone()).unwrap();
    let peers = crate::peers::Peers::open(&store, "alpha", Path::new(r"C:\repo")).unwrap();
    peers.publish(&[]).unwrap();
    crate::consents::grant(&store, "thread", "owner", "digest", "id").unwrap();
    let profiles =
        crate::credentials::CredentialProfiles::open(&crate::canonical(&store).unwrap()).unwrap();
    let secret = profiles
        .create_secret("label", "https://example.com", "owner")
        .unwrap();
    profiles.store_secret(&secret.id, "value").unwrap();
    write_bytes(&shared.join("written"), b"x", Durability::Ordered).unwrap();
    crate::platform::create_private(&shared.join("created")).unwrap();
    crate::platform::append_private(&shared.join("appended")).unwrap();
    crate::platform::open_lock(&shared.join("locked")).unwrap();
    let kept = crate::platform::private_tempdir("made-", &shared)
        .unwrap()
        .keep();
    fs::write(kept.join("inherits"), "").unwrap();
    Directory::open(&shared)
        .unwrap()
        .create(OsStr::new("handled"))
        .unwrap();

    let mut checked = 0;
    let mut folders = vec![shared];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() == "control" {
                continue;
            }
            let list = access_list(&entry.path());
            let trustees = list
                .split('(')
                .skip(1)
                .map(|entry| entry.trim_end_matches(')').rsplit(';').next().unwrap())
                .collect::<Vec<_>>();
            assert!(
                !trustees.is_empty() && trustees.iter().all(|who| ["SY", "USER"].contains(who)),
                "{}: {list}",
                entry.path().display()
            );
            checked += 1;
            if entry.file_type().unwrap().is_dir() {
                folders.push(entry.path());
            }
        }
    }
    assert!(checked >= 18, "{checked}");
}

#[test]
fn a_replaced_workspace_file_keeps_its_access_list() {
    let (_temp, root) = root();
    let shared = root.join("shared");
    shared_folder(&shared);
    fs::write(shared.join("file"), "old").unwrap();
    let before = access_list(&shared.join("file"));
    let transaction: crate::WorkspaceTransaction = serde_json::from_value(serde_json::json!({
        "expected": {"file": crate::sha256_hex("old"), "new": null},
        "writes": {"file": "new", "new": "new"},
    }))
    .unwrap();
    transaction.apply(&shared, || true).unwrap();
    assert_eq!(fs::read(shared.join("file")).unwrap(), b"new");
    let entries = |list: &str| list[list.find('(').unwrap()..].to_owned();
    for name in ["file", "new"] {
        let after = access_list(&shared.join(name));
        assert!(!after.starts_with("D:P"), "{name}: {after}");
        assert_eq!(entries(&after), entries(&before), "{name}");
    }
}

#[test]
fn shell_quote_leaves_plain_paths_and_quotes_the_rest() {
    for (text, quoted) in [
        (r"C:\Users\me\.omd\store", r"C:\Users\me\.omd\store"),
        (r"C:\Users\me\My Store", r#""C:\Users\me\My Store""#),
        (r"C:\it's", r#""C:\it's""#),
        (r"C:\$(calc)'s", r"'C:\$(calc)''s'"),
        ("", "\"\""),
    ] {
        assert_eq!(super::shell_quote(text), quoted);
    }
}

/// Points an existing junction at `target`, which `mklink` accepts only for a local folder.
fn retarget(link: &Path, target: &str) {
    let name = target.encode_utf16().collect::<Vec<_>>();
    let length = (name.len() * 2) as u16;
    let header = [0, length, length + 2, 0].map(u16::to_le_bytes).concat();
    let names = name
        .iter()
        .chain(&[0, 0])
        .flat_map(|unit| unit.to_le_bytes())
        .collect::<Vec<_>>();
    let data = [
        &IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes()[..],
        &((header.len() + names.len()) as u32).to_le_bytes(),
        &header,
        &names,
    ]
    .concat();
    let file = fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)
        .unwrap();
    // SAFETY: the data is passed with its size.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut 0,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(set, 0, "{target}: {}", std::io::Error::last_os_error());
}

#[test]
fn a_link_to_the_network_is_refused_unopened() {
    let (_temp, root) = root();
    let link = root.join("link");
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/file"), "").unwrap();
    link_folder(&root.join("target"), &link);
    let through = root.join("target/../link/file");
    assert_eq!(
        crate::canonical(&through).unwrap(),
        root.join("target").join("file")
    );

    retarget(&link, r"\??\UNC\192.0.2.1\share");
    let started = Instant::now();
    let error = crate::canonical(&link.join("file"))
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("local_path_required: "), "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));

    retarget(&link, &format!(r"\??\{}", link.display()));
    assert!(crate::canonical(&link.join("file")).is_err());

    let volume = std::process::Command::new("mountvol")
        .args([r"C:\", "/L"])
        .output()
        .unwrap();
    let volume = String::from_utf8(volume.stdout).unwrap();
    let volume = volume.trim().replacen(r"\\?\", r"\??\", 1);
    retarget(&link, &format!("{volume}Windows"));
    let error = crate::canonical(&link.join("System32")).unwrap_err();
    assert!(
        error.to_string().starts_with("local_path_required: "),
        "{error}"
    );
    retarget(&link, &volume);
    assert_eq!(
        crate::canonical(&link.join("Windows")).unwrap(),
        Path::new(r"C:\Windows")
    );
}
