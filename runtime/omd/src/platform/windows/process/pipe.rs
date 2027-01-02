use crate::platform::windows::access::Descriptor;
use crate::platform::windows::check;
use crate::platform::windows::files::is_code;
use crate::platform::windows::names::terminated;
use std::fs;
use std::hash::BuildHasher;
use std::hash::Hasher;
use std::hash::RandomState;
use std::io;
use std::io::Read;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::os::windows::io::OwnedHandle;
use std::ptr::null;
use std::ptr::null_mut;
use std::sync::Arc;
use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
use windows_sys::Win32::Foundation::ERROR_IO_PENDING;
use windows_sys::Win32::Foundation::ERROR_OPERATION_ABORTED;
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_FIRST_PIPE_INSTANCE;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::IO::CancelIoEx;
use windows_sys::Win32::System::IO::GetOverlappedResult;
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Pipes::CreateNamedPipeW;
use windows_sys::Win32::System::Pipes::PIPE_REJECT_REMOTE_CLIENTS;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::Threading::INFINITE;
use windows_sys::Win32::System::Threading::WaitForMultipleObjects;
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use windows_sys::core::BOOL;

const PIPE_BYTES: u32 = 64 << 10;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Direction {
    ToProgram,
    FromProgram,
}

/// This program's end of a stream of `program`. It ends with that program, because one started at the same moment can inherit a copy of the other end and keep it open.
pub struct Pipe {
    file: fs::File,
    ready: OwnedHandle,
    program: Arc<OwnedHandle>,
}

fn opened(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the caller passes a new handle, owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// This program's end of a new pipe, which can be waited for, and the plain end for another program.
pub(super) fn pipe(direction: Direction) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let name = terminated(format!(
        r"\\.\pipe\omd-{:016x}",
        RandomState::new().build_hasher().finish()
    ))?;
    let descriptor = Descriptor::private("", "GA")?;
    let (ours, theirs) = match direction {
        Direction::ToProgram => (PIPE_ACCESS_OUTBOUND, GENERIC_READ),
        Direction::FromProgram => (PIPE_ACCESS_INBOUND, GENERIC_WRITE | FILE_READ_ATTRIBUTES),
    };
    // SAFETY: the name ends in a NUL and the descriptor outlives both calls.
    unsafe {
        let ours = opened(CreateNamedPipeW(
            name.as_ptr(),
            ours | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BYTES,
            PIPE_BYTES,
            0,
            &descriptor.attributes(),
        ))?;
        let theirs = opened(CreateFileW(
            name.as_ptr(),
            theirs,
            0,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        ))?;
        Ok((ours, theirs))
    }
}

impl Pipe {
    pub(super) fn new(end: OwnedHandle, program: &Arc<OwnedHandle>) -> io::Result<Self> {
        Ok(Self {
            file: end.into(),
            // SAFETY: an unnamed event needs no other argument.
            ready: opened(unsafe { CreateEventW(null(), 1, 0, null()) })?,
            program: program.clone(),
        })
    }

    /// Runs one read or write to its end, or until the program ends or `going` says no.
    fn transfer(
        &self,
        going: Option<&dyn Fn() -> bool>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> BOOL,
    ) -> io::Result<usize> {
        let file = self.file.as_raw_handle();
        let mut state = OVERLAPPED {
            hEvent: self.ready.as_raw_handle(),
            ..Default::default()
        };
        let mut count = 0;
        // SAFETY: the state and the caller's buffer stay in place until the last call has seen the transfer end.
        unsafe {
            if start(file, &mut state) == 0 {
                let error = io::Error::last_os_error();
                if !is_code(&error, &[ERROR_IO_PENDING]) {
                    return Err(error);
                }
                let either = [state.hEvent, self.program.as_raw_handle()];
                let pause = if going.is_some() { 10 } else { INFINITE };
                let mut waited = WAIT_TIMEOUT;
                while waited == WAIT_TIMEOUT && going.is_none_or(|going| going()) {
                    waited = WaitForMultipleObjects(2, either.as_ptr(), 0, pause);
                }
                if waited != WAIT_OBJECT_0 {
                    CancelIoEx(file, &state);
                }
            }
            check(GetOverlappedResult(file, &state, &mut count, 1))?;
        }
        Ok(count as usize)
    }

    fn is_empty(&self) -> bool {
        let mut waiting = 0;
        // SAFETY: the pipe is open and the count is writable.
        let known = unsafe {
            PeekNamedPipe(
                self.file.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut waiting,
                null_mut(),
            )
        } != 0;
        !known || waiting == 0
    }
}

impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        loop {
            // SAFETY: the buffer holds `length` bytes.
            let read = self.transfer(None, |file, state| unsafe {
                ReadFile(file, buffer.as_mut_ptr(), length, null_mut(), state)
            });
            match read {
                Err(error) if is_code(&error, &[ERROR_BROKEN_PIPE]) => return Ok(0),
                Err(error) if is_code(&error, &[ERROR_OPERATION_ABORTED]) => {
                    if self.is_empty() {
                        return Ok(0);
                    }
                }
                read => return read,
            }
        }
    }
}

/// Writes all of `bytes`, or fails with `TimedOut` once the reader is behind and `going` says no.
pub(crate) fn write_while(
    pipe: &mut Pipe,
    mut bytes: &[u8],
    going: &dyn Fn() -> bool,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let count = pipe.send(bytes, Some(going)).map_err(|error| {
            if error.kind() == io::ErrorKind::BrokenPipe && !going() {
                io::ErrorKind::TimedOut.into()
            } else {
                error
            }
        })?;
        bytes = &bytes[count..];
    }
    Ok(())
}

impl Pipe {
    fn send(&self, bytes: &[u8], going: Option<&dyn Fn() -> bool>) -> io::Result<usize> {
        // SAFETY: the handle is open.
        if unsafe { WaitForSingleObject(self.program.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        // SAFETY: `bytes` holds `length` bytes.
        self.transfer(going, |file, state| unsafe {
            WriteFile(file, bytes.as_ptr(), length, null_mut(), state)
        })
        .map_err(|error| {
            if is_code(&error, &[ERROR_OPERATION_ABORTED]) {
                io::ErrorKind::BrokenPipe.into()
            } else {
                error
            }
        })
    }
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.send(bytes, None)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
