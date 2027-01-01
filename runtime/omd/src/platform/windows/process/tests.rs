use super::Child;
use super::container::confined;
use super::container::container;
use super::container::runner_command;
use super::container::spawn_runner;
use super::start;
use std::collections::BTreeMap;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::ptr::null_mut;
use std::time::Duration;
use std::time::Instant;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Security::CreateWellKnownSid;
use windows_sys::Win32::Security::SID_AND_ATTRIBUTES;
use windows_sys::Win32::Security::WinCapabilityInternetClientSid;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Diagnostics::ToolHelp::CreateToolhelp32Snapshot;
use windows_sys::Win32::System::Diagnostics::ToolHelp::TH32CS_SNAPTHREAD;
use windows_sys::Win32::System::Diagnostics::ToolHelp::THREADENTRY32;
use windows_sys::Win32::System::Diagnostics::ToolHelp::Thread32First;
use windows_sys::Win32::System::Diagnostics::ToolHelp::Thread32Next;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_PROCESS_MEMORY;
use windows_sys::Win32::System::JobObjects::JOBOBJECT_EXTENDED_LIMIT_INFORMATION;
use windows_sys::Win32::System::JobObjects::JobObjectExtendedLimitInformation;
use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;
use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
use windows_sys::Win32::System::SystemServices::SE_GROUP_ENABLED;
use windows_sys::Win32::System::Threading::GetProcessMitigationPolicy;
use windows_sys::Win32::System::Threading::ProcessChildProcessPolicy;
use windows_sys::Win32::System::Threading::ProcessControlFlowGuardPolicy;
use windows_sys::Win32::System::Threading::ProcessExtensionPointDisablePolicy;
use windows_sys::Win32::System::Threading::ProcessFontDisablePolicy;
use windows_sys::Win32::System::Threading::ProcessImageLoadPolicy;
use windows_sys::Win32::System::Threading::ProcessStrictHandleCheckPolicy;
use windows_sys::Win32::System::Threading::ProcessSystemCallDisablePolicy;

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
    container().unwrap();
    let package = format!(r"{local}\Packages\ohmydiff.runner");
    let user = format!(
        r"\Registry\User\{}",
        crate::platform::windows::access::user_sid().unwrap()
    );
    let reports = r"C:\ProgramData\Microsoft\Windows\WER";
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
        ("create/reports", format!(r"{reports}\Temp")),
        ("create/queue", format!(r"{reports}\ReportQueue")),
        ("network", String::new()),
        ("section", format!("omd-probe-{host}")),
        ("serve", format!(r"\\.\pipe\omd-probe-{host}-own")),
        ("serve/local", format!(r"\\.\pipe\LOCAL\omd-probe-{host}")),
        ("key", format!(r"{user}\Software\omd-probe-{host}")),
        (
            "key/storage",
            format!(
                r"{user}_Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Storage\ohmydiff.runner"
            ),
        ),
        (
            "key/open",
            format!(
                r"\Registry\Machine\SOFTWARE\Microsoft\Windows\CurrentVersion\PlayReady\Troubleshooter\omd-probe-{host}"
            ),
        ),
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

    let optional = ["read/profile", "create/reports", "create/queue", "key/open"];
    let allowed = results(&mut start(&command, true, true, None).unwrap());
    let failed = allowed
        .iter()
        .filter(|(name, result)| !optional.contains(&name.as_str()) && *result != "allowed")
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
    for (name, result) in results(&mut start(&command, true, true, None).unwrap()) {
        assert_eq!(result, "allowed", "the unconfined control: {name}");
    }
}

#[test]
fn runner_shared_memory_counts() {
    for (size, over) in [(64_u32 << 20, false), (600 << 20, true)] {
        let mut child = confined(&probe_command(&[("memory", size.to_string())])).unwrap();
        assert_eq!(results(&mut child)["memory"], "allowed");
        let bytes = super::footprint(child.id()).unwrap();
        assert!(bytes >= size.into(), "{bytes}");
        assert_eq!(bytes > 512 << 20, over, "{bytes}");
    }
}

#[test]
fn runner_keeps_every_restriction() {
    let child = spawn_runner(&runner()).unwrap();
    for (policy, expected) in [
        (ProcessStrictHandleCheckPolicy, 0b11),
        (ProcessSystemCallDisablePolicy, 0b1),
        (ProcessExtensionPointDisablePolicy, 0b1),
        (ProcessControlFlowGuardPolicy, 0b1),
        (ProcessFontDisablePolicy, 0b1),
        (ProcessImageLoadPolicy, 0b111),
        (ProcessChildProcessPolicy, 0b1),
    ] {
        let mut flags = 0_u32;
        // SAFETY: each of these policies is one word of flags.
        let known = unsafe {
            GetProcessMitigationPolicy(
                child.tree.process.as_raw_handle(),
                policy,
                (&raw mut flags).cast(),
                size_of::<u32>(),
            )
        };
        assert_ne!(known, 0, "{policy}");
        assert_eq!(flags & expected, expected, "policy {policy}: {flags:#b}");
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: the structure is writable and passed with its size.
    let known = unsafe {
        QueryInformationJobObject(
            child.tree.job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(known, 0);
    assert_eq!(
        limits.BasicLimitInformation.LimitFlags,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
    );
    assert_eq!(limits.BasicLimitInformation.ActiveProcessLimit, 1);
    assert_eq!(limits.ProcessMemoryLimit, 1 << 30);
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
    let mut writing = container.confinement().unwrap();
    writing.token = None;
    let mut internet = [0_u64; 9];
    let mut size = size_of_val(&internet) as u32;
    // SAFETY: `internet` holds the largest SID.
    unsafe {
        assert_ne!(
            CreateWellKnownSid(
                WinCapabilityInternetClientSid,
                null_mut(),
                internet.as_mut_ptr().cast(),
                &mut size,
            ),
            0
        );
    }
    let mut online = container.confinement().unwrap();
    let mut capability = SID_AND_ATTRIBUTES {
        Sid: internet.as_mut_ptr().cast(),
        Attributes: SE_GROUP_ENABLED as u32,
    };
    online.capabilities.Capabilities = &mut capability;
    online.capabilities.CapabilityCount = 1;
    for (weaker, reason) in [
        (None, "the runner has no app container"),
        (Some(&open), "the runner can reach what every app may read"),
        (Some(&writing), "the runner can write where every app may"),
        (Some(&online), "the runner has a capability"),
    ] {
        let child = start(&command, true, true, weaker).unwrap();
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

thread_local! {
    static COPIES: std::cell::RefCell<Option<Vec<OwnedHandle>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn keep_copies(ends: [&OwnedHandle; 3]) {
    COPIES.with_borrow_mut(|copies| {
        if let Some(copies) = copies {
            copies.extend(ends.map(|end| end.try_clone().unwrap()));
        }
    });
}

/// Starts `cmd` with a copy of each of its ends of the pipes left open here, as another program starting at the same moment can inherit them.
fn started_with_stray_copies(script: &str) -> (Child, Vec<OwnedHandle>) {
    let mut command = Command::new(
        crate::platform::windows::folders::windows_folder()
            .unwrap()
            .join(r"System32\cmd.exe"),
    );
    command.env_clear().args(["/d", "/c", script]);
    COPIES.set(Some(Vec::new()));
    let child = super::spawn_child(&command, true, false).unwrap();
    let copies = COPIES.take().unwrap();
    assert_eq!(copies.len(), 3);
    (child, copies)
}

#[test]
fn pipes_end_with_their_program_whoever_still_holds_them() {
    let (mut child, _copies) = started_with_stray_copies("echo text& exit 3");
    let started = Instant::now();
    let mut text = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text.trim(), "text");
    let mut errors = Vec::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut errors)
        .unwrap();
    assert!(errors.is_empty());
    let error = child
        .stdin
        .take()
        .unwrap()
        .write_all(&[b'x'; 1 << 20])
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    assert_eq!(child.wait().unwrap().code(), Some(3));
    assert!(started.elapsed() < Duration::from_secs(5));

    let (mut child, _copies) = started_with_stray_copies("for /L %i in (1,0,2) do @rem");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(&[b' '; 1 << 20]));
        let reader = scope.spawn(move || std::io::copy(&mut stdout, &mut std::io::sink()));
        std::thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none());
        child.kill();
        let started = Instant::now();
        let _ = writer.join().unwrap();
        reader.join().unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
    });
}

#[test]
fn a_large_exchange_arrives_whole() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("SystemRoot", std::env::var("SystemRoot").unwrap())
        .env("OMD_TEST_COPY", "1")
        .args(["--exact", "--nocapture"])
        .arg("platform::windows::process::tests::copy_role");
    let mut child = super::spawn_child(&command, true, false).unwrap();
    let sent = (0..3_000_000_u32)
        .map(|index| b'a' + (index % 23) as u8)
        .collect::<Vec<_>>();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            stdin.write_all(&sent).unwrap();
            drop(stdin);
        });
        let mut received = Vec::new();
        stdout.read_to_end(&mut received).unwrap();
        assert!(received.windows(sent.len()).any(|window| window == sent));
    });
}

/// Runs only as the child process of the test above.
#[test]
fn copy_role() {
    if std::env::var_os("OMD_TEST_COPY").is_some() {
        std::io::copy(&mut std::io::stdin(), &mut std::io::stdout()).unwrap();
        std::process::exit(0);
    }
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

#[test]
fn a_working_folder_too_long_for_windows_is_named() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::canonical(directory.path()).unwrap();
    let start = |length: usize| {
        let mut folder = root.join("a".repeat(100));
        folder.push("b".repeat(length - folder.as_os_str().len() - 1));
        std::fs::create_dir_all(&folder).unwrap();
        let mut command = Command::new(
            crate::platform::windows::folders::windows_folder()
                .unwrap()
                .join(r"System32\where.exe"),
        );
        command.current_dir(&folder);
        super::spawn_child(&command, false, false).map(|mut child| child.wait().unwrap())
    };
    start(258).unwrap();
    let error = start(259).err().unwrap().to_string();
    assert!(error.contains("longer than 258 characters"), "{error}");
}
