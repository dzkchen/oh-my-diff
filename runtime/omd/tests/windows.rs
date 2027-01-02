#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use codex_omd::File;
use codex_omd::ModInstallRequest;
use codex_omd::ModOsAccess;
use codex_omd::ModPackageSource;
use codex_omd::ModPackageTrust;
use codex_omd::ModStore;
use codex_omd::Snapshot;
use codex_omd::data_store::Origin;
use codex_omd::host::Authority;
use codex_omd::host::Caller;
use codex_omd::host::ExecAccess;
use codex_omd::host::Host;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use tempfile::TempDir;

#[path = "support/files.rs"]
mod files;

/// Whether a package with these manifest fields is valid.
fn inspected(package: &Path, fields: Value) -> std::io::Result<Value> {
    let mut manifest = json!({"schema": 1, "id": "fixture", "version": "1.0.0",
        "api": codex_omd::MOD_API_VERSION, "state_version": 1, "capabilities": ["commands"]});
    for (name, value) in fields.as_object().unwrap() {
        manifest[name] = value.clone();
    }
    std::fs::create_dir_all(package).unwrap();
    std::fs::write(package.join("mod.json"), manifest.to_string()).unwrap();
    std::fs::write(package.join("index.ts"), "export default () => {}\n").unwrap();
    ModStore::inspect_package(package)
}

struct Open(PathBuf);

impl Authority for Open {
    fn repository(&self) -> &Path {
        &self.0
    }

    fn readable(&self, path: &Path) -> bool {
        !path.starts_with(self.0.join(".codex")) && !path.starts_with(self.0.join("store"))
    }

    fn writable(&self, path: &Path) -> bool {
        self.readable(path)
    }

    fn command(&self, argv: Vec<String>, _access: &ExecAccess<'_>) -> Result<Command, String> {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        Ok(command)
    }
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    repository: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        let repository = root.join("repository with spaces");
        for folder in [".git", ".codex", "store of mods", "sub folder"] {
            std::fs::create_dir_all(repository.join(folder)).unwrap();
            std::fs::write(repository.join(folder).join("config"), "private\n").unwrap();
        }
        std::fs::rename(repository.join("store of mods"), repository.join("store")).unwrap();
        std::fs::write(repository.join("README.md"), "readme\n").unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        Self {
            _temp: temp,
            root,
            repository,
        }
    }

    fn call(&self, operation: &str, arguments: Value) -> Result<Value, String> {
        self.call_with(operation, arguments, None, &[])
    }

    fn call_with(
        &self,
        operation: &str,
        arguments: Value,
        os_access: Option<&ModOsAccess>,
        environment: &[String],
    ) -> Result<Value, String> {
        self.call_from(operation, arguments, os_access, None, environment)
    }

    fn call_from(
        &self,
        operation: &str,
        arguments: Value,
        os_access: Option<&ModOsAccess>,
        fs_access: Option<&codex_omd::ModFsAccess>,
        environment: &[String],
    ) -> Result<Value, String> {
        let capabilities = ["fs.read", "fs.write", "exec", "os"].map(str::to_owned);
        let authority = Open(self.repository.clone());
        Host {
            authority: &authority,
            data_root: &self.root.join("data"),
            environment: None,
            active: &|| true,
            record_changes: false,
        }
        .call(
            &Caller {
                id: "fixture",
                source_sha256: "0000000000000000000000000000000000000000000000000000000000000000",
                capabilities: &capabilities,
                exec_environment: environment,
                os_access,
                fs_access,
                origin: Origin::Tool,
                thread: Some("thread-1"),
            },
            operation,
            arguments,
        )
    }

    fn write(&self, name: &str) -> Result<Value, String> {
        self.call(
            "workspace.transaction",
            json!({"expected": {name: null}, "writes": {name: "planted\n"}}),
        )
    }

    /// Every way a mod can reach `name`; each must be refused.
    fn assert_unreachable(&self, name: &str) {
        for operation in ["workspace.read", "workspace.stat"] {
            let arguments = match operation {
                "workspace.stat" => json!({"paths": [name], "hash": true}),
                _ => json!({"paths": [name]}),
            };
            let result = self.call(operation, arguments);
            assert!(result.is_err(), "{operation} {name}: {result:?}");
        }
        for listed in [Path::new(name), Path::new(name).parent().unwrap()] {
            let listed = listed.to_str().unwrap();
            if !listed.is_empty() {
                let result = self.call("workspace.list", json!({"path": listed}));
                assert!(result.is_err(), "list {listed}: {result:?}");
            }
        }
        let hash = codex_omd::sha256_hex("private\n");
        for arguments in [
            json!({"expected": {name: null}, "writes": {name: "planted\n"}}),
            json!({"expected": {name: hash}, "writes": {name: "planted\n"}}),
            json!({"expected": {name: hash}, "deletes": [name]}),
        ] {
            let result = self.call("workspace.transaction", arguments);
            assert!(result.is_err(), "transaction {name}: {result:?}");
        }
        assert!(
            self.call("workspace.backup", json!({"expected": {name: hash}}))
                .is_err(),
            "backup {name}"
        );
    }

    fn assert_untouched(&self) {
        for folder in [".git", ".codex", "store"] {
            let folder = self.repository.join(folder);
            assert_eq!(
                std::fs::read_to_string(folder.join("config")).unwrap(),
                "private\n"
            );
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        }
    }
}

/// The 8.3 name of an entry, as `dir /x` prints it.
fn short_name(folder: &Path, name: &str) -> Option<String> {
    let output = Command::new("cmd")
        .args(["/d", "/c", "dir", "/x", "/a"])
        .arg(folder)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| line.ends_with(&format!(" {name}")))?
        .split_whitespace()
        .find(|word| word.contains('~'))
        .map(str::to_owned)
}

#[test]
fn name_aliases_never_reach_protected_folders() {
    let fixture = Fixture::new();
    let git = short_name(&fixture.repository, ".git").expect("this volume makes 8.3 names");
    let codex = short_name(&fixture.repository, ".codex").unwrap();
    for name in [
        format!("{git}/config"),
        format!("{git}/hooks"),
        format!("{codex}/config"),
        format!("{}/config", codex.to_lowercase()),
    ] {
        fixture.assert_unreachable(&name);
    }
    for name in [
        ".git/config",
        ".GIT/config",
        ".git./config",
        ".git /config",
        ".git../config",
        ".git::$INDEX_ALLOCATION/config",
        ".git:$I30:$INDEX_ALLOCATION/config",
        ".Codex/config",
        ".codex./config",
        ".codex /config",
        ".codex::$INDEX_ALLOCATION/config",
        ".codex/config::$DATA",
        "STORE/config",
        "store./config",
        "store /config",
        "store::$INDEX_ALLOCATION/config",
        "sub folder\\..\\.git\\config",
        "sub folder/../.git/config",
        "sub folder/..\\.git/config",
        "C:config",
        "C:/Windows/win.ini",
        "\\\\?\\C:\\Windows\\win.ini",
        "//localhost/C$/Windows/win.ini",
    ] {
        fixture.assert_unreachable(name);
    }
    for name in [
        "README.md::$DATA",
        "README.md:stream",
        "README.md.",
        "README.md ",
        "CON",
        "nul",
        "NUL.txt",
        "aux.log",
        "COM1",
        "com¹.txt",
        "LPT9",
        "sub folder/CONIN$",
        "sub folder/nul",
        "what?",
        "a*b",
        "tab\tname",
        "./README.md",
    ] {
        assert!(fixture.write(name).is_err(), "write {name}");
        assert!(
            fixture
                .call("workspace.read", json!({"paths": [name]}))
                .is_err(),
            "read {name}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(fixture.repository.join("README.md")).unwrap(),
        "readme\n"
    );
    fixture.assert_untouched();

    let long = short_name(&fixture.repository, "sub folder").unwrap();
    assert!(
        fixture
            .call(
                "workspace.read",
                json!({"paths": [format!("{long}/config")]})
            )
            .is_err(),
        "an ordinary file has one name too"
    );
    for name in [
        "sub folder/new file.txt",
        "GIT~9",
        "console.log",
        "nulls",
        "COM10",
        "a.b.c",
    ] {
        fixture
            .write(name)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[test]
fn junctions_are_never_followed() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("config"), "private\n").unwrap();
    let top = fixture.repository.join("linked");
    files::link_folder(&outside, &top);
    files::link_folder(&outside, &fixture.repository.join("sub folder/deep"));
    files::link_folder(
        &fixture.repository.join(".git"),
        &fixture.repository.join("history"),
    );
    for name in ["linked/config", "sub folder/deep/config", "history/config"] {
        fixture.assert_unreachable(name);
        let planted = name.replace("config", "planted");
        assert!(fixture.write(&planted).is_err(), "{planted}");
    }
    for name in ["linked", "linked/missing"] {
        let result = fixture.call("workspace.stat", json!({"paths": [name]}));
        assert!(result.is_err(), "{name}: {result:?}");
    }
    let listed = fixture
        .call(
            "workspace.list",
            json!({"recursive": true, "include_ignored": true}),
        )
        .unwrap()
        .to_string();
    assert!(
        !listed.contains("linked/config") && !listed.contains("deep/config"),
        "{listed}"
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    fixture.assert_untouched();
}

#[test]
fn environment_names_ignore_case() {
    for name in [
        "PATH",
        "Path",
        "path",
        "PathExt",
        "comspec",
        "SystemRoot",
        "windir",
        "UserProfile",
        "Temp",
        "home",
        "Git_Config_Global",
        "git_config_count",
        "Node_Options",
        "node_options",
        "cor_profiler",
        "ProgramFiles(x86)",
        "__compat_layer",
        "PSModulePath",
    ] {
        assert!(codex_omd::host::reserved_exec_name(name), "{name}");
        let result =
            codex_omd::host::validate_environment_set(&json!({"name": name, "value": "x"}));
        assert!(result.is_err(), "{name}: {result:?}");
    }
    for name in ["PATHS", "FIXTURE_VALUE", "SYSTEMROOTS"] {
        assert!(!codex_omd::host::reserved_exec_name(name), "{name}");
    }
    let fixture = Fixture::new();
    let error = fixture
        .call(
            "exec.run",
            json!({"program": "cmd", "env": {"Path": r"C:\planted"}}),
        )
        .unwrap_err();
    assert_eq!(error, "exec_arguments_invalid");
}

#[test]
fn batch_programs_are_refused() {
    let fixture = Fixture::new();
    let tools = fixture.root.join("tools");
    std::fs::create_dir(&tools).unwrap();
    let marker = fixture.root.join("ran");
    for name in ["tool.cmd", "tool.bat", "Tool two.CMD"] {
        std::fs::write(
            tools.join(name),
            format!("@echo ran > \"{}\"\r\n", marker.display()),
        )
        .unwrap();
    }
    let short = short_name(&tools, "Tool two.CMD").unwrap();
    // SAFETY: every test has its own process, and this one starts no thread.
    unsafe {
        let path = std::env::var_os("PATH").unwrap();
        let folders = std::iter::once(tools.clone()).chain(std::env::split_paths(&path));
        std::env::set_var("PATH", std::env::join_paths(folders).unwrap());
    }
    let access = ModOsAccess {
        programs: vec!["*".to_owned()],
        network: true,
    };
    let at = |name: &str| tools.join(name).display().to_string();
    for program in [
        "tool".to_owned(),
        "tool.cmd".to_owned(),
        "TOOL.BAT".to_owned(),
        "Tool two.CMD".to_owned(),
        at("tool.cmd"),
        at("tool.bat"),
        at("TOOL.Cmd"),
        at("tool.cmd."),
        at("tool.cmd "),
        at("tool.cmd::$DATA"),
        at(&short),
        at("tool.cmd").replace('\\', "/"),
        format!(r"\\?\{}", at("tool.cmd")),
    ] {
        for sandbox in [
            json!({"program": program, "sandbox": "none"}),
            json!({"program": program}),
        ] {
            let error = fixture
                .call_with("exec.run", sandbox, Some(&access), &[])
                .unwrap_err();
            let named = error.starts_with("exec_program_batch_unsupported: ")
                && error.contains("run the program it starts");
            assert!(
                named || error == "exec_program_unavailable",
                "{program}: {error}"
            );
        }
    }
    for program in [
        "tool".to_owned(),
        at("tool.cmd"),
        at("tool.bat"),
        at(&short),
    ] {
        let error = codex_omd::host::unrestricted_program(&access, &program, &fixture.repository)
            .unwrap_err();
        assert!(
            error.starts_with("exec_program_batch_unsupported: "),
            "{program}: {error}"
        );
    }
    assert!(!marker.exists());
}

#[test]
fn stored_names_use_forward_slashes() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.repository.join("src/deep")).unwrap();
    std::fs::write(fixture.repository.join("src/deep/lib.rs"), "one\n").unwrap();
    let listed = fixture
        .call("workspace.list", json!({"path": "src", "recursive": true}))
        .unwrap();
    let names = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["src/deep", "src/deep/lib.rs"]);

    let package = fixture.root.join("package");
    std::fs::create_dir_all(package.join("lib/deep")).unwrap();
    std::fs::write(package.join("lib/deep/data.json"), "{}\n").unwrap();
    inspected(&package, json!({"assets": ["lib/deep/data.json"]})).unwrap();
    for asset in [
        "lib\\deep\\data.json",
        "lib/deep/data.json::$DATA",
        "lib/nul",
        "lib./deep/data.json",
    ] {
        assert!(
            inspected(&package, json!({"assets": [asset]})).is_err(),
            "{asset}"
        );
    }
}

#[test]
fn posix_program_names_never_match_on_windows() {
    let fixture = Fixture::new();
    let manifest = |programs: Value| {
        inspected(
            &fixture.root.join("package"),
            json!({"capabilities": ["commands", "exec", "os"],
                "os_access": {"programs": programs, "network": false}}),
        )
    };
    let listed = ["/usr/bin/trash", "/bin/echo", "/usr/bin/open", "gio"];
    manifest(json!(listed)).unwrap();
    manifest(json!([r"C:\Windows\System32\where.exe"])).unwrap();
    for name in ["/usr/../bin/x", "bin/echo", r"bin\echo"] {
        assert!(manifest(json!([name])).is_err(), "{name}");
    }
    let access = ModOsAccess {
        programs: listed.map(str::to_owned).to_vec(),
        network: true,
    };
    for name in [
        "/usr/bin/trash",
        "/bin/echo",
        r"C:\bin\echo",
        r"C:\Windows\System32\where.exe",
        "where",
    ] {
        let error =
            codex_omd::host::unrestricted_program(&access, name, &fixture.repository).unwrap_err();
        assert!(
            error == "exec_program_unavailable" || error == format!("os_access_denied: {name}"),
            "{name}: {error}"
        );
    }
}

#[test]
fn snapshots_never_follow_links() {
    let temp = tempfile::tempdir().unwrap();
    let root = codex_omd::canonical(temp.path()).unwrap();
    let source = root.join("source");
    let outside = root.join("outside");
    for (folder, text) in [
        (source.join("folder"), "inside"),
        (outside.clone(), "outside"),
    ] {
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("file"), text).unwrap();
    }
    std::fs::hard_link(source.join("folder/file"), source.join("hard")).unwrap();
    files::link_folder(&outside, &source.join("link"));
    let capture = |name: &str| Snapshot::capture(&source, &BTreeSet::from([name.into()]), 4096);
    for name in ["hard", "folder/file", "link/file"] {
        assert!(capture(name).is_err(), "{name}");
    }
    std::fs::remove_file(source.join("hard")).unwrap();

    let spare = root.join("spare");
    files::link_folder(&outside, &spare);
    let swap = |folder: &Path, aside: &Path| {
        if std::fs::rename(folder, aside).is_ok() {
            if std::fs::rename(&spare, folder).is_ok() {
                std::thread::yield_now();
                while std::fs::rename(folder, &spare).is_err() {
                    std::thread::yield_now();
                }
            }
            while !folder.exists() && std::fs::rename(aside, folder).is_err() {
                std::thread::yield_now();
            }
        }
    };
    let stop = AtomicBool::new(false);
    let (mut good, mut refused) = (0, 0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Acquire) {
                swap(&source.join("folder"), &source.join("aside"));
            }
        });
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) {
            match capture("folder/file") {
                Ok(captured) => {
                    for file in captured.files.values() {
                        assert_eq!(file.bytes, b"inside");
                        good += 1;
                    }
                }
                Err(_) => refused += 1,
            }
        }
        stop.store(true, Ordering::Release);
    });
    assert!(good > 0 && refused > 0, "{good} {refused}");

    let input = Snapshot {
        files: (0..40)
            .map(|index| {
                let file = File {
                    bytes: vec![b'x'; 4096],
                    executable: false,
                    symlink: false,
                };
                (format!("folder/planted{index}"), file)
            })
            .collect(),
    };
    for round in 0..10 {
        let made = root.join(format!("made{round}"));
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| input.write_new(&made, 1 << 20));
            while !writer.is_finished() {
                swap(&made.join("folder"), &made.join("aside"));
            }
            let _ = writer.join().unwrap();
        });
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    }
}

#[test]
fn a_file_has_one_spelling_and_none_through_the_network() {
    let fixture = Fixture::new();
    let long = fixture.repository.join(["long folder name"; 18].join("\\"));
    let aux = PathBuf::from(format!(r"\\?\{}\aux", fixture.repository.display()));
    let dotted = PathBuf::from(format!(r"\\?\{}\dot.", fixture.repository.display()));
    for folder in [&long, &aux, &dotted] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::copy(r"C:\Windows\System32\where.exe", folder.join("tool.exe")).unwrap();
    }
    std::fs::copy(
        r"C:\Windows\System32\where.exe",
        fixture.repository.join("tool.exe"),
    )
    .unwrap();
    let access = ModOsAccess {
        programs: vec!["*".to_owned()],
        network: true,
    };
    let reachable = |program: &Path| {
        let name = program.to_str().unwrap();
        codex_omd::host::resolve_program(name, &fixture.repository).is_some()
            || codex_omd::host::unrestricted_program(&access, name, &fixture.repository).is_ok()
    };

    let program = long.join("tool.exe");
    assert!(program.as_os_str().len() > 260);
    for spelling in [
        program.clone(),
        PathBuf::from(format!(r"\\?\{}", program.display())),
        PathBuf::from(program.to_str().unwrap().to_uppercase()),
    ] {
        assert_eq!(codex_omd::canonical(&spelling).unwrap(), program);
        assert!(!reachable(&spelling), "{}", spelling.display());
    }
    for folder in [&aux, &dotted] {
        let program = folder.join("tool.exe");
        assert!(program.is_file());
        match codex_omd::canonical(&program) {
            Ok(plain) => assert_eq!(plain, fixture.repository.join("aux").join("tool.exe")),
            Err(error) => assert!(
                error.to_string().starts_with("path_alias_refused: "),
                "{error}"
            ),
        }
        assert!(!reachable(&program), "{}", program.display());
    }
    assert!(codex_omd::canonical(&dotted).is_err());

    let (drive, rest) = fixture.repository.to_str().unwrap().split_at(1);
    let share = format!(r"localhost\{drive}${}\tool.exe", &rest[1..]);
    for program in [
        format!(r"\\{share}"),
        format!("//{}", share.replace('\\', "/")),
        format!(r"\\?\UNC\{share}"),
        format!(r"\\.\UNC\{share}"),
        format!(r"\\.\{drive}{rest}\tool.exe"),
        format!(r"\\?\GLOBALROOT\??\{drive}{rest}\tool.exe"),
        r"\\192.0.2.1\share\tool.exe".to_owned(),
    ] {
        let started = Instant::now();
        let error = codex_omd::canonical(Path::new(&program))
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("local_path_required: "),
            "{program}: {error}"
        );
        assert!(!reachable(Path::new(&program)), "{program}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{program} was looked up"
        );
    }

    for root in [
        format!(r"\\?\{}", fixture.root.display()),
        format!(r"\\?\UNC\localhost\{drive}${}", &rest[1..]),
        format!(r"\\localhost\{drive}${}", &rest[1..]),
    ] {
        let access = serde_json::from_value(json!({"roots": [{"path": root}]})).unwrap();
        let error = fixture
            .call_from(
                "workspace.read",
                json!({"root": root, "paths": ["README.md"]}),
                None,
                Some(&access),
                &[],
            )
            .unwrap_err();
        assert!(error.starts_with("fs_root_not_canonical: "), "{error}");
    }
}

#[test]
fn packages_are_never_looked_up_through_the_network() {
    let fixture = Fixture::new();
    let store = ModStore::create(fixture.root.join("packages")).unwrap();
    for share in [r"\\192.0.2.1\share", "//192.0.2.1/share"] {
        let started = Instant::now();
        let index = Path::new(share).join("index.json");
        let error = store.package_index_entries(&index, "", 0, 10).unwrap_err();
        assert!(
            error.to_string().starts_with("local_path_required: "),
            "{error}"
        );
        let request = ModInstallRequest {
            action: None,
            source: ModPackageSource::Repository {
                repository: share.to_owned(),
                revision: "main".to_owned(),
                subdirectory: String::new(),
            },
            index: None,
            scope: "user".to_owned(),
            offline: false,
            trust: ModPackageTrust::default(),
            settings: BTreeMap::new(),
        };
        let error = store.package_plan(request).unwrap_err();
        assert_eq!(error.to_string(), "remote_repository_requires_https");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{share} was looked up"
        );
    }
}
