//! A device-free VST3 effect for latency/PDC integration tests (ENG-011).
#![allow(non_snake_case)]
use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper};

// The fixture editor uses HWND; NSView testing belongs to stage 3.
#[cfg(target_os = "windows")]
pub mod editor;

pub const CID: TUID = [88, 73, 82, 73, 85, 83, 76, 65, 84, 69, 78, 67, 89, 0, 0, 1];
/// Explicit fixture-only class IDs: zero inputs, zero outputs, mono, and sidechain.
/// Kept out of enumeration so existing scanner fixtures still expose one effect.
pub fn bus_layout_cid(mode: u8) -> [u8; 16] {
    assert!((2..=5).contains(&mode));
    let mut cid = CID.map(|b| b as u8);
    cid[15] = mode;
    cid
}
pub fn fixture_marker() {}

/// A host-loadable fixture: a DLL on Windows, a real bundle on macOS.
/// Kept under the test build directory and removed by cargo clean.
pub fn fixture_path(deps: &std::path::Path) -> std::path::PathBuf {
    #[cfg(not(target_os = "macos"))]
    {
        deps.join("xirius_test_vst3.dll")
    }
    #[cfg(target_os = "macos")]
    {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        PATH.get_or_init(|| {
            let root = deps.join(format!("xirius-fixture-{}.vst3", std::process::id()));
            let contents = root.join("Contents");
            std::fs::create_dir_all(contents.join("MacOS")).unwrap();
            std::fs::copy(deps.join("libxirius_test_vst3.dylib"), contents.join("MacOS/Fixture")).unwrap();
            std::fs::write(contents.join("Info.plist"), r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Fixture</string>
<key>CFBundleIdentifier</key><string>org.xirius.test-vst3</string>
<key>CFBundlePackageType</key><string>BNDL</string></dict></plist>"#).unwrap();
            root
        }).clone()
    }
}
/// Where a test keeps a copy of the fixture and the files beside it: a folder under the test
/// build directory, removed by cargo clean, not the temporary folder. A DLL loaded in a test's
/// process cannot be removed on Windows until that process ends, so the test's own folder stays
/// after it; the next test that asks removes those older than a test may run (nextest stops one
/// after 5 minutes, `.config/nextest.toml`).
pub fn copies_dir(deps: &std::path::Path) -> std::path::PathBuf {
    let dir = deps.join("xirius-test-copies");
    let _ = std::fs::create_dir_all(&dir);
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > std::time::Duration::from_secs(15 * 60));
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    dir
}
/// Momentary test trigger: a positive point exits the hosting process during processing.
pub const CRASH_PARAMETER: u32 = 3;
/// Independent observable value for consecutive owner-command regression tests.
pub const MIX_PARAMETER: u32 = 2;
/// "Gain": the output times its value (1, unity, by default), at the sample its points name.
/// A gain other than unity is saved after the latency, as four more bytes (an `f32`).
pub const GAIN_PARAMETER: u32 = 4;
pub const CRASH_EXIT_CODE: i32 = 86;
/// The keys its one program names (`IUnitInfo` program pitch names), and what it calls them.
pub const NOTE_NAMES: [(u8, &str); 2] = [(36, "Fixture Kick"), (38, "Fixture Snare")];
const PROGRAM_LIST: i32 = 7;
/// A copied fixture can be held independently by a gate beside its own DLL.
/// Unlike process environment settings this never affects another test's plugin.
#[cfg(windows)]
fn opening_gate() {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    let mut name = vec![0u16; 32768];
    // SAFETY: FROM_ADDRESS identifies the module containing this function, and
    // the output buffers remain valid for the calls. The reference count is unchanged.
    let path = unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            opening_gate as *const () as *const u16,
            &mut module,
        ) == 0
        {
            return;
        }
        let n = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32);
        if n == 0 {
            return;
        }
        std::path::PathBuf::from(String::from_utf16_lossy(&name[..n as usize]))
    };
    let gate = path.with_extension("gate");
    if !gate.exists() {
        return;
    }
    let _ = std::fs::write(path.with_extension("entered"), b"opening");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while gate.exists() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    if gate.exists() {
        let _ = std::fs::write(path.with_extension("timed-out"), b"gate timed out");
    }
}

/// Let a test see each host reach createInstance while none can finish opening.
fn wait_at_open_gate() -> bool {
    let Some(dir) = std::env::var_os("XIRIUS_TEST_VST3_OPEN_GATE") else {
        return true;
    };
    let dir = std::path::PathBuf::from(dir);
    let hold = dir.join("hold");
    if !hold.is_file() {
        return true;
    }
    let entered = dir.join(format!("{}.entered", std::process::id()));
    if std::fs::write(entered, b"").is_err() {
        return false;
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while hold.is_file() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    !hold.is_file()
}
struct Factory;
impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}
impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        if info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the SDK supplies a writable factory record.
        unsafe {
            *info = std::mem::zeroed();
        }
        kResultOk
    }
    unsafe fn countClasses(&self) -> int32 {
        1
    }
    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        if index != 0 || info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked output pointer; SDK fixed-size fields contain terminated strings.
        unsafe {
            *info = std::mem::zeroed();
            (*info).cid = CID;
            (*info).cardinality = i32::MAX;
            for (dst, src) in (*info).category.iter_mut().zip(b"Audio Module Class") {
                *dst = *src as i8;
            }
            for (dst, src) in (*info).name.iter_mut().zip(b"Xirius Test Latency") {
                *dst = *src as i8;
            }
        }
        kResultOk
    }
    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut std::ffi::c_void,
    ) -> tresult {
        if cid.is_null() || iid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        #[cfg(windows)]
        if std::env::var_os("XIRIUS_TEST_VST3_REQUIRE_OLE").is_some() {
            use windows_sys::Win32::System::Com::{
                APTTYPE_MAINSTA, APTTYPE_STA, CoGetApartmentType,
            };
            let mut kind = 0;
            let mut qualifier = 0;
            // SAFETY: both output pointers refer to writable stack values.
            let initialized = unsafe { CoGetApartmentType(&mut kind, &mut qualifier) } >= 0;
            if !initialized || (kind != APTTYPE_STA && kind != APTTYPE_MAINSTA) {
                return kResultFalse;
            }
        }
        // SAFETY: the factory ABI passes 16 readable UID bytes.
        let id = unsafe { std::slice::from_raw_parts(cid, 16) };
        if id[..15] != CID[..15] || !(1..=5).contains(&id[15]) {
            return kResultFalse;
        }
        let bus_mode = id[15] as u8;
        #[cfg(windows)]
        // A flag file lets an isolated UI test restore normal behavior before its Undo action.
        if std::env::var_os("XIRIUS_TEST_VST3_CRASH_OPEN")
            .is_some_and(|mode| mode == "1" || std::path::Path::new(&mode).is_file())
        {
            // SAFETY: intentional fatal fixture exception, isolated by the test runner.
            unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::RaiseException(
                    0xc0000005,
                    1,
                    0,
                    std::ptr::null(),
                );
            }
        }
        #[cfg(windows)]
        opening_gate();
        if !wait_at_open_gate() {
            return kResultFalse;
        }
        // A slow plugin for tests that need an opening to stay in progress.
        if let Some(ms) = std::env::var("XIRIUS_TEST_VST3_OPEN_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        // An instance that cannot be made while the host already has others (ENG-067): the
        // opening fails while the named file exists.
        if std::env::var_os("XIRIUS_TEST_VST3_FAIL_FILE")
            .is_some_and(|p| std::path::Path::new(&p).exists())
        {
            return kResultFalse;
        }
        let number = MADE.fetch_add(1, Ordering::Relaxed) + 1;
        #[cfg(not(target_os = "windows"))]
        let _ = number;
        let plugin = ComWrapper::new(Latency {
            bus_mode,
            arrangements_ok: AtomicU32::new(0),
            delay: Arc::new(AtomicU32::new(0)),
            mix: AtomicU32::new(0),
            gain: AtomicU32::new(1f32.to_bits()),
            #[cfg(target_os = "windows")]
            number,
            home: std::thread::current().id(),
            handler: UnsafeCell::new(None),
            buffers: UnsafeCell::new([[0.0; 512]; 2]),
            position: UnsafeCell::new(0),
        });
        let component = plugin.to_com_ptr::<IComponent>().unwrap();
        // SAFETY: the ABI supplies an interface UID and writable output; queryInterface
        // transfers one reference to the requested interface, or reports kNoInterface.
        let unknown = component.as_ptr().cast::<FUnknown>();
        unsafe { ((*(*unknown).vtbl).queryInterface)(unknown, iid.cast(), obj) }
    }
}

/// Instances made in this process so far.
static MADE: AtomicU32 = AtomicU32::new(0);

struct Latency {
    bus_mode: u8,
    arrangements_ok: AtomicU32,
    /// Shared with the editor's view, which shows it.
    delay: Arc<AtomicU32>,
    mix: AtomicU32,
    /// [`GAIN_PARAMETER`], as `f32` bits.
    gain: AtomicU32,
    /// Which instance of this process this is (1 for the first), shown in the editor.
    #[cfg(target_os = "windows")]
    number: u32,
    /// The thread that made it. Some plugins tie windows to it and break when another thread
    /// terminates them (ARC-044); [`FixtureTerminations`] counts those that were.
    home: std::thread::ThreadId,
    // Installed before processing, retained while processing, and replaced after it stops.
    handler: UnsafeCell<Option<ComPtr<IComponentHandler>>>,
    buffers: UnsafeCell<[[f32; 512]; 2]>,
    position: UnsafeCell<usize>,
}
impl Class for Latency {
    type Interfaces = (
        IComponent,
        IAudioProcessor,
        IEditController,
        IUnitInfo,
        IMidiMapping,
    );
}
impl IMidiMappingTrait for Latency {
    unsafe fn getMidiControllerAssignment(
        &self,
        bus: i32,
        channel: i16,
        number: i16,
        id: *mut ParamID,
    ) -> tresult {
        if bus == 0 && channel == 0 && number == 64 && !id.is_null() {
            // The continuous damper value is observable as the fixture's sample delay.
            // SAFETY: the SDK caller supplies a writable parameter ID.
            unsafe {
                *id = 1;
            }
            kResultOk
        } else {
            kResultFalse
        }
    }
}
impl IPluginBaseTrait for Latency {
    unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
        fixture_open_gate();
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        TERMINATED.fetch_add(1, Ordering::Relaxed);
        if std::thread::current().id() != self.home {
            TERMINATED_AWAY.fetch_add(1, Ordering::Relaxed);
        }
        kResultOk
    }
}
impl Latency {
    fn bus_count(&self, dir: BusDirection) -> int32 {
        match (self.bus_mode, dir) {
            (2, 0) | (3, 1) => 0,
            (5, 0) => 2,
            _ => 1,
        }
    }

    unsafe fn load(&self, state: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { vst3::ComRef::from_raw(state) }) else {
            return kInvalidArgument;
        };
        let mut bytes = [0u8; 4];
        let mut got = 0;
        // SAFETY: valid stream and fixed writable four-byte buffer.
        let result = unsafe { stream.read(bytes.as_mut_ptr().cast(), 4, &mut got) };
        if result == kResultOk && got == 4 {
            let delay = u32::from_le_bytes(bytes).min(256);
            if self.delay.swap(delay, Ordering::Relaxed) != delay {
                self.notify_latency();
            }
            let mut more = [0u8; 4];
            let mut got = 0;
            // SAFETY: as above; a state of four bytes has no gain, and is unity.
            let gain = if unsafe { stream.read(more.as_mut_ptr().cast(), 4, &mut got) } == kResultOk
                && got == 4
            {
                f32::from_le_bytes(more).clamp(0.0, 1.0)
            } else {
                1.0
            };
            self.gain.store(gain.to_bits(), Ordering::Relaxed);
        }
        result
    }
    unsafe fn save(&self, state: *mut IBStream) -> tresult {
        if std::thread::current().id() != self.home {
            STATE_AWAY.fetch_add(1, Ordering::Relaxed);
        }
        state_gate();
        let mut asked = asked_state();
        let end = std::time::Instant::now() + HELD_AT_MOST;
        while asked.held && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
            asked = asked_state();
        }
        if let Some(ms) = asked.slow {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        if asked.fail || STATE_FAIL.load(Ordering::Acquire) != 0 {
            return kResultFalse;
        }
        let Some(stream) = (unsafe { vst3::ComRef::from_raw(state) }) else {
            return kInvalidArgument;
        };
        let volatile = asked.volatile
            || STATE_VOLATILE.load(Ordering::Relaxed) != 0
            || std::env::var_os("XIRIUS_FIXTURE_VOLATILE_STATE").as_deref()
                == Some(std::ffi::OsStr::new("1"));
        let value = if volatile {
            STATE_COUNTER.fetch_add(1, Ordering::Relaxed)
        } else if let Some(patch) = asked.patch {
            patch
        } else {
            self.delay.load(Ordering::Relaxed)
        };
        let mut bytes = value.to_le_bytes();
        // SAFETY: valid stream and a four-byte buffer that outlives the call.
        let result = unsafe { stream.write(bytes.as_mut_ptr().cast(), 4, std::ptr::null_mut()) };
        let gain = f32::from_bits(self.gain.load(Ordering::Relaxed));
        if result != kResultOk || volatile || gain == 1.0 {
            return result;
        }
        let mut bytes = gain.to_le_bytes();
        // SAFETY: as above.
        unsafe { stream.write(bytes.as_mut_ptr().cast(), 4, std::ptr::null_mut()) }
    }
    fn notify_latency(&self) {
        self.notify(8);
    }
    fn notify(&self, flags: int32) {
        // SAFETY: the host installs the handler before processing and retains it until processing ends.
        if let Some(handler) = unsafe { &*self.handler.get() } {
            unsafe {
                handler.restartComponent(flags);
            }
        }
    }
}
impl IComponentTrait for Latency {
    unsafe fn getControllerClassId(&self, _: *mut TUID) -> tresult {
        kResultFalse
    }
    unsafe fn setIoMode(&self, _: IoMode) -> tresult {
        kResultOk
    }
    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> int32 {
        if media == 0 { self.bus_count(dir) } else { 0 }
    }
    unsafe fn getBusInfo(
        &self,
        media: MediaType,
        dir: BusDirection,
        index: int32,
        bus: *mut BusInfo,
    ) -> tresult {
        if media != 0 || index < 0 || index >= self.bus_count(dir) || bus.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked output record.
        unsafe {
            *bus = std::mem::zeroed();
            (*bus).mediaType = media;
            (*bus).direction = dir;
            (*bus).channelCount = if self.bus_mode == 4 { 1 } else { 2 };
            (*bus).busType = 0;
            (*bus).flags = 1;
            for (dst, src) in (*bus).name.iter_mut().zip(b"Stereo") {
                *dst = *src as u16;
            }
        }
        kResultOk
    }
    unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
        kResultFalse
    }
    unsafe fn activateBus(&self, _: MediaType, _: BusDirection, _: int32, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setActive(&self, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.load(state) }
    }
    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.save(state) }
    }
}
impl IAudioProcessorTrait for Latency {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_inputs: int32,
        outputs: *mut SpeakerArrangement,
        num_outputs: int32,
    ) -> tresult {
        let mut ok = true;
        for (ptr, count, dir) in [(inputs, num_inputs, 0), (outputs, num_outputs, 1)] {
            ok &= count == self.bus_count(dir);
            // Deliberately reproduce Iris 2: read element zero even when count is zero.
            // The host compatibility storage must keep this read valid.
            let first = unsafe { *ptr };
            ok &= first
                == if count == 0 {
                    SpeakerArr::kEmpty
                } else {
                    SpeakerArr::kStereo
                };
            for i in 0..count {
                ok &= unsafe { *ptr.add(i as usize) } == SpeakerArr::kStereo;
            }
        }
        self.arrangements_ok.store(u32::from(ok), Ordering::Relaxed);
        if ok && self.bus_mode != 4 {
            kResultOk
        } else {
            kResultFalse
        }
    }
    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: int32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        if arr.is_null() || index < 0 || index >= self.bus_count(dir) {
            return kInvalidArgument;
        }
        // Mono refuses stereo and retains its original arrangement.
        unsafe {
            *arr = if self.bus_mode == 4 {
                SpeakerArr::kMono
            } else {
                SpeakerArr::kStereo
            };
        }
        kResultOk
    }
    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        if size == 0 { kResultOk } else { kResultFalse }
    }
    unsafe fn getLatencySamples(&self) -> uint32 {
        self.delay.load(Ordering::Relaxed)
    }
    unsafe fn setupProcessing(&self, _: *mut ProcessSetup) -> tresult {
        if self.arrangements_ok.load(Ordering::Relaxed) == 1 {
            kResultOk
        } else {
            kResultFalse
        }
    }
    unsafe fn setProcessing(&self, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn getTailSamples(&self) -> uint32 {
        0
    }
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the host supplies planar f32 stereo buses, and serializes this audio call.
        unsafe {
            let data = &mut *data;
            if self.bus_mode != 1 {
                for (ptr, count, dir) in [
                    (data.inputs, data.numInputs, 0),
                    (data.outputs, data.numOutputs, 1),
                ] {
                    if count != self.bus_count(dir) {
                        return kResultFalse;
                    }
                    // Also inspect a zero-count ProcessData bus, without adding a real bus.
                    let bus = &*ptr;
                    if count == 0
                        && (bus.numChannels != 0 || !(*bus.__field0.channelBuffers32).is_null())
                    {
                        return kResultFalse;
                    }
                }
                if data.numOutputs > 0 {
                    let bus = &mut *data.outputs;
                    for ch in 0..bus.numChannels as usize {
                        let samples = *bus.__field0.channelBuffers32.add(ch);
                        for i in 0..data.numSamples as usize {
                            *samples.add(i) = 0.25;
                        }
                    }
                }
                return kResultOk;
            }
            // The gain's points in this block, in order: (offset, value).
            let mut gains = [(0i32, 0f32); 32];
            let mut gain_points = 0;
            if let Some(changes) = vst3::ComRef::from_raw(data.inputParameterChanges) {
                for i in 0..changes.getParameterCount() {
                    if let Some(queue) = vst3::ComRef::from_raw(changes.getParameterData(i))
                        && queue.getParameterId() == GAIN_PARAMETER
                    {
                        for point in 0..queue.getPointCount() {
                            let (mut offset, mut value) = (0, 0.0);
                            if gain_points < gains.len()
                                && queue.getPoint(point, &mut offset, &mut value) == kResultOk
                            {
                                gains[gain_points] = (offset, value.clamp(0.0, 1.0) as f32);
                                gain_points += 1;
                            }
                        }
                    }
                    if let Some(queue) = vst3::ComRef::from_raw(changes.getParameterData(i))
                        && queue.getParameterId() == CRASH_PARAMETER
                    {
                        for point in 0..queue.getPointCount() {
                            let (mut offset, mut value) = (0, 0.0);
                            if queue.getPoint(point, &mut offset, &mut value) == kResultOk
                                && value > 0.5
                            {
                                std::process::exit(CRASH_EXIT_CODE);
                            }
                        }
                    }
                    if let Some(queue) = vst3::ComRef::from_raw(changes.getParameterData(i))
                        && queue.getParameterId() == 1
                        && queue.getPointCount() > 0
                    {
                        let (mut offset, mut value) = (0, 0.0);
                        if queue.getPoint(queue.getPointCount() - 1, &mut offset, &mut value)
                            == kResultOk
                        {
                            let delay = (value.clamp(0.0, 1.0) * 256.0).round() as u32;
                            if self.delay.swap(delay, Ordering::Relaxed) != delay {
                                self.notify_latency();
                            }
                        }
                    }
                }
            }
            let gains = &gains[..gain_points];
            let mut gain = f32::from_bits(self.gain.load(Ordering::Relaxed));
            // A call without buffers only flushes parameters: nothing else to do.
            if let Some(&(_, last)) = gains.last() {
                self.gain.store(last.to_bits(), Ordering::Relaxed);
                if asked_state().tells {
                    self.notify(4); // kParamValuesChanged
                }
            }
            if data.numInputs < 1
                || data.numOutputs < 1
                || data.inputs.is_null()
                || data.outputs.is_null()
                || (*data.inputs).numChannels < 2
                || (*data.outputs).numChannels < 2
            {
                return kResultOk;
            }
            let input = (*data.inputs).__field0.channelBuffers32;
            let output = (*data.outputs).__field0.channelBuffers32;
            if input.is_null() || output.is_null() {
                return kResultOk;
            }
            // An out-of-range marker asks this fixture to echo the host clock.
            if data.numSamples >= 6 && **input == -777.0 && !data.processContext.is_null() {
                use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::kPlaying;
                let playing_flag: u32 = kPlaying as _;
                let c = &*data.processContext;
                let echo = [
                    c.tempo as f32,
                    c.projectTimeSamples as f32,
                    c.projectTimeMusic as f32,
                    c.timeSigNumerator as f32,
                    c.timeSigDenominator as f32,
                    (c.state & playing_flag != 0) as u8 as f32,
                ];
                std::ptr::copy_nonoverlapping(echo.as_ptr(), *output, echo.len());
                return kResultOk;
            }
            let delay = self.delay.load(Ordering::Relaxed) as usize;
            let buffers = &mut *self.buffers.get();
            let position = &mut *self.position.get();
            let mut next = gains.iter().peekable();
            for i in 0..data.numSamples as usize {
                while let Some(&(_, value)) = next.next_if(|p| p.0 <= i as i32) {
                    gain = value;
                }
                for (ch, buffer) in buffers.iter_mut().enumerate() {
                    let value = *(*input.add(ch)).add(i);
                    buffer[*position] = value;
                    *(*output.add(ch)).add(i) = buffer[(*position + 512 - delay) % 512] * gain;
                }
                *position = (*position + 1) % 512;
            }
        }
        kResultOk
    }
}
impl IEditControllerTrait for Latency {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.load(state) }
    }
    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.load(state) }
    }
    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.save(state) }
    }
    unsafe fn getParameterCount(&self) -> int32 {
        4
    }
    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        if !(0..4).contains(&index) || info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked writable SDK output; all parameters use bounded normalized values.
        unsafe {
            *info = std::mem::zeroed();
            (*info).id = match index {
                0 => 1,
                1 => CRASH_PARAMETER,
                2 => MIX_PARAMETER,
                _ => GAIN_PARAMETER,
            };
            (*info).stepCount = match index {
                1 => 1,
                3 => 0,
                _ => 256,
            };
            if index == 3 {
                (*info).defaultNormalizedValue = 1.0;
                (*info).units[0] = u16::from(b'x');
            }
            (*info).flags = 1;
            let title = match index {
                0 => "Latency",
                1 => "Crash",
                2 => "Mix",
                _ => "Gain",
            };
            for (dst, src) in (*info).title.iter_mut().zip(title.encode_utf16()) {
                *dst = src;
            }
        }
        kResultOk
    }
    unsafe fn getParamStringByValue(
        &self,
        _: ParamID,
        _: ParamValue,
        _: *mut String128,
    ) -> tresult {
        kResultFalse
    }
    unsafe fn getParamValueByString(
        &self,
        _: ParamID,
        _: *mut TChar,
        _: *mut ParamValue,
    ) -> tresult {
        kResultFalse
    }
    unsafe fn normalizedParamToPlain(&self, id: ParamID, value: ParamValue) -> ParamValue {
        if id == GAIN_PARAMETER {
            value
        } else {
            value * 256.0
        }
    }
    unsafe fn plainParamToNormalized(&self, id: ParamID, value: ParamValue) -> ParamValue {
        if id == GAIN_PARAMETER {
            value
        } else {
            value / 256.0
        }
    }
    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        if id == 1 {
            f64::from(self.delay.load(Ordering::Relaxed)) / 256.0
        } else if id == MIX_PARAMETER {
            f64::from(self.mix.load(Ordering::Relaxed)) / 256.0
        } else if id == GAIN_PARAMETER {
            f64::from(f32::from_bits(self.gain.load(Ordering::Relaxed)))
        } else {
            0.0
        }
    }
    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        if id == GAIN_PARAMETER {
            self.gain
                .store((value.clamp(0.0, 1.0) as f32).to_bits(), Ordering::Relaxed);
            return kResultOk;
        }
        if id == MIX_PARAMETER {
            self.mix.store(
                (value.clamp(0.0, 1.0) * 256.0).round() as u32,
                Ordering::Relaxed,
            );
            return kResultOk;
        }
        // The momentary trigger acts on processor events, and is never part of saved state.
        if id == CRASH_PARAMETER {
            return kResultOk;
        }
        if id != 1 {
            return kInvalidArgument;
        }
        self.delay.store(
            (value.clamp(0.0, 1.0) * 256.0).round() as u32,
            Ordering::Relaxed,
        );
        // SAFETY: the host owns controller calls, and keeps the handler alive until detach.
        self.notify_latency();
        kResultOk
    }
    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        // SAFETY: SDK controller-thread call. Add a reference before replacing the old handler.
        unsafe {
            *self.handler.get() = vst3::ComRef::from_raw(handler).map(|h| h.to_com_ptr());
        }
        kResultOk
    }
    unsafe fn createView(&self, _: FIDString) -> *mut IPlugView {
        #[cfg(target_os = "windows")]
        {
            editor::create(self.delay.clone(), self.number)
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::ptr::null_mut()
        }
    }
}

fn write_name(dst: *mut String128, name: &str) -> tresult {
    if dst.is_null() {
        return kInvalidArgument;
    }
    // SAFETY: checked writable SDK output.
    unsafe {
        *dst = [0; 128];
        for (d, s) in (*dst).iter_mut().zip(name.encode_utf16()) {
            *d = s;
        }
    }
    kResultOk
}

/// One root unit with one program list of one program, which names a few keys.
impl IUnitInfoTrait for Latency {
    unsafe fn getUnitCount(&self) -> int32 {
        1
    }
    unsafe fn getUnitInfo(&self, index: int32, info: *mut UnitInfo) -> tresult {
        if index != 0 || info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked writable SDK output.
        unsafe {
            *info = std::mem::zeroed();
            (*info).id = 0;
            (*info).parentUnitId = -1;
            (*info).programListId = PROGRAM_LIST;
            write_name(&mut (*info).name, "Root")
        }
    }
    unsafe fn getProgramListCount(&self) -> int32 {
        1
    }
    unsafe fn getProgramListInfo(&self, index: int32, info: *mut ProgramListInfo) -> tresult {
        if index != 0 || info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked writable SDK output.
        unsafe {
            *info = std::mem::zeroed();
            (*info).id = PROGRAM_LIST;
            (*info).programCount = 1;
            write_name(&mut (*info).name, "Kits")
        }
    }
    unsafe fn getProgramName(
        &self,
        list: ProgramListID,
        index: int32,
        name: *mut String128,
    ) -> tresult {
        if list != PROGRAM_LIST || index != 0 {
            return kInvalidArgument;
        }
        write_name(name, "Fixture Kit")
    }
    unsafe fn getProgramInfo(
        &self,
        _: ProgramListID,
        _: int32,
        _: vst3::Steinberg::Vst::CString,
        _: *mut String128,
    ) -> tresult {
        kResultFalse
    }
    unsafe fn hasProgramPitchNames(&self, list: ProgramListID, index: int32) -> tresult {
        if list == PROGRAM_LIST && index == 0 {
            kResultOk
        } else {
            kResultFalse
        }
    }
    unsafe fn getProgramPitchName(
        &self,
        list: ProgramListID,
        index: int32,
        pitch: int16,
        name: *mut String128,
    ) -> tresult {
        if list != PROGRAM_LIST || index != 0 {
            return kInvalidArgument;
        }
        match NOTE_NAMES.iter().find(|(key, _)| i16::from(*key) == pitch) {
            Some((_, n)) => write_name(name, n),
            None => kResultFalse,
        }
    }
    unsafe fn getSelectedUnit(&self) -> UnitID {
        0
    }
    unsafe fn selectUnit(&self, _: UnitID) -> tresult {
        kResultOk
    }
    unsafe fn getUnitByBus(
        &self,
        _: MediaType,
        _: BusDirection,
        _: int32,
        _: int32,
        unit: *mut UnitID,
    ) -> tresult {
        if unit.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked writable output.
        unsafe {
            *unit = 0;
        }
        kResultOk
    }
    unsafe fn setUnitProgramData(&self, _: int32, _: int32, _: *mut IBStream) -> tresult {
        kResultFalse
    }
}

/// # Safety
/// Called by a VST3 host; transfers one owned factory reference.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    #[cfg(windows)]
    opening_gate();
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory>()
        .unwrap()
        .into_raw()
}
#[unsafe(no_mangle)]
pub extern "system" fn InitDll() -> bool {
    INITIALIZED.fetch_add(1, Ordering::Relaxed);
    std::env::var_os("XIRIUS_TEST_VST3_INIT_FAIL").is_none()
}
#[unsafe(no_mangle)]
pub extern "system" fn ExitDll() -> bool {
    EXITED.fetch_add(1, Ordering::Relaxed);
    true
}

static INITIALIZED: AtomicU32 = AtomicU32::new(0);
static EXITED: AtomicU32 = AtomicU32::new(0);
static TERMINATED: AtomicU32 = AtomicU32::new(0);
static TERMINATED_AWAY: AtomicU32 = AtomicU32::new(0);
static STATE_AWAY: AtomicU32 = AtomicU32::new(0);
static STATE_FAIL: AtomicU32 = AtomicU32::new(0);
static STATE_VOLATILE: AtomicU32 = AtomicU32::new(0);
static STATE_COUNTER: AtomicU32 = AtomicU32::new(0);
static STATE_ENTERED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STATE_RELEASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static OPEN_ENTERED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static OPEN_RELEASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// # Safety
/// Retain both events until initialize returns. Use a private DLL copy when
/// another test can initialize instances concurrently.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FixtureOpenGate(entered: usize, release: usize) {
    OPEN_RELEASE.store(release, Ordering::Release);
    OPEN_ENTERED.store(entered, Ordering::Release);
}

#[cfg(not(target_os = "windows"))]
fn fixture_open_gate() {}

#[cfg(target_os = "windows")]
fn fixture_open_gate() {
    let entered = OPEN_ENTERED.load(Ordering::Acquire);
    if entered != 0 {
        let release = OPEN_RELEASE.load(Ordering::Acquire);
        // SAFETY: caller owns the handles until its explicit release.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(entered as _);
            windows_sys::Win32::System::Threading::WaitForSingleObject(release as _, 30_000);
        }
    }
}

/// # Safety
/// Handles must remain valid until getState returns. Arm only while no state call
/// is in flight; an instance in another test must use its own copy of this DLL.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn FixtureStateGate(entered: usize, release: usize) {
    STATE_RELEASE.store(release, Ordering::Release);
    STATE_ENTERED.store(entered, Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "system" fn FixtureStateAway() -> u32 {
    STATE_AWAY.load(Ordering::Relaxed)
}

/// Reject SDK snapshots in a private fixture DLL until the caller resets it.
#[unsafe(no_mangle)]
pub extern "system" fn FixtureStateFailure(fail: u32) {
    STATE_FAIL.store(fail, Ordering::Release);
}

/// While armed, getState answers bytes that differ every time it is asked, as plugins do
/// whose saved bytes are never twice the same (a clock, a meter, a phase). For the window's
/// close-save tests: a pull must not be counted as the person's edit.
#[unsafe(no_mangle)]
pub extern "system" fn FixtureVolatileState(arm: u32) {
    STATE_VOLATILE.store(arm, Ordering::Release);
}

/// How the file `XIRIUS_TEST_VST3_STATE_FILE` names says getState behaves, read at every call,
/// so a test changes it while the plugin runs in a host process: the words `volatile` (other
/// bytes every time it is asked), `slow=<ms>` (the answer takes that long), `held` (no answer
/// until the file says something else or is gone, [`HELD_AT_MOST`] at the longest), `fail`,
/// `patch=<n>` (another patch, as one chosen in the plugin's window that says nothing of it,
/// PLG-057) and `tells` (it says its values changed whenever it is given a gain).
#[derive(Default)]
struct AskedState {
    volatile: bool,
    slow: Option<u64>,
    held: bool,
    fail: bool,
    patch: Option<u32>,
    tells: bool,
}

/// A test that died with the answer held does not leave the host behind for longer.
const HELD_AT_MOST: std::time::Duration = std::time::Duration::from_secs(60);

fn asked_state() -> AskedState {
    let mut asked = AskedState::default();
    let Some(text) = std::env::var_os("XIRIUS_TEST_VST3_STATE_FILE")
        .and_then(|path| std::fs::read_to_string(path).ok())
    else {
        return asked;
    };
    for word in text.split_whitespace() {
        match word {
            "volatile" => asked.volatile = true,
            "held" => asked.held = true,
            "fail" => asked.fail = true,
            "tells" => asked.tells = true,
            _ => {
                if let Some(ms) = word.strip_prefix("slow=") {
                    asked.slow = ms.parse().ok();
                } else if let Some(patch) = word.strip_prefix("patch=") {
                    asked.patch = patch.parse().ok();
                }
            }
        }
    }
    asked
}

#[cfg(not(target_os = "windows"))]
fn state_gate() {}

#[cfg(target_os = "windows")]
fn state_gate() {
    let entered = STATE_ENTERED.load(Ordering::Acquire);
    if entered != 0 {
        let release = STATE_RELEASE.load(Ordering::Acquire);
        // SAFETY: the fixture caller retains these event handles until release.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(entered as _);
            windows_sys::Win32::System::Threading::WaitForSingleObject(release as _, 30_000);
        }
    }
}

/// The instances terminated so far (low half), and of those, the ones terminated on a thread
/// other than the one that made them (high half).
#[unsafe(no_mangle)]
pub extern "system" fn FixtureTerminations() -> u64 {
    u64::from(TERMINATED.load(Ordering::Relaxed))
        | (u64::from(TERMINATED_AWAY.load(Ordering::Relaxed)) << 32)
}

/// SDK objects created by this private fixture module, including controllers.
#[unsafe(no_mangle)]
pub extern "system" fn FixtureCreations() -> u32 {
    MADE.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "system" fn FixtureModuleCalls() -> u64 {
    u64::from(INITIALIZED.load(Ordering::Relaxed))
        | (u64::from(EXITED.load(Ordering::Relaxed)) << 32)
}

#[cfg(target_os = "windows")]
mod timer_fixture {
    use super::*;
    // A deliberately lingering DLL callback for the module-lifetime regression. The caller
    // owns the counter until the one-shot timer has fired. No editor or audio device is opened.
    static TIMER_TARGET: std::sync::atomic::AtomicPtr<AtomicU32> =
        std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

    /// # Safety
    /// Dispatch on the thread that armed FixtureLingeringTimer, while its counter is valid.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FixtureTimerCallback(
        _: windows_sys::Win32::Foundation::HWND,
        _: u32,
        timer: usize,
        _: u32,
    ) {
        // SAFETY: a thread timer created below, on this thread.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(std::ptr::null_mut(), timer)
        };
        let target = TIMER_TARGET.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !target.is_null() {
            // SAFETY: the fixture caller retains the counter through callback dispatch.
            unsafe { (*target).fetch_add(1, Ordering::Release) };
        }
    }

    /// # Safety
    /// `counter` must remain valid on this thread until its timer fires. Call once per process.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn FixtureLingeringTimer(counter: *mut AtomicU32) -> usize {
        TIMER_TARGET.store(counter, Ordering::Release);
        // SAFETY: the callback has the TIMERPROC ABI and lives in this DLL.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(
                std::ptr::null_mut(),
                0,
                1,
                Some(FixtureTimerCallback),
            )
        }
    }
}

// macOS requires both bundle entry points, even for a device-free fixture.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn bundleEntry(_bundle: *const std::ffi::c_void) -> bool {
    InitDll()
}
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub extern "C" fn bundleExit() -> bool {
    ExitDll()
}
