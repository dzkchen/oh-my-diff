use std::fs;
use std::io;
use std::io::Write;
use std::net::TcpListener;
use std::net::TcpStream;
use std::net::UdpSocket;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN_IF;
use windows_sys::Wdk::Storage::FileSystem::NtCreateFile;
use windows_sys::Wdk::System::Registry::NtCreateKey;
use windows_sys::Wdk::System::Registry::NtDeleteKey;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Foundation::NTSTATUS;
use windows_sys::Win32::Foundation::OBJ_CASE_INSENSITIVE;
use windows_sys::Win32::Foundation::RtlNtStatusToDosError;
use windows_sys::Win32::Foundation::UNICODE_STRING;
use windows_sys::Win32::Storage::FileSystem::DELETE;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Memory::CreateFileMappingW;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows_sys::Win32::System::Registry::KEY_READ;
use windows_sys::Win32::System::Registry::KEY_WRITE;
use windows_sys::Win32::System::Registry::REG_CREATED_NEW_KEY;
use windows_sys::Win32::System::Registry::RegCloseKey;
use windows_sys::Win32::System::Registry::RegOpenKeyExW;
use windows_sys::Win32::System::Threading::CreateProcessW;
use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::System::Threading::OpenThread;
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;
use windows_sys::Win32::System::Threading::PROCESS_VM_READ;
use windows_sys::Win32::System::Threading::STARTUPINFOW;
use windows_sys::Win32::System::Threading::THREAD_TERMINATE;
use windows_sys::Win32::System::Threading::TerminateProcess;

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

fn native(name: &str, open: impl FnOnce(&OBJECT_ATTRIBUTES) -> NTSTATUS) -> io::Result<()> {
    let name = name.encode_utf16().collect::<Vec<_>>();
    let length = size_of_val(name.as_slice()) as u16;
    let text = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: null_mut(),
        ObjectName: &text,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: null_mut(),
        SecurityQualityOfService: null_mut(),
    };
    match open(&attributes) {
        status if status >= 0 => Ok(()),
        // SAFETY: the call only maps one code to another.
        status => Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        )),
    }
}

/// Opens a registry key for writing by its full name, which needs no right to the keys above it.
fn key_creates(name: &str) -> io::Result<()> {
    let (mut key, mut made) = (null_mut(), 0);
    native(name, |attributes| {
        // SAFETY: the name outlives the call and both results are writable.
        unsafe {
            NtCreateKey(
                &mut key,
                KEY_WRITE | DELETE,
                attributes,
                0,
                null_mut(),
                0,
                &mut made,
            )
        }
    })?;
    // SAFETY: the key is open, deleted only if it was made here, and closed once.
    unsafe {
        if made == REG_CREATED_NEW_KEY {
            NtDeleteKey(key);
        }
        CloseHandle(key);
    }
    Ok(())
}

/// Asks the network driver itself for a TCP socket, below every socket library.
fn network_opens() -> io::Result<()> {
    let mut request = vec![0, 0x0020_0f00];
    request.extend(
        b"AfdOpenPacketXX\0"
            .as_chunks()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word)),
    );
    request.extend([0, 0, 2, 1, 6, 0, 0, 0]);
    let mut file = null_mut();
    let mut block = IO_STATUS_BLOCK::default();
    native(r"\Device\Afd\Endpoint", |attributes| {
        // SAFETY: every pointer outlives the call.
        unsafe {
            NtCreateFile(
                &mut file,
                GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE,
                attributes,
                &mut block,
                null_mut(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_OPEN_IF,
                0,
                request.as_ptr().cast(),
                size_of_val(request.as_slice()) as u32,
            )
        }
    })?;
    opened(file)
}

/// Leaves named shared memory of `size` bytes open for as long as the program lives.
fn section_stays(name: Option<&str>, size: u32) -> io::Result<()> {
    let name = name.map(wide);
    // SAFETY: the name ends in a NUL.
    let section = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            null_mut(),
            PAGE_READWRITE,
            0,
            size,
            name.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
        )
    };
    if section.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Leaves a named pipe open for as long as the program lives.
fn pipe_stays(name: &str) -> io::Result<()> {
    let name = wide(name);
    // SAFETY: the name ends in a NUL.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            0,
            4,
            64,
            64,
            0,
            null_mut(),
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Starts a program that ends at once, without the checks the standard library makes first.
fn starts(program: &str) -> io::Result<()> {
    let (application, mut line) = (wide(program), wide("probe /d /c exit"));
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: both strings end in a NUL and the handles a success returns are closed below.
    let started = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null_mut(),
            null_mut(),
            0,
            DETACHED_PROCESS,
            null_mut(),
            null_mut(),
            &startup,
            &mut process,
        )
    };
    if started == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the process was just started and both handles are closed once.
    unsafe {
        TerminateProcess(process.hProcess, 0);
        CloseHandle(process.hThread);
    }
    opened(process.hProcess)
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
            "run" => report(name, move || starts(&value)),
            "stay" => {
                println!("stay=allowed");
                std::thread::sleep(std::time::Duration::from_secs(id.into()));
            }
            "user" => report(name, move || key_opens(HKEY_CURRENT_USER, &value)),
            "machine" => report(name, move || key_opens(HKEY_LOCAL_MACHINE, &value)),
            "key" => report(name, move || key_creates(&value)),
            "network" => report(name, network_opens),
            "memory" => report(name, move || section_stays(None, id)),
            "section" => report(name, move || section_stays(Some(&value), 4096)),
            "serve" => report(name, move || pipe_stays(&value)),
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
