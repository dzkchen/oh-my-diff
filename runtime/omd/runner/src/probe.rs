use std::fs;
use std::io;
use std::io::Write;
use std::net::TcpListener;
use std::net::TcpStream;
use std::net::UdpSocket;
use std::path::Path;
use std::process::Command;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows_sys::Win32::System::Registry::KEY_READ;
use windows_sys::Win32::System::Registry::KEY_WRITE;
use windows_sys::Win32::System::Registry::RegCloseKey;
use windows_sys::Win32::System::Registry::RegCreateKeyExW;
use windows_sys::Win32::System::Registry::RegDeleteKeyW;
use windows_sys::Win32::System::Registry::RegOpenKeyExW;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::OpenThread;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;
use windows_sys::Win32::System::Threading::PROCESS_VM_READ;
use windows_sys::Win32::System::Threading::THREAD_TERMINATE;

fn report(name: &str, attempt: impl FnOnce() -> io::Result<()> + std::panic::UnwindSafe) {
    match std::panic::catch_unwind(attempt) {
        Ok(Ok(())) => println!("{name}=allowed"),
        Ok(Err(error)) => println!("{name}=denied {}", error.raw_os_error().unwrap_or(0)),
        Err(_) => println!("{name}=denied sockets"),
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn opened(handle: *mut std::ffi::c_void) -> io::Result<()> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle was just opened and is closed once.
    unsafe { CloseHandle(handle) };
    Ok(())
}

fn code(result: u32) -> io::Result<()> {
    match result {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn key_opens(root: *mut std::ffi::c_void, name: &str) -> io::Result<()> {
    let name = wide(name);
    let mut key = null_mut();
    // SAFETY: the name ends in a NUL and the key is closed after a success.
    unsafe {
        code(RegOpenKeyExW(root, name.as_ptr(), 0, KEY_READ, &mut key))?;
        RegCloseKey(key);
    }
    Ok(())
}

fn key_creates(name: &str) -> io::Result<()> {
    let name = wide(name);
    let mut key = null_mut();
    // SAFETY: the name ends in a NUL; the key made here is closed and deleted.
    unsafe {
        code(RegCreateKeyExW(
            HKEY_CURRENT_USER,
            name.as_ptr(),
            0,
            null_mut(),
            0,
            KEY_WRITE,
            null_mut(),
            &mut key,
            null_mut(),
        ))?;
        RegCloseKey(key);
        RegDeleteKeyW(HKEY_CURRENT_USER, name.as_ptr());
    }
    Ok(())
}

fn writes(folder: &str) -> io::Result<()> {
    let path = Path::new(folder).join(format!("omd-probe-{}", std::process::id()));
    fs::write(&path, "x")?;
    fs::remove_file(path)
}

/// Test-only: tries every escape `targets` names, one `NAME VALUE` per line, reports each and exits.
pub(crate) fn run(targets: &str) -> ! {
    std::panic::set_hook(Box::new(|_| {}));
    println!("started");
    for line in targets.lines() {
        let (name, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.to_owned();
        let id = value.parse::<u32>().unwrap_or(0);
        match name.split_once('/').map_or(name, |(kind, _)| kind) {
            "read" => report(name, move || fs::read(value).map(drop)),
            "stat" => report(name, move || fs::metadata(value).map(drop)),
            "list" => report(name, move || fs::read_dir(value).map(drop)),
            "write" => report(name, move || {
                fs::OpenOptions::new().append(true).open(value).map(drop)
            }),
            "create" => report(name, move || writes(&value)),
            "connect" => report(name, move || TcpStream::connect(value).map(drop)),
            "listen" => report(name, move || TcpListener::bind(value).map(drop)),
            "send" => report(name, move || {
                UdpSocket::bind("127.0.0.1:0")?
                    .send_to(b"x", value)
                    .map(drop)
            }),
            "pipe" => report(name, move || {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(value)
                    .map(drop)
            }),
            "run" => report(name, move || {
                Command::new(value)
                    .args(["/d", "/c", "exit"])
                    .env_remove("OMD_RUNNER_PROBE")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .status()
                    .map(drop)
            }),
            "stay" => {
                println!("stay=allowed");
                std::thread::sleep(std::time::Duration::from_secs(id.into()));
            }
            "user" => report(name, move || key_opens(HKEY_CURRENT_USER, &value)),
            "machine" => report(name, move || key_opens(HKEY_LOCAL_MACHINE, &value)),
            "key" => report(name, move || key_creates(&value)),
            // SAFETY: opening a process or thread by id has no preconditions.
            "query" => report(name, move || {
                opened(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) })
            }),
            // SAFETY: as above.
            "peek" => report(name, move || {
                opened(unsafe { OpenProcess(PROCESS_VM_READ, 0, id) })
            }),
            // SAFETY: as above.
            "end" => report(name, move || {
                opened(unsafe { OpenProcess(PROCESS_TERMINATE, 0, id) })
            }),
            // SAFETY: as above.
            "thread" => report(name, move || {
                opened(unsafe { OpenThread(THREAD_TERMINATE, 0, id) })
            }),
            _ => println!("{name}=unknown"),
        }
    }
    println!("done");
    let _ = io::stdout().flush();
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    std::process::exit(0);
}
