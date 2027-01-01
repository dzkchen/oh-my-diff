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
            "answer" => answer(value),
            "serve" => {
                let (port, ended) = value.split_once(" until ").unwrap();
                TcpListener::bind("127.0.0.1:0").and_then(|listener| {
                    let address = listener.local_addr()?.to_string();
                    std::fs::write(format!("{port}.new"), address)?;
                    std::fs::rename(format!("{port}.new"), port)?;
                    while !Path::new(ended).exists() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Ok(())
                })
            }
            "temporary" => {
                assert_eq!(std::env::temp_dir(), Path::new(value));
                std::fs::write(std::env::temp_dir().join("temporary"), "")
            }
            "terminal" => outside::terminal(Path::new(value)),
            "interrupted" => outside::interrupted(Path::new(value)),
            "window" => outside::window(value),
            "note" => {
                let (note, window) = value.split_once(" has ").unwrap();
                outside::window(window).and_then(|()| std::fs::write(note, ""))
            }
            "desktop" => {
                let (desktop, window) = value.split_once(" has ").unwrap();
                outside::on_desktop(desktop, window)
            }
            "service" => outside::service(value),
            "credential" => outside::credential(value),
            "starter" => outside::starter(),
            "user" => outside::user(),
            "signin" => outside::signin(value),
            "seal" => outside::seal(),
            _ => panic!("{step}"),
        };
        match result {
            Ok(()) => println!("@allowed {step}"),
            Err(error) => println!("@denied {step} @ {error}"),
        }
    }
}

/// What a program could reach beyond files and the network.
mod outside {
    use super::STEPS;
    use std::fs::File;
    use std::io;
    use std::path::Path;
    use std::process::Command;
    use std::ptr::null;
    use std::ptr::null_mut;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use std::time::Instant;
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    use windows_sys::Wdk::System::Threading::ProcessBasicInformation;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::Authentication::Identity::AcquireCredentialsHandleW;
    use windows_sys::Win32::Security::Authentication::Identity::InitializeSecurityContextW;
    use windows_sys::Win32::Security::Authentication::Identity::SECBUFFER_TOKEN;
    use windows_sys::Win32::Security::Authentication::Identity::SECPKG_CRED_OUTBOUND;
    use windows_sys::Win32::Security::Authentication::Identity::SECURITY_NATIVE_DREP;
    use windows_sys::Win32::Security::Authentication::Identity::SecBuffer;
    use windows_sys::Win32::Security::Authentication::Identity::SecBufferDesc;
    use windows_sys::Win32::Security::Credentials::CRED_TYPE_GENERIC;
    use windows_sys::Win32::Security::Credentials::CredReadW;
    use windows_sys::Win32::Security::Credentials::SecHandle;
    use windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB;
    use windows_sys::Win32::Security::Cryptography::CryptProtectData;
    use windows_sys::Win32::System::Com::CLSCTX_ALL;
    use windows_sys::Win32::System::Com::CLSIDFromString;
    use windows_sys::Win32::System::Com::CoCreateInstance;
    use windows_sys::Win32::System::Com::CoInitializeEx;
    use windows_sys::Win32::System::Console::CTRL_C_EVENT;
    use windows_sys::Win32::System::Console::GenerateConsoleCtrlEvent;
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::StationsAndDesktops::GetProcessWindowStation;
    use windows_sys::Win32::System::StationsAndDesktops::GetThreadDesktop;
    use windows_sys::Win32::System::StationsAndDesktops::GetUserObjectInformationW;
    use windows_sys::Win32::System::StationsAndDesktops::UOI_NAME;
    use windows_sys::Win32::System::SystemServices::MAXIMUM_ALLOWED;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    use windows_sys::Win32::System::Threading::CREATE_UNICODE_ENVIRONMENT;
    use windows_sys::Win32::System::Threading::CreateProcessW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::System::Threading::INFINITE;
    use windows_sys::Win32::System::Threading::OpenProcess;
    use windows_sys::Win32::System::Threading::PROCESS_BASIC_INFORMATION;
    use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
    use windows_sys::Win32::System::Threading::STARTUPINFOW;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows_sys::core::GUID;

    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn done(ok: bool) -> io::Result<()> {
        if ok {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn listen() {
        unsafe extern "system" fn handler(event: u32) -> i32 {
            INTERRUPTED.store(event == CTRL_C_EVENT, Ordering::SeqCst);
            1
        }
        // SAFETY: the handler only sets a flag.
        done(unsafe { SetConsoleCtrlHandler(Some(handler), 1) } != 0).unwrap();
    }

    fn until(what: impl Fn() -> bool) -> io::Result<()> {
        let started = Instant::now();
        while !what() {
            if started.elapsed() > Duration::from_secs(20) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Runs the command in `folder/argv` in this process's console and presses Ctrl+C once it listens.
    pub fn terminal(folder: &Path) -> io::Result<()> {
        listen();
        let argv: Vec<String> =
            serde_json::from_slice(&std::fs::read(folder.join("argv"))?).unwrap();
        let screen = || File::options().read(true).write(true).open("CONOUT$");
        let mut program = Command::new(&argv[0])
            .args(&argv[1..])
            .env(STEPS, format!("interrupted {}", folder.display()))
            .stdin(File::options().read(true).write(true).open("CONIN$")?)
            .stdout(screen()?)
            .stderr(screen()?)
            .spawn()?;
        let ready = until(|| folder.join("ready").exists());
        // SAFETY: the call takes no pointers.
        let sent = done(unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) } != 0);
        let status = program.wait()?;
        ready.and(sent)?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(status.to_string()))
        }
    }

    pub fn interrupted(folder: &Path) -> io::Result<()> {
        listen();
        std::fs::write(folder.join("ready"), "")?;
        until(|| INTERRUPTED.load(Ordering::SeqCst))?;
        std::thread::sleep(Duration::from_millis(500));
        std::fs::write(folder.join("survived"), "")
    }

    pub fn window(title: &str) -> io::Result<()> {
        let title = wide(title);
        // SAFETY: the title ends in a NUL.
        done(unsafe { !FindWindowW(null(), title.as_ptr()).is_null() })
    }

    pub fn desktop() -> String {
        let name = |object| {
            let mut name = [0_u16; 256];
            let mut length = 0;
            // SAFETY: the buffer is as long as it says.
            done(
                unsafe {
                    GetUserObjectInformationW(
                        object,
                        UOI_NAME,
                        name.as_mut_ptr().cast(),
                        size_of_val(&name) as u32,
                        &mut length,
                    )
                } != 0,
            )
            .unwrap();
            String::from_utf16_lossy(&name[..length as usize / 2 - 1])
        };
        // SAFETY: both calls only return handles that stay open.
        unsafe {
            format!(
                "{}\\{}",
                name(GetProcessWindowStation()),
                name(GetThreadDesktop(GetCurrentThreadId()))
            )
        }
    }

    /// Looks for a window from a new program on that desktop.
    pub fn on_desktop(desktop: &str, window: &str) -> io::Result<()> {
        let program = std::env::current_exe()?;
        let mut line = wide(&format!(
            "\"{}\" --exact probe --nocapture",
            program.display()
        ));
        let mut desktop = wide(desktop);
        let note = std::env::temp_dir().join("note");
        let _ = std::fs::remove_file(&note);
        let environment = std::env::vars()
            .filter(|(name, _)| name != STEPS)
            .chain([(
                STEPS.to_owned(),
                format!("note {} has {window}", note.display()),
            )])
            .flat_map(|(name, value)| wide(&format!("{name}={value}")))
            .chain([0])
            .collect::<Vec<_>>();
        // SAFETY: every string ends in a NUL and outlives the call, and both handles are closed once.
        unsafe {
            let mut startup: STARTUPINFOW = std::mem::zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.lpDesktop = desktop.as_mut_ptr();
            let mut started: PROCESS_INFORMATION = std::mem::zeroed();
            done(
                CreateProcessW(
                    null(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    null(),
                    &startup,
                    &mut started,
                ) != 0,
            )?;
            WaitForSingleObject(started.hProcess, INFINITE);
            CloseHandle(started.hProcess);
            CloseHandle(started.hThread);
        }
        std::fs::metadata(note).map(|_| ())
    }

    /// Reaches a program that already runs outside and starts others when asked.
    pub fn service(class: &str) -> io::Result<()> {
        let mut id = GUID::from_u128(0);
        let unknown = GUID::from_u128(0x0000_0000_0000_0000_C000_0000_0000_0046);
        let mut object = null_mut();
        let class = wide(class);
        // SAFETY: the text ends in a NUL, and the object lives until this process ends.
        let result = unsafe {
            let ready = CoInitializeEx(null(), 0);
            if ready < 0 {
                return Err(io::Error::from_raw_os_error(ready));
            }
            CLSIDFromString(class.as_ptr(), &mut id);
            CoCreateInstance(&id, null_mut(), CLSCTX_ALL, &unknown, &mut object)
        };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }

    pub fn credential(target: &str) -> io::Result<()> {
        let target = wide(target);
        let mut credential = null_mut();
        // SAFETY: the name ends in a NUL.
        done(unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } != 0)
    }

    pub fn user() -> io::Result<()> {
        let mut name = [0_u16; 257];
        let mut length = name.len() as u32;
        // SAFETY: the buffer has the length passed with it.
        done(unsafe { GetUserNameW(name.as_mut_ptr(), &mut length) } != 0)
    }

    /// Proves to a server who the user is, without asking them.
    pub fn signin(protocol: &str) -> io::Result<()> {
        let (protocol, server) = (wide(protocol), wide("HTTP/omd-sandbox-test"));
        let mut token = [0_u8; 8192];
        let mut buffer = SecBuffer {
            cbBuffer: token.len() as u32,
            BufferType: SECBUFFER_TOKEN,
            pvBuffer: token.as_mut_ptr().cast(),
        };
        let mut output = SecBufferDesc {
            ulVersion: 0,
            cBuffers: 1,
            pBuffers: &mut buffer,
        };
        let mut credentials = SecHandle::default();
        let mut context = SecHandle::default();
        let (mut attributes, mut expiry) = (0, 0);
        // SAFETY: the names end in a NUL, and every buffer outlives the calls.
        let result = unsafe {
            let acquired = AcquireCredentialsHandleW(
                null(),
                protocol.as_ptr(),
                SECPKG_CRED_OUTBOUND,
                null(),
                null(),
                None,
                null(),
                &mut credentials,
                &mut expiry,
            );
            if acquired < 0 {
                return Err(io::Error::from_raw_os_error(acquired));
            }
            InitializeSecurityContextW(
                &credentials,
                null(),
                server.as_ptr(),
                0,
                0,
                SECURITY_NATIVE_DREP,
                null(),
                0,
                &mut context,
                &mut output,
                &mut attributes,
                &mut expiry,
            )
        };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }

    /// Uses the key that also opens what browsers and other programs store for the user.
    pub fn seal() -> io::Result<()> {
        let data = CRYPT_INTEGER_BLOB {
            cbData: 1,
            pbData: [0_u8].as_mut_ptr(),
        };
        let mut sealed = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: the input outlives the call, and the output lives until this process ends.
        done(
            unsafe { CryptProtectData(&data, null(), null(), null(), null(), 0, &mut sealed) } != 0,
        )
    }

    /// Opens the process that started this one, which in the sandbox still has the rights this one lost.
    pub fn starter() -> io::Result<()> {
        let mut own = PROCESS_BASIC_INFORMATION {
            ExitStatus: 0,
            PebBaseAddress: null_mut(),
            AffinityMask: 0,
            BasePriority: 0,
            UniqueProcessId: 0,
            InheritedFromUniqueProcessId: 0,
        };
        // SAFETY: the class fills this structure; the handle is closed once.
        unsafe {
            let status = NtQueryInformationProcess(
                GetCurrentProcess(),
                ProcessBasicInformation,
                (&raw mut own).cast(),
                size_of_val(&own) as u32,
                null_mut(),
            );
            assert!(status >= 0 && own.InheritedFromUniqueProcessId != 0);
            let starter = OpenProcess(MAXIMUM_ALLOWED, 0, own.InheritedFromUniqueProcessId as u32);
            done(!starter.is_null())?;
            CloseHandle(starter);
        }
        Ok(())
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

/// Talks to itself over an address of this computer, as `asyncio` and local servers do.
fn answer(address: &str) -> io::Result<()> {
    let listener = TcpListener::bind(address)?;
    let _client = TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_secs(2))?;
    listener.accept().map(|_| ())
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
            read: vec![self.root.join("project"), self.root.join("scratch")],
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
            .env("TEMP", self.root.join("scratch"))
            .env("TMP", self.root.join("scratch"))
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
        read: vec![fixture.root.join("project")],
        ..fixture.policy()
    };
    denied.push(notes);
    denied.push(format!("list {}", fixture.path("")));
    denied.push(format!("list {}", program.parent().unwrap().display()));
    fixture.check(
        &limited,
        &[format!("read {}", fixture.path("project/a.txt"))],
        &denied,
    );
}

/// A spare drive letter that leads to a folder.
struct Drive(String);

impl Drive {
    fn to(folder: &str) -> Self {
        let name = ('G'..='Z')
            .map(|letter| format!("{letter}:"))
            .find(|name| {
                !Path::new(&format!("{name}\\")).exists()
                    && Command::new("subst")
                        .args([name, folder])
                        .status()
                        .unwrap()
                        .success()
            })
            .unwrap();
        Self(name)
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        let _ = Command::new("subst").args([&self.0, "/d"]).status();
    }
}

#[test]
fn windows_sandbox_sees_through_links_and_drive_letters() {
    let fixture = Fixture::new();
    for folder in ["moved", "store/inner"] {
        std::fs::create_dir(fixture.path(folder)).unwrap();
    }
    std::fs::write(fixture.path("store/inner/secret.txt"), "planted").unwrap();
    let made = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .args([fixture.path("linked"), fixture.path("moved")])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let mut policy = fixture.policy();
    policy.write.push(fixture.root.join("moved"));
    policy.protected.push(fixture.root.join("linked/later.txt"));
    let project = Drive::to(&fixture.path("project"));
    let inner = Drive::to(&fixture.path("store/inner"));
    fixture.check(
        &policy,
        &[
            format!("read {}\\a.txt", project.0),
            format!("write {}", fixture.path("project/new.txt")),
            format!("write {}", fixture.path("moved/other.txt")),
        ],
        &[
            format!("write {}", fixture.path("moved/later.txt")),
            format!("write {}", fixture.path("linked/later.txt")),
            format!("read {}\\secret.txt", inner.0),
            format!("read {}", fixture.path("store/inner/secret.txt")),
        ],
    );
}

/// A refused download leaves an empty job behind, and Windows allows each user 60.
struct Jobs(String);

impl Jobs {
    fn left(&self) -> String {
        let count = format!(
            "@(Get-BitsTransfer | Where-Object DisplayName -eq {}).Count",
            self.0
        );
        let output = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &count])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        let clear = format!("Get-BitsTransfer -Name {} | Remove-BitsTransfer", self.0);
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &clear])
            .output();
    }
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
            format!("temporary {}", fixture.path("scratch")),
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
fn windows_sandbox_keeps_folders_above_protected_paths() {
    let fixture = Fixture::new();
    std::fs::create_dir_all(fixture.root.join("outside/deep/er")).unwrap();
    let policy = Policy {
        write: vec![fixture.root.clone(), fixture.root.join("project")],
        protected: vec![
            fixture.root.join("outside/deep/secret.txt"),
            fixture.root.join("OUTSIDE/deep/er/secret.txt"),
        ],
        ..fixture.policy()
    };
    let moved = |from: &str| {
        format!(
            "move {} to {}",
            fixture.path(from),
            fixture.path("elsewhere")
        )
    };
    fixture.check(
        &policy,
        &[
            format!("write {}", fixture.path("outside/deep/new")),
            format!("folder {}", fixture.path("free")),
            moved("free"),
        ],
        &["outside", "outside/deep", "outside/deep/er", "project"].map(moved),
    );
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
        let kept = folder.join(".git").exists();
        std::fs::write(fixture.root.join("ended"), "").unwrap();
        assert!(kept, "another command still needs it");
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
    let outside = ["tcp 1.1.1.1:443", "udp 1.1.1.1:53"].map(str::to_owned);
    let own = ["answer 127.0.0.1:0", "answer [::1]:0"].map(str::to_owned);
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
        &own,
        &[local.clone(), outside.to_vec()].concat(),
    );
    let loopback = Policy {
        loopback: true,
        ..fixture.policy()
    };
    fixture.check(&loopback, &[local.as_slice(), &own].concat(), &outside);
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
        &[
            local,
            outside.to_vec(),
            vec!["resolve example.com".to_owned()],
        ]
        .concat(),
    );
}

#[test]
fn windows_sandbox_keeps_servers_to_themselves() {
    let fixture = Fixture::new();
    let reached = |loopback: bool| {
        let name = format!("scratch/port-{loopback}");
        let (port, ended) = (fixture.path(&name), fixture.path(&format!("{name}-ended")));
        let serving = Policy {
            loopback,
            ..fixture.policy()
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                fixture.check(&serving, &[format!("serve {port} until {ended}")], &[]);
            });
            for _ in 0..1000 {
                if Path::new(&port).exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let step = [format!("tcp {}", std::fs::read_to_string(&port).unwrap())];
            let host = fixture.probe(None, &step)[&step[0]];
            let other = fixture.probe(Some(&fixture.policy()), &step)[&step[0]];
            std::fs::write(&ended, "").unwrap();
            [host, other]
        })
    };
    assert_eq!(reached(false), [false, false]);
    assert!(
        reached(true)[0],
        "the host must reach a server that asked for it"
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
    let steps = [
        "service {9BA05972-F6A8-11CF-A442-00A0C90A8F39}",
        &format!("credential {}", target.0),
        "starter own",
        "signin NTLM",
        "signin Negotiate",
        "seal own",
    ]
    .map(str::to_owned);
    for (step, allowed) in fixture.probe(None, &steps) {
        assert!(allowed, "{step} must work outside the sandbox");
    }
    fixture.check(&fixture.policy(), &["user own".to_owned()], &steps);
}

/// Each line asks something that runs outside to start a program or fetch a file, and says whether it agreed.
const REQUESTS: &str = r#"
$ErrorActionPreference = 'Stop'
function Request($name, $request) { try { $null = & $request; "@$name allowed" } catch { "@$name denied" } }
"@sum $((1..4 | Measure-Object -Sum).Sum)"
Request 'task' {
    $tasks = New-Object -ComObject Schedule.Service
    $tasks.Connect()
    $task = $tasks.NewTask(0)
    $task.Actions.Create(0).Path = 'cmd.exe'
    $folder = $tasks.GetFolder('\')
    $folder.RegisterTaskDefinition($env:REQUEST, $task, 6, $null, $null, 3)
    $folder.DeleteTask($env:REQUEST, 0)
}
Request 'wmi' {
    $made = Invoke-CimMethod Win32_Process Create -Arguments @{ CommandLine = 'cmd.exe /d /c exit' }
    if ($made.ReturnValue) { throw 'refused' }
}
Request 'download' {
    $job = Start-BitsTransfer $env:REQUEST_URL "$env:TEMP\fetched" -Asynchronous -DisplayName $env:REQUEST
    Remove-BitsTransfer $job
}
if ($env:REQUEST_LINK) { Request 'link' { Start-Process $env:REQUEST_URL } }
"#;

#[test]
fn windows_sandbox_runs_powershell_without_a_way_out() {
    let fixture = Fixture::new();
    let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
        .display()
        .to_string();
    let script = fixture.path("project/requests.ps1");
    std::fs::write(&script, REQUESTS).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let jobs = Jobs(format!("omd-sandbox-test-{}", std::process::id()));
    let answers = |policy: Option<Policy>, argv: &[&str]| {
        let argv = argv.iter().map(|argument| (*argument).to_owned()).collect();
        let argv: Vec<String> = match &policy {
            Some(policy) => policy
                .wrap(Path::new(env!("CARGO_BIN_EXE_omd-sandbox")), argv)
                .unwrap(),
            None => argv,
        };
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env("REQUEST", &jobs.0)
            .env("REQUEST_URL", &url)
            .env("TEMP", fixture.root.join("scratch"))
            .env("TMP", fixture.root.join("scratch"))
            .current_dir(fixture.root.join("project"))
            .stdin(std::process::Stdio::null());
        if policy.is_some() {
            command.env("REQUEST_LINK", "1");
        }
        let output = command.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let answers = text
            .lines()
            .filter_map(|line| line.strip_prefix('@'))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(!answers.is_empty(), "{output:?}");
        answers
    };
    let direct = [
        &shell,
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        &script,
    ];
    assert_eq!(
        answers(None, &direct),
        ["sum 10", "task allowed", "wmi allowed", "download allowed"],
        "every request must work outside the sandbox"
    );
    let refused = [
        "sum 10",
        "task denied",
        "wmi denied",
        "download denied",
        "link denied",
    ];
    let loopback = Policy {
        loopback: true,
        ..fixture.policy()
    };
    let system = std::env::var("SystemRoot").unwrap();
    let nested = format!(r"{system}\System32\cmd.exe");
    let nested = [&[nested.as_str(), "/d", "/c"], direct.as_slice()].concat();
    assert_eq!(answers(Some(fixture.policy()), &direct), refused);
    assert_eq!(answers(Some(loopback), &direct), refused);
    assert_eq!(answers(Some(fixture.policy()), &nested), refused);
    assert_eq!(jobs.left(), "0", "a refused download must leave no job");
}

#[test]
fn windows_sandbox_hides_the_desktop() {
    use windows_sys::Win32::UI::WindowsAndMessaging::CreateWindowExW;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
    let fixture = Fixture::new();
    let title = format!("omd-sandbox-test-{}", std::process::id());
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let (class, name) = (wide("STATIC"), wide(&title));
    // SAFETY: both strings end in a NUL, and this thread destroys the window below.
    let window = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!window.is_null());
    let steps = [
        format!("window {title}"),
        format!("desktop {} has {title}", outside::desktop()),
    ];
    for (step, allowed) in fixture.probe(None, &steps) {
        assert!(allowed, "{step} must work outside the sandbox");
    }
    fixture.check(&fixture.policy(), &[], &steps);
    // SAFETY: this thread made the window.
    unsafe { DestroyWindow(window) };
}

#[test]
fn windows_sandbox_leaves_interrupts_to_the_program() {
    use std::os::windows::process::CommandExt;
    let fixture = Fixture::new();
    let program = std::env::current_exe().unwrap().display().to_string();
    let argv = fixture
        .policy()
        .wrap(
            Path::new(env!("CARGO_BIN_EXE_omd-sandbox")),
            [&program, "--exact", "probe", "--nocapture"]
                .map(str::to_owned)
                .into(),
        )
        .unwrap();
    let scratch = fixture.root.join("scratch");
    std::fs::write(scratch.join("argv"), serde_json::to_vec(&argv).unwrap()).unwrap();
    let output = Command::new(program)
        .args(["--exact", "probe", "--nocapture"])
        .env(STEPS, format!("terminal {}", scratch.display()))
        .current_dir(fixture.root.join("project"))
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("@allowed terminal"), "{text}");
    assert!(scratch.join("survived").exists(), "{text}");
}
