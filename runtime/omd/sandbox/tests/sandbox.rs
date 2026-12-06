#![cfg(target_os = "linux")]

use codex_omd_sandbox::Network;
use codex_omd_sandbox::Policy;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

fn run(policy: &Policy, script: &str) -> (i32, String) {
    let argv = policy
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            vec!["/usr/bin/python3".into(), "-I".into(), "-c".into(), script.into()],
        )
        .unwrap();
    let output = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    (output.status.code().unwrap_or(-1), text)
}

fn abis() -> Vec<u32> {
    let kernel = codex_omd_sandbox::probe().expect("Landlock and seccomp user notification");
    (1..=kernel).filter(|abi| [1, 2, 3, 4, 5, 6].contains(abi) || *abi == kernel).collect()
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for directory in ["home/.ssh", "home/project/.git", "home/project/src", "scratch"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::write(root.join("home/.ssh/id"), "key").unwrap();
        std::fs::write(root.join("home/notes"), "notes").unwrap();
        std::fs::write(root.join("home/project/.git/HEAD"), "ref").unwrap();
        std::os::unix::fs::symlink(root.join("home/.ssh/id"), root.join("home/project/key")).unwrap();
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
        let script = PROBE.replace("os.environ[\"ROOT\"]", &format!("{:?}", fixture.root.display().to_string()));
        let (code, output) = run(&fixture.policy(abi), &script);
        assert_eq!(code, 0, "abi {abi}: {output}");
        let verdicts = verdicts(&output);
        let allowed = |name: &str| verdicts.get(name).is_some_and(|verdict| verdict == "allowed");
        for name in ["read_notes", "list_home", "write_src", "write_scratch", "write_null", "unix_pair"] {
            assert!(allowed(name), "abi {abi}: {name} should be allowed: {output}");
        }
        let layers = verdicts.get("layers").cloned().unwrap_or_default();
        assert!(layers.starts_with(&format!("landlock-{abi},seccomp")), "{output}");
        assert_eq!(allowed("write_project_root"), layers.ends_with(",mounts"), "abi {abi}: {output}");
        for name in [
            "read_key", "read_key_link", "write_git", "write_home", "write_shm", "tcp", "udp",
            "unix_connect", "keyctl", "ptrace",
        ] {
            assert!(!allowed(name), "abi {abi}: {name} should be denied: {output}");
        }
    }
}

#[test]
fn unconfined_files_keep_unix_sockets_but_no_ip() {
    let (code, output) = run(
        &Policy { network: Network::Unix, ..Policy::default() },
        "import socket\nsocket.socketpair()\ntry:\n    socket.socket(socket.AF_INET)\n    print('ip allowed')\nexcept OSError:\n    print('ip denied')\nprint(open('/etc/hostname').read() and 'read ok')",
    );
    assert_eq!(code, 0, "{output}");
    assert!(output.contains("ip denied") && output.contains("read ok"), "{output}");
}

#[test]
fn a_missing_program_fails_with_127() {
    let argv = Policy::default()
        .wrap(Path::new(env!("CARGO_BIN_EXE_omd-sandbox")), vec!["/nonexistent/program".into()])
        .unwrap();
    let status = Command::new(&argv[0]).args(&argv[1..]).status().unwrap();
    assert_eq!(status.code(), Some(127));
}

const GRANTS: &str = r#"
import errno, os, signal, socket, subprocess, sys, time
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
attempt("unix_granted", lambda: unix(unix_path))
attempt("unix_relative", lambda: (os.chdir(os.path.dirname(unix_path)), unix(os.path.basename(unix_path)))[1])
attempt("unix_other", lambda: unix(other_path))
child = subprocess.Popen(["/bin/sleep", "30"])
attempt("kill_child", lambda: os.kill(child.pid, signal.SIGTERM))
child.wait()
attempt("kill_outside", lambda: os.kill(outside, 0))
attempt("kill_init", lambda: os.kill(1, 0))
attempt("kill_self", lambda: os.kill(os.getpid(), 0))
print("layers", os.environ.get("OMD_SANDBOX", "").replace(" ", ","))
"#;

#[test]
fn supervised_grants_reach_only_loopback_and_named_sockets() {
    use std::io::Write;
    let fixture = Fixture::new();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port();
    let granted = fixture.root.join("scratch/granted.sock");
    let other = fixture.root.join("scratch/other.sock");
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
        let output = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "abi {abi}: {text}");
        let verdicts = verdicts(&text);
        let verdict = |name: &str| verdicts.get(name).cloned().unwrap_or_default();
        assert_eq!(verdict("tcp_loopback"), "reply tcp", "abi {abi}: {text}");
        assert_eq!(verdict("unix_granted"), "reply unix", "abi {abi}: {text}");
        assert_eq!(verdict("unix_relative"), "reply unix", "abi {abi}: {text}");
        for name in ["bind_loopback", "kill_child", "kill_self"] {
            assert_eq!(verdict(name), "allowed", "abi {abi}: {name}: {text}");
        }
        for name in ["tcp_remote", "udp", "bind_any", "unix_other", "kill_outside", "kill_init"] {
            assert!(verdict(name).starts_with("denied"), "abi {abi}: {name}: {text}");
        }
        assert!(verdict("layers").contains(",supervisor"), "abi {abi}: {text}");
    }
    outside.kill().unwrap();
    outside.wait().unwrap();
}

#[test]
fn supervised_programs_keep_their_exit_status_and_signals() {
    use std::os::unix::process::CommandExt;
    let policy = Policy { confine_files: true, full_read: true, loopback: true, ..Policy::default() };
    let wrap = |script: &str| {
        policy
            .wrap(Path::new(env!("CARGO_BIN_EXE_omd-sandbox")), vec!["/bin/sh".into(), "-c".into(), script.into()])
            .unwrap()
    };
    let argv = wrap("exit 7");
    assert_eq!(Command::new(&argv[0]).args(&argv[1..]).status().unwrap().code(), Some(7));
    let argv = wrap("kill -TERM $$");
    let status = Command::new(&argv[0]).args(&argv[1..]).status().unwrap();
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM));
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
