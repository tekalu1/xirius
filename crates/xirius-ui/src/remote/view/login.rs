//! 「PC の起動時に Xirius を起動」: Xirius starts when this person signs in to the PC, so a PC
//! away from its person can still be operated (UI-391). Off unless it is turned on.
//!
//! Registered where the person's own sign-in starts programs, with no administrator's rights:
//! on Windows the current user's `Run` key, on macOS a launch agent in the person's
//! `~/Library/LaunchAgents`. What it starts is the Xirius that turned it on. A registration whose
//! Xirius is no longer there (an update or a new install moved it) is written again for this one
//! as it starts; one whose Xirius is still there stays, so a build run once from elsewhere (a
//! developer's, a copy on another drive) does not take it. One the system took away, or the person turned off in the system's own list (Task
//! Manager's 「スタートアップ アプリ」, macOS's login items), shows as off.
//!
//! Everything goes through [`Place`]: the tests put in their own and never touch the PC's. The
//! window never calls [`System`] itself: the settings read and write it in a worker
//! ([`crate::studio::Studio::remote_login_tick`]).

/// Where the system keeps what starts at sign-in.
pub trait Place {
    /// What is registered now (the command line or the agent), if anything.
    fn entry(&self) -> Option<String>;
    fn put(&self, entry: &str) -> Result<(), String>;
    fn remove(&self) -> Result<(), String>;
    /// The person turned it off in the system's own list.
    fn turned_off(&self) -> bool;
    /// Lets it run again after [`Place::turned_off`] (it is being turned on here).
    fn turn_on(&self) -> Result<(), String>;
    /// What this Xirius would register; `None` where there is no such place.
    fn wanted(&self) -> Option<String>;
    /// A program is at `path`.
    fn exists(&self, path: &str) -> bool;
}

/// The program a registration starts: the quoted path of a `Run` value, or the first argument
/// of a launch agent.
pub fn program(entry: &str) -> Option<String> {
    if let Some(args) = entry.split_once("<array>").map(|(_, rest)| rest) {
        let (_, rest) = args.split_once("<string>")?;
        let (path, _) = rest.split_once("</string>")?;
        let path = path
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        return Some(path).filter(|p| !p.is_empty());
    }
    let entry = entry.trim();
    let path = match entry.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?.0,
        None => entry.split_whitespace().next()?,
    };
    Some(path.to_string()).filter(|p| !p.is_empty())
}

/// Whether this system has a list of what starts at sign-in that Xirius writes to.
pub const fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Whether Xirius starts at sign-in; `None` where the system has no such place.
pub fn enabled(p: &dyn Place) -> Option<bool> {
    p.wanted()?;
    Some(p.entry().is_some() && !p.turned_off())
}

/// Turns it on or off.
pub fn set(p: &dyn Place, on: bool) -> Result<(), String> {
    if on {
        let wanted = p.wanted().ok_or_else(|| UNSUPPORTED.to_string())?;
        p.put(&wanted)?;
        p.turn_on()
    } else {
        p.remove()
    }
}

/// A registration whose Xirius is no longer there is written again for this one. One that still
/// starts a Xirius stays, whichever it is; one that cannot be read is left as it is. True when it
/// was written.
pub fn repair(p: &dyn Place) -> bool {
    let (Some(now), Some(wanted)) = (p.entry(), p.wanted()) else {
        return false;
    };
    if now == wanted {
        return false;
    }
    let Some(path) = program(&now) else {
        return false;
    };
    // design-lint: allow(ui-blocking-io) worker-only: repair runs in background::Job "remote-login-repair" (remote_login_tick).
    !p.exists(&path) && p.put(&wanted).is_ok()
}

/// The PC's own [`Place::exists`].
#[cfg(any(windows, target_os = "macos"))]
fn file_there(path: &str) -> bool {
    // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
    std::path::Path::new(path).is_file()
}

const UNSUPPORTED: &str = "この PC では、起動時に Xirius を起動できません";
const FAILED: &str = "起動時の設定を変更できません";

/// The PC's own place.
pub struct System;

#[cfg(windows)]
mod os {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
        RegGetValueW, RegSetKeyValueW,
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where Task Manager keeps what the person turned off (an odd first byte).
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "Xirius";

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn get(key: &str, kind: u32) -> Option<Vec<u8>> {
        let (key, name) = (wide(key), wide(NAME));
        let mut len = 0u32;
        // SAFETY: the strings end in 0 and outlive the calls; the buffer is as long as `len`.
        unsafe {
            if RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut len,
            ) != 0
            {
                return None;
            }
            let mut buf = vec![0u8; len as usize];
            if RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            ) != 0
            {
                return None;
            }
            buf.truncate(len as usize);
            Some(buf)
        }
    }

    fn delete(key: &str) -> Result<(), String> {
        let (key, name) = (wide(key), wide(NAME));
        // SAFETY: both strings end in 0 and outlive the call.
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        // Not there is what was wanted.
        if r == 0 || r == 2 {
            Ok(())
        } else {
            Err(super::FAILED.into())
        }
    }

    impl super::Place for super::System {
        fn entry(&self) -> Option<String> {
            let bytes = get(RUN, RRF_RT_REG_SZ)?;
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|u| *u != 0)
                .collect();
            Some(String::from_utf16_lossy(&units))
        }

        fn put(&self, entry: &str) -> Result<(), String> {
            let (key, name, data) = (wide(RUN), wide(NAME), wide(entry));
            // SAFETY: the strings end in 0 and outlive the call; the size is the data's in bytes.
            let r = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            };
            if r == 0 {
                Ok(())
            } else {
                Err(super::FAILED.into())
            }
        }

        fn remove(&self) -> Result<(), String> {
            delete(RUN)?;
            delete(APPROVED)
        }

        fn turned_off(&self) -> bool {
            get(APPROVED, RRF_RT_REG_BINARY)
                .and_then(|b| b.first().copied())
                .is_some_and(|b| b & 1 == 1)
        }

        fn turn_on(&self) -> Result<(), String> {
            delete(APPROVED)
        }

        fn wanted(&self) -> Option<String> {
            let exe = std::env::current_exe().ok()?;
            Some(format!("\"{}\"", exe.display()))
        }

        fn exists(&self, path: &str) -> bool {
            super::file_there(path)
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::path::PathBuf;
    use std::process::Command;

    const LABEL: &str = "xirius.launch-at-login";

    fn plist() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
        )
    }

    fn domain() -> String {
        // SAFETY: getuid has no preconditions.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    impl super::Place for super::System {
        fn entry(&self) -> Option<String> {
            // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
            std::fs::read_to_string(plist()?).ok()
        }

        fn put(&self, entry: &str) -> Result<(), String> {
            let path = plist().ok_or(super::FAILED)?;
            if let Some(dir) = path.parent() {
                // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
                std::fs::create_dir_all(dir).map_err(|_| super::FAILED.to_string())?;
            }
            // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
            std::fs::write(&path, entry).map_err(|_| super::FAILED.to_string())
        }

        fn remove(&self) -> Result<(), String> {
            let Some(path) = plist() else {
                return Ok(());
            };
            // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
            match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(super::FAILED.into()),
            }
        }

        fn turned_off(&self) -> bool {
            // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
            let Ok(out) = Command::new("/bin/launchctl")
                .args(["print-disabled", &domain()])
                .output()
            else {
                return false;
            };
            String::from_utf8_lossy(&out.stdout).lines().any(|l| {
                l.contains(&format!("\"{LABEL}\""))
                    && (l.contains("disabled") || l.contains("true"))
            })
        }

        fn turn_on(&self) -> Result<(), String> {
            // design-lint: allow(ui-blocking-io) worker-only: the settings call the system's sign-in list through background::Job (remote_login_tick).
            let ok = Command::new("/bin/launchctl")
                .args(["enable", &format!("{}/{LABEL}", domain())])
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                Ok(())
            } else {
                Err(super::FAILED.into())
            }
        }

        fn wanted(&self) -> Option<String> {
            let exe = std::env::current_exe().ok()?;
            Some(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\">\n<dict>\n\
                 \t<key>Label</key>\n\t<string>{LABEL}</string>\n\
                 \t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t</array>\n\
                 \t<key>RunAtLoad</key>\n\t<true/>\n\
                 \t<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>\n\
                 </dict>\n</plist>\n",
                escape(&exe.display().to_string())
            ))
        }

        fn exists(&self, path: &str) -> bool {
            super::file_there(path)
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl Place for System {
    fn entry(&self) -> Option<String> {
        None
    }
    fn put(&self, _: &str) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    fn remove(&self) -> Result<(), String> {
        Ok(())
    }
    fn turned_off(&self) -> bool {
        false
    }
    fn turn_on(&self) -> Result<(), String> {
        Ok(())
    }
    fn wanted(&self) -> Option<String> {
        None
    }
    fn exists(&self, _: &str) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A place of the test's own: the PC's registration is never read or written.
    #[derive(Default)]
    struct Fake {
        entry: RefCell<Option<String>>,
        off: RefCell<bool>,
        wanted: Option<String>,
        /// The programs that are there.
        there: Vec<String>,
    }

    impl Place for Fake {
        fn entry(&self) -> Option<String> {
            self.entry.borrow().clone()
        }
        fn put(&self, entry: &str) -> Result<(), String> {
            *self.entry.borrow_mut() = Some(entry.into());
            Ok(())
        }
        fn remove(&self) -> Result<(), String> {
            *self.entry.borrow_mut() = None;
            *self.off.borrow_mut() = false;
            Ok(())
        }
        fn turned_off(&self) -> bool {
            *self.off.borrow()
        }
        fn turn_on(&self) -> Result<(), String> {
            *self.off.borrow_mut() = false;
            Ok(())
        }
        fn wanted(&self) -> Option<String> {
            self.wanted.clone()
        }
        fn exists(&self, path: &str) -> bool {
            self.there.iter().any(|t| t == path)
        }
    }

    fn here() -> Fake {
        Fake {
            wanted: Some("\"C:\\Xirius\\xirius.exe\"".into()),
            there: vec!["C:\\Xirius\\xirius.exe".into()],
            ..Fake::default()
        }
    }

    #[test]
    fn it_is_off_until_turned_on_and_off_again_once_turned_off() {
        let p = here();
        assert_eq!(enabled(&p), Some(false));
        set(&p, true).unwrap();
        assert_eq!(enabled(&p), Some(true));
        assert_eq!(p.entry().as_deref(), Some("\"C:\\Xirius\\xirius.exe\""));
        set(&p, false).unwrap();
        assert_eq!(enabled(&p), Some(false));
        assert_eq!(p.entry(), None);
    }

    #[test]
    fn what_the_system_took_away_or_turned_off_shows_as_off() {
        let p = here();
        set(&p, true).unwrap();
        *p.off.borrow_mut() = true;
        assert_eq!(enabled(&p), Some(false));
        // Turned on here again, it runs again.
        set(&p, true).unwrap();
        assert_eq!(enabled(&p), Some(true));
        *p.entry.borrow_mut() = None;
        assert_eq!(enabled(&p), Some(false));
    }

    #[test]
    fn a_registration_whose_xirius_is_gone_is_written_again_and_none_is_not_made() {
        let p = here();
        assert!(!repair(&p));
        assert_eq!(p.entry(), None);
        *p.entry.borrow_mut() = Some("\"D:\\old\\xirius.exe\"".into());
        assert!(repair(&p));
        assert_eq!(p.entry(), p.wanted());
        assert!(!repair(&p));
    }

    /// A build run once from elsewhere does not take the registration of the one still there.
    #[test]
    fn a_registration_whose_xirius_is_still_there_stays() {
        let mut p = here();
        p.wanted = Some("\"D:\\build\\debug\\xirius.exe\"".into());
        let installed = "\"C:\\Xirius\\xirius.exe\"";
        *p.entry.borrow_mut() = Some(installed.into());
        assert!(!repair(&p));
        assert_eq!(p.entry().as_deref(), Some(installed));
        // One that cannot be read is not written over either.
        *p.entry.borrow_mut() = Some(String::new());
        assert!(!repair(&p));
        assert_eq!(p.entry().as_deref(), Some(""));
    }

    #[test]
    fn the_program_of_a_run_value_and_of_a_launch_agent() {
        assert_eq!(
            program("\"C:\\Program Files\\Xirius\\xirius.exe\" --quiet").as_deref(),
            Some("C:\\Program Files\\Xirius\\xirius.exe")
        );
        assert_eq!(
            program("C:\\Xirius\\xirius.exe").as_deref(),
            Some("C:\\Xirius\\xirius.exe")
        );
        let agent = "<plist>\n<dict>\n\t<key>Label</key>\n\t<string>xirius.launch-at-login</string>\n\
                     \t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Applications/A &amp; B/Xirius</string>\n\
                     \t</array>\n</dict>\n</plist>\n";
        assert_eq!(
            program(agent).as_deref(),
            Some("/Applications/A & B/Xirius")
        );
        assert_eq!(program(""), None);
        assert_eq!(program("\"\""), None);
    }

    #[test]
    fn a_system_with_no_such_place_has_no_switch() {
        let p = Fake::default();
        assert_eq!(enabled(&p), None);
        assert!(set(&p, true).is_err());
    }
}
