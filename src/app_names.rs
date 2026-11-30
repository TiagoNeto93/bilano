use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows::core::{w, PCWSTR};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

/// Look up the publisher's label in the executable's Windows version resource.
pub fn from_executable(path: &OsStr) -> Option<String> {
    let path: Vec<_> = path.encode_wide().chain([0]).collect();
    let path = PCWSTR(path.as_ptr());
    unsafe {
        let size = GetFileVersionInfoSizeW(path, None);
        if size == 0 || size > 1024 * 1024 {
            return None;
        }
        let mut info = vec![0u8; size as usize];
        GetFileVersionInfoW(path, 0, size, info.as_mut_ptr().cast()).ok()?;

        let translations = query(&info, w!("\\VarFileInfo\\Translation"), 1).unwrap_or_default();
        let tables = || {
            translations
                .as_chunks::<4>()
                .0
                .iter()
                .map(|pair| {
                    (
                        u16::from_le_bytes([pair[0], pair[1]]),
                        u16::from_le_bytes([pair[2], pair[3]]),
                    )
                })
                .chain([(0x0409, 1200), (0x0409, 1252), (0, 1200)])
        };

        for field in ["FileDescription", "ProductName"] {
            for (language, codepage) in tables() {
                let key: Vec<_> = format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\{field}")
                    .encode_utf16()
                    .chain([0])
                    .collect();
                let Some(bytes) = query(&info, PCWSTR(key.as_ptr()), 2) else {
                    continue;
                };
                if bytes.len() > 512 {
                    continue;
                }
                let name = String::from_utf16_lossy(
                    &bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(u16::from_le_bytes)
                        .take_while(|&ch| ch != 0)
                        .collect::<Vec<_>>(),
                );
                let name = name.trim();
                // Many distinct system components share this product name.
                if !name.is_empty()
                    && !name.chars().any(char::is_control)
                    && !name.eq_ignore_ascii_case("Microsoft® Windows® Operating System")
                    && !name.to_ascii_lowercase().ends_with(".exe")
                {
                    return Some(name.to_owned());
                }
            }
        }
        None
    }
}

/// Check that the returned range fits inside the buffer. String lengths from
/// VerQueryValueW are in UTF-16 units, while translation lengths are in bytes.
unsafe fn query(info: &[u8], key: PCWSTR, unit_bytes: usize) -> Option<&[u8]> {
    let mut value = ptr::null_mut();
    let mut len = 0;
    if !VerQueryValueW(info.as_ptr().cast(), key, &mut value, &mut len).as_bool() {
        return None;
    }
    let start = (value as usize).checked_sub(info.as_ptr() as usize)?;
    let end = start.checked_add((len as usize).checked_mul(unit_bytes)?)?;
    info.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_description_from_a_windows_version_resource() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            from_executable(exe.as_os_str()).as_deref(),
            Some("Bilano - game vs chat volume balance")
        );
    }
}
