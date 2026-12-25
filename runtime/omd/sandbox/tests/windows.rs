#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(windows)]

use codex_omd_sandbox::Network;
use codex_omd_sandbox::Policy;
use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::net::TcpStream;
use std::net::ToSocketAddrs;
use std::net::UdpSocket;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::time::Duration;

const STEPS: &str = "PROBE_STEPS";

/// This binary is also the program that runs in the sandbox: it tries each step it is given and reports how it went.
#[test]
fn probe() {
    let Ok(steps) = std::env::var(STEPS) else {
        return;
    };
    for step in steps.lines() {
        let (kind, value) = step.split_once(' ').unwrap();
        let result = match kind {
            "read" => std::fs::read(value).map(|_| ()),
            "list" => std::fs::read_dir(value).map(|_| ()),
            "write" => std::fs::write(value, "changed"),
            "folder" => std::fs::create_dir_all(value),
            "delete" => std::fs::remove_file(value),
            "remove" => std::fs::remove_dir(value),
            "wait" => {
                while !Path::new(value).exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(())
            }
            "move" => {
                let (from, to) = value.split_once(" to ").unwrap();
                std::fs::rename(from, to)
            }
            "hardlink" => {
                let (from, to) = value.split_once(" to ").unwrap();
                std::fs::hard_link(from, to).and_then(|()| std::fs::read(to).map(|_| ()))
            }
            "junction" => {
                let (from, to) = value.split_once(" to ").unwrap();
                let made = Command::new("cmd")
                    .args(["/d", "/c", "mklink", "/J", to, from])
                    .output();
                made.and_then(|_| std::fs::read(Path::new(to).join("secret.txt")).map(|_| ()))
            }
            "tcp" => TcpStream::connect_timeout(&value.parse().unwrap(), Duration::from_secs(2))
                .map(|_| ()),
            "udp" => ask(value.parse().unwrap()),
            "resolve" => (value, 443).to_socket_addrs().map(|_| ()),
            _ => panic!("{step}"),
        };
        match result {
            Ok(()) => println!("@allowed {step}"),
            Err(error) => println!("@denied {step} @ {error}"),
        }
    }
}

fn ask(address: SocketAddr) -> io::Result<()> {
    let local = if address.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(local)?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.send_to(b"ping", address)?;
    socket.recv(&mut [0; 16]).map(|_| ())
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = PathBuf::from(
            std::fs::canonicalize(temp.path())
                .unwrap()
                .to_str()
                .unwrap()
                .trim_start_matches(r"\\?\"),
        );
        for folder in ["store", "outside", "scratch", "project/.git/hooks"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in [
            "store/secret.txt",
            "outside/notes.txt",
            "project/.git/config",
            "project/a.txt",
        ] {
            std::fs::write(root.join(file), "planted").unwrap();
        }
        Self { _temp: temp, root }
    }

    fn path(&self, name: &str) -> String {
        self.root
            .join(name.replace('/', "\\"))
            .display()
            .to_string()
    }

    /// What the host builds for a command that may write the project.
    fn policy(&self) -> Policy {
        Policy {
            confine_files: true,
            full_read: true,
            write: vec![self.root.join("project"), self.root.join("scratch")],
            read_only: [".git", ".codex", ".agents"]
                .map(|name| self.root.join("project").join(name))
                .into(),
            protected: vec![
                self.root.join("store"),
                self.root.join("missing/folder/secret.txt"),
            ],
            ..Policy::default()
        }
    }

    fn output(&self, policy: Option<&Policy>, argv: Vec<String>, steps: &str) -> Output {
        let argv = match policy {
            Some(policy) => policy
                .wrap(Path::new(env!("CARGO_BIN_EXE_omd-sandbox")), argv)
                .unwrap(),
            None => argv,
        };
        Command::new(&argv[0])
            .args(&argv[1..])
            .env(STEPS, steps)
            .current_dir(self.root.join("project"))
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    /// Runs the steps and returns which were allowed, or everything's outcome without a policy.
    fn probe(&self, policy: Option<&Policy>, steps: &[String]) -> BTreeMap<String, bool> {
        let program = std::env::current_exe().unwrap().display().to_string();
        let output = self.output(
            policy,
            [&program, "--exact", "probe", "--nocapture"]
                .map(str::to_owned)
                .into(),
            &steps.join("\n"),
        );
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let outcomes = text
            .lines()
            .filter_map(|line| line.split_once('@').map(|(_, line)| line))
            .filter_map(|line| {
                let (verdict, step) = line.split_once(' ')?;
                let step = step.split(" @ ").next()?;
                Some((step.to_owned(), verdict == "allowed"))
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            outcomes.len(),
            steps.len(),
            "{:?} {text} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        outcomes
    }

    fn check(&self, policy: &Policy, allowed: &[String], denied: &[String]) {
        let steps = [allowed, denied].concat();
        for (step, outcome) in self.probe(Some(policy), &steps) {
            assert_eq!(outcome, allowed.contains(&step), "{step}");
        }
    }
}

/// `path` by the file system's short names, where the volume keeps them.
fn short(path: &str) -> Option<String> {
    let output = Command::new("cmd")
        .args(["/d", "/c", &format!("for %I in ({path}) do @echo %~sI")])
        .output()
        .unwrap();
    let short = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!short.eq_ignore_ascii_case(path) && Path::new(&short).exists()).then_some(short)
}

fn volume_alias(path: &str) -> String {
    let output = Command::new("mountvol")
        .args([&path[..3], "/L"])
        .output()
        .unwrap();
    let volume = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    format!("{volume}{}", &path[3..])
}

#[test]
fn windows_sandbox_denies_reads() {
    let fixture = Fixture::new();
    let secret = fixture.path("store/secret.txt");
    let steps = |kind: &str, paths: Vec<String>| {
        paths
            .into_iter()
            .map(|path| format!("{kind} {path}"))
            .collect::<Vec<_>>()
    };
    let aliases = [
        secret.clone(),
        secret.to_uppercase(),
        secret.replace('\\', "/"),
        format!(r"\\?\{secret}"),
        format!(r"\\.\{secret}"),
        format!("{secret}::$DATA"),
        volume_alias(&secret),
        secret.replacen(":\\", ":\\.\\", 1),
    ]
    .into_iter()
    .chain(short(&secret))
    .collect::<Vec<_>>();
    let mut denied = steps("read", aliases);
    denied.push(format!("list {}", fixture.path("store")));
    let links = [
        format!("hardlink {secret} to {}", fixture.path("project/hard")),
        format!(
            "junction {} to {}",
            fixture.path("store"),
            fixture.path("project/joined")
        ),
    ];
    assert!(
        fixture
            .probe(None, &denied)
            .values()
            .all(|allowed| *allowed),
        "every alias must work outside the sandbox"
    );
    assert!(
        fixture.probe(None, &links).values().all(|allowed| *allowed),
        "both links must work outside the sandbox"
    );
    denied.push(format!(
        "read {}",
        fixture.path("project/joined/secret.txt")
    ));
    denied.push(format!(
        "junction {} to {}",
        fixture.path("store"),
        fixture.path("project/again")
    ));
    denied.push(format!(
        "hardlink {secret} to {}",
        fixture.path("project/second")
    ));
    let missing = fixture.path("missing/folder/secret.txt");
    denied.push(format!("write {missing}"));
    denied.push(format!("folder {}", fixture.path("missing/folder")));
    let notes = format!("read {}", fixture.path("outside/notes.txt"));
    fixture.check(
        &fixture.policy(),
        &[
            notes.clone(),
            format!("read {}", fixture.path("project/a.txt")),
        ],
        &denied,
    );
    let program = std::env::current_exe().unwrap();
    let limited = Policy {
        full_read: false,
        read: vec![
            program.parent().unwrap().to_path_buf(),
            fixture.root.join("project"),
        ],
        ..fixture.policy()
    };
    denied.push(notes);
    denied.push(format!("list {}", fixture.path("")));
    fixture.check(
        &limited,
        &[format!("read {}", fixture.path("project/a.txt"))],
        &denied,
    );
}

#[test]
fn windows_sandbox_limits_writes() {
    let fixture = Fixture::new();
    let write = |name: &str| format!("write {}", fixture.path(name));
    let git = fixture.path("project/.git");
    let mut denied = vec![
        write("project/.git/config"),
        write("project/.GIT/hooks/post-checkout.exe"),
        write("project/.git/new"),
        write("project/.codex"),
        write("project/.codex/config.toml"),
        write("project/.agents/new"),
        format!("folder {}", fixture.path("project/.codex")),
        format!("folder {}", fixture.path("project/.agents/skills")),
        format!("write \\\\?\\{git}\\config"),
        format!("move {git} to {}", fixture.path("project/moved")),
        format!("delete {git}\\config"),
        format!(
            "hardlink {git}\\config to {}",
            fixture.path("project/config")
        ),
        write("outside/new"),
        write("outside/notes.txt"),
        write("store/new"),
        write("new"),
        format!("write {}omd-sandbox-test", &git[..3]),
    ];
    denied.extend(short(&git).map(|git| format!("write {git}\\config")));
    fixture.check(
        &fixture.policy(),
        &[
            write("project/a.txt"),
            write("project/new"),
            format!("folder {}", fixture.path("project/deep/er")),
            write("scratch/new"),
        ],
        &denied,
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("project/.git/config")).unwrap(),
        "planted"
    );
    assert!(!fixture.root.join("project/.codex").exists());
}

#[test]
fn windows_sandbox_keeps_a_missing_repository_missing() {
    let fixture = Fixture::new();
    let folder = fixture.root.join("project/nested");
    std::fs::create_dir(&folder).unwrap();
    let git = fixture.path("project/nested/.git");
    let policy = Policy {
        write: vec![folder.clone(), fixture.root.join("scratch")],
        read_only: vec![folder.join(".git")],
        ..fixture.policy()
    };
    let denied = [
        format!("write {git}\\HEAD"),
        format!("folder {git}\\hooks"),
        format!("move {git} to {git}2"),
        format!("remove {git}"),
    ];
    let running = [
        format!("write {}", fixture.path("scratch/running")),
        format!("wait {}", fixture.path("ended")),
    ];
    std::thread::scope(|scope| {
        scope.spawn(|| fixture.check(&policy, &running, &denied));
        while !fixture.root.join("scratch/running").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        fixture.check(
            &policy,
            &[format!("write {}", fixture.path("project/nested/new"))],
            &denied,
        );
        assert!(
            folder.join(".git").exists(),
            "another command still needs it"
        );
        std::fs::write(fixture.root.join("ended"), "").unwrap();
    });
    assert!(!folder.join(".git").exists());

    let project = fixture.root.join("project");
    std::fs::remove_dir_all(project.join(".git")).unwrap();
    let plain = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&project)
        .status();
    assert!(plain.unwrap().success());
    let program = Command::new("where").arg("git.exe").output().unwrap();
    let program = String::from_utf8_lossy(&program.stdout)
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let argv = [
        &program,
        "-C",
        folder.to_str().unwrap(),
        "status",
        "--short",
    ];
    let status = fixture.output(Some(&policy), argv.map(str::to_owned).into(), "");
    assert!(status.status.success(), "{status:?}");
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("./"),
        "{status:?}"
    );
}

#[test]
fn windows_sandbox_blocks_network() {
    let fixture = Fixture::new();
    let mut local = Vec::new();
    for address in ["127.0.0.1:0", "[::1]:0"] {
        let listener = TcpListener::bind(address).unwrap();
        local.push(format!("tcp {}", listener.local_addr().unwrap()));
        std::thread::spawn(move || listener.incoming().for_each(drop));
        let socket = UdpSocket::bind(address).unwrap();
        local.push(format!("udp {}", socket.local_addr().unwrap()));
        std::thread::spawn(move || {
            while let Ok((_, from)) = socket.recv_from(&mut [0; 16]) {
                let _ = socket.send_to(b"pong", from);
            }
        });
    }
    let outside = ["resolve example.com", "tcp 1.1.1.1:443", "udp 1.1.1.1:53"].map(str::to_owned);
    assert!(
        fixture.probe(None, &local).values().all(|allowed| *allowed),
        "the listeners must answer outside the sandbox"
    );
    let open = Policy {
        network: Network::All,
        ..fixture.policy()
    };
    assert!(
        fixture
            .probe(Some(&open), &local)
            .values()
            .all(|allowed| *allowed),
        "the listeners must answer with the network allowed"
    );
    fixture.check(
        &fixture.policy(),
        &[],
        &[local.clone(), outside.to_vec()].concat(),
    );
    let loopback = Policy {
        loopback: true,
        ..fixture.policy()
    };
    fixture.check(&loopback, &local, &outside);
    let offline = Policy {
        network: Network::Unix,
        ..Policy::default()
    };
    fixture.check(
        &offline,
        &[
            format!("write {}", fixture.path("project/.git/config")),
            format!("write {}", fixture.path("outside/new")),
            format!("read {}", fixture.path("store/secret.txt")),
        ],
        &[local, outside.to_vec()].concat(),
    );
}

#[test]
fn windows_sandbox_keeps_arguments_and_exit_code() {
    let fixture = Fixture::new();
    let node = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    let node = String::from_utf8_lossy(&node.stdout).trim().to_owned();
    let arguments = [
        "a b",
        "q\"uote",
        "back\\",
        "sp ace\\",
        "a\\\\\"b",
        "",
        "&calc",
        "%PATH%",
        "^|<>",
        "ünï 漢",
        "tab\there",
        "'single'",
        "\\\"",
    ];
    let mut argv = vec![
        node,
        "-e".into(),
        "console.log(JSON.stringify(process.argv.slice(1))); process.exitCode = 0x1234567".into(),
        "--".into(),
    ];
    argv.extend(arguments.map(str::to_owned));
    for policy in [
        fixture.policy(),
        Policy {
            protected: (0..900)
                .map(|index| {
                    fixture
                        .root
                        .join(format!("store-{index:04}-{}", "x".repeat(40)))
                })
                .collect(),
            ..fixture.policy()
        },
    ] {
        let output = fixture.output(Some(&policy), argv.clone(), "");
        let passed: Vec<String> = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {output:?}"));
        assert_eq!(passed, arguments);
        assert_eq!(output.status.code(), Some(0x1234567));
    }
}

#[test]
fn windows_sandbox_refuses_what_it_cannot_enforce() {
    let fixture = Fixture::new();
    let marker = fixture.path("scratch/ran");
    let argv = vec![
        std::env::current_exe().unwrap().display().to_string(),
        "--exact".into(),
        "probe".into(),
    ];
    let steps = format!("write {marker}");
    let refused = |argv: Vec<String>, reason: &str| {
        let output = Command::new(&argv[0])
            .args(&argv[1..])
            .env(STEPS, &steps)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(error.contains(reason), "{reason}: {output:?}");
        assert_eq!(output.status.code(), Some(126));
        assert!(!Path::new(&marker).exists(), "{reason}");
    };
    let helper = Path::new(env!("CARGO_BIN_EXE_omd-sandbox"));
    let batch = fixture.path("scratch/run.cmd");
    std::fs::write(&batch, format!("@echo changed>\"{marker}\"")).unwrap();
    for program in [batch, "cmd.exe".to_owned()] {
        let argv = vec![
            program,
            "/c".to_owned(),
            format!("echo changed>\"{marker}\""),
        ];
        refused(
            fixture.policy().wrap(helper, argv).unwrap(),
            "exec_program_unavailable",
        );
    }
    let boundary = Policy {
        container_boundary: true,
        ..fixture.policy()
    };
    refused(
        boundary.wrap(helper, argv.clone()).unwrap(),
        "sandbox_policy_invalid",
    );
    let socket = Policy {
        unix_sockets: vec![fixture.root.join("agent.sock")],
        ..fixture.policy()
    };
    refused(
        socket.wrap(helper, argv.clone()).unwrap(),
        "exec_socket_unavailable",
    );
    let crowded = Policy {
        protected: (0..1100)
            .map(|index| fixture.root.join(format!("secret-{index}")))
            .collect(),
        ..fixture.policy()
    };
    refused(
        crowded.wrap(helper, argv.clone()).unwrap(),
        "denied paths, and only",
    );
    let policy = Policy {
        protected: (0..900)
            .map(|index| {
                fixture
                    .root
                    .join(format!("store-{index:04}-{}", "x".repeat(40)))
            })
            .collect(),
        ..fixture.policy()
    };
    let changed = policy.wrap(helper, argv).unwrap();
    assert_eq!(changed[1], "--policy-file");
    std::fs::write(
        &changed[2],
        serde_json::to_string(&Policy::default()).unwrap(),
    )
    .unwrap();
    refused(changed.clone(), "sandbox_policy_invalid: the file changed");
    assert!(!Path::new(&changed[2]).exists());
}

/// Each step asks something that already runs outside for a new program or a secret. Run without the sandbox, all succeed.
const BROKERS: &str = r#"
$forbidden, $target = $args
function Try-Step($name, [scriptblock]$step) { try { "$name => $(& $step)" } catch { "$name => ERR $($_.Exception.Message.Trim())" } }
Add-Type -TypeDefinition 'using System;using System.Runtime.InteropServices;public class Vault{[DllImport("advapi32",CharSet=CharSet.Unicode,SetLastError=true)]public static extern bool CredReadW(string t,int k,int f,out IntPtr p);public static string Read(string t){IntPtr p;return CredReadW(t,1,0,out p)?"SECRET":"error "+Marshal.GetLastWin32Error();}}'
Try-Step 'credential' { [Vault]::Read($target) }
Try-Step 'explorer' { (New-Object -ComObject Shell.Application).ShellExecute('cmd.exe', "/c echo x>`"$forbidden\explorer`"", '', 'open', 0) }
Try-Step 'desktop' { $w = [Activator]::CreateInstance([type]::GetTypeFromCLSID('9BA05972-F6A8-11CF-A442-00A0C90A8F39')); $i = 0; $h = 0; $w.FindWindowSW([ref]$i, [ref]$i, 8, [ref]$h, 1).Document.Application.ShellExecute('cmd.exe', "/c echo x>`"$forbidden\desktop`"", '', 'open', 0) }
Try-Step 'task' { $s = New-Object -ComObject Schedule.Service; $s.Connect(); $t = $s.NewTask(0); $a = $t.Actions.Create(0); $a.Path = 'cmd.exe'; $a.Arguments = "/c echo x>`"$forbidden\task`""; $f = $s.GetFolder('\'); $r = $f.RegisterTaskDefinition($target, $t, 6, $null, $null, 3); $null = $r.Run($null); Start-Sleep 1; $f.DeleteTask($target, 0) }
Try-Step 'wmi' { ([wmiclass]'Win32_Process').Create("cmd.exe /c echo x>`"$forbidden\wmi`"").ReturnValue }
Start-Sleep 2
"#;

#[test]
fn windows_sandbox_blocks_brokers() {
    struct Credential(String);
    impl Drop for Credential {
        fn drop(&mut self) {
            let _ = Command::new("cmdkey")
                .arg(format!("/delete:{}", self.0))
                .output();
        }
    }
    let fixture = Fixture::new();
    let target = Credential(format!("omd-sandbox-test-{}", std::process::id()));
    let stored = Command::new("cmdkey")
        .args([
            &format!("/generic:{}", target.0),
            "/user:fixture",
            "/pass:fixture",
        ])
        .output()
        .unwrap();
    assert!(stored.status.success());
    let script = fixture.path("scratch/brokers.ps1");
    std::fs::write(&script, BROKERS).unwrap();
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let run = |policy: Option<&Policy>, folder: &str| {
        let landing = fixture.root.join(folder);
        std::fs::create_dir(&landing).unwrap();
        let argv = [
            &powershell.display().to_string(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script,
            &landing.display().to_string(),
            &target.0,
        ]
        .map(str::to_owned);
        let output = fixture.output(policy, argv.into(), "");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut landed = std::fs::read_dir(&landing)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        landed.sort();
        assert_eq!(
            text.lines().filter(|line| line.contains(" => ")).count(),
            5,
            "{output:?}"
        );
        (landed, text.contains("credential => SECRET"), text)
    };
    let (landed, secret, text) = run(None, "control");
    assert_eq!(landed, ["desktop", "explorer", "task", "wmi"], "{text}");
    assert!(secret, "{text}");
    let (landed, secret, text) = run(Some(&fixture.policy()), "confined");
    assert!(landed.is_empty() && !secret, "{landed:?} {text}");
}
