//! Real-time scheduling for the audio thread (ENG-007).

/// Keeps the calling thread in the platform's audio scheduling class until dropped.
pub struct ProAudioThread {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(target_os = "macos")]
    thread: u32,
    #[cfg(target_os = "macos")]
    _same_thread: std::marker::PhantomData<*const ()>,
}

// The handle is only used to revert the thread it was taken on, which is where the guard lives.
unsafe impl Send for ProAudioThread {}

impl ProAudioThread {
    /// Joins the calling thread to MMCSS "Pro Audio". Returns `None` if Windows refused.
    #[cfg(windows)]
    pub fn join() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            AVRT_PRIORITY_HIGH, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority,
        };
        let name: Vec<u16> = "Pro Audio".encode_utf16().chain([0]).collect();
        let mut index = 0u32;
        // SAFETY: `name` is a NUL-terminated UTF-16 string and `index` outlives the call.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` was just returned by AvSetMmThreadCharacteristicsW.
        unsafe { AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH) };
        Some(Self { handle })
    }

    #[cfg(target_os = "macos")]
    pub fn join() -> Option<Self> {
        let thread = mac::time_constraint(mac::Constraint {
            period_ns: 2_000_000,
            computation_ns: 750_000,
            constraint_ns: 1_500_000,
        })?;
        Some(Self {
            thread,
            _same_thread: std::marker::PhantomData,
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn join() -> Option<Self> {
        None
    }
}

#[cfg(target_os = "macos")]
impl Drop for ProAudioThread {
    fn drop(&mut self) {
        // The guard is dropped by the thread that joined this policy.
        mac::standard(self.thread);
    }
}

#[cfg(windows)]
impl Drop for ProAudioThread {
    fn drop(&mut self) {
        // SAFETY: the handle came from AvSetMmThreadCharacteristicsW on this thread.
        unsafe {
            windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.handle)
        };
    }
}

/// Keeps the calling thread above the ordinary ones until dropped: for a thread that feeds
/// the audio from outside the callback (a network's sound) and may lock and allocate. A busy
/// machine then holds it up less.
///
/// Windows: MMCSS "Audio" at its normal priority, below the callback's "Pro Audio". macOS: a
/// time constraint of its own (a 5 ms period, 1 ms of work within 4 ms), looser than the
/// callback's. Measured on a Mac runner, the user-interactive QoS class let each 5 ms wait run
/// 10 to 25 ms late; this constraint, a millisecond or less.
pub struct FeedThread {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(target_os = "macos")]
    thread: u32,
    _same_thread: std::marker::PhantomData<*const ()>,
}

impl FeedThread {
    /// Raises the calling thread. `None` when the system refused, or has no such class.
    #[cfg(windows)]
    pub fn join() -> Option<Self> {
        use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let name: Vec<u16> = "Audio".encode_utf16().chain([0]).collect();
        let mut index = 0u32;
        // SAFETY: `name` is a NUL-terminated UTF-16 string and `index` outlives the call.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index) };
        if handle.is_null() {
            return None;
        }
        Some(Self {
            handle,
            _same_thread: std::marker::PhantomData,
        })
    }

    #[cfg(target_os = "macos")]
    pub fn join() -> Option<Self> {
        let thread = mac::time_constraint(mac::Constraint {
            period_ns: 5_000_000,
            computation_ns: 1_000_000,
            constraint_ns: 4_000_000,
        })?;
        Some(Self {
            thread,
            _same_thread: std::marker::PhantomData,
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn join() -> Option<Self> {
        None
    }
}

#[cfg(windows)]
impl Drop for FeedThread {
    fn drop(&mut self) {
        // SAFETY: the handle came from AvSetMmThreadCharacteristicsW on this thread, where
        // the guard is dropped (it is not Send).
        unsafe {
            windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.handle)
        };
    }
}

#[cfg(target_os = "macos")]
impl Drop for FeedThread {
    fn drop(&mut self) {
        // The guard is dropped by the thread that joined this policy (it is not Send).
        mac::standard(self.thread);
    }
}

/// The Mach time constraint policy, shared by the callback's thread and the feeding one.
#[cfg(target_os = "macos")]
mod mac {
    /// `THREAD_STANDARD_POLICY` and `THREAD_TIME_CONSTRAINT_POLICY` of `<mach/thread_policy.h>`.
    const STANDARD: i32 = 1;
    const TIME_CONSTRAINT: i32 = 2;

    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    #[repr(C)]
    struct TimeConstraint {
        period: u32,
        computation: u32,
        constraint: u32,
        preemptible: u32,
    }

    unsafe extern "C" {
        fn pthread_mach_thread_np(thread: libc::pthread_t) -> u32;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
        fn thread_policy_set(thread: u32, flavor: i32, policy: *const i32, count: u32) -> i32;
    }

    /// What a thread asks for: every period, this much work, done within the constraint.
    pub(super) struct Constraint {
        pub(super) period_ns: u32,
        pub(super) computation_ns: u32,
        pub(super) constraint_ns: u32,
    }

    /// Puts the calling thread under `c` (preemptible). Its Mach thread, to put it back with
    /// [`standard`] on the same thread; `None` when the system refused.
    pub(super) fn time_constraint(c: Constraint) -> Option<u32> {
        let mut base = Timebase { numer: 0, denom: 0 };
        // SAFETY: the output points to a valid timebase value.
        if unsafe { mach_timebase_info(&mut base) } != 0 || base.numer == 0 || base.denom == 0 {
            return None;
        }
        let ticks = |ns: u32| {
            ((u128::from(ns) * u128::from(base.denom)) / u128::from(base.numer))
                .min(u128::from(u32::MAX)) as u32
        };
        let policy = TimeConstraint {
            period: ticks(c.period_ns),
            computation: ticks(c.computation_ns),
            constraint: ticks(c.constraint_ns),
            preemptible: 1,
        };
        // SAFETY: this is the current thread and policy contains four 32-bit fields.
        let thread = unsafe { pthread_mach_thread_np(libc::pthread_self()) };
        if unsafe {
            thread_policy_set(
                thread,
                TIME_CONSTRAINT,
                (&policy as *const TimeConstraint).cast(),
                4,
            )
        } != 0
        {
            return None;
        }
        Some(thread)
    }

    /// Puts `thread` back under the standard policy. Called on that thread.
    pub(super) fn standard(thread: u32) {
        // SAFETY: the standard policy takes no data; `thread` is the caller's own.
        unsafe { thread_policy_set(thread, STANDARD, std::ptr::null(), 0) };
    }
}
