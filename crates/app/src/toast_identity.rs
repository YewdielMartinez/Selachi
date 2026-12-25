//! Who a Windows notification comes from: "Selachi", with its icon.
//!
//! An app without a package gets a name and an icon in its notifications by describing its id in
//! `HKCU\Software\Classes\AppUserModelId\<id>` (`DisplayName`, `IconUri`). It is written the first
//! time a notification is posted, from that notification's thread, so starting costs nothing. The
//! uninstaller removes the key (`packaging/installer/selachi.iss`).

use std::io;
use std::path::Path;
use std::sync::OnceLock;

use tauri_winrt_notification::Toast;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

const APP_ID: &str = "Selachi";
const ICON: &[u8] = include_bytes!("../../../assets/app-icon/png/64x64.png");
const ICON_FILE: &str = "notification-icon.png";

/// The id to send notifications with. When Selachi cannot be registered it is PowerShell's, which
/// Windows always knows: a notification under another name is better than none.
pub fn app_id() -> &'static str {
    static ID: OnceLock<&'static str> = OnceLock::new();
    ID.get_or_init(|| {
        let registered = store::paths::app_data_dir()
            .map_err(io::Error::other)
            .and_then(|dir| register(APP_ID, "Selachi", &dir));
        match registered {
            Ok(()) => APP_ID,
            Err(e) => {
                log::warn!("could not register the notification identity: {e}");
                Toast::POWERSHELL_APP_ID
            }
        }
    })
}

fn key_of(id: &str) -> String {
    format!(r"Software\Classes\AppUserModelId\{id}")
}

/// Describes `id` to Windows; its icon is kept in `dir`.
fn register(id: &str, name: &str, dir: &Path) -> io::Result<()> {
    let icon = dir.join(ICON_FILE);
    if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
        std::fs::write(&icon, ICON)?;
    }
    let key = key_of(id);
    set_text(&key, "DisplayName", name)?;
    set_text(&key, "IconUri", &icon.to_string_lossy())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Writes a text value of `HKCU\<key>`, creating the key when it is missing.
fn set_text(key: &str, value: &str, data: &str) -> io::Result<()> {
    let (key, value, data) = (wide(key), wide(value), wide(data));
    // SAFETY: the three buffers end in NUL and outlive the call; the size is that of `data`.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW};

    use super::*;

    fn text(key: &str, value: &str) -> Option<String> {
        let (key, value) = (wide(key), wide(value));
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `bytes` is the size of `buf`, and the names end in NUL.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        (status == ERROR_SUCCESS)
            .then(|| String::from_utf16_lossy(&buf[..(bytes as usize / 2).saturating_sub(1)]))
    }

    /// Removes the test's own key, also when an assertion fails.
    struct Registered(String);
    impl Drop for Registered {
        fn drop(&mut self) {
            let key = wide(&key_of(&self.0));
            // SAFETY: the name ends in NUL.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        }
    }

    #[test]
    fn registering_gives_the_name_and_an_icon_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let id = Registered(format!("Selachi.Test.{}", std::process::id()));
        register(&id.0, "Selachi", dir.path()).unwrap();
        // Again, as every later run does.
        register(&id.0, "Selachi", dir.path()).unwrap();
        let key = key_of(&id.0);
        assert_eq!(text(&key, "DisplayName").as_deref(), Some("Selachi"));
        let icon = text(&key, "IconUri").unwrap();
        assert_eq!(std::fs::read(icon).unwrap(), ICON);
    }

    /// Shows a real notification: `cargo test -p selachi shows_a_real -- --ignored`.
    #[test]
    #[ignore = "shows a notification on the desktop"]
    fn shows_a_real_notification() {
        let dir = tempfile::tempdir().unwrap();
        let id = Registered(format!("Selachi.Test.{}", std::process::id()));
        register(&id.0, "Selachi", dir.path()).unwrap();
        Toast::new(&id.0)
            .title("Prueba de Selachi")
            .text1("Esta notificación ya sale con su nombre e icono")
            .show()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(7));
    }
}
