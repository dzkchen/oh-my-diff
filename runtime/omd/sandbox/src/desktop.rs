//! Keeps a program away from the user's screen, windows, clipboard and input.

use std::io;
use std::ptr::null;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::Authorization::SDDL_REVISION_1;
use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::GetTokenInformation;
use windows_sys::Win32::Security::LABEL_SECURITY_INFORMATION;
use windows_sys::Win32::Security::PSECURITY_DESCRIPTOR;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Security::SetUserObjectSecurity;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::Security::TOKEN_USER;
use windows_sys::Win32::Security::TokenUser;
use windows_sys::Win32::System::StationsAndDesktops::CreateDesktopW;
use windows_sys::Win32::System::StationsAndDesktops::CreateWindowStationW;
use windows_sys::Win32::System::StationsAndDesktops::SetProcessWindowStation;
use windows_sys::Win32::System::StationsAndDesktops::SetThreadDesktop;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::Threading::OpenProcessToken;

const STATION: u32 = 0xF_037F;
const DESKTOP: u32 = 0xF_01FF;
const USE_STATION: u32 = 0x2_0327;

pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(crate) fn new(text: &str) -> io::Result<Self> {
        let text = wide(text);
        let mut descriptor = null_mut();
        // SAFETY: the text ends in a NUL; success returns memory that this value frees.
        unsafe {
            checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ))?;
        }
        Ok(Self(descriptor))
    }

    pub(crate) fn raw(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the memory came from the conversion and is freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// Moves this process to a desktop of its own, which the programs it starts inherit. The user's window station lets in
/// every app container, so `stage` also takes away the identity it asks for.
pub(crate) fn leave() -> io::Result<()> {
    let user = user()?;
    let station = Descriptor::new(&format!(
        "D:P(A;;{STATION:#x};;;{user})(A;;{STATION:#x};;;SY)\
         (A;;{USE_STATION:#x};;;AC)(A;;{USE_STATION:#x};;;S-1-15-2-2)S:(ML;;NW;;;LW)"
    ))?;
    let desktop = Descriptor::new(&format!(
        "D:P(A;;{DESKTOP:#x};;;{user})(A;;{DESKTOP:#x};;;SY)\
         (A;;{DESKTOP:#x};;;AC)(A;;{DESKTOP:#x};;;S-1-15-2-2)S:(ML;;NW;;;LW)"
    ))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: desktop.raw(),
        bInheritHandle: 0,
    };
    let name = wide(&format!("omd-{}", std::process::id()));
    // SAFETY: the name ends in a NUL and the descriptors outlive the calls. This thread has no window, and both handles
    // stay open because the desktop has to last as long as this process.
    unsafe {
        // Only an administrator may name a station; Windows gives an unnamed one to the whole logon session.
        let created = CreateWindowStationW(null(), 0, STATION, null());
        present(created)?;
        checked(SetUserObjectSecurity(
            created,
            &(DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION),
            station.raw(),
        ))?;
        checked(SetProcessWindowStation(created))?;
        let created = CreateDesktopW(name.as_ptr(), null(), null(), 0, DESKTOP, &attributes);
        present(created)?;
        checked(SetThreadDesktop(created))
    }
}

fn user() -> io::Result<String> {
    let mut token = null_mut();
    let mut user = [0_u64; 32];
    let mut length = 0;
    let mut text = null_mut();
    // SAFETY: the buffer is aligned and holds any user, whose SID lies in it; the text is freed once.
    unsafe {
        checked(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let read = checked(GetTokenInformation(
            token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut length,
        ));
        windows_sys::Win32::Foundation::CloseHandle(token);
        read?;
        checked(ConvertSidToStringSidW(
            (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            &mut text,
        ))?;
        let length = (0..).take_while(|&index| *text.add(index) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(sid)
    }
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(crate) fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn present<T>(handle: *mut T) -> io::Result<()> {
    checked(i32::from(!handle.is_null()))
}
