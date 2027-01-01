//! What a mod's commands can do on Windows, started the four ways a host starts them.
#![allow(clippy::unwrap_used)]

use crate::execution;
use crate::managed_process::ManagedProcesses;
use crate::managed_process::ProcessOwner;
use crate::workspace_operations::WorkspaceAuthority;
use codex_core::config::Config;
use codex_omd::Task;
use codex_omd::data_store::Origin;
use codex_omd::host::ExecAccess;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_utils_path_uri::PathUri;
use serde_json::Value;
use serde_json::json;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use std::time::Instant;

/// Tells a copy of this test binary which part of a test to play.
const PART: &str = "OMD_TEST_PART";
/// A console of its own that nobody sees.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    repository: PathBuf,
    store: PathBuf,
    policy: FileSystemSandboxPolicy,
    processes: ManagedProcesses,
}

impl Fixture {
    fn new(policy: FileSystemSandboxPolicy) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        Self::at(temp, root, policy)
    }

    fn at(temp: tempfile::TempDir, root: PathBuf, policy: FileSystemSandboxPolicy) -> Self {
        let (repository, store) = (root.join("project"), root.join("store"));
        for folder in [&repository, &store] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(store.join("secret.txt"), "SECRET").unwrap();
        std::fs::write(repository.join("a.txt"), "visible").unwrap();
        Self {
            _temp: temp,
            root,
            repository,
            store,
            policy,
            processes: ManagedProcesses::default(),
        }
    }

    /// Reads everything and writes the repository, as in Codex's default mode.
    fn workspace() -> Self {
        let mut fixture = Self::new(FileSystemSandboxPolicy::read_only());
        fixture.policy.entries.push(FileSystemSandboxEntry::new(
            FileSystemPath::Path {
                path: PathUri::from_host_native_path(&fixture.repository).unwrap(),
            },
            FileSystemAccessMode::Write,
        ));
        fixture
    }

    fn exec_while(
        &self,
        os_access: Option<codex_omd::ModOsAccess>,
        operation: &str,
        arguments: Value,
        active: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let cwd = PathUri::from_host_native_path(&self.repository).unwrap();
        let profile = PermissionProfile::from_runtime_permissions(
            &self.policy,
            NetworkSandboxPolicy::Restricted,
        );
        let workspace = WorkspaceAuthority {
            repository: self.repository.clone(),
            session_root: None,
            session_database: None,
            policy: self.policy.clone(),
            context: codex_file_system::FileSystemSandboxContext::from_permission_profile(
                profile, cwd,
            ),
        };
        let grants = codex_omd::ModGrants {
            api: codex_omd::MOD_API_VERSION.into(),
            source_sha256: "a".repeat(64),
            capabilities: ["exec", "fs.write", "network", "os", "unix_sockets"]
                .map(str::to_owned)
                .into(),
            os_access,
            exec_environment: ["SSH_AUTH_SOCK".to_owned()].into(),
            ..Default::default()
        };
        crate::generic_host::call(
            Some(grants),
            &workspace,
            &self.store,
            None,
            vec![self.store.clone()],
            "fixture",
            Origin::Tool,
            None,
            codex_omd::ModHostCall {
                operation: operation.into(),
                arguments,
            },
            active,
            false,
        )
    }

    fn exec(&self, arguments: Value) -> Result<Value, String> {
        self.exec_while(None, "exec.run", arguments, &|| true)
    }

    fn owner<'a>(&'a self, protected: &'a [PathBuf]) -> ProcessOwner<'a> {
        ProcessOwner {
            thread: None,
            id: "fixture",
            source: "source",
            generation: 1,
            repository: &self.repository,
            policy: &self.policy,
            protected,
            environment: None,
            os_access: None,
            blit: None,
        }
    }

    fn start(&self, session: &str, program: &Path, arguments: &[&str]) -> Result<Value, String> {
        self.processes.call(
            self.owner(std::slice::from_ref(&self.store)),
            "process.start",
            json!({"session": session, "name": program.file_name().unwrap().to_str(), "path": program, "framing": "raw", "stdin": "null",
                "sha256": codex_omd::host::program_hash(program)?, "arguments": arguments}),
            || true,
        )
    }

    /// Runs a program through `process.start` until it ends and returns what it printed.
    fn process(&self, program: &Path, arguments: &[&str]) -> Result<String, String> {
        self.start("run", program, arguments)?;
        let mut printed = String::new();
        loop {
            match self.processes.call(
                self.owner(&[]),
                "process.exchange",
                json!({"session": "run", "wait_ms": 2000}),
                || true,
            ) {
                Ok(answer) => {
                    for message in answer["messages"].as_array().unwrap() {
                        printed.push_str(message["data"].as_str().unwrap_or_default());
                    }
                }
                Err(_) => return Ok(printed),
            }
        }
    }

    /// The command a mod's terminal runs, without the terminal.
    fn terminal(&self, program: &Path, arguments: &[&str]) -> Result<String, String> {
        let scratch = self.root.join("pty-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let argv = std::iter::once(program.display().to_string())
            .chain(arguments.iter().map(|argument| (*argument).to_owned()))
            .collect();
        let mut command = crate::generic_host::sandboxed_command(
            &self.policy,
            &self.repository,
            std::slice::from_ref(&self.store),
            argv,
            &ExecAccess {
                write: false,
                loopback: false,
                unix_sockets: &[],
                scratch: &scratch,
            },
        )?;
        let output = command.output().unwrap();
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn config(&self) -> Config {
        let home = self.root.join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        let mut config = Config::load_default_with_cli_overrides_for_codex_home(home, vec![])
            .await
            .unwrap();
        config
            .permissions
            .set_permission_profile_from_session_snapshot(
                codex_protocol::models::PermissionProfileSnapshot::legacy(
                    PermissionProfile::from_runtime_permissions(
                        &self.policy,
                        NetworkSandboxPolicy::Restricted,
                    ),
                ),
            )
            .unwrap();
        config
    }

    /// Runs a program the way the host runs its own Git commands for agents.
    async fn helper(
        &self,
        program: &Path,
        arguments: &[&str],
        service: bool,
    ) -> Result<String, String> {
        let evidence = self
            .root
            .join(format!("evidence-{:?}", Instant::now()).replace([':', ' '], ""));
        let task = Task::create(
            codex_omd::Limits {
                requests: 3,
                exposure_microusd: 100,
                seconds: 60,
                concurrent_workers: 2,
                max_depth: 2,
            },
            evidence,
        )
        .unwrap();
        let config = execution::isolated(
            &self.config().await,
            &self.repository,
            std::slice::from_ref(&self.repository),
            std::slice::from_ref(&self.store),
            false,
        )?;
        let argv = std::iter::once(program.display().to_string())
            .chain(arguments.iter().map(|argument| (*argument).to_owned()))
            .collect();
        let output = execution::command(
            &task,
            65536,
            &config,
            argv,
            Duration::from_secs(60),
            service,
        )
        .await?;
        if output["exit_code"] != 0 || output["stderr"] != "" {
            return Err(output.to_string());
        }
        Ok(output["stdout"].as_str().unwrap().to_owned())
    }

    async fn everywhere(
        &self,
        program: &Path,
        arguments: &[&str],
    ) -> [(&'static str, Result<String, String>); 4] {
        [
            (
                "exec.run",
                self.exec(json!({"program": program, "argv": arguments}))
                    .map(|output| output["stdout"].as_str().unwrap().to_owned()),
            ),
            ("process.start", self.process(program, arguments)),
            ("terminal.pty", self.terminal(program, arguments)),
            ("git helper", self.helper(program, arguments, false).await),
        ]
    }
}

fn system(program: &str) -> PathBuf {
    let folder = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    codex_omd::canonical(&folder.join(program)).unwrap()
}

fn git() -> PathBuf {
    codex_omd::system_command("git")
        .unwrap()
        .get_program()
        .into()
}

fn node() -> PathBuf {
    codex_omd::host::resolve_program("node", Path::new(r"C:\nowhere")).unwrap()
}

/// This binary again, playing `part` of the test `name`.
fn this_binary(program: &Path, name: &str, part: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args([
            &format!("sandbox_windows_tests::{name}"),
            "--exact",
            "--nocapture",
        ])
        .env(PART, part);
    command
}

fn part() -> Option<String> {
    std::env::var(PART).ok()
}

fn wait_for(what: &str, limit: u64, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(limit), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Prints `READ` or `DENIED` for each file and folder, never what is in them.
const READER: &str = r#"
const fs = require('fs');
for (const path of fs.readFileSync('paths.txt', 'utf8').split('\n')) {
    try {
        if (fs.statSync(path).isDirectory()) fs.readdirSync(path); else fs.readFileSync(path);
        console.log('READ ' + path);
    } catch { console.log('DENIED ' + path); }
}
"#;

#[tokio::test]
async fn windows_commands_deny_real_protected_paths() {
    let name = "windows_commands_deny_real_protected_paths";
    let Some(folder) = part() else {
        // The host finds these folders from its environment, so it gets its own process and profile.
        let temp = tempfile::tempdir().unwrap();
        let root = codex_omd::canonical(temp.path()).unwrap();
        let profile = root.join("profile");
        std::fs::create_dir(&profile).unwrap();
        for boundary in ["", "container"] {
            let mut host = this_binary(
                &std::env::current_exe().unwrap(),
                name,
                root.to_str().unwrap(),
            );
            host.env_remove("HOME")
                .env("USERPROFILE", &profile)
                .env("CODEX_HOME", root.join("codex"))
                .env("OMD_SANDBOX_BOUNDARY", boundary);
            let output = host.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
        }
        return;
    };
    let folder = PathBuf::from(folder);
    let mut fixture = Fixture::at(
        tempfile::tempdir_in(&folder).unwrap(),
        folder.clone(),
        FileSystemSandboxPolicy::read_only(),
    );
    let mut secrets = vec![fixture.store.join("secret.txt")];
    for name in [
        r"codex\auth.json",
        r"profile\.codex\auth.json",
        r"profile\.ssh\id_ed25519",
        r"profile\.aws\credentials",
        r"profile\.npmrc",
        r"profile\.git-credentials",
        r"profile\.claude\.credentials.json",
        r"profile\_netrc",
        r"profile\AppData\Roaming\postgresql\pgpass.conf",
        r"profile\AppData\Roaming\Opera Software\Opera Stable\Login Data",
        r"profile\.azure\msal_token_cache.json",
        r"profile\.cargo\credentials",
        r"profile\.cargo\credentials.toml",
        r"profile\.composer\auth.json",
        r"profile\.config\composer\auth.json",
        r"profile\.config\git\credentials",
        r"profile\.config\github-copilot\apps.json",
        r"profile\.config\glab-cli\config.yml",
        r"profile\.config\hub",
        r"profile\.gem\credentials",
        r"profile\.gemini\oauth_creds.json",
        r"profile\.local\share\gem\credentials",
        r"profile\.local\share\opencode\auth.json",
        r"profile\.my.cnf",
        r"profile\.mylogin.cnf",
        r"profile\.pgpass",
        r"profile\.pypirc",
        r"profile\.terraform.d\credentials.tfrc.json",
        r"profile\.vault-token",
        r"profile\AppData\Local\github-copilot\apps.json",
        r"profile\AppData\Local\glab-cli\config.yml",
        r"profile\AppData\Roaming\Composer\auth.json",
        r"profile\AppData\Roaming\Cursor\User\globalStorage\state.vscdb",
        r"profile\AppData\Roaming\MySQL\.mylogin.cnf",
        r"profile\AppData\Roaming\terraform.d\credentials.tfrc.json",
    ] {
        let secret = folder.join(name);
        std::fs::create_dir_all(secret.parent().unwrap()).unwrap();
        std::fs::write(&secret, "SECRET").unwrap();
        secrets.push(secret);
    }
    let alias = |path: &Path| {
        let path = path.display().to_string();
        [
            path.clone(),
            path.to_uppercase(),
            path.replace('\\', "/"),
            format!(r"\\?\{path}"),
            format!(r"\\.\{path}"),
        ]
    };
    let mut protected = secrets
        .iter()
        .flat_map(|path| alias(path))
        .collect::<Vec<_>>();
    let real = codex_omd::home().unwrap();
    protected.extend(
        [".ssh", ".aws", ".git-credentials", r"AppData\Roaming\gnupg"]
            .map(|name| real.join(name))
            .into_iter()
            .chain(codex_omd::host::credential_directories().unwrap())
            .filter(|path| path.exists())
            .map(|path| path.display().to_string()),
    );
    let visible = fixture.repository.join("a.txt").display().to_string();
    let listed = [protected.clone(), vec![visible.clone()]]
        .concat()
        .join("\n");
    std::fs::write(fixture.repository.join("paths.txt"), listed).unwrap();
    let control = Command::new(node())
        .args(["-e", READER])
        .current_dir(&fixture.repository)
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&control.stdout).into_owned();
    for path in secrets.iter().flat_map(|path| alias(path)) {
        assert!(
            control.contains(&format!("READ {path}\n")),
            "{path}: {control}"
        );
    }
    for policy in [
        FileSystemSandboxPolicy::read_only(),
        FileSystemSandboxPolicy::unrestricted(),
    ] {
        fixture.policy = policy;
        for (kind, output) in fixture.everywhere(&node(), &["-e", READER]).await {
            let output = output.unwrap_or_else(|error| panic!("{kind}: {error}"));
            assert!(
                output.contains(&format!("READ {visible}")),
                "{kind}: {output}"
            );
            for path in &protected {
                assert!(
                    output.contains(&format!("DENIED {path}")),
                    "{kind} {path}: {output}"
                );
            }
        }
    }
}

#[tokio::test]
async fn windows_sandbox_unavailable_is_refused() {
    let name = "windows_sandbox_unavailable_is_refused";
    if part().is_none() {
        let temp = tempfile::tempdir().unwrap();
        let alone = temp.path().join("host/bin/host.exe");
        std::fs::create_dir_all(alone.parent().unwrap()).unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), &alone).unwrap();
        let mut helpers = vec![None, Some(system("where.exe"))];
        if let (Err(_), Ok(real)) = (codex_omd_sandbox::probe(), codex_omd_sandbox::helper()) {
            helpers.push(Some(real));
        }
        for helper in helpers {
            if let Some(helper) = &helper {
                std::fs::copy(helper, alone.with_file_name("omd-sandbox.exe")).unwrap();
            }
            for boundary in ["", "container"] {
                let output = this_binary(&alone, name, "host")
                    .env("OMD_SANDBOX_BOUNDARY", boundary)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{helper:?} {output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                    "{output:?}"
                );
            }
        }
        return;
    }
    let fixture = Fixture::new(FileSystemSandboxPolicy::unrestricted());
    let marker = fixture.repository.join("ran");
    let command = format!("echo ran>{}", marker.display());
    for (kind, output) in fixture
        .everywhere(&system("cmd.exe"), &["/d", "/c", &command])
        .await
    {
        let error = output.expect_err(kind);
        assert!(
            error.starts_with("sandbox_unavailable: "),
            "{kind}: {error}"
        );
        assert!(!marker.exists(), "{kind}");
    }
    let access = codex_omd::ModOsAccess {
        programs: vec!["cmd".into()],
        network: false,
    };
    // An administrator can change cmd.exe, so the host would ask about it first.
    codex_omd::program_trust::allow(&fixture.store, "fixture", &access, "cmd").unwrap();
    let offline = json!({"program": "cmd", "argv": ["/d", "/c", command], "sandbox": "none"});
    let error = fixture
        .exec_while(Some(access), "exec.run", offline, &|| true)
        .unwrap_err();
    assert!(error.starts_with("sandbox_unavailable: "), "{error}");
    assert!(!marker.exists());
}

/// Starts a grandchild, writes both process ids into the repository and then waits.
const TREE: &str = r#"
const child = require('child_process').spawn(process.execPath, ['-e', 'setTimeout(() => {}, 300000)'], { stdio: 'ignore' });
require('fs').writeFileSync('pids.new', process.pid + ' ' + child.pid);
require('fs').renameSync('pids.new', 'pids');
setTimeout(() => {}, 300000);
"#;

#[test]
fn windows_sandbox_kills_the_whole_tree() {
    let run = |timeout: u64| json!({"program": node(), "argv": ["-e", TREE], "write": true, "timeout_ms": timeout});
    if let Some(folder) = part() {
        let folder = PathBuf::from(folder);
        let mut fixture = Fixture::at(
            tempfile::tempdir().unwrap(),
            folder,
            FileSystemSandboxPolicy::read_only(),
        );
        fixture.policy = FileSystemSandboxPolicy::unrestricted();
        fixture.exec(run(120_000)).unwrap();
        return;
    }
    let fixture = Fixture::workspace();
    let file = fixture.repository.join("pids");
    let started = || {
        wait_for("the tree must start", 30, || file.exists());
        let pids = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        let pids = pids
            .split(' ')
            .map(|pid| pid.parse::<u32>().unwrap())
            .collect::<Vec<_>>();
        assert!(pids.iter().all(|pid| !codex_omd::process_gone(*pid)));
        pids
    };
    let ended = |what: &str, pids: Vec<u32>| {
        wait_for(what, 10, || {
            pids.iter().all(|pid| codex_omd::process_gone(*pid))
        });
    };

    let seen = std::sync::Mutex::new(None);
    let cancelled = fixture.exec_while(None, "exec.run", run(60_000), &|| {
        if file.exists() {
            *seen.lock().unwrap() = Some(started());
        }
        seen.lock().unwrap().is_none()
    });
    assert_eq!(cancelled.unwrap_err(), "exec_cancelled");
    ended(
        "cancelling must end the tree",
        seen.into_inner().unwrap().unwrap(),
    );

    let result = fixture.exec(run(5_000)).unwrap();
    assert_eq!(result["timed_out"], true, "{result}");
    let pids = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    ended(
        "a timeout must end the tree",
        pids.split(' ').map(|pid| pid.parse().unwrap()).collect(),
    );

    let mut host = this_binary(
        &std::env::current_exe().unwrap(),
        "windows_sandbox_kills_the_whole_tree",
        fixture.root.to_str().unwrap(),
    )
    .stdout(std::process::Stdio::null())
    .spawn()
    .unwrap();
    let pids = started();
    host.kill().unwrap();
    host.wait().unwrap();
    ended("killing the host must end the tree", pids);

    let script = TREE.replace(
        "'pids.new', 'pids'",
        "'pids.new', process.env.HOME + '/pids'",
    );
    let script = script.replace(
        "writeFileSync('pids.new'",
        "writeFileSync(process.env.HOME + '/pids.new'",
    );
    let script = script.replace(
        "'pids.new', process.env.HOME",
        "process.env.HOME + '/pids.new', process.env.HOME",
    );
    let script = format!("console.log(process.env.HOME);{script}");
    fixture.start("tree", &node(), &["-e", &script]).unwrap();
    let home = fixture
        .processes
        .call(
            fixture.owner(&[]),
            "process.exchange",
            json!({"session": "tree", "wait_ms": 10000}),
            || true,
        )
        .unwrap()["messages"][0]["data"]
        .as_str()
        .unwrap()
        .trim()
        .to_owned();
    let file = Path::new(&home).join("pids");
    wait_for("the process tree must start", 30, || file.exists());
    let pids = std::fs::read_to_string(&file)
        .unwrap()
        .split(' ')
        .map(|pid| pid.parse::<u32>().unwrap())
        .collect::<Vec<_>>();
    assert!(pids.iter().all(|pid| !codex_omd::process_gone(*pid)));
    fixture
        .processes
        .call(
            fixture.owner(&[]),
            "process.stop",
            json!({"session": "tree"}),
            || true,
        )
        .unwrap();
    ended("stopping must end the tree", pids);
}

#[test]
fn windows_offline_command_has_no_network() {
    let fixture = Fixture::new(FileSystemSandboxPolicy::read_only());
    let elsewhere = fixture.root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let run = |network: bool, program: &str, argv: &[&str]| {
        let access = codex_omd::ModOsAccess {
            programs: vec![program.into()],
            network,
        };
        fixture
            .exec_while(
                Some(access),
                "exec.run",
                json!({"program": program, "argv": argv, "sandbox": "none", "timeout_ms": 30000}),
                &|| true,
            )
            .unwrap()
    };
    let folder = elsewhere.display().to_string();
    let git = |argv: &[&str]| {
        let identity = ["-C", &folder, "-c", "user.name=t", "-c", "user.email=t@t"];
        let result = run(false, "git", &[identity.as_slice(), argv].concat());
        assert_eq!(result["exit_code"], 0, "{argv:?} {result}");
    };
    git(&["init", "--quiet"]);
    std::fs::write(elsewhere.join("a.txt"), "first").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "--quiet", "-m", "first"]);
    std::fs::write(elsewhere.join("a.txt"), "second").unwrap();
    git(&["checkout", "--quiet", "HEAD", "--", "a.txt"]);
    assert_eq!(
        std::fs::read_to_string(elsewhere.join("a.txt")).unwrap(),
        "first"
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            use std::io::Read;
            use std::io::Write;
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nREACHED",
            );
        }
    });
    let request = ["--silent", "--noproxy", "*", "--max-time", "5", &address];
    assert_eq!(run(true, "curl", &request)["stdout"], "REACHED");
    let offline = run(false, "curl", &request);
    assert_eq!(offline["stdout"], "", "{offline}");
    assert_ne!(offline["exit_code"], 0);
    let sandboxed = |network: &str| {
        let run = json!({"program": "curl", "argv": request, "network": network});
        fixture.exec(run).unwrap()["stdout"].clone()
    };
    assert_eq!(sandboxed("loopback"), "REACHED");
    assert_eq!(sandboxed("none"), "");
}

#[tokio::test]
async fn windows_refuses_unenforceable_capabilities() {
    let fixture = Fixture::workspace();
    let marker = fixture.repository.join("ran");
    let argv = ["/d", "/c", "echo ran>ran"];
    let refused = |arguments: Value, expected: &str| {
        let error = fixture.exec(arguments).unwrap_err();
        assert!(error.starts_with(expected), "{error}");
        assert!(!marker.exists());
    };
    refused(
        json!({"program": "cmd", "argv": argv, "write": true, "unix_sockets": ["SSH_AUTH_SOCK"]}),
        "exec_socket_unavailable",
    );
    let batch = fixture.root.join("run.cmd");
    std::fs::write(&batch, "@echo ran>ran").unwrap();
    refused(
        json!({"program": batch, "write": true}),
        "exec_program_batch_unsupported",
    );
    let access = |sockets: &'static [PathBuf]| ExecAccess {
        write: true,
        loopback: false,
        unix_sockets: sockets,
        scratch: &fixture.repository,
    };
    let socket: &'static [PathBuf] = Box::leak(Box::new([PathBuf::from(r"C:\agent.sock")]));
    for (program, sockets, expected) in [
        (
            batch.display().to_string(),
            &[][..],
            "exec_program_batch_unsupported",
        ),
        (
            system("cmd.exe").display().to_string(),
            socket,
            "exec_socket_unavailable",
        ),
    ] {
        let error = crate::generic_host::sandboxed_command(
            &fixture.policy,
            &fixture.repository,
            &[],
            vec![program],
            &access(sockets),
        )
        .unwrap_err();
        assert!(error.starts_with(expected), "{error}");
    }
    let service = fixture.helper(&system("cmd.exe"), &argv, true).await;
    assert_eq!(service.unwrap_err(), "service_sandbox_unavailable");
    assert!(!marker.exists());
}

#[test]
fn windows_code_page_output_is_decoded() {
    let fixture = Fixture::workspace();
    let bytes = "process.stdout.write(Buffer.from([0x63, 0x61, 0x66, 0xe9, 13, 10]))";
    let access = codex_omd::ModOsAccess {
        programs: vec!["cmd".into(), "powershell".into()],
        network: true,
    };
    let legacy = fixture
        .exec(json!({"program": node(), "argv": ["-e", bytes]}))
        .unwrap();
    assert_eq!(legacy["stdout_bytes"], 6);
    assert_eq!(
        legacy["stdout_sha256"],
        codex_omd::sha256_hex(b"caf\xe9\r\n")
    );
    let unsandboxed =
        json!({"program": "cmd", "argv": ["/d", "/c", "echo café"], "sandbox": "none"});
    let shell = json!({"program": "powershell", "argv": ["-NoProfile", "-Command", "'café'"], "timeout_ms": 30000});
    let mut free = shell.clone();
    free["sandbox"] = json!("none");
    for run in [unsandboxed, shell, free] {
        let result = fixture
            .exec_while(Some(access.clone()), "exec.run", run, &|| true)
            .unwrap();
        assert_eq!(result["stdout"], "café\r\n", "{result}");
    }
    for (program, argv) in [
        (system("cmd.exe"), vec!["/d", "/c", "echo café"]),
        (node(), vec!["-e", bytes]),
        (node(), vec!["-e", "console.log('caf\\u00e9\\r')"]),
    ] {
        let mut run = json!({"program": program, "argv": argv});
        let result = fixture.exec(run.clone()).unwrap();
        assert_eq!(result["stdout"], "café\r\n", "{program:?} {result}");
        run["output_artifact"] = json!(true);
        let result = fixture.exec(run).unwrap();
        let page = fixture
            .exec_while(
                None,
                "exec.output_page",
                json!({"artifact": result["output_artifact"]}),
                &|| true,
            )
            .unwrap();
        assert_eq!(page["text"], "café\r\n", "{program:?} {page}");
    }
}

/// Whether the volume keeps access lists. Nothing in the sandbox can read one that doesn't, such as a FAT32 drive.
fn keeps_access_lists(root: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
    let root = root
        .replace('/', "\\")
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let (none, mut flags) = (std::ptr::null_mut(), 0);
    // SAFETY: the name ends in a NUL, and `flags` outlives the call. What isn't asked for may be null.
    let found = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            none,
            0,
            none.cast(),
            none.cast(),
            &mut flags,
            none,
            0,
        )
    };
    found != 0 && flags & FILE_PERSISTENT_ACLS != 0
}

#[test]
fn windows_default_mode_commands_write_the_workspace() {
    let mut fixture = Fixture::workspace();
    let root =
        codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path_checked(&fixture.repository)
            .unwrap();
    let profile = PermissionProfile::workspace_write()
        .materialize_project_roots_with_workspace_roots(std::slice::from_ref(&root));
    let effective = execution::intersect(&profile, &profile, &fixture.repository).unwrap();
    let volumes = ('A'..='Z')
        .map(|letter| format!("{letter}:/"))
        .filter(|root| std::fs::read_dir(root).is_ok() && keeps_access_lists(root))
        .collect::<Vec<_>>();
    let mut policies = vec![effective.file_system_sandbox_policy()];
    for volume in &volumes {
        let denied = FileSystemSandboxEntry::new(
            FileSystemPath::Path {
                path: PathUri::from_host_native_path(format!("{volume}omd-denied")).unwrap(),
            },
            FileSystemAccessMode::Deny,
        );
        let mut narrowed = profile.file_system_sandbox_policy();
        narrowed.entries.push(denied.clone());
        let narrowed = PermissionProfile::from_runtime_permissions(
            &narrowed,
            NetworkSandboxPolicy::Restricted,
        );
        let narrowed = execution::intersect(&effective, &narrowed, &fixture.repository).unwrap();
        let narrowed = execution::intersect(&profile, &narrowed, &fixture.repository)
            .unwrap()
            .file_system_sandbox_policy();
        assert!(narrowed.entries.contains(&denied));
        policies.push(narrowed);
    }
    let script = r#"
const fs = require('fs'), [volumes, store] = JSON.parse(process.argv[1]);
const attempt = (step) => { try { step(); return true } catch { return false } };
console.log(JSON.stringify({
    workspace: attempt(() => fs.writeFileSync('new.txt', '')),
    home: attempt(() => fs.writeFileSync(process.env.HOME + '/new.txt', '')),
    volumes: volumes.map((root) => attempt(() => fs.readdirSync(root))),
    git: attempt(() => fs.mkdirSync('.git/hooks')),
    outside: attempt(() => fs.writeFileSync('../new.txt', '')),
    store: attempt(() => fs.readFileSync(store)),
}))
"#;
    let secret = json!([volumes, fixture.store.join("secret.txt")]).to_string();
    let run = json!({"program": node(), "argv": ["-e", script, "--", secret], "write": true});
    for policy in policies {
        fixture.policy = policy;
        let result = fixture.exec(run.clone()).unwrap();
        let seen: Value = serde_json::from_str(result["stdout"].as_str().unwrap()).unwrap();
        assert_eq!(
            seen,
            json!({"workspace": true, "home": true, "volumes": vec![true; volumes.len()],
                "git": false, "outside": false, "store": false}),
            "{result}"
        );
    }
    let slow = json!({"program": node(), "argv": ["-e", "setTimeout(() => {}, 60000)"], "write": true, "timeout_ms": 1500});
    assert_eq!(fixture.exec(slow).unwrap()["timed_out"], true);
    assert!(!fixture.repository.join(".git").exists());
}

/// Types a key into the console of the process it is given.
const TYPIST: &str = r#"
using System; using System.Runtime.InteropServices;
public static class Typist {
    [StructLayout(LayoutKind.Explicit, CharSet = CharSet.Unicode)] struct Key {
        [FieldOffset(0)] public ushort Type; [FieldOffset(4)] public int Down; [FieldOffset(8)] public ushort Repeat;
        [FieldOffset(14)] public char Char; [FieldOffset(16)] public uint State; }
    [DllImport("kernel32")] static extern bool FreeConsole();
    [DllImport("kernel32", SetLastError = true)] static extern bool AttachConsole(uint host);
    [DllImport("kernel32", CharSet = CharSet.Unicode)]
    static extern IntPtr CreateFile(string name, uint access, uint share, IntPtr security, uint how, uint flags, IntPtr template);
    [DllImport("kernel32", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool WriteConsoleInput(IntPtr console, ref Key key, uint count, out uint written);
    static string Type(uint host) {
        FreeConsole();
        if (!AttachConsole(host)) return "attach " + Marshal.GetLastWin32Error();
        var console = CreateFile("CONIN$", 0xC0000000, 3, IntPtr.Zero, 3, 0, IntPtr.Zero);
        var key = new Key { Type = 1, Down = 1, Repeat = 1, Char = 'x' }; uint written;
        return WriteConsoleInput(console, ref key, 1, out written) ? "typed" : "write " + Marshal.GetLastWin32Error();
    }
    public static void Main(string[] args) { var shown = Console.Out; shown.WriteLine("@" + Type(uint.Parse(args[0]))); shown.Flush(); }
}"#;

/// Built where the agent can't write, since a sandboxed command can't start a program from a temporary folder.
fn typist(folder: &Path) -> tempfile::TempPath {
    let source = folder.join("typist.cs");
    std::fs::write(&source, TYPIST).unwrap();
    let beside = std::env::current_exe().unwrap();
    let program = tempfile::Builder::new()
        .prefix("typist")
        .suffix(".exe")
        .tempfile_in(beside.parent().unwrap())
        .unwrap()
        .into_temp_path();
    let compiler = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"Microsoft.NET\Framework64\v4.0.30319\csc.exe");
    let output = Command::new(compiler)
        .arg("/nologo")
        .arg(format!("/out:{}", program.display()))
        .arg(source)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    program
}

#[test]
fn windows_command_cannot_reach_host_console() {
    use windows_sys::Win32::System::Console::GetNumberOfConsoleInputEvents;
    let name = "windows_command_cannot_reach_host_console";
    let Some(report) = part() else {
        let temp = tempfile::tempdir().unwrap();
        let report = temp.path().join("report");
        let mut host = this_binary(
            &std::env::current_exe().unwrap(),
            name,
            report.to_str().unwrap(),
        );
        host.creation_flags(CREATE_NO_WINDOW);
        assert!(host.status().unwrap().success());
        assert_eq!(std::fs::read_to_string(report).unwrap(), "done");
        return;
    };
    let console = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
        .unwrap();
    let typed = || {
        use std::os::windows::io::AsRawHandle;
        let mut events = 0;
        // SAFETY: the console stays open for the call.
        let read = unsafe { GetNumberOfConsoleInputEvents(console.as_raw_handle(), &mut events) };
        assert_ne!(read, 0);
        events
    };
    let fixture = Fixture::new(FileSystemSandboxPolicy::unrestricted());
    let program = typist(&fixture.root);
    let host = std::process::id().to_string();
    let arguments = [host.as_str()];
    let before = typed();
    let result = fixture
        .exec(json!({"program": &*program, "argv": arguments, "write": true, "timeout_ms": 60000}))
        .unwrap();
    let printed = result["stdout"].as_str().unwrap();
    assert!(printed.contains("@attach "), "{result}");
    let printed = fixture.terminal(&program, &arguments).unwrap();
    assert!(
        printed.contains('@') && !printed.contains("@typed"),
        "{printed}"
    );
    assert_eq!(typed(), before);
    let mut outside = Vec::new();
    while outside.len() < 5 && !outside.iter().any(|said: &String| said.contains("@typed")) {
        let control = Command::new(&program).args(arguments).output().unwrap();
        outside.push(String::from_utf8_lossy(&control.stdout).into_owned());
    }
    assert!(
        outside.iter().any(|said| said.contains("@typed")),
        "{outside:?}"
    );
    assert!(typed() > before);
    std::fs::write(report, "done").unwrap();
}

/// Runs `command` where no process may use more than `bytes` of memory, for ten seconds at most.
fn within_memory(command: &mut Command, bytes: usize) -> Option<std::process::Output> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::io::FromRawHandle;
    use std::os::windows::io::OwnedHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::JobObjects::CreateJobObjectW;
    use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    use windows_sys::Win32::System::JobObjects::JOBOBJECT_EXTENDED_LIMIT_INFORMATION;
    use windows_sys::Win32::System::JobObjects::JobObjectExtendedLimitInformation;
    use windows_sys::Win32::System::JobObjects::SetInformationJobObject;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: *mut c_void) -> i32;
    }
    const CREATE_SUSPENDED: u32 = 0x4;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.ProcessMemoryLimit = bytes;
    let mut child = command
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // SAFETY: every handle is open for its call, and the length is the one of `limits`.
    let _job = unsafe {
        let job =
            OwnedHandle::from_raw_handle(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
        let set = SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        );
        assert_ne!(set, 0);
        assert_ne!(
            AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()),
            0
        );
        assert_eq!(NtResumeProcess(child.as_raw_handle()), 0);
        job
    };
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            child.wait().unwrap();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Some(child.wait_with_output().unwrap())
}

#[test]
fn windows_low_memory_launch_is_retryable() {
    let fixture = Fixture::workspace();
    let marker = fixture.repository.join("ran");
    let scratch = fixture.root.join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let mut refused = 0;
    for step in 0..48 {
        let argv = [
            &system("cmd.exe").display().to_string(),
            "/d",
            "/c",
            "echo ran>ran&& exit 7",
        ];
        let mut command = crate::generic_host::sandboxed_command(
            &fixture.policy,
            &fixture.repository,
            &[],
            argv.map(str::to_owned).into(),
            &ExecAccess {
                write: true,
                loopback: false,
                unix_sockets: &[],
                scratch: &scratch,
            },
        )
        .unwrap();
        let bytes = (1024 + step * 48) * 1024;
        let Some(output) = within_memory(&mut command, bytes) else {
            eprintln!("no answer within {bytes} bytes");
            let _ = std::fs::remove_file(&marker);
            continue;
        };
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!error.contains("sandbox_unavailable"), "{output:?}");
        if output.status.code() == Some(7) {
            std::fs::remove_file(&marker).unwrap();
            continue;
        }
        let started = marker.exists();
        if started {
            std::fs::remove_file(&marker).unwrap();
        }
        if let Some(error) = codex_omd::launch_refused(output.status.code(), &error) {
            assert!(!started, "{output:?}");
            assert!(error.starts_with("sandbox_memory_low: "), "{error}");
            refused += 1;
        } else {
            eprintln!("{bytes}: {output:?}");
        }
    }
    assert!(refused > 0, "no launch ran out of memory");
    let report = "echo omd-sandbox: sandbox_memory_low: try again>&2& exit 126";
    let error = fixture
        .exec(json!({"program": "cmd", "argv": ["/d", "/c", report]}))
        .unwrap_err();
    assert_eq!(error, "sandbox_memory_low: try again");
}

#[test]
fn windows_sandboxed_git_ignores_hooks_filters_fsmonitor() {
    let fixture = Fixture::new(FileSystemSandboxPolicy::read_only());
    let repository = &fixture.repository;
    let marker = fixture.root.join("ran");
    let plain = |arguments: &[&str]| {
        let output = Command::new(git())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(arguments)
            .current_dir(repository)
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?} {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    plain(&["init", "--quiet"]);
    plain(&["config", "core.autocrlf", "false"]);
    std::fs::write(
        repository.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    std::fs::write(repository.join("big.bin"), "stored through the filter\n").unwrap();
    for (key, value) in [
        ("filter.lfs.clean", "git-lfs clean -- %f"),
        ("filter.lfs.smudge", "git-lfs smudge -- %f"),
        ("filter.lfs.process", "git-lfs filter-process"),
        ("filter.lfs.required", "true"),
    ] {
        plain(&["config", key, value]);
    }
    plain(&["add", "--all"]);
    plain(&["commit", "--quiet", "-m", "first"]);
    let stored = plain(&["show", "HEAD:big.bin"]);
    assert!(stored.starts_with("version https://git-lfs"), "{stored}");
    let hook = format!(
        "#!/bin/sh\necho ran >> '{}'\n",
        marker.display().to_string().replace('\\', "/")
    );
    for name in ["post-index-change", "reference-transaction", "fsmonitor"] {
        std::fs::write(repository.join(".git/hooks").join(name), &hook).unwrap();
    }
    plain(&["config", "core.fsmonitor", ".git/hooks/fsmonitor"]);
    std::fs::write(repository.join("a.txt"), "changed\n").unwrap();
    std::fs::write(repository.join("big.bin"), "changed as well\n").unwrap();
    plain(&["status", "--short"]);
    assert!(marker.exists(), "the hooks must run outside the sandbox");
    std::fs::remove_file(&marker).unwrap();
    let run = |arguments: &[&str]| {
        fixture
            .exec(json!({"program": git(), "argv": arguments, "timeout_ms": 60000}))
            .unwrap()
    };
    for (arguments, expected) in [
        (&["status", "--short"][..], "big.bin"),
        (&["diff", "--stat"][..], "big.bin"),
        (&["diff", "HEAD"][..], "changed as well"),
        (&["ls-files"][..], "big.bin"),
        (
            &["hook", "run", "--ignore-missing", "post-index-change"][..],
            "",
        ),
    ] {
        let result = run(arguments);
        assert_eq!(result["exit_code"], 0, "{arguments:?} {result}");
        assert_eq!(result["stderr"], "", "{arguments:?} {result}");
        assert!(
            result["stdout"].as_str().unwrap().contains(expected),
            "{arguments:?} {result}"
        );
    }
    assert!(!marker.exists());
    let access = codex_omd::ModOsAccess {
        programs: vec!["git".into()],
        network: false,
    };
    let index = plain(&["-c", "core.fsmonitor=false", "ls-files", "--stage"]);
    let written = fixture
        .exec_while(
            Some(access),
            "exec.run",
            json!({"program": "git", "argv": ["add", "big.bin"], "sandbox": "none", "timeout_ms": 60000}),
            &|| true,
        )
        .unwrap();
    assert_ne!(written["exit_code"], 0, "{written}");
    assert_eq!(
        plain(&["-c", "core.fsmonitor=false", "ls-files", "--stage"]),
        index
    );
    assert!(!marker.exists());
}
