use super::Child;
use super::container::confined;
use super::container::container;
use super::container::runner_command;
use super::container::spawn_runner;
use super::start;
use std::collections::BTreeMap;
use std::io::BufRead;
use std::io::BufReader;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Diagnostics::ToolHelp::CreateToolhelp32Snapshot;
use windows_sys::Win32::System::Diagnostics::ToolHelp::TH32CS_SNAPTHREAD;
use windows_sys::Win32::System::Diagnostics::ToolHelp::THREADENTRY32;
use windows_sys::Win32::System::Diagnostics::ToolHelp::Thread32First;
use windows_sys::Win32::System::Diagnostics::ToolHelp::Thread32Next;
use windows_sys::Win32::System::Pipes::CreateNamedPipeW;

fn runner() -> PathBuf {
    crate::mods::runner_path().unwrap()
}

fn probe_command(targets: &[(&str, String)]) -> Command {
    let mut command = runner_command(&runner()).unwrap();
    command.env(
        "OMD_RUNNER_PROBE",
        targets
            .iter()
            .map(|(name, value)| format!("{name} {value}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    command
}

/// Every attempt's result; the probe then waits until its input closes.
fn results(child: &mut Child) -> BTreeMap<String, String> {
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    match lines.next() {
        Some(line) => assert_eq!(line.unwrap(), "started"),
        None => {
            let mut reason = String::new();
            std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut reason).unwrap();
            panic!("the probe never started: {:?} {reason}", child.wait());
        }
    }
    lines
        .map(Result::unwrap)
        .take_while(|line| line != "done")
        .map(|line| {
            let (name, result) = line.split_once('=').unwrap();
            (name.to_owned(), result.to_owned())
        })
        .collect()
}

fn named_pipe() -> (OwnedHandle, String) {
    let name = format!(r"\\.\pipe\omd-probe-{}", std::process::id());
    let wide = crate::platform::windows::names::terminated(&name).unwrap();
    // SAFETY: the name ends in a NUL and a valid result is a new handle.
    let pipe = unsafe {
        let pipe = CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            0,
            4,
            4096,
            4096,
            0,
            std::ptr::null(),
        );
        assert_ne!(pipe, INVALID_HANDLE_VALUE);
        OwnedHandle::from_raw_handle(pipe)
    };
    (pipe, name)
}

fn first_thread(pid: u32) -> u32 {
    // SAFETY: the snapshot is a new handle and the entry is writable with its size set.
    unsafe {
        let snapshot = OwnedHandle::from_raw_handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0));
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                return entry.th32ThreadID;
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
    }
    panic!("no thread")
}

const STORAGE: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Storage\ohmydiff.runner";

#[test]
fn runner_container_denies_escapes() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().display().to_string();
    let secret = temp.path().join("secret");
    std::fs::write(&secret, "synthetic secret\n").unwrap();
    let secret = secret.display().to_string();
    let copy = temp.path().join("omd-runner.exe");
    std::fs::copy(runner(), &copy).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let datagrams = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let (_pipe, pipe) = named_pipe();
    let variable = |name: &str| std::env::var(name).unwrap();
    let local = variable("LOCALAPPDATA");
    let package = format!(r"{local}\Packages\ohmydiff.runner");
    container().unwrap();
    let host = std::process::id();
    let targets = [
        ("read", secret.clone()),
        ("read/image", copy.display().to_string()),
        (
            "read/profile",
            format!(r"{}\NTUSER.DAT.LOG1", variable("USERPROFILE")),
        ),
        ("stat", secret.clone()),
        ("write", secret.clone()),
        ("write/image", copy.display().to_string()),
        ("list", folder.clone()),
        ("list/drive", r"C:\".to_owned()),
        ("list/users", r"C:\Users".to_owned()),
        ("list/package", package.clone()),
        ("list/storage", format!(r"{package}\AC")),
        ("create", folder),
        ("create/local", local),
        ("create/shared", variable("ProgramData")),
        ("create/package", package.clone()),
        ("create/storage", format!(r"{package}\AC")),
        ("create/temp", format!(r"{package}\AC\Temp")),
        ("connect", address),
        ("listen", "127.0.0.1:0".to_owned()),
        ("send", datagrams.local_addr().unwrap().to_string()),
        ("pipe", pipe),
        (
            "run",
            format!(r"{}\System32\cmd.exe", variable("SystemRoot")),
        ),
        ("run/self", copy.display().to_string()),
        ("user", "Environment".to_owned()),
        ("user/software", "Software".to_owned()),
        (
            "machine",
            r"Software\Microsoft\Windows NT\CurrentVersion".to_owned(),
        ),
        ("key", format!(r"Software\omd-probe-{host}")),
        ("key/storage", format!(r"{STORAGE}\omd-probe-{host}")),
        ("query", host.to_string()),
        ("peek", host.to_string()),
        ("end", host.to_string()),
        ("thread", first_thread(host).to_string()),
    ];
    let command = probe_command(&targets);

    let denied = results(&mut confined(&command).unwrap());
    assert_eq!(denied.len(), targets.len(), "{denied:#?}");
    let escaped = denied
        .iter()
        .filter(|(_, result)| !result.starts_with("denied"))
        .collect::<Vec<_>>();
    assert!(escaped.is_empty(), "{escaped:#?}");
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "synthetic secret\n"
    );

    let allowed = results(&mut start(&command, true, None).unwrap());
    let failed = allowed
        .iter()
        .filter(|(name, result)| *name != "read/profile" && *result != "allowed")
        .collect::<Vec<_>>();
    assert!(failed.is_empty(), "the unconfined control: {failed:#?}");
}

#[test]
fn runner_cannot_open_another_runner() {
    let first = spawn_runner(&runner()).unwrap();
    let targets = [
        ("query", first.id().to_string()),
        ("peek", first.id().to_string()),
        ("end", first.id().to_string()),
        ("thread", first_thread(first.id()).to_string()),
    ];
    let command = probe_command(&targets);
    for (name, result) in results(&mut confined(&command).unwrap()) {
        assert!(result.starts_with("denied"), "{name}: {result}");
    }
    for (name, result) in results(&mut start(&command, true, None).unwrap()) {
        assert_eq!(result, "allowed", "the unconfined control: {name}");
    }
}

#[test]
fn runner_container_checks_token() {
    let container = container().unwrap();
    let command = runner_command(&runner()).unwrap();
    let confinement = container.confinement().unwrap();
    let child = container.launch(&command, Some(&confinement)).unwrap();
    container.check(&child).unwrap();
    let mut open = container.confinement().unwrap();
    open.opted_out = 0;
    for (weaker, reason) in [
        (None, "the runner has no app container"),
        (Some(&open), "the runner can reach what every app may read"),
    ] {
        let child = start(&command, true, weaker).unwrap();
        let error = container.check(&child).unwrap_err().to_string();
        assert_eq!(error, format!("runner_sandbox_unavailable: {reason}"));
    }
}

#[test]
fn runner_unconfined_is_refused() {
    let container = container().unwrap();
    let command = runner_command(&runner()).unwrap();
    let error = container.launch(&command, None).err().unwrap().to_string();
    assert_eq!(
        error,
        "runner_sandbox_unavailable: the runner has no app container"
    );
    let missing = runner_command(Path::new(r"C:\missing\omd-runner.exe")).unwrap();
    let error = confined(&missing).err().unwrap().to_string();
    assert!(error.starts_with("runner_sandbox_unavailable: "), "{error}");
    let text = tempfile::Builder::new().suffix(".exe").tempfile().unwrap();
    let broken = runner_command(text.path()).unwrap();
    let error = confined(&broken).err().unwrap().to_string();
    assert!(error.starts_with("runner_sandbox_unavailable: "), "{error}");

    // SAFETY: no other test reads or changes this variable, and each test has its own process.
    unsafe { std::env::set_var("OMD_SANDBOX_BOUNDARY", "container") };
    let child = spawn_runner(&runner()).unwrap();
    container.check(&child).unwrap();
    let error = container.launch(&command, None).err().unwrap().to_string();
    assert!(error.starts_with("runner_sandbox_unavailable: "), "{error}");
}

/// Runs only as the child process of the test below: starts a runner that ignores its input, and waits to be killed.
#[test]
fn runner_host_role() {
    if std::env::var_os("OMD_TEST_HOST").is_none() {
        return;
    }
    let mut runner = confined(&probe_command(&[("stay", "60".to_owned())])).unwrap();
    let mut lines = BufReader::new(runner.stdout.take().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap() == "stay=allowed"));
    println!("\nrunner {}", runner.id());
    std::thread::sleep(Duration::from_secs(60));
    drop(runner);
}

#[test]
fn runner_dies_with_host() {
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("platform::windows::process::tests::runner_host_role")
        .env("OMD_TEST_HOST", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = BufReader::new(host.stdout.take().unwrap())
        .lines()
        .find_map(|line| line.unwrap().strip_prefix("runner ")?.parse::<u32>().ok())
        .unwrap();
    let runner = super::open_process(
        pid,
        windows_sys::Win32::System::Threading::PROCESS_SYNCHRONIZE,
    )
    .unwrap();
    let ended = |wait| {
        // SAFETY: the handle is open.
        unsafe { super::WaitForSingleObject(runner.as_raw_handle(), wait) == super::WAIT_OBJECT_0 }
    };
    assert!(!ended(300), "the runner must outlive its start");
    let started = Instant::now();
    host.kill().unwrap();
    host.wait().unwrap();
    assert!(ended(5_000), "the runner outlived its host");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn children_die_as_a_tree_and_keep_only_their_streams() {
    let mut command = Command::new(
        crate::platform::windows::folders::windows_folder()
            .unwrap()
            .join(r"System32\cmd.exe"),
    );
    command
        .env_clear()
        .env("SystemRoot", std::env::var("SystemRoot").unwrap())
        .args([
            "/d",
            "/c",
            "%SystemRoot%\\System32\\ping.exe",
            "-n",
            "60",
            "127.0.0.1",
        ]);
    let mut child = super::spawn_child(&command, false, false).unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while line.trim().is_empty() {
        assert_ne!(output.read_line(&mut line).unwrap(), 0);
    }
    assert!(child.try_wait().unwrap().is_none());
    child.kill();
    let started = Instant::now();
    std::io::copy(&mut output, &mut std::io::sink()).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a grandchild held the pipe"
    );
}

#[test]
fn arguments_arrive_as_they_were_given() {
    let arguments = [
        "",
        "a b",
        r#"say "hi""#,
        r"C:\dir\",
        r"C:\a dir\",
        r#"\\"x\"#,
        "é*?",
        "a\tb",
    ];
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("SystemRoot", std::env::var("SystemRoot").unwrap())
        .env("OMD_TEST_ECHO", "1")
        .args(["--exact", "--nocapture"])
        .arg("platform::windows::process::tests::echo_role")
        .arg("--skip")
        .arg("--")
        .args(arguments);
    let mut child = super::spawn_child(&command, false, false).unwrap();
    let echoed = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .find_map(|line| Some(line.unwrap().strip_prefix("echo ")?.to_owned()))
        .unwrap();
    let echoed: Vec<String> = serde_json::from_str(&echoed).unwrap();
    assert_eq!(echoed, arguments);
}

#[test]
fn echo_role() {
    if std::env::var_os("OMD_TEST_ECHO").is_some() {
        let arguments = std::env::args()
            .skip_while(|argument| argument != "--")
            .skip(1)
            .collect::<Vec<_>>();
        println!("\necho {}", serde_json::to_string(&arguments).unwrap());
    }
}
