//! «Запускать вместе с Windows»: a value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` that starts this executable at
//! sign-in. The registry is the only record of the setting, so it stays correct when
//! the user turns it off in Task Manager or Windows Settings, and it is not part of
//! the exported settings (it belongs to this computer).

#[cfg(windows)]
mod imp {
    use std::io;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "Quokka File Manager";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open(access: u32) -> io::Result<Key> {
        let mut key: HKEY = std::ptr::null_mut();
        let path = wide(RUN_KEY);
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, access, &mut key) };
        if rc != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        Ok(Key(key))
    }

    /// The command line registered for Quokka, if any.
    pub fn command() -> Option<String> {
        let key = open(KEY_QUERY_VALUE).ok()?;
        let name = wide(VALUE);
        let mut kind = 0u32;
        let mut len = 0u32;
        let rc = unsafe { RegQueryValueExW(key.0, name.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut len) };
        if rc != ERROR_SUCCESS || len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let rc = unsafe {
            RegQueryValueExW(key.0, name.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr().cast(), &mut len)
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    pub fn set_command(command: Option<&str>) -> io::Result<()> {
        let key = open(KEY_SET_VALUE)?;
        let name = wide(VALUE);
        let rc = match command {
            Some(cmd) => {
                let data = wide(cmd);
                unsafe {
                    RegSetValueExW(key.0, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
                }
            }
            None => match unsafe { RegDeleteValueW(key.0, name.as_ptr()) } {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                rc => rc,
            },
        };
        if rc != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        Ok(())
    }

    pub fn command_for(exe: &Path) -> String {
        format!("\"{}\"", exe.display())
    }
}

#[cfg(not(windows))]
mod imp {
    use std::io;
    use std::path::Path;

    pub fn command() -> Option<String> {
        None
    }

    pub fn set_command(_: Option<&str>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn command_for(exe: &Path) -> String {
        format!("\"{}\"", exe.display())
    }
}

/// Whether Quokka is set to start when the user signs in to Windows.
pub fn is_enabled() -> bool {
    imp::command().is_some()
}

/// Turn starting with Windows on (for the running executable) or off.
pub fn set(enabled: bool) -> std::io::Result<()> {
    if enabled {
        let exe = std::env::current_exe()?;
        imp::set_command(Some(&imp::command_for(&exe)))
    } else {
        imp::set_command(None)
    }
}

/// When starting with Windows is on but registered for another path (a portable copy
/// that was moved, or a reinstall into another folder), point it at this executable.
pub fn refresh() {
    let (Some(current), Ok(exe)) = (imp::command(), std::env::current_exe()) else { return };
    let wanted = imp::command_for(&exe);
    if needs_update(&current, &wanted) {
        let _ = imp::set_command(Some(&wanted));
    }
}

/// Windows paths ignore case, so `C:\Apps\Quokka.exe` and `c:\apps\quokka.exe` are the
/// same registration and need no rewrite.
fn needs_update(current: &str, wanted: &str) -> bool {
    !current.eq_ignore_ascii_case(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn command_quotes_the_path() {
        assert_eq!(imp::command_for(Path::new(r"C:\Program Files\Quokka\quokka.exe")), r#""C:\Program Files\Quokka\quokka.exe""#);
        assert_eq!(imp::command_for(Path::new(r"D:\Портативные программы\quokka.exe")), r#""D:\Портативные программы\quokka.exe""#);
    }

    #[test]
    fn refresh_only_when_the_path_changed() {
        let a = imp::command_for(Path::new(r"C:\Program Files\Quokka\quokka.exe"));
        assert!(!needs_update(&a, &a));
        assert!(!needs_update(&a.to_ascii_lowercase(), &a));
        assert!(needs_update(&a, &imp::command_for(Path::new(r"D:\Quokka\quokka.exe"))));
        // a value written by hand without quotes is replaced by the quoted form
        assert!(needs_update(r"C:\Program Files\Quokka\quokka.exe", &a));
    }

    /// Writes to `HKCU\...\Run` and puts back what was there before.
    #[cfg(windows)]
    #[test]
    #[ignore = "changes the Windows sign-in startup list; run explicitly"]
    fn registry_round_trip() {
        let before = imp::command();
        let cmd = imp::command_for(Path::new(r"C:\Quokka test\quokka.exe"));
        imp::set_command(Some(&cmd)).unwrap();
        let read = imp::command();
        imp::set_command(None).unwrap();
        let gone = imp::command();
        imp::set_command(None).unwrap(); // removing a missing value is not an error
        if let Some(b) = &before {
            imp::set_command(Some(b)).unwrap();
        }
        assert_eq!(read.as_deref(), Some(cmd.as_str()));
        assert_eq!(gone, None);
        assert_eq!(is_enabled(), before.is_some());
    }
}
