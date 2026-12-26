use std::borrow::Cow;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::STATUS_COMMITMENT_LIMIT;
use windows_sys::Win32::Globalization::CP_ACP;
use windows_sys::Win32::Globalization::CP_OEMCP;
use windows_sys::Win32::Globalization::MB_ERR_INVALID_CHARS;
use windows_sys::Win32::Globalization::MultiByteToWideChar;

/// What a program printed, as UTF-8. Many still write each line in one of the system's older code pages instead.
pub(crate) fn printed(bytes: Vec<u8>, truncated: bool) -> Vec<u8> {
    let cut =
        std::str::from_utf8(&bytes).is_err_and(|error| truncated && error.error_len().is_none());
    if cut || std::str::from_utf8(&bytes).is_ok() || bytes.contains(&0) {
        return bytes;
    }
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .flat_map(|line| decoded(line).into_owned())
        .collect()
}

fn decoded(line: &[u8]) -> Cow<'_, [u8]> {
    if std::str::from_utf8(line).is_ok() {
        return line.into();
    }
    // Consoles use the OEM page, whose letters start at 0x80; the ANSI pages keep rare punctuation there.
    let pages = if line.iter().any(|byte| (0x80..0xa0).contains(byte)) {
        [CP_OEMCP, CP_ACP]
    } else {
        [CP_ACP, CP_OEMCP]
    };
    pages
        .into_iter()
        .find_map(|page| from_page(line, page))
        .map_or(line.into(), |text| text.into_bytes().into())
}

fn from_page(line: &[u8], page: u32) -> Option<String> {
    let length = i32::try_from(line.len()).ok()?;
    let convert = |text: *mut u16, room: i32| {
        // SAFETY: the lengths match the buffers, and a null buffer only asks for the length.
        unsafe {
            MultiByteToWideChar(
                page,
                MB_ERR_INVALID_CHARS,
                line.as_ptr(),
                length,
                text,
                room,
            )
        }
    };
    let room = convert(null_mut(), 0);
    let mut text = vec![0; usize::try_from(room).ok().filter(|room| *room > 0)?];
    (convert(text.as_mut_ptr(), room) == room).then(|| String::from_utf16(&text).ok())?
}

pub(crate) fn spawn_refused(error: &std::io::Error) -> Option<String> {
    codex_omd_sandbox::spawn_refused(error)
}

/// Why the sandbox helper started nothing, which it prints in place of the program's own output.
pub fn launch_refused(code: Option<i32>, stderr: &str) -> Option<String> {
    if code == Some(STATUS_COMMITMENT_LIMIT) {
        return Some(codex_omd_sandbox::MEMORY_LOW.to_owned());
    }
    (code == Some(126)).then_some(())?;
    Some(stderr.strip_prefix("omd-sandbox: ")?.trim().to_owned())
}
