//! The input a short save holds back (PRJ-031): before the save needs its veil, the window's
//! presses, keys and typed text wait, as they did with a synchronous save, and come in order
//! once it is done; after the veil they go. A key's characters come as text of their own,
//! not with the key's event let through again, so the text waits beside the keys (UI-326,
//! review 3 M1: a value typed while a double press's undo runs on the worker). A copy or a
//! paste of inserts asking its plug-ins for their state holds the input the same way, all
//! the while it waits, as it has no veil (MIX-045).

use std::ops::Range;

use crate::studio::{Geometry, Studio};
use gpui::{Context, PlatformInput, Window};
use std::rc::Rc;

/// One piece of input held back: an event, or text typed into a field.
pub(crate) enum Held {
    Event(PlatformInput, Option<Box<crate::native_key::Native>>),
    Text(Option<Range<usize>>, String),
    Mark(Option<Range<usize>>, String),
    Unmark,
    ReleaseKeys,
    ReleasePointer,
    Files {
        paths: Vec<std::path::PathBuf>,
        at: (f32, f32),
        shift: bool,
        alt: Option<bool>,
    },
}

impl Held {
    pub(crate) fn apply(self, s: &mut Studio, g: &Geometry) {
        match self {
            Self::Text(range, text) => s.ime_replace(range, &text, false),
            Self::Mark(range, text) => s.ime_replace(range, &text, true),
            Self::Unmark => s.ime_unmark(),
            Self::ReleasePointer => s.end_window_pointer(),
            Self::ReleaseKeys => s.release_window_keys(),
            Self::Files {
                paths,
                at,
                shift,
                alt,
            } => {
                if let Some(alt) = alt {
                    s.arrange.clip_drop.alt = alt;
                }
                s.files_landed(g, at.0, at.1, &paths, shift);
            }
            Self::Event(..) => unreachable!("GPUI dispatches window events"),
        }
    }
}

/// What waits for the save, in the order it came.
#[derive(Default)]
pub(crate) struct HeldInput {
    inputs: Vec<Held>,
    song: Option<Rc<()>>,
}

impl Studio {
    // There may be no mouse-up after deactivation. Finish continuous controls,
    // but never commit a drop at an unknown destination.
    pub(crate) fn end_window_pointer(&mut self) {
        if self.instruments.detached_target.is_some() {
            self.device_focus_lost();
        } else if self.instruments.detached_macros {
            self.level_up();
            self.macro_up();
            if let Some(w) = self.macro_pad.as_mut() {
                w.focused = false;
            }
        } else if self.instruments.detached_channel {
            self.level_up();
            self.channel_note_off();
            if let Some(w) = self.channel.as_mut() {
                w.grab = None;
                w.keyboard_drag = None;
            }
        } else {
            self.main_focus_lost();
            self.pointer_held = false;
            self.text_drag = false;
            self.coarse_up();
            self.knobs_up();
            self.bar_up();
            self.edge_up();
            self.side_up();
            self.pan_end();
            self.input_map.middle_origin = None;
            self.input_map.zoom_box = None;
            self.ruler_drag_up();
            self.level_up();
            self.drag_end();
            self.mixer.seam.pressed = false;
            self.mixer.insert_drag = None;
            self.mixer.name_drag = None;
            self.mixer.fx_drag = None;
            if self.browser.file_drag.is_some() {
                self.clip_drop_end();
            }
            self.let_go_drags();
            if self.arrange.drag.take().is_some() {
                self.arrange.touched();
            }
            if self.roll.drag.is_some() || self.roll.listen.is_some() {
                self.roll.cancel();
                self.sound_roll_audition();
            }
        }
    }

    fn release_window_keys(&mut self) {
        if !self.pc_keys.down.is_empty() {
            self.pc_keys_release();
        }
        self.key_sound_up();
    }

    pub(crate) fn input_pending(&self) -> bool {
        Rc::strong_count(&self.pending_input) > 1
    }
}

impl HeldInput {
    /// Focus can move before a queued key press runs. The release may then
    /// go to a different app, so end the note after the press in this queue.
    /// Return true if this window can finish the pointer gesture immediately.
    #[must_use]
    pub(crate) fn focus_lost(&mut self, s: &mut Studio) -> bool {
        self.discard_old_song(s);
        let pressed = self
            .inputs
            .iter()
            .any(|h| matches!(h, Held::Event(PlatformInput::KeyDown(_), _)))
            || !s.pc_keys.down.is_empty()
            || s.roll.audition_by_key;
        if pressed && self.queue(s, Held::ReleaseKeys).is_some() {
            s.release_window_keys();
        }
        // A read can borrow the session after a knob press has already run.
        self.queue(s, Held::ReleasePointer).is_some()
    }

    /// Keep new arrivals behind earlier input until the window can replay it.
    /// Each waiting window keeps one reference, including during deferred dispatch.
    /// Closing the window releases it too, without needing a final frame.
    pub(crate) fn queue(&mut self, s: &Studio, mut input: Held) -> Option<Held> {
        self.discard_old_song(s);
        let Some(defers) = s
            .input_hold()
            .or_else(|| (!self.inputs.is_empty()).then_some(true))
        else {
            return Some(input);
        };
        if let Held::Event(PlatformInput::KeyDown(_), native) = &mut input {
            *native = crate::native_key::take().map(Box::new);
        }
        if defers
            || matches!(input, Held::ReleaseKeys | Held::ReleasePointer)
            || self.releases_press(&input)
        {
            self.song.get_or_insert_with(|| s.pending_input.clone());
            self.inputs.push(input);
        }
        None
    }

    // After a save's veil, keep only releases whose presses already wait.
    fn releases_press(&self, held: &Held) -> bool {
        let waits = |f: &dyn Fn(&PlatformInput) -> bool| {
            self.inputs
                .iter()
                .any(|h| matches!(h, Held::Event(e, _) if f(e)))
        };
        match held {
            Held::Event(PlatformInput::MouseUp(up), _) => {
                waits(&|e| matches!(e, PlatformInput::MouseDown(down) if down.button == up.button))
            }
            Held::Event(PlatformInput::KeyUp(up), _) => waits(
                &|e| matches!(e, PlatformInput::KeyDown(down) if down.keystroke.key == up.keystroke.key),
            ),
            _ => false,
        }
    }

    fn discard_old_song(&mut self, s: &Studio) {
        if self
            .song
            .as_ref()
            .is_some_and(|song| !Rc::ptr_eq(song, &s.pending_input))
        {
            self.inputs.clear();
            self.song = None;
        }
    }

    pub(crate) fn release(&mut self, s: &Studio) -> Vec<Held> {
        self.discard_old_song(s);
        if s.input_hold().is_some() {
            return Vec::new();
        }
        self.song = None;
        std::mem::take(&mut self.inputs)
    }

    pub(crate) fn replay<V: 'static>(
        &mut self,
        studio: &Rc<std::cell::RefCell<Studio>>,
        window: &mut Window,
        cx: &mut Context<V>,
        apply: fn(&mut V, Held, &Window, &mut Context<V>),
    ) {
        if self.inputs.is_empty() {
            return;
        }
        let inputs = self.release(&studio.borrow());
        if inputs.is_empty() {
            window.request_animation_frame();
            return;
        }
        let view = cx.entity();
        let studio = studio.clone();
        let pending = studio.borrow().pending_input.clone();
        window.defer(cx, move |window, cx| {
            for input in inputs {
                if !Rc::ptr_eq(&pending, &studio.borrow().pending_input) {
                    break;
                }
                match input {
                    Held::Event(event @ PlatformInput::KeyDown(_), native) => {
                        crate::native_key::replay(native.map(|n| *n), || {
                            window.dispatch_event(event, cx);
                        });
                    }
                    Held::Event(event, _) => {
                        window.dispatch_event(event, cx);
                    }
                    other => view.update(cx, |v, cx| apply(v, other, window, cx)),
                }
            }
        });
    }
}
