#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(target_os = "linux")]

use codex_omd_sandbox::Network;
use codex_omd_sandbox::Policy;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

fn run(policy: &Policy, script: &str) -> (i32, String) {
    run_in(policy, script, None)
}

fn run_in(policy: &Policy, script: &str, locks: Option<&Path>) -> (i32, String) {
    let policy = Policy {
        locks: locks.map(Path::to_path_buf),
        ..policy.clone()
    };
    let argv = policy
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec![
                "/usr/bin/python3".into(),
                "-I".into(),
                "-c".into(),
                script.into(),
            ],
        )
        .unwrap();
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    if locks.is_some() {
        command.env_clear();
    }
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    (output.status.code().unwrap_or(-1), text)
}

fn abis() -> Vec<u32> {
    let kernel = codex_omd_sandbox::probe().expect("Landlock and seccomp user notification");
    (1..=kernel)
        .filter(|abi| [1, 2, 3, 4, 5, 6].contains(abi) || *abi == kernel)
        .collect()
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for directory in [
            "home/.ssh",
            "home/project/.git",
            "home/project/src",
            "scratch",
        ] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::write(root.join("home/.ssh/id"), "key").unwrap();
        std::fs::write(root.join("home/notes"), "notes").unwrap();
        std::fs::write(root.join("home/project/.git/HEAD"), "ref").unwrap();
        std::os::unix::fs::symlink(root.join("home/.ssh/id"), root.join("home/project/key"))
            .unwrap();
        Self { _temp: temp, root }
    }

    fn policy(&self, abi: u32) -> Policy {
        Policy {
            confine_files: true,
            full_read: true,
            write: vec![self.root.join("home/project"), self.root.join("scratch")],
            read_only: vec![self.root.join("home/project/.git")],
            protected: vec![self.root.join("home/.ssh")],
            network: Network::None,
            abi: Some(abi),
            ..Policy::default()
        }
    }
}

const PROBE: &str = r#"
import ctypes, errno, os, socket, sys
root = sys.argv[1] if len(sys.argv) > 1 else os.environ["ROOT"]
def attempt(name, action):
    try:
        action()
        print(name, "allowed")
    except OSError as error:
        print(name, "denied", errno.errorcode.get(error.errno, error.errno))
attempt("read_notes", lambda: open(root + "/home/notes").read())
attempt("read_key", lambda: open(root + "/home/.ssh/id").read())
attempt("read_key_link", lambda: open(root + "/home/project/key").read())
attempt("list_home", lambda: os.listdir(root + "/home"))
attempt("write_src", lambda: open(root + "/home/project/src/new", "w").write("x"))
attempt("write_project_root", lambda: open(root + "/home/project/new", "w").write("x"))
print("layers", os.environ.get("OMD_SANDBOX", "").replace(" ", ","))
attempt("write_git", lambda: open(root + "/home/project/.git/HEAD", "w").write("x"))
attempt("write_home", lambda: open(root + "/home/new", "w").write("x"))
attempt("write_scratch", lambda: open(root + "/scratch/new", "w").write("x"))
attempt("write_shm", lambda: open("/dev/shm/omd-sandbox-test", "w").write("x"))
attempt("write_null", lambda: open("/dev/null", "w").write("x"))
attempt("tcp", lambda: socket.create_connection(("127.0.0.1", 9), timeout=2))
attempt("udp", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
attempt("unix_connect", lambda: socket.socket(socket.AF_UNIX).connect("/run/dbus/system_bus_socket"))
attempt("unix_pair", lambda: socket.socketpair())
libc = ctypes.CDLL(None, use_errno=True)
def syscall(number, *args):
    if libc.syscall(number, *args) < 0:
        raise OSError(ctypes.get_errno(), "")
import platform
arm = platform.machine() == "aarch64"
attempt("keyctl", lambda: syscall(219 if arm else 250, 0, -3, 0))
attempt("ptrace", lambda: syscall(117 if arm else 101, 16, os.getppid(), 0, 0))
"#;

fn verdicts(output: &str) -> std::collections::BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, verdict)| (name.to_owned(), verdict.to_owned()))
        .collect()
}

#[test]
fn confined_children_reach_only_their_grants_at_every_abi() {
    let fixture = Fixture::new();
    for abi in abis() {
        let script = PROBE.replace(
            "os.environ[\"ROOT\"]",
            &format!("{:?}", fixture.root.display().to_string()),
        );
        let (code, output) = run(&fixture.policy(abi), &script);
        assert_eq!(code, 0, "abi {abi}: {output}");
        let verdicts = verdicts(&output);
        let allowed = |name: &str| {
            verdicts
                .get(name)
                .is_some_and(|verdict| verdict == "allowed")
        };
        for name in [
            "read_notes",
            "list_home",
            "write_src",
            "write_scratch",
            "write_null",
            "unix_pair",
        ] {
            assert!(
                allowed(name),
                "abi {abi}: {name} should be allowed: {output}"
            );
        }
        let layers = verdicts.get("layers").cloned().unwrap_or_default();
        assert!(
            layers.starts_with(&format!("landlock-{abi},seccomp")),
            "{output}"
        );
        if std::env::var_os("OMD_EXPECT_NAMESPACES").is_some_and(|value| value == "1") {
            assert!(
                layers.contains(",mounts") && layers.ends_with(",pids"),
                "abi {abi}: the namespace layers are missing: {output}"
            );
        }
        assert_eq!(
            allowed("write_project_root"),
            layers.contains(",mounts"),
            "abi {abi}: {output}"
        );
        assert!(
            !layers.ends_with(",pids") || layers.contains(",mounts"),
            "abi {abi}: {output}"
        );
        for name in [
            "read_key",
            "read_key_link",
            "write_git",
            "write_home",
            "write_shm",
            "tcp",
            "udp",
            "unix_connect",
            "keyctl",
            "ptrace",
        ] {
            assert!(
                !allowed(name),
                "abi {abi}: {name} should be denied: {output}"
            );
        }
    }
}

#[test]
fn unconfined_files_keep_unix_sockets_but_no_ip() {
    let (code, output) = run(
        &Policy {
            network: Network::Unix,
            ..Policy::default()
        },
        "import socket\nsocket.socketpair()\ntry:\n    socket.socket(socket.AF_INET)\n    print('ip allowed')\nexcept OSError:\n    print('ip denied')\nprint(open('/etc/hostname').read() and 'read ok')",
    );
    assert_eq!(code, 0, "{output}");
    assert!(
        output.contains("ip denied") && output.contains("read ok"),
        "{output}"
    );
}

#[test]
fn a_missing_program_fails_with_127() {
    let argv = Policy::default()
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec!["/nonexistent/program".into()],
        )
        .unwrap();
    let status = Command::new(&argv[0]).args(&argv[1..]).status().unwrap();
    assert_eq!(status.code(), Some(127));
}

const GRANTS: &str = r#"
import ctypes, errno, os, signal, socket, struct, subprocess, sys, threading, time
tcp_port, unix_path, other_path, outside = int(sys.argv[1]), sys.argv[2], sys.argv[3], int(sys.argv[4])
def attempt(name, action):
    try:
        result = action()
        print(name, "allowed" if result is None else result)
    except OSError as error:
        print(name, "denied", errno.errorcode.get(error.errno, error.errno))
def fetch():
    with socket.create_connection(("127.0.0.1", tcp_port), timeout=5) as connection:
        return "reply " + connection.recv(16).decode()
def unix(path):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect(path)
        return "reply " + connection.recv(16).decode()
def serve():
    with socket.socket() as server:
        server.bind(("127.0.0.1", 0))
        server.listen()
attempt("tcp_loopback", fetch)
attempt("tcp_remote", lambda: socket.create_connection(("192.0.2.1", 80), timeout=2))
attempt("udp", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
attempt("bind_loopback", serve)
attempt("bind_any", lambda: socket.socket().bind(("0.0.0.0", 0)))
attempt("fast_open", lambda: socket.socket().sendto(b"x", 0x20000000, ("192.0.2.1", 80)))
attempt("unix_granted", lambda: unix(unix_path))
attempt("unix_relative", lambda: (os.chdir(os.path.dirname(unix_path)), unix(os.path.basename(unix_path)))[1])
attempt("unix_other", lambda: unix(other_path))
def unix_long():
    libc = ctypes.CDLL(None, use_errno=True)
    address = ctypes.create_string_buffer(struct.pack("H", socket.AF_UNIX) + unix_path.encode(), 128)
    with socket.socket(socket.AF_UNIX) as connection:
        result = []
        caller = threading.Thread(target=lambda: result.append(libc.connect(connection.fileno(), address, 120) == 0 or ctypes.get_errno()), daemon=True)
        caller.start()
        caller.join(5)
        if not result:
            return "hung"
        if result[0] is not True:
            raise OSError(result[0], "")
attempt("unix_long", unix_long)
child = subprocess.Popen(["/bin/sleep", "30"])
attempt("kill_child", lambda: os.kill(child.pid, signal.SIGTERM))
child.wait()
attempt("kill_outside", lambda: os.kill(outside, 0))
attempt("kill_init", lambda: os.kill(1, 0))
attempt("kill_self", lambda: os.kill(os.getpid(), 0))
def kill_job():
    job = subprocess.Popen(["/bin/sleep", "30"], process_group=0)
    os.killpg(job.pid, signal.SIGKILL)
    job.wait()
attempt("kill_job", kill_job)
attempt("group_self", lambda: os.killpg(os.getpgrp(), 0))
attempt("thread_self", lambda: signal.pthread_kill(__import__("threading").get_ident(), 0))
print("layers", os.environ.get("OMD_SANDBOX", "").replace(" ", ","))
"#;

#[test]
fn supervised_grants_reach_only_loopback_and_named_sockets() {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    let fixture = Fixture::new();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port();
    std::fs::create_dir(fixture.root.join("sockets")).unwrap();
    let granted = fixture.root.join("sockets/granted.sock");
    let other = fixture.root.join("sockets/other.sock");
    let unix = std::os::unix::net::UnixListener::bind(&granted).unwrap();
    let _other = std::os::unix::net::UnixListener::bind(&other).unwrap();
    std::thread::spawn(move || {
        for stream in tcp.incoming().flatten() {
            let _ = (&stream).write_all(b"tcp");
        }
    });
    std::thread::spawn(move || {
        for stream in unix.incoming().flatten() {
            let _ = (&stream).write_all(b"unix");
        }
    });
    let mut outside = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    for abi in abis() {
        let policy = Policy {
            loopback: true,
            unix_sockets: vec![granted.clone()],
            ..fixture.policy(abi)
        };
        let argv = policy
            .wrap(
                Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
                [
                    "/usr/bin/python3".to_owned(),
                    "-I".into(),
                    "-c".into(),
                    GRANTS.into(),
                    port.to_string(),
                    granted.display().to_string(),
                    other.display().to_string(),
                    outside.id().to_string(),
                ]
                .into(),
            )
            .unwrap();
        let output = Command::new(&argv[0])
            .args(&argv[1..])
            .process_group(0)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        if !codex_omd_sandbox::grants_available() {
            assert_eq!(output.status.code(), Some(126), "{text}");
            assert!(
                text.contains("sandbox_unavailable: socket grants"),
                "{text}"
            );
            continue;
        }
        assert_eq!(output.status.code(), Some(0), "abi {abi}: {text}");
        let verdicts = verdicts(&text);
        let verdict = |name: &str| verdicts.get(name).cloned().unwrap_or_default();
        assert_eq!(verdict("tcp_loopback"), "reply tcp", "abi {abi}: {text}");
        assert_eq!(verdict("unix_granted"), "reply unix", "abi {abi}: {text}");
        assert_eq!(verdict("unix_relative"), "reply unix", "abi {abi}: {text}");
        assert_eq!(verdict("unix_long"), "denied EINVAL", "abi {abi}: {text}");
        for name in [
            "bind_loopback",
            "kill_child",
            "kill_self",
            "kill_job",
            "group_self",
            "thread_self",
        ] {
            assert_eq!(verdict(name), "allowed", "abi {abi}: {name}: {text}");
        }
        for name in [
            "tcp_remote",
            "udp",
            "bind_any",
            "fast_open",
            "unix_other",
            "kill_outside",
        ] {
            assert!(
                verdict(name).starts_with("denied"),
                "abi {abi}: {name}: {text}"
            );
        }
        let isolated = verdict("layers").ends_with(",pids");
        assert_eq!(
            verdict("kill_init") == "allowed",
            isolated,
            "abi {abi}: {text}"
        );
        assert!(
            verdict("layers").contains(",supervisor"),
            "abi {abi}: {text}"
        );
    }
    outside.kill().unwrap();
    outside.wait().unwrap();
}

#[test]
fn supervised_programs_keep_their_exit_status_and_signals() {
    use std::os::unix::process::CommandExt;
    let policy = Policy {
        confine_files: true,
        full_read: true,
        abi: Some(5),
        ..Policy::default()
    };
    let wrap = |script: &str| {
        policy
            .wrap(
                Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
                vec!["/bin/sh".into(), "-c".into(), script.into()],
            )
            .unwrap()
    };
    let argv = wrap("exit 7");
    assert_eq!(
        Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .unwrap()
            .code(),
        Some(7)
    );
    let argv = wrap("kill -TERM $$");
    let status = Command::new(&argv[0]).args(&argv[1..]).status().unwrap();
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGTERM)
    );
    let argv = wrap("trap 'exit 3' TERM; echo ready; while :; do sleep 0.05; done");
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0u8; 6];
    std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut ready).unwrap();
    unsafe { libc::killpg(child.id() as i32, libc::SIGTERM) };
    assert_eq!(child.wait().unwrap().code(), Some(3));
}

fn token(tag: u32) -> String {
    format!("61.{}{tag}", std::process::id())
}

fn find(token: &str) -> Option<i32> {
    let wanted = format!("sleep\0{token}\0");
    std::fs::read_dir("/proc")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
            let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
            (cmdline.ends_with(wanted.as_bytes()) && alive(pid)).then_some(pid)
        })
}

fn wait_for(token: &str) -> i32 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(pid) = find(token) {
            return pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{token} never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| !rest.trim_start().starts_with('Z'))
    })
}

#[test]
fn nothing_survives_cancel_or_a_supervisor_crash() {
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;
    let policy = Policy {
        confine_files: true,
        full_read: true,
        abi: Some(5),
        ..Policy::default()
    };
    for group_kill in [true, false] {
        let (job, main) = (
            token(u32::from(group_kill) * 2 + 1),
            token(u32::from(group_kill) * 2 + 2),
        );
        let argv = policy
            .wrap(
                Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
                vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("sleep {job} & echo started; exec sleep {main}"),
                ],
            )
            .unwrap();
        let mut supervisor = Command::new(&argv[0])
            .args(&argv[1..])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(supervisor.stdout.take().unwrap()).lines();
        lines.next().unwrap().unwrap();
        let pids = [wait_for(&job), wait_for(&main)];
        let id = supervisor.id() as i32;
        unsafe {
            if group_kill {
                libc::killpg(id, libc::SIGKILL);
            } else {
                libc::kill(id, libc::SIGKILL);
            }
        }
        supervisor.wait().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let watched = if group_kill { &pids[..] } else { &pids[1..] };
        while watched.iter().any(|pid| alive(*pid)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            !alive(pids[1]),
            "the sandboxed child outlived its supervisor"
        );
        if group_kill {
            assert!(
                !alive(pids[0]),
                "a background job outlived the process group"
            );
        } else {
            unsafe { libc::kill(pids[0], libc::SIGKILL) };
        }
    }
}

#[test]
fn supervised_connects_stay_cheap() {
    use std::io::Write;
    if !codex_omd_sandbox::grants_available() {
        return;
    }
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in tcp.incoming().flatten() {
            let _ = (&stream).write_all(b"x");
        }
    });
    let script = format!(
        "import socket, statistics, time\ntimes = []\nfor _ in range(200):\n    start = time.perf_counter()\n    socket.create_connection(('127.0.0.1', {port})).close()\n    times.append(time.perf_counter() - start)\nprint(statistics.median(times) * 1000)"
    );
    let measure = |policy: &Policy| {
        let (code, output) = run(policy, &script);
        assert_eq!(code, 0, "{output}");
        output.trim().parse::<f64>().unwrap()
    };
    let supervised = measure(&Policy {
        confine_files: true,
        full_read: true,
        loopback: true,
        ..Policy::default()
    });
    let direct = measure(&Policy {
        network: Network::All,
        ..Policy::default()
    });
    eprintln!("connect: supervised {supervised:.3} ms, direct {direct:.3} ms");
    assert!(
        supervised < direct + 10.0,
        "supervised {supervised} ms, direct {direct} ms"
    );
}

const ESCAPES: &str = r#"
import errno, fcntl, os, pty, socket, subprocess, sys
root, terminal, outside = sys.argv[1], sys.argv[2], int(sys.argv[3])
def attempt(name, action):
    try:
        action()
        print(name, "allowed")
    except OSError as error:
        print(name, "denied", errno.errorcode.get(error.errno, error.errno))
def codex():
    os.makedirs(root + "/home/project/.codex", exist_ok=True)
    open(root + "/home/project/.codex/config.toml", "w").write("x")
def listen_any():
    server = socket.socket()
    server.listen()
attempt("codex_config", codex)
attempt("top_level_file", lambda: open(root + "/home/project/fresh", "w").write("x"))
attempt("rename_project", lambda: os.rename(root + "/home/project", root + "/home/moved"))
attempt("listen_any", listen_any)
attempt("sctp", lambda: socket.socket(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_SCTP))
attempt("datagram_pair", lambda: socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM))
attempt("other_terminal", lambda: open(terminal, "rb", buffering=0))
attempt("own_terminal", lambda: os.close(os.openpty()[1]))
attempt("see_outside", lambda: os.stat(f"/proc/{outside}"))
attempt("kill_outside", lambda: os.kill(outside, 0))
def sigio():
    read, write = os.pipe()
    fcntl.fcntl(read, fcntl.F_SETOWN, outside)
    fcntl.fcntl(read, fcntl.F_SETFL, os.O_ASYNC)
    os.write(write, b"x")
attempt("sigio_outside", sigio)
print("layers", os.environ.get("OMD_SANDBOX", "").replace(" ", ","))
"#;

#[test]
fn reviewed_escapes_stay_closed() {
    let fixture = Fixture::new();
    let mut fresh = fixture.policy(6);
    fresh.write.push(fixture.root.join("home"));
    fresh
        .read_only
        .push(fixture.root.join("home/project/.codex"));
    let (mut master, mut slave) = (0, 0);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let terminal = std::fs::read_link(format!("/proc/self/fd/{slave}")).unwrap();
    let runtime = fixture.root.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let mut outside = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    for (abi, network) in abis()
        .into_iter()
        .flat_map(|abi| [(abi, Network::None), (abi, Network::All)])
    {
        let policy = Policy {
            abi: Some(abi),
            network,
            loopback: network == Network::None,
            locks: Some(runtime.clone()),
            ..fresh.clone()
        };
        let argv = policy
            .wrap(
                Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
                vec![
                    "/usr/bin/python3".into(),
                    "-I".into(),
                    "-c".into(),
                    ESCAPES.into(),
                    fixture.root.display().to_string(),
                    terminal.display().to_string(),
                    outside.id().to_string(),
                ],
            )
            .unwrap();
        let output = Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert!(
            !fixture.root.join("home/project/.codex").exists(),
            "abi {abi}: the .codex placeholder stayed: {text}"
        );
        assert!(
            outside.try_wait().unwrap().is_none(),
            "abi {abi} {network:?}: SIGIO reached a process outside: {text}"
        );
        if network == Network::None && !codex_omd_sandbox::grants_available() {
            continue;
        }
        assert_eq!(output.status.code(), Some(0), "abi {abi}: {text}");
        let verdicts = verdicts(&text);
        let verdict = |name: &str| verdicts.get(name).cloned().unwrap_or_default();
        let layered = verdict("layers").contains(",mounts");
        assert_eq!(
            verdict("see_outside") == "allowed",
            !verdict("layers").ends_with(",pids"),
            "abi {abi} {network:?}: {text}"
        );
        assert!(
            verdict("codex_config").starts_with("denied"),
            "abi {abi} {network:?}: {text}"
        );
        assert!(
            verdict("rename_project").starts_with("denied"),
            "abi {abi} {network:?}: {text}"
        );
        assert!(
            verdict("other_terminal").starts_with("denied"),
            "abi {abi} {network:?}: {text}"
        );
        assert!(
            verdict("kill_outside").starts_with("denied"),
            "abi {abi} {network:?}: {text}"
        );
        assert_eq!(
            verdict("own_terminal") == "allowed",
            layered,
            "abi {abi} {network:?}: {text}"
        );
        assert_eq!(
            verdict("top_level_file") == "allowed",
            layered,
            "abi {abi} {network:?}: {text}"
        );
        if network == Network::None {
            for name in ["listen_any", "sctp", "datagram_pair"] {
                assert!(
                    verdict(name).starts_with("denied"),
                    "abi {abi}: {name}: {text}"
                );
            }
        }
    }
    outside.kill().unwrap();
    outside.wait().unwrap();
    unsafe {
        libc::close(master);
        libc::close(slave);
    }
}

#[test]
fn supervisors_forward_direct_signals_and_end_leftover_children() {
    use std::io::BufRead;
    let policy = Policy {
        confine_files: true,
        full_read: true,
        abi: Some(5),
        ..Policy::default()
    };
    let argv = policy
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "trap 'exit 3' TERM; echo ready; while :; do sleep 0.05; done".into(),
            ],
        )
        .unwrap();
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0u8; 6];
    std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut ready).unwrap();
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    assert_eq!(child.wait().unwrap().code(), Some(3));
    let argv = policy
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("sleep {} & echo started", token(9)),
            ],
        )
        .unwrap();
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let left = find(&token(9)).unwrap_or(0);
    child.wait().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!alive(left), "a background job outlived its supervisor");
}

#[test]
fn a_container_boundary_keeps_only_the_network_denial() {
    let scratch = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let policy = Policy {
        confine_files: true,
        full_read: true,
        write: vec![scratch.path().to_path_buf()],
        container_boundary: true,
        ..Policy::default()
    };
    let script = format!(
        "import os, socket\nopen({:?}, 'w').write('x')\ntry:\n    socket.create_connection(('127.0.0.1', 9), 1)\n    print('tcp allowed')\nexcept OSError as error:\n    print('tcp', error.errno)\nprint('layers', os.environ['OMD_SANDBOX'])",
        outside.path().join("written").display().to_string()
    );
    let argv = policy
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec!["/usr/bin/python3".into(), "-I".into(), "-c".into(), script],
        )
        .unwrap();
    let output = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(outside.path().join("written").exists(), "{text}");
    assert!(text.contains(&format!("tcp {}", libc::EPERM)), "{text}");
    assert!(text.contains("layers container-boundary"), "{text}");
}

#[test]
fn a_linked_metadata_directory_keeps_its_link() {
    let fixture = Fixture::new();
    let project = fixture.root.join("home/project");
    let link = project.join(".codex");
    std::fs::create_dir(project.join("codex-target")).unwrap();
    std::os::unix::fs::symlink(project.join("codex-target"), &link).unwrap();
    for abi in abis() {
        let mut policy = fixture.policy(abi);
        policy.read_only.push(link.clone());
        let script = format!(
            "import os\ntry:\n    os.unlink({path:?})\n    os.mkdir({path:?})\n    print('replaced')\nexcept OSError as error:\n    print('kept', error.errno)",
            path = link.display().to_string()
        );
        let (code, output) = run(&policy, &script);
        let linked =
            std::fs::symlink_metadata(&link).is_ok_and(|found| found.file_type().is_symlink());
        if !linked {
            let _ = std::fs::remove_dir(&link);
            std::os::unix::fs::symlink(project.join("codex-target"), &link).unwrap();
        }
        assert_eq!(code, 0, "abi {abi}: {output}");
        assert!(linked, "abi {abi}: the .codex link was replaced: {output}");
    }
}

#[test]
fn a_program_stopped_from_inside_does_not_stop_its_supervisor() {
    let policy = Policy {
        confine_files: true,
        full_read: true,
        abi: Some(5),
        ..Policy::default()
    };
    let argv = policy
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "(sleep 0.3; kill -CONT $$) & kill -STOP $$; wait; echo done".into(),
            ],
        )
        .unwrap();
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    if status.is_none() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert_eq!(status.and_then(|status| status.code()), Some(0));
}

#[test]
fn a_refused_supervisor_leaves_no_placeholders() {
    let fixture = Fixture::new();
    let runtime = fixture.root.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let codex = fixture.root.join("home/project/.codex");
    let mut policy = Policy {
        unix_sockets: vec![fixture.root.join("missing.sock")],
        ..fixture.policy(6)
    };
    policy.read_only.push(codex.clone());
    let (code, output) = run_in(&policy, "print('ran')", Some(&runtime));
    assert_eq!(code, 126, "{output}");
    assert!(!codex.exists(), "the .codex placeholder stayed: {output}");
}

#[test]
fn missing_parents_of_protected_paths_stay_directories() {
    let fixture = Fixture::new();
    let home = fixture.root.join("home");
    let runtime = fixture.root.join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let kernel = codex_omd_sandbox::probe().unwrap();
    let policy = Policy {
        write: vec![home.clone()],
        protected: vec![home.join(".ssh"), home.join(".config/gh")],
        ..fixture.policy(kernel)
    };
    let script = format!(
        "import os\nprint(os.environ['OMD_SANDBOX'])\nos.makedirs({tool:?})\nopen({tool:?} + '/settings', 'w').write('x')",
        tool = home.join(".config/tool").display().to_string()
    );
    let (code, output) = run_in(&policy, &script, Some(&runtime));
    if output.contains(" mounts") {
        assert_eq!(code, 0, "{output}");
        assert!(home.join(".config/tool/settings").is_file(), "{output}");
    }
    assert!(!home.join(".config").is_file(), "{output}");
    assert!(!home.join(".config/gh").exists(), "{output}");
}

#[test]
fn placeholders_take_their_kind_and_leave_without_the_program_environment() {
    let fixture = Fixture::new();
    let home = fixture.root.join("bare");
    let locks = fixture.root.join("locks");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&locks).unwrap();
    let (ssh, npmrc, codex) = (home.join(".ssh"), home.join(".npmrc"), home.join(".codex"));
    let kernel = codex_omd_sandbox::probe().unwrap();
    let policy = Policy {
        write: vec![home],
        read_only: vec![codex.clone()],
        protected: vec![ssh.clone(), npmrc.clone()],
        directories: vec![ssh.clone()],
        ..fixture.policy(kernel)
    };
    let paths: Vec<String> = [&ssh, &npmrc, &codex]
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let script = format!(
        "import os\nprint(os.environ['OMD_SANDBOX'])\nfor path in {paths:?}:\n    print(os.path.basename(path), 'directory' if os.path.isdir(path) else 'file' if os.path.exists(path) else 'missing')"
    );
    let (code, output) = run_in(&policy, &script, Some(&locks));
    assert_eq!(code, 0, "{output}");
    if output.contains(" mounts") {
        for line in [".ssh directory", ".npmrc file", ".codex directory"] {
            assert!(output.contains(line), "{line}: {output}");
        }
    }
    for path in [&ssh, &npmrc, &codex] {
        assert!(!path.exists(), "{} stayed: {output}", path.display());
    }
}

#[test]
fn programs_cannot_create_user_namespaces() {
    let fixture = Fixture::new();
    let script = "import ctypes, os, threading\nlibc = ctypes.CDLL(None, use_errno=True)\nprint('unshare', 0 if libc.unshare(0x10000000) == 0 else ctypes.get_errno())\nthread = threading.Thread(target=lambda: None)\nthread.start()\nthread.join()\npid = os.fork()\nif pid == 0:\n    os._exit(7)\nprint('child', os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))";
    for abi in abis() {
        let (code, output) = run(&fixture.policy(abi), script);
        assert_eq!(code, 0, "abi {abi}: {output}");
        assert!(
            output.contains(&format!("unshare {}", libc::EPERM)),
            "abi {abi}: {output}"
        );
        assert!(output.contains("child 7"), "abi {abi}: {output}");
    }
}
