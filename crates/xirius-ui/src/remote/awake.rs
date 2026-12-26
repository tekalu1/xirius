//! Keeps the computer from sleeping by itself while another device operates it (ARC-063): the
//! person is away from this one, so it looks idle. Let go when the session ends. The screen
//! may still turn off and lock; only the system's idle sleep waits.

/// Held while a session is open.
pub(crate) struct Awake {
    #[cfg(target_os = "macos")]
    id: Option<u32>,
}

#[cfg(windows)]
impl Awake {
    pub(crate) fn hold() -> Awake {
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };
        // SAFETY: only sets this thread's execution state; dropping clears it on this thread,
        // the screen's, which holds the session.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        Awake {}
    }
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
        // SAFETY: clears what `hold` set on this thread.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    const ON: u32 = 255;

    pub(super) fn hold() -> Option<u32> {
        let kind = CFString::from_static_string("PreventUserIdleSystemSleep");
        let name = CFString::from_static_string("Xirius: operated from another device");
        let mut id = 0u32;
        // SAFETY: both strings live through the call; `id` is written on success.
        let ok = unsafe {
            IOPMAssertionCreateWithName(
                kind.as_concrete_TypeRef(),
                ON,
                name.as_concrete_TypeRef(),
                &mut id,
            )
        } == 0;
        ok.then_some(id)
    }

    pub(super) fn release(id: u32) {
        // SAFETY: `id` came from a successful `IOPMAssertionCreateWithName`.
        unsafe { IOPMAssertionRelease(id) };
    }
}

#[cfg(target_os = "macos")]
impl Awake {
    pub(crate) fn hold() -> Awake {
        Awake { id: mac::hold() }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            mac::release(id);
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
impl Awake {
    pub(crate) fn hold() -> Awake {
        Awake {}
    }
}

#[cfg(all(test, windows))]
mod tests {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    /// What this thread asks of the system, read by setting `then` and getting what was before.
    fn asked(then: u32) -> u32 {
        // SAFETY: only sets this thread's execution state.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | then) }
    }

    #[test]
    fn the_system_stays_up_while_held_and_may_sleep_once_let_go() {
        let held = super::Awake::hold();
        assert_ne!(asked(ES_SYSTEM_REQUIRED) & ES_SYSTEM_REQUIRED, 0);
        drop(held);
        assert_eq!(asked(0) & ES_SYSTEM_REQUIRED, 0);
    }
}
