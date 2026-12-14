//! The interface every sound-making or sound-changing node implements.
//!
//! A [`Processor`] is prepared on a non-real-time thread and then moved to the audio thread,
//! where only [`Processor::process`] is called. `process` must not allocate, lock or do I/O.

/// A note event inside one block. `offset` is the frame index inside the block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteEvent {
    pub offset: u32,
    pub kind: NoteKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoteKind {
    On {
        pitch: u8,
        velocity: f32,
    },
    Off {
        pitch: u8,
    },
    /// A controller change on the note's channel: a MIDI CC (`number` 0..=127, `value`
    /// 0..=127), channel aftertouch ([`CTRL_AFTERTOUCH`], 0..=127) or pitch bend
    /// ([`CTRL_PITCH_BEND`], -8192..=8191). An instrument that wants them keeps them with
    /// [`ControlState`](crate::control::ControlState).
    Control {
        number: u8,
        value: i32,
    },
}

/// The `number` of a [`NoteKind::Control`] that is channel aftertouch.
pub const CTRL_AFTERTOUCH: u8 = 128;
/// The `number` of a [`NoteKind::Control`] that is pitch bend.
pub const CTRL_PITCH_BEND: u8 = 129;

impl NoteKind {
    pub fn control(number: u8, value: i32) -> NoteKind {
        NoteKind::Control { number, value }
    }
}

/// One block of stereo audio, processed in place.
///
/// Sources (instruments, oscillators) overwrite it; effects read and write it.
pub struct AudioIo<'a> {
    pub transport: Option<crate::sandbox::BlockTime>,
    pub left: &'a mut [f32],
    pub right: &'a mut [f32],
    /// The sidechain key summed for this block, aligned to the main signal at
    /// this insert (ENG-078). `None` (everywhere but the key's insert): the
    /// processor takes its own signal as its key.
    pub key: Option<(&'a [f32], &'a [f32])>,
    /// Pad signals taken before the channel inserts. Only a routed kit uses these.
    pub pad_routes: Option<&'a mut [PadRoute]>,
    /// The instrument plug-in currently producing the block.
    pub route_owner: u64,
}

/// A preallocated block for one pad's direct bus output.
pub struct PadRoute {
    pub plugin: u64,
    pub pad: usize,
    pub bus: usize,
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    pub(crate) saved_left: Vec<f32>,
    pub(crate) saved_right: Vec<f32>,
    pub(crate) layer_delays: Vec<crate::split::Line>,
}

impl PadRoute {
    pub fn new(plugin: u64, pad: usize, bus: usize, frames: usize) -> Self {
        Self::with_layers(plugin, pad, bus, frames, &[])
    }

    pub(crate) fn with_layers(
        plugin: u64,
        pad: usize,
        bus: usize,
        frames: usize,
        delays: &[u32],
    ) -> Self {
        Self {
            plugin,
            pad,
            bus,
            left: vec![0.0; frames],
            right: vec![0.0; frames],
            saved_left: vec![0.0; frames],
            saved_right: vec![0.0; frames],
            layer_delays: delays
                .iter()
                .map(|&d| crate::split::Line::new(d, frames))
                .collect(),
        }
    }

    pub fn clear(&mut self, frames: usize) {
        self.left[..frames].fill(0.0);
        self.right[..frames].fill(0.0);
    }
}

impl AudioIo<'_> {
    pub fn frames(&self) -> usize {
        self.left.len()
    }

    pub fn clear(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
    }
}

impl<'a> AudioIo<'a> {
    /// A block over `left` and `right`, as a processor that runs others hands them one.
    pub fn new(left: &'a mut [f32], right: &'a mut [f32]) -> AudioIo<'a> {
        AudioIo {
            transport: None,
            left,
            right,
            key: None,
            pad_routes: None,
            route_owner: 0,
        }
    }
}

/// Whether a block is rendered for the device or faster/slower than real time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderMode {
    Realtime,
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcessSetup {
    pub sample_rate: f64,
    /// The engine never calls `process` with more frames than this (ENG-023).
    pub max_block: usize,
    pub mode: RenderMode,
}

pub trait Processor: Send {
    fn name(&self) -> &str;

    /// Called on a non-real-time thread before the processor joins a plan.
    fn prepare(&mut self, setup: &ProcessSetup);

    /// Called on the audio thread. `io.frames() <= setup.max_block`.
    fn process(&mut self, io: &mut AudioIo<'_>, events: &[NoteEvent]);

    /// Collect the instrument track indices this processor's note receiving effects use.
    /// Called only while building a plan.
    fn note_sources(&self, _out: &mut Vec<usize>) {}

    /// Give note receivers the current block before any track renders. Implementations must
    /// use storage prepared off the audio thread.
    fn note_block(&mut self, _source: usize, _events: &[NoteEvent], _start: u64, _reset: bool) {}

    /// Absolute input latency, including the inserts before this processor.
    fn note_delay(&mut self, _before: u32) {}

    /// Latency the processor adds, in frames.
    fn latency(&self) -> u32 {
        0
    }
    /// True only for a silent source whose signal comes wholly from its timeline.
    /// Mixing that signal ahead does not advance any processor state.
    fn timeline_only(&self) -> bool {
        false
    }
    /// For a processor whose work runs in another process (ENG-060): the frames processed
    /// there and the time that took, in ns, both counted from a point of its own. `None` for
    /// one that works where it is called.
    fn child_time(&self) -> Option<(u64, u64)> {
        None
    }

    /// Starts getting ready for `setup` before the plan is built (ENG-064), so that a song's
    /// plugins open one by one while its window keeps drawing. A processor whose work runs in
    /// another process asks for the opening there and returns at once, and
    /// [`Processor::preparing`] is true until the answer has come; [`Processor::finish_prepare`]
    /// then takes it. By default the processor is prepared here.
    fn begin_prepare(&mut self, setup: &ProcessSetup) {
        self.prepare(setup);
    }

    /// Ends what [`Processor::begin_prepare`] started for the same `setup`, waiting for it if
    /// need be. By default there is nothing left.
    fn finish_prepare(&mut self, _setup: &ProcessSetup) {}

    /// True while what [`Processor::begin_prepare`] started is still going on.
    fn preparing(&self) -> bool {
        false
    }

    /// Lets [`Processor::finish_prepare`] return before the work in another process is done
    /// (ENG-065): the processor then stands in with the dry signal (silence, for an
    /// instrument) and sounds from the block it is ready in. By default there is nothing to
    /// wait for.
    fn allow_late(&mut self) {}

    /// The splitter itself, for a [`crate::split::SplitProc`] (ENG-074): the plan reaches its
    /// branches through it. `None` for every other processor.
    fn split(&self) -> Option<&crate::split::SplitProc> {
        None
    }

    /// The splitter itself, to hand a sidechain key to a plug-in in its branches (ENG-079).
    fn split_mut(&mut self) -> Option<&mut crate::split::SplitProc> {
        None
    }

    /// The multi-instrument itself, for a [`crate::multi::MultiProc`] (ENG-075): the plan
    /// reaches its layers' values through it. `None` for every other processor.
    fn multi(&self) -> Option<&crate::multi::MultiProc> {
        None
    }

    /// Queues a source-owned note without borrowing a controller or allocating.
    fn live_input(&mut self, _input: crate::performance::Input) -> bool {
        false
    }
    fn release_live_inputs(&mut self) {}
}

/// A processor made ready before its plan (ENG-064): `prepare` with the setup it was readied
/// for only ends that ([`Processor::finish_prepare`]); with another one it prepares anew.
pub struct Readied {
    inner: Box<dyn Processor>,
    setup: Option<ProcessSetup>,
}

impl Readied {
    /// Begins readying `inner` for `setup`.
    pub fn new(mut inner: Box<dyn Processor>, setup: &ProcessSetup) -> Readied {
        inner.begin_prepare(setup);
        Readied {
            inner,
            setup: Some(*setup),
        }
    }
}

impl Processor for Readied {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn prepare(&mut self, setup: &ProcessSetup) {
        if self.setup.take() == Some(*setup) {
            self.inner.finish_prepare(setup);
        } else {
            self.inner.prepare(setup);
        }
    }

    fn process(&mut self, io: &mut AudioIo<'_>, events: &[NoteEvent]) {
        self.inner.process(io, events);
    }

    fn latency(&self) -> u32 {
        self.inner.latency()
    }

    fn timeline_only(&self) -> bool {
        self.inner.timeline_only()
    }

    fn child_time(&self) -> Option<(u64, u64)> {
        self.inner.child_time()
    }

    fn preparing(&self) -> bool {
        self.setup.is_some() && self.inner.preparing()
    }

    fn allow_late(&mut self) {
        self.inner.allow_late();
    }

    fn split(&self) -> Option<&crate::split::SplitProc> {
        self.inner.split()
    }

    fn split_mut(&mut self) -> Option<&mut crate::split::SplitProc> {
        self.inner.split_mut()
    }

    fn multi(&self) -> Option<&crate::multi::MultiProc> {
        self.inner.multi()
    }

    fn live_input(&mut self, input: crate::performance::Input) -> bool {
        self.inner.live_input(input)
    }
    fn release_live_inputs(&mut self) {
        self.inner.release_live_inputs();
    }
}
