//! The real screen: the top bar that is also the title bar, the track column,
//! the arrangement and the drawer.
//!
//! The pictures of the three regions are [`crate::draw`]; what is where and
//! what a press does is [`crate::studio`]. This file wires them to GPUI: it
//! paints the top bar, turns mouse, wheel and key events into
//! calls on the [`Studio`], and runs the window (and, with `--shot`, the
//! screenshot run of [`crate::shot`]).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, Bounds, Context, DragMoveEvent, ElementInputHandler, EntityInputHandler, ExternalPaths,
    FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, Render, ScrollDelta, ScrollWheelEvent, TitlebarOptions, TouchPhase,
    UTF16Selection, Window, WindowBounds, WindowControlArea, WindowDecorations, WindowOptions,
    canvas, div, point, prelude::*, px, size, svg,
};
use xirius_design::{FontSize, Layout, Weight};

use xirius_session::output::OutputMode;

use crate::app::Place;
use crate::assets::{Assets, LOGO_PATH};
use crate::draw::{Pen, paint_overlay, paint_roll};
use crate::held_input::{Held, HeldInput};
use crate::paint::Colors;
use crate::park::{PARK_AT, park};
use crate::shot::{self, Act, Capture, Outcome, Play};
use crate::studio::{FileRequest, Geometry, Hit, Studio};
use crate::theme::{THEME, ui_font};
use crate::tools::Mods;

pub const WINDOW_TITLE: &str = "Xirius";

/// How long the end of the last window waits for the song a callback still holds (UI-282).
const CLOSED_BORROW_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Wheel "lines" are this many pixels (only for real mouse wheels).
const LINE_PX: f32 = 20.0;
/// One notch of the wheel zooms by one step.
pub(crate) const ZOOM_NOTCH_PX: f32 = 60.0;

pub struct Options {
    /// Logical size of the window.
    pub window: (f32, f32),
    pub place: Place,
    /// Run the screenshot script and write the pictures here.
    pub shots: Option<PathBuf>,
    /// Which script: one of [`crate::SCRIPTS`].
    pub script: &'static [shot::Shot],
    pub roll_bench: Option<PathBuf>,
    /// Measure 64 strips playing in the mixer (UI-024) and write the numbers here.
    pub mixer_bench: Option<PathBuf>,
    /// With `mixer_bench`, a splitter of this many branches in one strip, its editor open
    /// (MIX-045); 0 for none.
    pub bench_branches: usize,
    /// The measured splitter's channel editor is open (`--editor closed` shuts it).
    pub bench_editor: bool,
    pub light: bool,
    /// Where the transport plays to.
    pub output: OutputMode,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            window: (1440.0, 860.0),
            place: Place::Centered,
            shots: None,
            script: shot::SCRIPT,
            roll_bench: None,
            mixer_bench: None,
            bench_branches: 0,
            bench_editor: true,
            light: false,
            output: OutputMode::Device,
        }
    }
}

/// The body's size for a window: everything between the top bar and the bottom bar.
fn body_size(window: &Window) -> (f32, f32) {
    let s = window.viewport_size();
    (
        f32::from(s.width),
        (f32::from(s.height) - Layout::TOP_BAR_H - Layout::BOTTOM_BAR_H).max(0.0),
    )
}

pub(crate) fn geometry(studio: &Studio, window: &Window) -> Geometry {
    let (w, h) = body_size(window);
    studio.geometry(w, h)
}

/// A point in the window as a point in the body.
fn in_body(p: Point<gpui::Pixels>) -> (f32, f32) {
    (f32::from(p.x), f32::from(p.y) - Layout::TOP_BAR_H)
}

fn mods(m: Modifiers) -> Mods {
    Mods {
        ctrl: m.control || m.platform,
        shift: m.shift,
        alt: m.alt,
    }
}

pub(crate) struct Screen {
    device_windows: crate::device_window::Windows,
    loading_windows: crate::editor_loading::Windows,
    pending_save_input: HeldInput,
    context_touch: crate::context::touch::Touch<MouseDownEvent>,
    replaying_touch: bool,
    studio: Rc<RefCell<Studio>>,
    colors: Rc<Colors>,
    focus: FocusHandle,
    background: gpui::Entity<crate::roll::layer::Background>,
    /// The theme a script asked for (`--light`); otherwise `ui.theme` decides (SET-002).
    fixed_theme: Option<xirius_design::Theme>,
    /// This window's handle once the tools' cursors are set up on it (`pointer_os`), and how
    /// many frames have looked for it.
    #[cfg(windows)]
    pointer_window: Option<isize>,
    #[cfg(windows)]
    pointer_looks: u8,
    /// The MCP server an outside AI reaches the song through; it stops with
    /// the window.
    _ai_server: Option<xirius_mcp::background::Background>,
    /// Files from outside are being dragged over the window.
    files_dragged: bool,
    /// Whether Caps Lock was on at the last change of the modifiers this window saw; forgotten
    /// while the window is in the background, so a Caps Lock pressed in another app does not
    /// count (KEY-012).
    last_caps: Option<bool>,
    _activation: Option<gpui::Subscription>,
    _visibility: gpui::Subscription,
}

impl Screen {
    /// Before a short save needs a veil, input waits as it did with a synchronous save; while
    /// inserts ask their plug-ins too (MIX-045).
    fn queue_save_input(&mut self, input: PlatformInput) -> bool {
        self.pending_save_input
            .queue(&self.studio.borrow(), Held::Event(input, None))
            .is_none()
    }

    fn input(&mut self, input: Held, window: &Window, cx: &mut Context<Self>) {
        let mut studio = self.studio.borrow_mut();
        if let Some(input) = self.pending_save_input.queue(&studio, input) {
            if !studio.input_blocked() && !studio.remote_card_holds() {
                let g = geometry(&studio, window);
                input.apply(&mut studio, &g);
            } else if matches!(input, Held::Files { .. }) {
                studio.drop_hover(false);
            }
        }
        cx.notify();
    }

    fn right_pressed(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.queue_save_input(PlatformInput::MouseDown(ev.clone())) {
            return;
        }
        if self.context_touch.waiting() {
            let _ = self
                .context_touch
                .poll(std::time::Instant::now() + crate::context::touch::HOLD);
        }
        self.studio.borrow_mut().view_read.cleanup.want_open = false;
        window.focus(&self.focus, cx);
        let mut s = self.studio.borrow_mut();
        if s.input_blocked() {
            return;
        }
        let g = geometry(&s, window);
        let (x, y) = in_body(ev.position);
        // A card of remote control covers the screen: no menu opens under it (UI-391).
        if s.remote_card_at(&g, x, y).is_some() {
            return;
        }
        if s.sound_preparing() || s.recovery.is_some() || s.settings.is_some() {
            return;
        }
        if s.palette.is_some() {
            if s.close_palette() {
                cx.notify();
            }
            return;
        }
        if s.window_right_press(&g, x, y, ev.modifiers.shift) {
            cx.notify();
        }
    }
    fn moved(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.pressed_button.is_some()
            && self.queue_save_input(PlatformInput::MouseMove(ev.clone()))
        {
            return;
        }
        if ev.pressed_button.is_none() {
            let _ = self.context_touch.release();
        }
        if let Some(press) = self.context_touch.moved(in_body(ev.position)) {
            self.replaying_touch = true;
            self.pressed(&press, window, cx);
            self.replaying_touch = false;
        }
        if self.context_touch.waiting() {
            return;
        }
        let mut studio = self.studio.borrow_mut();
        if ev.pressed_button.is_none() {
            // A release outside the window that did not come here.
            studio.pointer_held = false;
            studio.text_drag = false;
        }
        if studio.text_drag {
            let g = geometry(&studio, window);
            let (x, y) = in_body(ev.position);
            if studio.text_drag_to(&g, x, y) {
                cx.notify();
                return;
            }
        }
        if studio.opening.is_some() {
            let g = geometry(&studio, window);
            let (x, y) = in_body(ev.position);
            let open = studio.opening.as_mut().unwrap();
            let full = crate::opening_view::name_rect(&g).contains(x, y);
            let cancel = crate::opening_view::cancel_rect(&g).contains(x, y);
            if open.full_name != full || open.cancel_hover != cancel {
                open.full_name = full;
                open.cancel_hover = cancel;
                cx.notify();
            }
            return;
        }
        let g = geometry(&studio, window);
        let (x, y) = in_body(ev.position);
        // A card of remote control covers the screen (UI-391): its buttons light, and nothing
        // under it follows the pointer.
        if let Some(spot) = studio.remote_card_at(&g, x, y) {
            let hover = Hit::Remote(spot);
            if studio.hover != hover {
                studio.hover = hover;
                cx.notify();
            }
            return;
        }
        // A knob of the list of a plugin's knobs held (PLG-080).
        if ev.pressed_button.is_some() && studio.knobs_moved(&g, x, y, mods(ev.modifiers)) {
            cx.notify();
            return;
        }
        // What covers the body takes the move below, before the press flow: the pointer's
        // place and shape still follow it.
        if (studio.saving.is_some()
            || studio.sound_preparing()
            || studio.recovery.is_some()
            || studio.settings.is_some()
            || studio.palette.is_some())
            && studio.covered_moved(&g, x, y)
        {
            cx.notify();
        }
        if studio.saving.is_some() {
            if studio.save_hover(&g, x, y) {
                cx.notify();
            }
            return;
        }
        if studio.sound_preparing() {
            if studio.prepare_hover(&g, x, y) {
                cx.notify();
            }
            return;
        }
        if studio.recovery.is_some() {
            if studio.recovery_hover(&g, x, y) {
                cx.notify();
            }
            return;
        }
        if studio.settings.is_some() {
            if studio.settings_hover(x, y) {
                cx.notify();
            }
            return;
        }
        if studio.palette.is_some() {
            if studio.palette_hover(&g, x, y) {
                cx.notify();
            }
            return;
        }
        // A browser row's drag asks what is under the pointer, frontmost first, before the
        // press flow lights its plan (UI-353): the button's window keeps the drag's events.
        if ev.pressed_button.is_some()
            && (studio.browser.file_drag.is_some() || studio.browser.drag.is_some())
        {
            let over = self.device_windows.over(window, (x, y), cx);
            if over != studio.over {
                let old = std::mem::replace(&mut studio.over, over);
                for over in [old, studio.over] {
                    if let crate::independent::Over::Window(kind, _) = over {
                        self.device_windows.notify(kind, cx);
                    }
                }
                cx.notify();
            }
        }
        if studio.window_moved(&g, x, y, mods(ev.modifiers)) {
            cx.notify();
        }
    }

    /// The pointer left the window without a last move: nothing is under it,
    /// so the hover goes (a button pressed last would stay lit otherwise).
    fn exited(&mut self, _ev: &MouseExitEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.context_touch.release();
        let mut studio = self.studio.borrow_mut();
        studio.seam_left(std::time::Instant::now());
        if studio.hover != Hit::None {
            studio.hover = Hit::None;
            cx.notify();
        }
        cx.notify();
    }

    fn pressed(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if !self.replaying_touch && crate::pointer_os::from_touch() {
            let studio = self.studio.borrow();
            if !studio.input_blocked()
                && studio.popup.is_none()
                && studio.settings.is_none()
                && studio.palette.is_none()
                && studio.recovery.is_none()
                && !studio.sound_preparing()
                // A touch on a card of remote control presses it at once (UI-391).
                && studio.remote_card().is_none()
            {
                drop(studio);
                self.context_touch.press(
                    ev.clone(),
                    in_body(ev.position),
                    std::time::Instant::now(),
                );
                window.request_animation_frame();
                return;
            }
        }
        self.studio.borrow_mut().view_read.cleanup.want_open = false;
        self.studio.borrow_mut().pointer_held = true;
        if self.queue_save_input(PlatformInput::MouseDown(ev.clone())) {
            let mut s = self.studio.borrow_mut();
            let g = geometry(&s, window);
            let (x, y) = in_body(ev.position);
            s.saving_press(&g, x, y);
            cx.notify();
            return;
        }
        window.focus(&self.focus, cx);
        let mut studio = self.studio.borrow_mut();
        let g = geometry(&studio, window);
        let (x, y) = in_body(ev.position);
        #[cfg(windows)]
        let coarse = Some((
            crate::pointer_os::from_touch(),
            crate::pointer_os::from_pen_or_touch(),
        ));
        #[cfg(not(windows))]
        let coarse = None;
        // The order is the studio's, the one the tests drive (`screen_press`).
        let out = studio.screen_press(&g, x, y, ev.click_count as u32, mods(ev.modifiers), coarse);
        drop(studio);
        if out.notify {
            cx.notify();
        }
        if out.settings {
            self.settings_files(cx);
        } else if out.files {
            self.files(cx);
        }
    }

    /// The middle button holds the view under it (EDT-068).
    fn middle_pressed(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.studio.borrow_mut().view_read.cleanup.want_open = false;
        window.focus(&self.focus, cx);
        let mut studio = self.studio.borrow_mut();
        studio.pointer_held = true;
        if studio.input_blocked() || studio.home_shown() {
            return;
        }
        let g = geometry(&studio, window);
        let (x, y) = in_body(ev.position);
        if studio.remote_card_at(&g, x, y).is_some() {
            return;
        }
        if studio.settings.is_none() && studio.middle_down(&g, x, y) {
            cx.notify();
        }
    }

    fn middle_released(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mut studio = self.studio.borrow_mut();
        studio.pointer_held = false;
        if studio.input_blocked() {
            return;
        }
        let g = geometry(&studio, window);
        if studio.middle_up(&g) {
            cx.notify();
        }
    }

    fn wheel(&mut self, ev: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.queue_save_input(PlatformInput::ScrollWheel(ev.clone())) {
            return;
        }
        let mut studio = self.studio.borrow_mut();
        let g = geometry(&studio, window);
        // A card of remote control covers the screen: nothing under it scrolls (UI-391).
        let (x, y) = in_body(ev.position);
        if studio.remote_card_at(&g, x, y).is_some() {
            return;
        }
        let d = ev.delta.pixel_delta(px(LINE_PX));
        if studio.window_wheel(
            &g,
            in_body(ev.position),
            f32::from(d.x),
            f32::from(d.y),
            mods(ev.modifiers),
            ev.modifiers.control,
        ) {
            cx.notify();
        }
    }

    /// 「Xirius について」 from the app's menu (macOS's menu bar; LIC-015).
    fn about_menu(
        &mut self,
        _: &crate::app_menu::AboutXirius,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut studio = self.studio.borrow_mut();
        let g = geometry(&studio, window);
        if studio.about_from_menu(&g) {
            cx.notify();
        }
    }

    fn key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if (!matches!(k.key.as_str(), "space" | "escape")
            || self
                .studio
                .borrow()
                .saving
                .as_ref()
                .is_some_and(|s| s.borrows_session()))
            && self.queue_save_input(PlatformInput::KeyDown(ev.clone()))
        {
            return;
        }
        let blocked_key = {
            let mut s = self.studio.borrow_mut();
            s.unsaved_key(&k.key)
                || s.remote_bar_key(&k.key)
                || s.prepare_key(&k.key)
                || s.opening_key(&k.key)
                || s.saving_key(&k.key)
        };
        if blocked_key {
            cx.notify();
            return;
        }
        // A veil over a job that stops the person: Esc cancels it before anything else (UI-061).
        if k.key == "escape" && crate::wait::cancel() {
            cx.notify();
            return;
        }
        let native = crate::native_key::take();
        let key = native
            .as_ref()
            .and_then(|key| key.key.as_deref())
            .unwrap_or(&k.key);
        let code = native.as_ref().and_then(|key| key.code.as_deref());
        let character = native
            .as_ref()
            .and_then(|key| key.character.as_deref())
            .or(k.key_char.as_deref());
        let mut studio = self.studio.borrow_mut();
        let g = geometry(&studio, window);
        let m = mods(k.modifiers);
        // The song's instruments are opening: only Esc (後で読む) does anything (ENG-064).
        if studio.prepare_key(&k.key) {
            cx.notify();
            return;
        }
        // The card after a crash waits for an answer before any key does anything.
        if studio.recovery_key(&g, &k.key) {
            cx.notify();
            return;
        }
        // So does 「使われていない録音を整理」 (BRW-004).
        if studio.cleanup_key(&g, &k.key) {
            cx.notify();
            return;
        }
        // The start screen's keys (UI-350): Tab, the arrows, Enter, Space, Esc.
        if studio.home_key(&g, &k.key, m) {
            cx.notify();
            return;
        }
        // The list of a plugin's knobs (PLG-080): its fields and the knob that has the keys.
        if studio.knobs_key(&k.key, m) {
            cx.notify();
            return;
        }
        // A field of text takes its editing keys first (Ctrl+A/Z/Y/C/X/V and the selecting keys).
        if text_key_with_clipboard(&mut studio, &k.key, m, cx) {
            cx.notify();
            return;
        }
        // The settings take every key while open, and Ctrl+, opens them
        // (SET-001); their fields' letters come through the IME too.
        let logical = character.filter(|c| {
            c.chars().count() == 1
                && !c
                    .chars()
                    .any(|ch| ch.is_alphanumeric() || ch.is_whitespace() || ch.is_control())
        });
        let capture_mods = if logical.is_some() {
            Mods { shift: false, ..m }
        } else {
            m
        };
        if studio.settings.is_some() && studio.settings_key(logical.unwrap_or(key), capture_mods) {
            cx.notify();
            drop(studio);
            self.settings_files(cx);
            return;
        }
        // The palette's letters do not come with the key: the IME hands
        // them on (`EntityInputHandler` below).
        if m.ctrl
            && k.key == "c"
            && let Some(text) = studio
                .palette
                .as_ref()
                .and_then(|p| p.selected_result_text())
        {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            return;
        }
        if studio.palette.is_some() && studio.palette_key(&g, &k.key, m) {
            cx.notify();
            drop(studio);
            self.files(cx);
            return;
        }
        let out = studio.song_key(
            &g,
            crate::input_dispatch::KeyIn {
                key: &k.key,
                mapped: key,
                key_char: k.key_char.as_deref(),
                character,
                code,
                mods: m,
                held: ev.is_held,
            },
        );
        if out.notify {
            cx.notify();
        }
        drop(studio);
        if out.files {
            self.files(cx);
        }
    }

    /// A key came up: a PC key that played a note lets it go (UI-074).
    fn key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.queue_save_input(PlatformInput::KeyUp(ev.clone())) {
            return;
        }
        let mut studio = self.studio.borrow_mut();
        // Space let go during a drag: the edge scroll goes back to its pace (EDT-046).
        if studio.drag_space(&ev.keystroke.key, false)
            | studio.pc_key_up(&ev.keystroke.key)
            | studio.key_sound_up()
        {
            cx.notify();
        }
    }

    fn released(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (tap, consumed) = self.context_touch.release();
        if let Some(press) = tap {
            self.replaying_touch = true;
            self.pressed(&press, window, cx);
            self.replaying_touch = false;
        }
        {
            let mut s = self.studio.borrow_mut();
            // A click can raise the main window without changing the foreground window.
            #[cfg(windows)]
            if s.pointer_held {
                s.raise_editors_over(crate::device_window::hwnd_of(window) as u64);
            }
            s.pointer_held = false;
            s.text_drag = false;
            // A knob of the list of a plugin's knobs let go: its value goes in (PLG-080).
            if s.knobs_up() {
                drop(s);
                cx.notify();
                return;
            }
        }
        if consumed {
            return;
        }
        if self.queue_save_input(PlatformInput::MouseUp(ev.clone())) {
            return;
        }
        let mut studio = self.studio.borrow_mut();
        studio.coarse_up();
        if studio.input_blocked() {
            studio.let_go_drags();
            return;
        }
        if studio.bar_up() || studio.edge_up() | studio.side_up() {
            cx.notify();
            return;
        }
        if studio.palette.is_some()
            || studio.settings.is_some()
            || studio.recovery.is_some()
            || studio.sound_preparing()
        {
            studio.let_go_drags();
            return;
        }
        let g = geometry(&studio, window);
        let (x, y) = in_body(ev.position);
        // A card of remote control took the press: nothing under it is let go on (UI-391).
        if studio.remote_card_at(&g, x, y).is_some() {
            studio.let_go_drags();
            return;
        }
        // The release lands where the frontmost window under the pointer takes it
        // (UI-353): the drag's window keeps its events, so this asks again.
        if studio.browser.file_drag.is_some() || studio.browser.drag.is_some() {
            studio.over = crate::shot::take_drop_target()
                .unwrap_or_else(|| self.device_windows.over(window, (x, y), cx));
        }
        if studio.window_released(&g, x, y, mods(ev.modifiers)) {
            cx.notify();
        }
    }

    fn modifiers(
        &mut self,
        ev: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let caps = ev.capslock.on;
        let caps_pressed = self.last_caps.is_some_and(|was| was != caps);
        self.last_caps = Some(caps);
        let mut studio = self.studio.borrow_mut();
        // A card of remote control covers the screen: Caps Lock's mapped key and the like do
        // nothing under it (UI-391).
        if studio.input_blocked() || studio.remote_card_holds() {
            return;
        }
        // Shift pressed or let go over a Drum Kit while files are dragged: what they would
        // do changes where the pointer is (N3-kit-1).
        if self.files_dragged {
            let g = geometry(&studio, window);
            if studio.drag_shift(&g, ev.modifiers.shift) {
                cx.notify();
            }
        }
        // The same for a browser row's drag over a device window (UI-353).
        if let crate::independent::Over::Window(kind, _) = studio.over
            && studio.browser_row_over(ev.modifiers.shift)
        {
            self.device_windows.notify(kind, cx);
            cx.notify();
        }
        if studio.recovery.is_some() || studio.sound_preparing() {
            return;
        }
        if studio.settings.is_some() {
            if studio.settings_mods(mods(ev.modifiers)) {
                cx.notify();
            }
            return;
        }
        if studio.palette.is_some() {
            return;
        }
        let g = geometry(&studio, window);
        // Caps Lock reaches the window only as a change of its light.
        if caps_pressed && studio.mapped_key(&g, "capslock", None, mods(ev.modifiers)) {
            cx.notify();
        }
        if let Some(ctx) = studio.roll_ctx(&g) {
            let out = studio.roll.mods_changed(&ctx, mods(ev.modifiers));
            if studio.apply_roll(&g, out) {
                cx.notify();
            }
        }
        if studio.arrange_mods(mods(ev.modifiers)) {
            cx.notify();
        }
    }

    /// Files dragged over the window.
    fn files_over(
        &mut self,
        ev: &DragMoveEvent<ExternalPaths>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files_dragged = true;
        let mut studio = self.studio.borrow_mut();
        // A card of remote control covers the screen: nothing under it lights for the files
        // (UI-391).
        if studio.remote_card_holds() {
            if studio.drop_hover(false) {
                cx.notify();
            }
            return;
        }
        let paths = ev.drag(cx).paths();
        let g = geometry(&studio, window);
        let (x, y) = in_body(ev.event.position);
        if studio.files_moved(&g, x, y, paths, ev.event.modifiers.shift) {
            cx.notify();
        }
    }

    /// Files dropped on the window (UI-076).
    fn files_dropped(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files_dragged = false;
        self.input(
            Held::Files {
                paths: paths.paths().to_vec(),
                at: in_body(window.mouse_position()),
                shift: window.modifiers().shift,
                alt: Some(window.modifiers().alt),
            },
            window,
            cx,
        );
    }

    fn files(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.studio.borrow_mut().file_request.take() else {
            return;
        };
        if request == FileRequest::SaveAs {
            let destination = self.studio.borrow_mut().save_test_destination.take();
            if let Some(path) = destination {
                self.studio.borrow_mut().start_file_request(request, &path);
                return;
            }
        }
        if matches!(
            request,
            FileRequest::PresetOpen(_) | FileRequest::PresetSave(_)
        ) {
            let file = self.studio.borrow_mut().mixer.preset_file.take();
            if let Some(file) = file {
                self.studio.borrow_mut().start_file_request(request, &file);
                cx.notify();
                return;
            }
        }
        // A script answers the request itself (`finish_file_request`): the system's window
        // would wait for a person.
        if !self.studio.borrow().os_files {
            self.studio.borrow_mut().file_request = Some(request);
            return;
        }
        if matches!(
            request,
            FileRequest::Audio
                | FileRequest::Place
                | FileRequest::Locate(_)
                | FileRequest::LocateFolder
                | FileRequest::MediaFolder
                | FileRequest::Sample(..)
                | FileRequest::PadSamples(..)
                | FileRequest::BrowseSamples(..)
        ) {
            return self.pick(request, cx);
        }
        #[cfg(windows)]
        if let FileRequest::PresetOpen(id) | FileRequest::PresetSave(id) = request {
            let owner = self
                .studio
                .borrow()
                .mixer
                .editor_touches
                .get(&id)
                .map(|&(hwnd, _)| hwnd as isize)
                .or_else(|| crate::park::own_handle(WINDOW_TITLE));
            if let Some(owner) = owner.and_then(crate::file_owner::Owner::new) {
                let intent = self.studio.borrow_mut().begin_picker();
                let dialog = rfd::AsyncFileDialog::new()
                    .set_parent(&owner)
                    .add_filter("Preset", &["xirius-preset"]);
                cx.spawn(async move |this, cx| {
                    let result = if matches!(request, FileRequest::PresetOpen(_)) {
                        dialog.pick_file().await
                    } else {
                        dialog
                            .set_file_name("Preset.xirius-preset")
                            .save_file()
                            .await
                    };
                    let _ = this.update(cx, |this, cx| {
                        let mut studio = this.studio.borrow_mut();
                        if studio.accept_picker(intent)
                            && let Some(file) = result
                        {
                            studio.start_file_request(request, file.path());
                        }
                        cx.notify();
                    });
                })
                .detach();
                return;
            }
        }
        let directory = self.studio.borrow().save_place();
        let preset_open = matches!(request, FileRequest::PresetOpen(_));
        let preset_save = matches!(request, FileRequest::PresetSave(_));
        let dawproject_open = request == FileRequest::OpenDawproject;
        let files = preset_open || dawproject_open;
        let open = request == FileRequest::Open || files;
        let intent = self.studio.borrow_mut().begin_picker();
        let existing = open.then(|| {
            cx.prompt_for_paths(gpui::PathPromptOptions {
                files,
                directories: !files,
                multiple: false,
                prompt: Some(
                    if preset_open {
                        "プリセットを読み込む"
                    } else if dawproject_open {
                        "DAWproject を開く"
                    } else {
                        "曲を開く"
                    }
                    .into(),
                ),
            })
        });
        let dawproject_name = (request == FileRequest::ExportDawproject)
            .then(|| xirius_session::dawproject::file_name(&self.studio.borrow().project()));
        // The song's own folder, where `export.dawproject` writes when no place is named.
        let directory = match &dawproject_name {
            Some(_) => self.studio.borrow().song().dir().unwrap_or(directory),
            None => directory,
        };
        let new = (!open).then(|| {
            cx.prompt_for_new_path(
                &directory,
                Some(if preset_save {
                    "Preset.xirius-preset"
                } else if let Some(name) = &dawproject_name {
                    name
                } else {
                    "新しい曲"
                }),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = if let Some(picker) = existing {
                picker.await.map(|r| r.map(|p| p.and_then(|mut p| p.pop())))
            } else {
                new.unwrap().await
            };
            let _ = this.update(cx, |this, cx| {
                if !this.studio.borrow_mut().accept_picker(intent) {
                    return;
                }
                match result {
                    Ok(Ok(Some(path))) => {
                        this.studio.borrow_mut().start_file_request(request, &path)
                    }
                    Ok(Ok(None)) => this.studio.borrow_mut().save_as_dropped(),
                    _ => {
                        let mut studio = this.studio.borrow_mut();
                        studio.save_as_dropped();
                        studio.error = Some("ファイルを選択できませんでした".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The folder or file the settings asked for, from the system's dialogs.
    fn settings_files(&mut self, cx: &mut Context<Self>) {
        use crate::settings::Ask;
        let Some(ask) = self.studio.borrow_mut().settings_take_ask() else {
            return;
        };
        let pick = |directories: bool, prompt: &str| {
            cx.prompt_for_paths(gpui::PathPromptOptions {
                files: !directories,
                directories,
                multiple: false,
                prompt: Some(prompt.to_string().into()),
            })
        };
        let intent = self.studio.borrow_mut().begin_picker();
        let existing = match &ask {
            Ask::Folder(_) => Some(pick(true, "フォルダーを追加")),
            Ask::ImportStudioPro | Ask::ImportToml => Some(pick(false, "読み込む")),
            Ask::Export(_) => None,
        };
        let new = match &ask {
            Ask::Export(format) => {
                let name = if format == "toml" {
                    "keymap.toml"
                } else {
                    "keymap.html"
                };
                let dir = dirs_home();
                Some(cx.prompt_for_new_path(&dir, Some(name)))
            }
            _ => None,
        };
        cx.spawn(async move |this, cx| {
            let result = if let Some(picker) = existing {
                picker.await.map(|r| r.map(|p| p.and_then(|mut p| p.pop())))
            } else {
                new.unwrap().await
            };
            let _ = this.update(cx, |this, cx| {
                if !this.studio.borrow_mut().accept_picker(intent) {
                    return;
                }
                if let Ok(Ok(Some(path))) = result {
                    this.studio.borrow_mut().settings_answer(ask, &path);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks the OS's file window for audio files or for a folder (UI-017, BRW-005).
    fn pick(&mut self, request: FileRequest, cx: &mut Context<Self>) {
        if matches!(request, FileRequest::BrowseSamples(..)) {
            let intent = self.studio.borrow_mut().begin_picker();
            let mut dialog = rfd::AsyncFileDialog::new()
                .set_title("サンプルを選ぶ")
                .add_filter("音声ファイル", xirius_session::decode::EXTENSIONS);
            if let Some(dir) = self.studio.borrow().song().dir() {
                dialog = dialog.set_directory(dir);
            }
            let picker = dialog.pick_files();
            cx.spawn(async move |this, cx| {
                let paths = picker.await;
                let _ = this.update(cx, |this, cx| {
                    let mut studio = this.studio.borrow_mut();
                    if studio.accept_picker(intent)
                        && let Some(paths) = paths
                    {
                        let paths: Vec<_> = paths.iter().map(|f| f.path().to_path_buf()).collect();
                        studio.finish_picked(request, &paths);
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let files = matches!(
            request,
            FileRequest::Audio
                | FileRequest::Locate(_)
                | FileRequest::Sample(..)
                | FileRequest::PadSamples(..)
                | FileRequest::BrowseSamples(..)
        );
        let prompt = match request {
            FileRequest::Audio => "取り込む",
            FileRequest::Sample(..) => "置き換える",
            FileRequest::PadSamples(..) => "パッドに足す",
            FileRequest::Locate(_) => "場所を指定",
            FileRequest::LocateFolder => "探すフォルダー",
            FileRequest::MediaFolder => "置き場所を選ぶ",
            _ => "場所に追加",
        };
        let intent = self.studio.borrow_mut().begin_picker();
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files,
            directories: !files,
            multiple: matches!(
                request,
                FileRequest::Audio | FileRequest::PadSamples(..) | FileRequest::BrowseSamples(..)
            ),
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |this, cx| {
                if !this.studio.borrow_mut().accept_picker(intent) {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => this.studio.borrow_mut().finish_picked(request, &paths),
                    Ok(Ok(None)) => {}
                    _ => {
                        this.studio.borrow_mut().error =
                            Some("ファイルを選択できませんでした".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Hands each run of the AI to the studio, on the window's thread.
    fn start_server(job: crate::ai::serve::Starting, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                if let Some(result) = job.poll() {
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok((server, jobs, busy_port)) => {
                                this.studio.borrow_mut().ai.busy_port = busy_port;
                                this.studio.borrow_mut().ai.connection =
                                    Some(Ok(crate::ai::Connection {
                                        url: server.mcp_url(),
                                        token: server.token.clone(),
                                    }));
                                this._ai_server = Some(server);
                                Self::listen(jobs, cx);
                            }
                            Err(e) => {
                                let mut studio = this.studio.borrow_mut();
                                if this._ai_server.is_some() {
                                    studio.error = Some(e);
                                } else {
                                    studio.ai.connection = Some(Err(e));
                                }
                            }
                        }
                        let mut studio = this.studio.borrow_mut();
                        studio.ai.renewing = false;
                        studio.refresh_popup();
                        cx.notify();
                    });
                    break;
                }
                if this.update(cx, |_, _| {}).is_err() {
                    break;
                }
                cx.background_executor().timer(crate::health::POLL).await;
            }
        })
        .detach();
    }

    fn listen(mut jobs: xirius_mcp::Jobs, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(job) = jobs.recv().await {
                let gone = this.update(cx, |this, cx| {
                    this.studio.borrow_mut().ai_job(job);
                    cx.notify();
                });
                if gone.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
#[test]
fn main_idle_releases_a_queued_drag_without_drawing_or_mouse_up() {
    use crate::device_window::tests::headless::{HeadlessPlatform, open_test};
    use crate::side_shots::{at, button, mid, moved};
    use gpui::{Application, Bounds, point, size};
    let platform = HeadlessPlatform::new();
    let app = Application::with_platform(platform.clone()).run_embedded(|_| {});
    let studio = Rc::new(RefCell::new(Studio::new(crate::song::Song::empty())));
    let screen = studio.clone();
    let main = app.update(|cx| {
        open_test(
            cx,
            Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.))),
            move |window, cx| Screen::for_test(screen, window, cx),
        )
        .unwrap()
    });
    let win = platform.windows.borrow()[0].clone();
    win.draw();
    let (x, y, calls) = {
        let mut s = studio.borrow_mut();
        let g = s.geometry(
            1280.,
            800. - xirius_design::Layout::TOP_BAR_H - xirius_design::Layout::BOTTOM_BAR_H,
        );
        let (x, y) = mid(s.side_edge(&g, crate::side_edge::Side::Head).unwrap());
        (x, y, crate::review_io_tests::queue_many(&mut s, 2))
    };
    win.dispatch(button(true, at(x, y), 1));
    win.dispatch(moved(at(x + 30., y), true));
    studio.borrow_mut().wait_for_save();
    assert!(studio.borrow().input_pending());
    app.update(|cx| {
        main.update(cx, |screen, window, cx| screen.poll_idle(window, cx, false))
            .unwrap()
    });
    assert!(studio.borrow().side_size.drag.is_some());
    app.update(|cx| {
        main.update(cx, |screen, window, cx| {
            screen.focus_lost();
            assert!(!screen.studio.borrow().gesture_active());
            screen.poll_idle(window, cx, false);
        })
        .unwrap()
    });
    let mut s = studio.borrow_mut();
    assert!(s.song.waiting_ai.is_empty());
    s.wait_for_save();
    for call in calls {
        call.join().unwrap().unwrap();
    }
}

#[cfg(test)]
#[test]
fn a_warm_top_seam_editor_retires_its_loading_window_without_a_main_frame() {
    use crate::device_window::tests::headless::{HeadlessPlatform, open_test};
    use crate::mixer::editors::{OpenEditor, Where};
    use gpui::{Application, Bounds, point, size};
    use serde_json::json;
    use xirius_core::id::{Node, PluginId, TrackId};

    fn add(studio: &mut Studio, index: usize) -> (TrackId, PluginId) {
        let data = studio
            .song
            .run(
                "track.add.with-effect",
                json!({"index":index, "effect":"Fixture Effect", "format":"vst3", "uid":"fixture"}),
            )
            .unwrap();
        let track = data["id"].as_str().unwrap().parse().unwrap();
        let id = data["plugin"].as_str().unwrap().parse().unwrap();
        studio.open_when_loaded(track, id);
        (track, id)
    }

    let platform = HeadlessPlatform::new();
    let _app = Application::with_platform(platform).run_embedded(move |cx| {
        let mut studio = Studio::sample();
        studio.mixer.fake_load = Some(Default::default());
        let end = studio.project().root.len();
        let (bottom, bottom_fx) = add(&mut studio, end);
        studio
            .mixer
            .fake_load
            .as_mut()
            .unwrap()
            .loaded
            .push(bottom_fx);
        studio.idle();
        let (middle, middle_fx) = add(&mut studio, 1);
        assert!(studio.run_command("history.undo", json!({})));
        let (top, top_fx) = add(&mut studio, 0);
        assert_ne!(middle_fx, top_fx);
        let root = &studio.project().root;
        assert_eq!(root.first(), Some(&Node::Track(top)));
        assert_eq!(root.last(), Some(&Node::Track(bottom)));
        assert!(!root.contains(&Node::Track(middle)));

        let studio = Rc::new(RefCell::new(studio));
        let main = open_test(
            cx,
            Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(800.0))),
            move |window, cx| Screen::for_test(studio, window, cx),
        )
        .unwrap();
        main.update(cx, |screen, window, cx| {
            screen.loading_windows.sync(&screen.studio, window, cx);
            assert!(screen.loading_windows.has_pending());
            {
                let mut studio = screen.studio.borrow_mut();
                let host = studio.mixer.fake_load.as_mut().unwrap();
                host.loaded.extend([middle_fx, top_fx]);
                studio.idle();
                let host = studio.mixer.fake_load.as_ref().unwrap();
                assert_eq!(host.asked, [(bottom, bottom_fx), (top, top_fx)]);
                // Simulate the host reporting the top editor open without another frame.
                studio.mixer.editors.push(OpenEditor {
                    id: top_fx,
                    title: "Fixture Effect".into(),
                    at: Where::Host { opened: true },
                    foreground_from: 1,
                    retired_loading: None,
                });
            }
            screen.poll_idle(window, cx, false);
            assert!(!screen.loading_windows.has_pending());
            assert_eq!(
                screen.studio.borrow().mixer.editors[0].retired_loading,
                Some(0)
            );
        })
        .unwrap();
    });
}

/// Asks for the plugins between frames too, every [`crate::health::POLL`]: a minimized window
/// draws none (PLG-053, [`crate::idle`]). A plugin that went down blinks the taskbar button
/// once, unless a script runs the window.
fn watch(window: &Window, cx: &mut Context<Screen>, attention: bool) {
    cx.spawn_in(window, async move |this, cx| {
        loop {
            cx.background_executor().timer(crate::health::POLL).await;
            let alive =
                this.update_in(cx, |this, window, cx| this.poll_idle(window, cx, attention));
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
}

impl Screen {
    fn focus_lost(&mut self) {
        let _ = self.context_touch.release();
        let mut s = self.studio.borrow_mut();
        if self.pending_save_input.focus_lost(&mut s) {
            s.end_window_pointer();
        }
    }

    fn poll_idle(&mut self, window: &mut Window, cx: &mut Context<Self>, attention: bool) {
        let Ok(mut studio) = self.studio.try_borrow_mut() else {
            return;
        };
        let mut idle = studio.idle();
        let remote = studio.remote_start_tick();
        idle.changed |= remote.changed;
        if !studio.live_midi.assign.commands.is_empty() {
            let g = geometry(&studio, window);
            idle.changed |= studio.run_midi_commands(&g);
        }
        if studio.has_asked() {
            idle.changed = true;
        }
        idle.changed |= studio.poll_other_change(|s| geometry(s, window));
        let restart = if std::mem::take(&mut studio.ai.renew_requested) {
            let job = crate::ai::serve::renew_window(&mut studio);
            if job.is_none() {
                studio.ai.renewing = false;
                studio.refresh_popup();
            }
            job
        } else {
            None
        };
        let replay = studio.input_pending() && studio.input_hold().is_none();
        drop(studio);
        // Minimized and locked windows receive no animation frames.
        if replay {
            self.pending_save_input
                .replay(&self.studio, window, cx, Self::input);
            self.device_windows.replay_inputs(cx);
        }
        if remote.started {
            drive_remote(window, cx);
        }
        self.loading_windows
            .sync_after_poll(&self.studio, window, cx);
        if let Some(job) = restart {
            Screen::start_server(job, cx);
        }
        if idle.went_down && attention {
            window.request_attention();
        }
        if idle.changed {
            cx.notify();
        }
    }
}

/// The control-pipe reader wakes the screen after it queues editor messages. Register before
/// waiting, then drain once: a message arriving between those two steps still wakes this task.
fn watch_editor_bar(window: &Window, cx: &mut Context<Screen>) {
    let (sender, mut receiver) = std::sync::mpsc::sync_channel(1);
    let callback: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
        let _ = sender.try_send(());
    });
    xirius_engine::server::subscribe_editor_wake(&callback);
    cx.spawn_in(window, async move |this, cx| {
        let mut pending = true;
        loop {
            if pending {
                let alive = this.update_in(cx, |this, window, cx| {
                    let Ok(mut studio) = this.studio.try_borrow_mut() else {
                        return false;
                    };
                    let changed = !studio.mixer.editors.is_empty() && studio.poll_editors();
                    drop(studio);
                    if changed {
                        this.device_windows.close_retired(&this.studio, cx);
                        this.loading_windows
                            .sync_after_poll(&this.studio, window, cx);
                        cx.notify();
                    }
                    true
                });
                match alive {
                    Ok(true) => pending = false,
                    Ok(false) => {
                        // An input callback briefly owns Studio. Retry the queued message
                        // without waiting for a second host notification.
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1))
                            .await;
                        continue;
                    }
                    Err(_) => break,
                }
            }
            let (next, received) = cx
                .background_executor()
                .spawn(async move {
                    (
                        // design-lint: allow(ui-blocking-io) UI-364: this runs on GPUI's background executor, never in render or the audio callback; the timeout releases a closed window's task.
                        receiver.recv_timeout(std::time::Duration::from_secs(1)),
                        receiver,
                    )
                })
                .await;
            receiver = received;
            match next {
                Ok(()) => pending = true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if this.update_in(cx, |_, _, _| ()).is_err() {
                        break;
                    }
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(callback);
    })
    .detach();
}

/// Once remote control opened (ARC-063, ARC-064): the song, the commands and the sound move on
/// every [`crate::remote::STEP`] while a session is open, whether the window draws or not (a
/// minimized or locked window draws nothing); between sessions it looks for one ten times a
/// second. Never started on a PC that does not use it.
fn drive_remote(window: &Window, cx: &mut Context<Screen>) {
    cx.spawn_in(window, async move |this, cx| {
        loop {
            let active = this.update_in(cx, |this, window, cx| {
                let Ok(mut studio) = this.studio.try_borrow_mut() else {
                    return true;
                };
                if studio.remote_step(std::time::Instant::now(), false) {
                    cx.notify();
                }
                // An update another PC asked for closes the window as 「更新して再起動」 does,
                // drawn or not (ARC-066).
                if studio.remote_update_quit() {
                    drop(studio);
                    this.device_windows.close(cx);
                    this.loading_windows.close(cx);
                    window.defer(cx, |window, _| window.remove_window());
                    return true;
                }
                studio.remote.active()
            });
            let Ok(active) = active else {
                break;
            };
            let wait = if active {
                crate::remote::STEP
            } else {
                std::time::Duration::from_millis(100)
            };
            cx.background_executor().timer(wait).await;
        }
    })
    .detach();
}

/// Sample the scan and resume editor placement after native input or window removal,
/// even when no frame is otherwise needed.
fn watch_plugin_status(window: &Window, cx: &mut Context<Screen>) {
    cx.spawn_in(window, async move |this, cx| {
        #[cfg(windows)]
        let mut previous_foreground = 0;
        #[cfg(windows)]
        let mut previous_ara_foreground = 0;
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            let alive = this.update_in(cx, |this, _window, cx| {
                let Ok(mut studio) = this.studio.try_borrow_mut() else {
                    return;
                };
                #[cfg(windows)]
                {
                    let main = crate::device_window::hwnd_of(_window) as u64;
                    studio.sync_modal_editor_order(main);
                    if this.device_windows.channel_closed() {
                        studio.raise_editors_over(main);
                    }
                    // GPUI can report activation while Windows still has another
                    // foreground HWND. Sample the OS, including returns to palettes.
                    if !studio.ara.editor_windows.is_empty()
                        && std::env::var_os(xirius_vst3::OFFSCREEN_ENV).is_none()
                    {
                        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
                        // SAFETY: only reads the foreground window handle.
                        let foreground = unsafe { GetForegroundWindow() } as u64;
                        if foreground != previous_ara_foreground {
                            previous_ara_foreground = foreground;
                            studio.touch_ara_editor(foreground);
                        }
                    } else {
                        previous_ara_foreground = 0;
                    }
                    let foreground = if studio.mixer.editors.is_empty()
                        && studio.ara.editor_windows.is_empty()
                    {
                        0
                    } else {
                        Studio::editor_foreground()
                    };
                    if foreground != previous_foreground {
                        previous_foreground = foreground;
                        if foreground != 0
                            && (foreground == main
                                || this.device_windows.contains_hwnd(foreground, cx))
                        {
                            studio.studio_window_activated(foreground);
                        }
                    }
                    if foreground != 0 && foreground == main {
                        studio.keep_ara_above_main(main);
                    }
                }
                if !studio.finish_editor_open() {
                    studio.pump_editor_raises();
                }
                if studio.poll_plugin_scan() {
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
}

fn top_bar(studio: Rc<RefCell<Studio>>, window: &Window, c: Rc<Colors>) -> gpui::Div {
    let layout = studio
        .borrow()
        .bar_layout(f32::from(window.viewport_size().width));
    let mut bar = div()
        .relative()
        .w_full()
        .h(px(Layout::TOP_BAR_H))
        .flex_none()
        .bg(c.surface_0);
    for (x0, x1) in &layout.drag {
        bar = bar.child(
            div()
                .absolute()
                .left(px(*x0))
                .top(px(0.0))
                .w(px(x1 - x0))
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        );
    }
    let logo = layout.logo;
    // The logo's face, under the mark (the bar's canvas would cover it).
    let v = studio.borrow().bar_view();
    let face = {
        let b = crate::topbar::BarButton::Logo;
        if v.open == Some(b) {
            Some(c.sel)
        } else if v.hover == Some(b) {
            Some(c.hover)
        } else {
            None
        }
    };
    if let Some(face) = face {
        let r = layout.rect(crate::topbar::BarButton::Logo);
        bar = bar.child(
            div()
                .absolute()
                .left(px(r.x))
                .top(px(r.y))
                .w(px(r.w))
                .h(px(r.h))
                .rounded(px(xirius_design::Radius::S.px()))
                .bg(face),
        );
    }
    bar = bar.child(
        svg()
            .absolute()
            .left(px(logo.x))
            .top(px(logo.y))
            .w(px(logo.w))
            .h(px(logo.h))
            .path(LOGO_PATH)
            .text_color(c.ink_strong),
    );
    // A newer version is out (UI-262).
    if v.update
        && let Some(d) = layout.update_dot()
    {
        bar = bar.child(
            div()
                .absolute()
                .left(px(d.x))
                .top(px(d.y))
                .w(px(d.w))
                .h(px(d.h))
                .rounded(px(xirius_design::Radius::Pill.px()))
                .bg(c.fill),
        );
    }
    if cfg!(windows) {
        let side = crate::caption::icon_side();
        for (i, (area, path)) in crate::caption::buttons(window.is_maximized())
            .into_iter()
            .enumerate()
        {
            // The close button's hover face is the danger fill: its glyph takes
            // the ink on that fill (UI-309).
            let is_close = i == 2;
            let hover = if is_close { c.danger } else { c.surface_3 };
            let hover_ink = if is_close { c.on_fill } else { c.ink };
            let group = gpui::SharedString::from(format!("caption-{i}"));
            bar = bar.child(
                div()
                    .group(group.clone())
                    .absolute()
                    .right(px((2 - i) as f32 * Layout::CAPTION_BUTTON_W))
                    .top(px(0.0))
                    .w(px(Layout::CAPTION_BUTTON_W))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .window_control_area(area)
                    .hover(move |s| s.bg(hover))
                    .child(
                        svg()
                            .w(px(side))
                            .h(px(side))
                            .path(path)
                            .text_color(c.ink)
                            .group_hover(group, move |s| s.text_color(hover_ink)),
                    ),
            );
        }
    }
    bar.child(
        canvas(
            |_, _, _| (),
            move |b, (), window, cx| {
                let studio = studio.borrow();
                let mut pen = Pen {
                    window,
                    cx,
                    c: &c,
                    origin: (f32::from(b.origin.x), f32::from(b.origin.y)),
                };
                // The start screen's bar has only the logo (UI-350).
                if !layout.is_logo_only() {
                    crate::topbar::paint(&mut pen, &layout, &studio.bar_view());
                    crate::remote::view::bar::paint_tag(&mut pen, &studio, &layout);
                }
                if bars_veiled(&studio) {
                    // The veil of the palette covers the bar too (UI-087), as
                    // the settings' and the recovery card's do.
                    let veil = pen.c.veil;
                    pen.fill(
                        crate::studio::Rect::new(0.0, 0.0, layout.width, Layout::TOP_BAR_H),
                        veil,
                    );
                }
            },
        )
        .size_full(),
    )
}

/// Whether a veil covers the bars: the palette's, the settings', the recovery card's.
fn bars_veiled(studio: &Studio) -> bool {
    studio
        .opening
        .as_ref()
        .is_some_and(|open| open.visible(crate::wait::now()))
        || studio.palette.is_some()
        || studio.settings.is_some()
        || studio.recovery.is_some()
        || studio.sound_preparing()
}

/// The bottom bar under the drawer (UI-300): the CPU and the transport.
fn bottom_bar(studio: Rc<RefCell<Studio>>, window: &Window, c: Rc<Colors>) -> gpui::Div {
    let layout = studio
        .borrow()
        .bar_layout(f32::from(window.viewport_size().width));
    div()
        .relative()
        .w_full()
        .h(px(Layout::BOTTOM_BAR_H))
        .flex_none()
        .bg(c.surface_0)
        .child(
            canvas(
                |_, _, _| (),
                move |b, (), window, cx| {
                    let studio = studio.borrow();
                    let mut pen = Pen {
                        window,
                        cx,
                        c: &c,
                        origin: (f32::from(b.origin.x), f32::from(b.origin.y)),
                    };
                    // The start screen has no bottom bar (UI-350).
                    if !studio.home_shown() {
                        crate::topbar::paint_bottom(&mut pen, &layout, &studio.bar_view());
                    }
                    if bars_veiled(&studio) {
                        let veil = pen.c.veil;
                        pen.fill(
                            crate::studio::Rect::new(0.0, 0.0, layout.width, Layout::BOTTOM_BAR_H),
                            veil,
                        );
                    }
                },
            )
            .size_full(),
        )
}

/// Where the keymap is written to first: the home folder.
fn dirs_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The palette's search field, as GPUI's IME sees it (UI-087), and the
/// settings' fields (SET-001). Registered only while one of them is open;
/// each call goes to [`crate::palette::Palette`] or the settings' field.
impl EntityInputHandler for Screen {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let studio = self.studio.borrow();
        let (text, real) = studio.ime_field()?.text_for_range(range);
        *adjusted = Some(real);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let studio = self.studio.borrow();
        Some(UTF16Selection {
            range: studio.ime_field()?.selected_range(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.studio.borrow().ime_field()?.marked_range()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input(Held::Unmark, window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input(Held::Text(range, text.to_owned()), window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input(Held::Mark(range, text.to_owned()), window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let studio = self.studio.borrow();
        let g = studio.geometry(
            f32::from(element_bounds.size.width),
            f32::from(element_bounds.size.height),
        );
        let f = studio.ime_field()?;
        let (at, fsize, weight) = studio.text_place(&g)?;
        let mut pen = Pen {
            window,
            cx,
            c: &self.colors,
            origin: (0.0, 0.0),
        };
        let r = f.text_bounds(at, range, |t| pen.measure(t, fsize, weight));
        Some(Bounds::new(
            point(
                element_bounds.origin.x + px(r.x),
                element_bounds.origin.y + px(r.y),
            ),
            size(px(r.w), px(r.h)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        // The character of the focused field under the point (the IME asks while it converts);
        // `None` when the point is off the field.
        let studio = self.studio.borrow();
        let g = geometry(&studio, window);
        let (x, y) = in_body(point);
        let at = studio.text_index(&g, x, y, false)?;
        let text = &studio.ime_field()?.value;
        Some(crate::palette::utf16_len(text.get(..at)?))
    }
}

impl Screen {
    /// Asks the system for the tool's own cursor over the body (`None`: the system's shape).
    /// The window is found by its title the first few frames, then kept.
    #[cfg(windows)]
    fn tool_cursor(&mut self, shape: Option<crate::pointer::Shape>) {
        if self.pointer_window.is_none() && self.pointer_looks < 20 {
            self.pointer_looks += 1;
            self.pointer_window = crate::park::own_handle(WINDOW_TITLE)
                .filter(|hwnd| crate::pointer_os::install(*hwnd));
        }
        if let Some(hwnd) = self.pointer_window {
            crate::pointer_os::show(hwnd, shape);
        }
    }
}

impl Render for Screen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.device_windows.sync(&self.studio, window, cx);
        self.loading_windows.sync(&self.studio, window, cx);
        // The theme follows `ui.theme` at once (SET-002); `auto` follows the system.
        let theme = self.fixed_theme.unwrap_or_else(|| {
            let system = match window.appearance() {
                gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => {
                    xirius_design::Theme::Dark
                }
                _ => xirius_design::Theme::Light,
            };
            self.studio.borrow().wanted_theme(system)
        });
        self.studio.borrow_mut().set_caption_theme(theme);
        if theme != self.colors.theme {
            self.colors = Rc::new(Colors::new(theme));
            let colors = self.colors.clone();
            self.background
                .update(cx, |view, cx| view.set_colors(colors, cx));
        }
        let c = self.colors.clone();
        if let Some(press) = self.context_touch.poll(std::time::Instant::now()) {
            self.right_pressed(&press, window, cx);
        }
        if self.context_touch.waiting() {
            window.request_animation_frame();
        }
        {
            let mut studio = self.studio.borrow_mut();
            // "Animation effects" can be turned off while the app runs (UI-055).
            if let Some(reduced) = studio
                .motion_watch
                .as_mut()
                .and_then(|w| w.poll_os(std::time::Instant::now()))
            {
                studio.ai.motion.reduced = reduced;
            }
            // An unpinned macro window shows the channel chosen since (MIX-041).
            studio.macro_follow();
            let g = geometry(&studio, window);
            studio.resized(&g);
            if !studio.input_blocked() {
                studio.run_midi_commands(&g);
            }
            // Screen commands asked for from the command line or the AI (KEY-012).
            if !studio.input_blocked() {
                studio.run_asked(&g);
            }
            match studio.take_window_ask() {
                Some(crate::context::key_more::WindowAsk::Fullscreen) => {
                    window.toggle_fullscreen();
                }
                Some(crate::context::key_more::WindowAsk::Quit) if studio.close_now() => {
                    self.device_windows.close(cx);
                    self.loading_windows.close(cx);
                    window.defer(cx, |window, _| window.remove_window());
                }
                Some(crate::context::key_more::WindowAsk::Quit) | None => {}
            }
            let menu_animating = studio.context_hover_tick(&g, std::time::Instant::now());
            let seam_moving = studio.seam_tick(&g, std::time::Instant::now());
            let drop_moving = studio.clip_drop_tick(&g, std::time::Instant::now());
            if studio.tick()
                || self.loading_windows.has_pending()
                || menu_animating
                || seam_moving
                || drop_moving
                || studio.motion.moving()
                || crate::wait::pending()
                || crate::repaint_shots::still_frames()
            {
                window.request_animation_frame();
            }
            #[cfg(windows)]
            studio.sync_modal_editor_order(crate::device_window::hwnd_of(window) as u64);
            studio.follow_playhead(&g);
            if studio.drag_edge_frame(&g) {
                window.request_animation_frame();
            }
            // Files dragged out of the window again leave no light behind.
            if self.files_dragged && !cx.has_active_drag() {
                self.files_dragged = false;
                studio.drop_hover(false);
            }
            if let Some(text) = studio.ai.copy.take() {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
        }
        // Independent device windows use the same queued file requests. Resolve
        // them after drawing, just as a main-window input callback does.
        if self.studio.borrow().file_request.is_some() {
            let screen = cx.entity();
            cx.defer(move |cx| screen.update(cx, |this, cx| this.files(cx)));
        }
        self.pending_save_input
            .replay(&self.studio, window, cx, Self::input);
        let g = geometry(&self.studio.borrow(), window);
        self.background.update(cx, |view, cx| view.sync(g, cx));
        let mut background_style = gpui::StyleRefinement::default();
        background_style.size.width = Some(px(g.size.0).into());
        background_style.size.height = Some(px(g.size.1).into());
        let bar = top_bar(self.studio.clone(), window, c.clone());
        let bottom_nodes = crate::a11y::bottom_bar_nodes(&self.studio.borrow(), &g);
        let bottom = bottom_bar(self.studio.clone(), window, c.clone())
            .id("bottom-bar")
            .when(self.studio.borrow().settings.is_none(), |bar| {
                let nodes = bottom_nodes;
                bar.role(gpui::Role::Toolbar)
                    .aria_label("トランスポート")
                    .a11y_synthetic_children(move |tree| {
                        for (i, node) in nodes {
                            tree.push_child(tree.synthetic_node_id(("bottom-bar", i)), node);
                        }
                    })
            });
        let studio = self.studio.clone();
        let colors = self.colors.clone();
        let (entity, focus) = (cx.entity(), self.focus.clone());
        let started = std::time::Instant::now();
        let pointer = {
            let studio = self.studio.borrow();
            crate::pointer::of_studio(&studio, &g)
        };
        let pointed = started.elapsed();
        #[cfg(windows)]
        self.tool_cursor(pointer.shape);
        let cursor = pointer.style;
        // The cached song overview, then the roll and what floats over both
        // (the playhead, the mixer, pop-overs, the error line) in one canvas
        // on top.
        let settings_nodes = crate::a11y::settings_nodes(&self.studio.borrow(), &g);
        let has_settings = self.studio.borrow().settings.is_some();
        let about_nodes = crate::a11y::about_nodes(&self.studio.borrow(), &g);
        let has_about = !has_settings && !about_nodes.is_empty();
        let track_rows = crate::a11y::track_rows(&self.studio.borrow(), &g);
        let mut marks = crate::a11y::marks(&self.studio.borrow(), &g);
        marks.extend(crate::a11y::toast_marks(&self.studio.borrow(), &g));
        {
            let studio = self.studio.borrow();
            let marked = started.elapsed().saturating_sub(pointed);
            studio.mixer.pointer_us.set(pointed.as_micros() as u64);
            studio.mixer.marks_us.set(marked.as_micros() as u64);
        }
        let body = div()
            .id("studio-body")
            .when(has_settings, |body| {
                body.role(gpui::Role::Dialog)
                    .aria_label("設定")
                    .a11y_synthetic_children(move |tree| {
                        for (i, node) in settings_nodes {
                            tree.push_child(tree.synthetic_node_id(("settings", i)), node);
                        }
                    })
            })
            .when(has_about, |body| {
                body.role(gpui::Role::Dialog)
                    .aria_label("Xirius について")
                    .a11y_synthetic_children(move |tree| {
                        for (i, node) in about_nodes {
                            tree.push_child(tree.synthetic_node_id(("about", i)), node);
                        }
                    })
            })
            .when(
                !has_settings && !has_about && !track_rows.is_empty(),
                |body| {
                    body.role(gpui::Role::Tree)
                        .aria_label("トラック")
                        .a11y_synthetic_children(move |tree| {
                            // Several rows can be selected at once (UI-340).
                            tree.parent_node().set_multiselectable();
                            for (i, node) in track_rows {
                                tree.push_child(tree.synthetic_node_id(("track-row", i)), node);
                            }
                        })
                },
            )
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .child(self.background.clone().cached(background_style))
            .child(
                canvas(
                    |_, _, _| (),
                    move |b, (), window, cx| {
                        let studio = studio.borrow();
                        let mut pen = Pen {
                            window,
                            cx,
                            c: &colors,
                            origin: (f32::from(b.origin.x), f32::from(b.origin.y)),
                        };
                        let g = studio.geometry(f32::from(b.size.width), f32::from(b.size.height));
                        if g.drawer_body.h > 0.0 && studio.tab == crate::studio::DrawerTab::Roll {
                            pen.mask(g.drawer_body, |pen| paint_roll(pen, &studio, g.drawer_body));
                        }
                        paint_overlay(&mut pen, &studio, &g);
                        // While the palette is open its field takes text,
                        // and the IME is on (it is off for the shortcuts).
                        if studio.ime_target().is_some() {
                            window.handle_input(&focus, ElementInputHandler::new(b, entity), cx);
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c.surface_0)
            .text_color(c.ink)
            .font(ui_font(Weight::Regular, false))
            .text_size(px(FontSize::Small.px()))
            .track_focus(&self.focus)
            // Over the whole window, the bars too (UI-383): the body, the top bar and the
            // bottom bar set none of their own.
            .cursor(cursor)
            .on_mouse_move(cx.listener(Self::moved))
            .on_mouse_exit(cx.listener(Self::exited))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::pressed))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::right_pressed))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::middle_pressed))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::middle_released))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::middle_released))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(Self::about_menu))
            .on_key_up(cx.listener(Self::key_up))
            .on_drag_move(cx.listener(Self::files_over))
            .on_drop(cx.listener(Self::files_dropped))
            .on_modifiers_changed(cx.listener(Self::modifiers))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::released))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::released))
            .child(bar)
            .child(body)
            .child(bottom)
            .child(crate::opening_view::accessible(self.studio.clone(), &g))
            .child(crate::prepare_card::accessible(self.studio.clone(), &g))
            .child(crate::unsaved::accessible(self.studio.clone(), &g))
            .children(marks.into_iter().map(|m| mark(m, self.studio.clone())))
    }
}

/// An empty box over a control that is only painted, carrying its accessible node (UI-298):
/// it takes no pointer, and a screen reader's press on a count of takes opens the take rows.
pub(crate) fn mark(m: crate::a11y::Mark, studio: Rc<RefCell<Studio>>) -> gpui::Stateful<gpui::Div> {
    let n = &m.node;
    let b = n.bounds().unwrap_or_default();
    let mut el = div()
        .id(gpui::SharedString::from(format!("a11y-{}", m.key)))
        .absolute()
        .left(px(b.x0 as f32))
        .top(px(b.y0 as f32))
        .w(px(b.width() as f32))
        .h(px(b.height() as f32))
        .role(n.role());
    if let Some(label) = n.label() {
        el = el.aria_label(label.to_string());
    }
    if let Some(value) = n.value() {
        el = el.aria_value(value.to_string());
    }
    if let Some(open) = n.is_expanded() {
        el = el.aria_expanded(open);
    }
    if let Some(selected) = n.is_selected() {
        el = el.aria_selected(selected);
    }
    if let Some(toggled) = n.toggled() {
        el = el.aria_toggled(toggled);
    }
    if let Some(v) = n.numeric_value() {
        el = el.aria_numeric_value(v);
    }
    if let Some(v) = n.min_numeric_value() {
        el = el.aria_min_numeric_value(v);
    }
    if let Some(v) = n.max_numeric_value() {
        el = el.aria_max_numeric_value(v);
    }
    if let Some(v) = n.numeric_value_step() {
        el = el.aria_numeric_value_step(v);
    }
    // A device's Slider steps and takes a value from a screen reader (M-ui-2).
    if let Some((plugin, k)) = m.turn {
        use gpui::accesskit::Action;
        for action in [Action::Increment, Action::Decrement, Action::SetValue] {
            let studio = studio.clone();
            el = el.on_a11y_action(action, move |data, window, _| {
                let Some(way) = slider_turn(action, data) else {
                    return;
                };
                if crate::a11y::turn(&mut studio.borrow_mut(), plugin, k, way) {
                    window.refresh();
                }
            });
        }
    }
    // A layer's edge steps and takes a velocity from a screen reader (low 3).
    if let Some((plugin, j)) = m.edge {
        use gpui::accesskit::Action;
        for action in [Action::Increment, Action::Decrement, Action::SetValue] {
            let studio = studio.clone();
            el = el.on_a11y_action(action, move |data, window, _| {
                let Some(way) = slider_turn(action, data) else {
                    return;
                };
                if crate::a11y::edge(&mut studio.borrow_mut(), plugin, j, way) {
                    window.refresh();
                }
            });
        }
    }
    el = el.children(m.children.into_iter().map(|mut child| {
        if let Some(r) = child.node.bounds() {
            child.node.set_bounds(gpui::accesskit::Rect::new(
                r.x0 - b.x0,
                r.y0 - b.y0,
                r.x1 - b.x0,
                r.y1 - b.y0,
            ));
        }
        mark(child, studio.clone())
    }));
    if let Some(track) = m.fold {
        el = el.on_a11y_action(gpui::accesskit::Action::Click, move |_, window, _| {
            if crate::a11y::fold(&mut studio.borrow_mut(), track) {
                window.refresh();
            }
        });
    } else if let Some(track) = m.pick {
        el = el.on_a11y_action(gpui::accesskit::Action::Click, move |_, window, _| {
            let g = geometry(&studio.borrow(), window);
            if crate::a11y::pick(&mut studio.borrow_mut(), &g, track) {
                window.refresh();
            }
        });
    } else if let Some(hit) = m.press {
        el = el.on_a11y_action(gpui::accesskit::Action::Click, move |_, window, _| {
            let g = geometry(&studio.borrow(), window);
            if crate::a11y::press(&mut studio.borrow_mut(), &g, hit) {
                window.refresh();
            }
        });
    }
    el
}

// ------------------------------------------------------- screenshot driver

enum Phase {
    /// Frames to wait before the first step (fonts, first layout).
    Warm(u32),
    /// Frames to wait after a step before taking the picture.
    Settle(u32),
    Capturing(Capture),
}

struct Driver {
    todo: VecDeque<&'static shot::Shot>,
    current: Option<&'static shot::Shot>,
    phase: Phase,
    dir: PathBuf,
    saved: usize,
    failed: usize,
}

struct Run {
    studio: Rc<RefCell<Studio>>,
    place: Place,
    parked: bool,
    driver: Option<Driver>,
    roll_bench: Option<crate::roll::probe::Bench>,
    mixer_bench: Option<crate::mixer::bench::Bench>,
}

const WARM_FRAMES: u32 = 40;
const SETTLE_FRAMES: u32 = 8;

fn modifiers(ctrl: bool) -> Modifiers {
    Modifiers {
        control: ctrl,
        ..Modifiers::default()
    }
}

/// Sends one act through the window's input path.
fn perform(act: &Act, run: &Run, window: &mut Window, cx: &mut App) {
    let aim = |target| {
        let studio = run.studio.borrow();
        let hit = shot::resolve(&studio, target)?;
        let g = geometry(&studio, window);
        let (x, y) = studio.center_of(&g, hit)?;
        Some(point(px(x), px(y + Layout::TOP_BAR_H)))
    };
    let mouse_move = |at| {
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at,
            pressed_button: None,
            modifiers: Modifiers::default(),
        })
    };
    match *act {
        Act::Stage(play, stage) => match play {
            Play::Studio(f) => f(&mut run.studio.borrow_mut(), stage),
            Play::Laid(f) => {
                let mut s = run.studio.borrow_mut();
                let g = geometry(&s, window);
                f(&mut s, &g, stage);
            }
            Play::Window(f) => f(stage, &run.studio, window, cx),
        },
        Act::RollRuler(stage) => crate::rollruler_shots::play(stage, &run.studio, window, cx),
        Act::Import(stage) => {
            let mut s = run.studio.borrow_mut();
            let g = geometry(&s, window);
            crate::import_shots::stage(&mut s, &g, stage);
        }
        Act::ClipEdit(stage) => {
            let mut s = run.studio.borrow_mut();
            let g = geometry(&s, window);
            crate::clipedit_shots::stage(&mut s, &g, stage);
        }
        Act::Plugin(stage) => {
            let shot = run
                .driver
                .as_ref()
                .and_then(|d| Some((d.dir.as_path(), d.current?.name)));
            crate::plugin_shots::play(stage, &run.studio, shot, window, cx);
        }
        Act::Settings(stage) => {
            let mut s = run.studio.borrow_mut();
            let g = geometry(&s, window);
            crate::settings::shots::stage(&mut s, &g, stage);
        }
        Act::Reset => {
            let mut s = run.studio.borrow_mut();
            let mode = s.transport.mode;
            *s = Studio::sample();
            s.transport.mode = mode;
            s.bind_window_io();
            if run.roll_bench.is_some() {
                crate::roll::probe::Bench::prepare(&mut s);
            }
            window.refresh();
        }
        Act::Hover(target) => match aim(target) {
            Some(at) => {
                window.dispatch_event(mouse_move(at), cx);
            }
            // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
            None => eprintln!("cannot aim at {target:?}"),
        },
        Act::Press(target) => match aim(target) {
            Some(at) => {
                window.dispatch_event(mouse_move(at), cx);
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: at,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: at,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            }
            // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
            None => eprintln!("cannot aim at {target:?}"),
        },
        Act::Wheel { at, dx, dy, ctrl } => match aim(at) {
            Some(at) => {
                window.dispatch_event(mouse_move(at), cx);
                window.dispatch_event(
                    PlatformInput::ScrollWheel(ScrollWheelEvent {
                        position: at,
                        delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
                        modifiers: modifiers(ctrl),
                        touch_phase: TouchPhase::Moved,
                    }),
                    cx,
                );
            }
            // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
            None => eprintln!("cannot aim at {at:?}"),
        },
        Act::Drag { at, dx, dy } => match aim(at) {
            Some(at) => {
                let to = point(at.x + px(dx), at.y + px(dy));
                window.dispatch_event(mouse_move(at), cx);
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: at,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: to,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: to,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            }
            // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
            None => eprintln!("cannot aim at {at:?}"),
        },
        Act::Key(source) => match Keystroke::parse(source) {
            Ok(keystroke) => {
                let m = keystroke.modifiers;
                let letter = keystroke
                    .key_char
                    .clone()
                    .or_else(|| (keystroke.key.chars().count() == 1).then(|| keystroke.key.clone()))
                    .filter(|_| !m.control && !m.alt && !m.platform);
                window.dispatch_event(
                    PlatformInput::KeyDown(KeyDownEvent {
                        keystroke,
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
                // The letter follows the key, as Windows sends WM_CHAR after
                // it; the field that owns the IME takes it, whatever kind of
                // field it is (UI-338).
                if let Some(letter) = letter {
                    run.studio.borrow_mut().ime_replace(None, &letter, false);
                }
            }
            // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
            Err(e) => eprintln!("bad key {source}: {e}"),
        },
    }
}

/// Runs at the start of every frame and schedules itself for the next.
fn step(run: &Rc<RefCell<Run>>, window: &mut Window, cx: &mut App) {
    {
        let mut r = run.borrow_mut();
        if !r.parked && r.place == Place::Parked {
            r.parked = park(WINDOW_TITLE, PARK_AT, PARK_AT);
        }
        // Parking alone is a one-time placement, not a screenshot/benchmark loop.
        if r.parked && r.driver.is_none() && r.roll_bench.is_none() && r.mixer_bench.is_none() {
            return;
        }
    }
    if crate::ara_real_shots::observing(&run.borrow().studio.borrow()) {
        let next = run.clone();
        window.on_next_frame(move |window, cx| step(&next, window, cx));
        return;
    }
    let mut quit = false;
    let (events, finished) = {
        let mut r = run.borrow_mut();
        let studio = r.studio.clone();
        if let Some(bench) = &mut r.roll_bench {
            let mut s = studio.borrow_mut();
            let g = geometry(&s, window);
            bench.tick(&mut s, &g)
        } else if let Some(bench) = &mut r.mixer_bench {
            let mut s = studio.borrow_mut();
            let g = geometry(&s, window);
            (Vec::new(), bench.tick(&mut s, &g))
        } else {
            (Vec::new(), false)
        }
    };
    let had_events = !events.is_empty();
    for event in events {
        window.dispatch_event(event, cx);
    }
    quit |= finished;
    let studio = run.borrow().studio.clone();
    #[cfg(feature = "loading-probe")]
    let opening_ready = crate::opening_shots::ready(&studio);
    #[cfg(not(feature = "loading-probe"))]
    let opening_ready = studio.borrow().opening.is_none();
    let capture_ready = opening_ready
        && {
            #[cfg(feature = "loading-probe")]
            {
                crate::prepared_shots::ready(&studio) && crate::live_edit_shots::ready(&studio)
            }
            #[cfg(not(feature = "loading-probe"))]
            {
                true
            }
        }
        && crate::saving_shots::ready(&studio, window, cx)
        && crate::otherproc_shots::ready(&studio, window, cx)
        && {
            #[cfg(windows)]
            {
                crate::preset_input_shots::ready(&studio, window, cx)
                    && crate::device_window::drag_shots::ready(&studio, window, cx)
                    && crate::device_window::verify_shots::ready(&studio, window, cx)
            }
            #[cfg(not(windows))]
            {
                true
            }
        };
    // Handlers borrow the studio, so nothing here is held while dispatching.
    let acts: Option<&'static shot::Shot> = {
        let mut r = run.borrow_mut();
        match r.driver.take() {
            None => None,
            Some(mut d) => {
                let mut next = None;
                match &mut d.phase {
                    Phase::Warm(n) | Phase::Settle(n) if *n > 0 => *n -= 1,
                    Phase::Warm(_) => next = d.todo.pop_front(),
                    Phase::Settle(_) if capture_ready => {
                        let name = d.current.map_or("shot", |s| s.name);
                        let path = d.dir.join(format!("{name}.bmp"));
                        #[cfg(windows)]
                        let hwnd = match name {
                            "layer-selected" | "layer-hover" => {
                                crate::independent::Kind::Channel.hwnd().unwrap_or_default()
                            }
                            _ => crate::device_window::hwnd_of(window),
                        };
                        #[cfg(not(windows))]
                        let hwnd = 0;
                        d.phase = Phase::Capturing(Capture::start(hwnd, path));
                    }
                    Phase::Settle(_) => {}
                    Phase::Capturing(capture) => match capture.outcome() {
                        Outcome::Pending => {}
                        done => {
                            if done == Outcome::Saved {
                                d.saved += 1;
                            } else {
                                d.failed += 1;
                            }
                            next = d.todo.pop_front();
                            if next.is_none() {
                                // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
                                println!(
                                    "screenshots: {} saved, {} failed, in {}",
                                    d.saved,
                                    d.failed,
                                    d.dir.display()
                                );
                                quit = true;
                            }
                        }
                    },
                }
                if let Some(shot) = next {
                    d.current = Some(shot);
                    d.phase = Phase::Settle(SETTLE_FRAMES);
                }
                r.driver = Some(d);
                next
            }
        }
    };
    if let Some(shot) = acts {
        for act in shot.acts {
            let r = run.borrow();
            perform(act, &r, window, cx);
        }
    }
    // Frames being measured are asked for by the screen itself, as in use: a `refresh` would
    // paint every cached view again.
    if crate::repaint_shots::still_frames() || crate::ara_real_shots::observing(&studio.borrow()) {
    } else if !had_events || run.borrow().roll_bench.is_none() {
        window.refresh();
    }
    if quit {
        cx.quit();
        return;
    }
    let next = run.clone();
    window.on_next_frame(move |window, cx| step(&next, window, cx));
}

/// Opens the window and runs until it is closed (or the script ends).
pub fn run(opts: Options) {
    if let Err(e) = crate::crash_reports::install() {
        // design-lint: allow(ui-blocking-io) PRJ-031: startup failure before a usable window; no interactive callback remains.
        eprintln!("could not initialize crash records: {e}");
        return;
    }
    crate::about::prepare_startup();
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            crate::transport::mark_window_thread();
            if let Err(e) = crate::fonts::load(cx) {
                // design-lint: allow(ui-blocking-io) PRJ-031: startup failure before a usable window; no interactive callback remains.
                eprintln!("could not load the bundled fonts: {e}");
            }
            crate::app_menu::install(cx);
            let (w, h) = opts.window;
            let bounds = match opts.place {
                Place::At(x, y) => Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
                // Parked: opened centred, then moved away by `step` (see park.rs).
                Place::Centered | Place::Parked => Bounds::centered(None, size(px(w), px(h)), cx),
            };
            let measured = opts.roll_bench.is_some() || opts.mixer_bench.is_some();
            let ara_restart = opts
                .script
                .first()
                .is_some_and(|shot| shot.name == crate::ara_real_shots::RESTART[0].name);
            let initial = if (opts.shots.is_some() || measured) && !ara_restart {
                Studio::sample()
            } else {
                Studio::new(crate::song::Song::empty())
            };
            let studio = Rc::new(RefCell::new(initial));
            studio.borrow_mut().bind_window_io();
            // A script or a measurement never sounds on the speakers.
            studio.borrow_mut().transport.mode = if opts.shots.is_some() || measured {
                OutputMode::Silent { paced: true }
            } else {
                opts.output
            };
            if opts.roll_bench.is_some() {
                crate::roll::probe::Bench::prepare(&mut studio.borrow_mut());
            }
            if opts.mixer_bench.is_some()
                && let Err(e) =
                    crate::mixer::bench::prepare(&mut studio.borrow_mut(), opts.bench_branches)
            {
                // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
                eprintln!("could not make the 64 strips: {e}");
            }
            // A script keeps the mock's list, so its pictures do not depend on this PC.
            if opts.shots.is_none() && !measured {
                let mut s = studio.borrow_mut();
                s.use_installed_plugins();
                s.os_files = true;
                // The places, favourites and hidden things kept from the last run (BRW-005).
                s.browser.start_prefs(xirius_session::places::path());
                s.browser.prefs_io.legacy =
                    Some(xirius_session::xpreset::dir().join(".browser-favourites.json"));
                // Off the window's thread: the device's channels (its format only) and,
                // from then on, the MIDI ports plugged in and out (ENG-001).
                s.read_input_channels();
                s.watch_midi_ports();
            }
            let driver = opts.shots.as_ref().map(|dir| {
                // design-lint: allow(ui-blocking-io) PRJ-031: offline/startup or explicit screenshot/benchmark harness, outside live Studio callbacks.
                if let Err(e) = std::fs::create_dir_all(dir) {
                    // design-lint: allow(ui-blocking-io) PRJ-031: explicit screenshot/benchmark harness output, outside normal Studio callbacks.
                    eprintln!("could not create {}: {e}", dir.display());
                }
                Driver {
                    todo: opts.script.iter().collect(),
                    current: None,
                    phase: Phase::Warm(WARM_FRAMES),
                    dir: dir.clone(),
                    saved: 0,
                    failed: 0,
                }
            });
            let run = Rc::new(RefCell::new(Run {
                studio: studio.clone(),
                place: opts.place,
                parked: false,
                driver,
                roll_bench: opts.roll_bench.clone().map(crate::roll::probe::Bench::new),
                mixer_bench: opts.mixer_bench.clone().map(|out| {
                    crate::mixer::bench::Bench::new(out, opts.bench_branches, opts.bench_editor)
                }),
            }));
            let scripted = opts.shots.is_some() || measured;
            if ara_restart {
                studio
                    .borrow_mut()
                    .start_keeping(crate::ara_real_shots::recent_keep());
            }
            // What the last window moved when it closed: said once (REC-016).
            if !scripted {
                studio.borrow_mut().take_left(&crate::notice::left_path());
                // A script keeps the default settings in memory.
                studio.borrow_mut().settings_at_launch(
                    &xirius_prefs::config_path(),
                    xirius_session::update::UpdateCheck::in_dir(
                        &xirius_session::recent::root(),
                        xirius_session::update::curl(),
                    ),
                );
                // The song is kept as it is edited (PRJ-001), and the start screen shows
                // (UI-350).
                studio
                    .borrow_mut()
                    .start_keeping(crate::keep::Keep::at(crate::keep::root()));
                // The cleanups the last window stopped when it closed run again (REC-026).
                studio.borrow_mut().tidy_later(&crate::notice::later_path());
                // A UIA test opens a page this way (no OS input): XIRIUS_OPEN_SECTION=audio
                // puts the audio settings up on the fixture's simulated devices.
                let open = std::env::var("XIRIUS_OPEN_SECTION").ok();
                if open.as_deref() == Some("sample") {
                    studio.borrow_mut().open_sample();
                } else if open.as_deref() == Some("audio") {
                    let mut s = studio.borrow_mut();
                    crate::audioset_shots::fixture(&mut s);
                    s.open_settings(crate::settings::Section::Audio);
                    // An input is chosen so the radios' selection is real (UI-080).
                    assert!(
                        // design-lint: allow(ui-blocking-io) UI-322: explicit UIA fixture; run_command queues settings on the owner and the harness waits below.
                        s.run_command("audio.input.select", serde_json::json!({ "channel": 1 }),)
                    );
                    crate::shot::run_for(&mut s, 10.0, |s| s.saving.is_none());
                    assert!(s.saving.is_none() && s.error.is_none(), "{:?}", s.error);
                } else if open.as_deref() == Some("midi") {
                    studio
                        .borrow_mut()
                        .open_settings(crate::settings::Section::Midi);
                }
            }
            // The drawer's heights the last window left (UI-095). A script
            // keeps its own unless it names a file.
            if !scripted || std::env::var_os("XIRIUS_VIEW_FILE").is_some() {
                let path = crate::drawer_edge::view_path();
                let mut studio = studio.borrow_mut();
                studio.read_view(path);
            }
            // Closing the window closes the song: the recordings nothing
            // names any more go to the recycle bin (REC-016). A script or a
            // measurement leaves them.
            let closing = (!scripted).then(|| studio.clone());
            cx.on_window_closed(move |cx, _| {
                if cx.windows().is_empty() {
                    let closing = closing.clone();
                    // Keep the process alive while accepted browser snapshots are saved.
                    // The foreground executor continues pumping; no UI thread joins I/O.
                    cx.spawn(async move |cx| {
                        // The song may be held by a callback still running (UI-282): its
                        // cleanup waits for it rather than being left out.
                        let mut exit = None;
                        if let Some(studio) = &closing {
                            let until = std::time::Instant::now() + CLOSED_BORROW_WAIT;
                            loop {
                                if let Ok(mut s) = studio.try_borrow_mut() {
                                    exit = Some(s.after_window_closed());
                                    break;
                                }
                                if std::time::Instant::now() >= until {
                                    crate::ancillary_io::log!(
                                        "注意: 曲の後始末を始められませんでした"
                                    );
                                    break;
                                }
                                cx.background_executor().timer(crate::health::POLL).await;
                            }
                        }
                        let recent_since = exit
                            .as_ref()
                            .map_or_else(std::time::Instant::now, |e| e.recent_since);
                        let mut recent_done = false;
                        loop {
                            if !recent_done
                                && let Some(errors) = crate::recent_worker::finish(recent_since)
                            {
                                for error in errors {
                                    crate::ancillary_io::log!("recent list close: {error}");
                                }
                                recent_done = true;
                            }
                            if recent_done
                                && !crate::ancillary_io::pending()
                                && let Some(failures) = crate::browser_prefs_save::finish()
                            {
                                for error in failures {
                                    crate::ancillary_io::log!("注意: {error}");
                                }
                                if crate::ancillary_io::pending() {
                                    cx.background_executor().timer(crate::health::POLL).await;
                                    continue;
                                }
                                cx.update(|cx| {
                                    if cx.windows().is_empty() {
                                        if let Some(exit) = &exit {
                                            exit.quitting();
                                        }
                                        cx.quit();
                                    }
                                });
                                break;
                            }
                            cx.background_executor().timer(crate::health::POLL).await;
                        }
                    })
                    .detach();
                }
            })
            .detach();
            studio.borrow().motion.enabled.set(true);
            // The AI reaches the song over MCP (AI-019); a script or a
            // measurement keeps no server and the OS's motion setting out.
            let served = if scripted {
                None
            } else {
                let mut s = studio.borrow_mut();
                s.ai.motion.reduced = crate::about::initial_reduced();
                s.motion_watch = Some(Default::default());
                crate::ai::serve::start_window(&mut s)
            };
            let parked = opts.place == Place::Parked;
            let knock = studio.borrow().close_knock.clone();
            let handle = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(WINDOW_TITLE.into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(
                            px(Layout::TRAFFIC_LIGHT_X),
                            px(Layout::TRAFFIC_LIGHT_Y),
                        )),
                    }),
                    window_decorations: Some(WindowDecorations::Client),
                    // A window in the background keeps its frame rate.
                    inactive_frame_interval: None,
                    // Shown without taking the focus (SW_SHOWNOACTIVATE).
                    focus: false,
                    // The body keeps 520 px between the two bars (UI-300). A run of shots may
                    // ask for less, to show a narrow layout (UI-350).
                    window_min_size: Some({
                        let (mw, mh) = crate::studio::WINDOW_MIN;
                        if scripted {
                            size(px(w.min(mw)), px(h.min(mh)))
                        } else {
                            size(px(mw), px(mh))
                        }
                    }),
                    ..WindowOptions::default()
                },
                move |window, cx| {
                    // Called from the OS's close message (the caption's ×, Alt+F4, the
                    // taskbar), outside drawing and where a panic cannot unwind: it must not
                    // ask for the view being drawn (`request_animation_frame` does, UI-282),
                    // nor borrow a song another callback holds. It only knocks; the next
                    // frame closes the way 「終了」 does, and the window goes from there.
                    window.on_window_should_close(cx, move |window, _| {
                        knock.set(true);
                        window.refresh();
                        false
                    });
                    if scripted || parked {
                        let first = run.clone();
                        window.on_next_frame(move |window, cx| step(&first, window, cx));
                    }
                    let focus = cx.focus_handle();
                    crate::native_key::install();
                    window.focus(&focus, cx);
                    // A script's pictures keep the theme it asked for.
                    let fixed_theme = (opts.light || scripted).then_some(if opts.light {
                        xirius_design::Theme::Light
                    } else {
                        THEME
                    });
                    let colors = Rc::new(Colors::new(fixed_theme.unwrap_or(THEME)));
                    let background = cx.new(|_| {
                        crate::roll::layer::Background::new(studio.clone(), colors.clone())
                    });
                    cx.new(|cx| {
                        if let Some(job) = served {
                            Screen::start_server(job, cx);
                        }
                        let _ai_server = None;
                        watch(window, cx, !scripted);
                        watch_editor_bar(window, cx);
                        watch_plugin_status(window, cx);
                        // Remote control opens from the polls ([`Screen::poll_idle`]) where this
                        // PC uses it, or once it is asked for; a script's window never opens it.
                        if !scripted {
                            studio.borrow_mut().start_remote_once_read();
                        }
                        let _activation =
                            Some(cx.observe_window_activation(window, |this, window, cx| {
                                if !window.is_window_active() {
                                    this.last_caps = None;
                                    this.focus_lost();
                                    cx.notify();
                                }
                            }));
                        let _visibility =
                            cx.observe_window_visibility(window, |this, visibility, _, _| {
                                if visibility == gpui::WindowVisibility::Visible {
                                    this.studio.borrow_mut().raise_editors_over(0);
                                }
                            });
                        Screen {
                            device_windows: Default::default(),
                            loading_windows: Default::default(),
                            pending_save_input: HeldInput::default(),
                            context_touch: Default::default(),
                            replaying_touch: false,
                            studio,
                            colors,
                            focus,
                            background,
                            fixed_theme,
                            #[cfg(windows)]
                            pointer_window: None,
                            #[cfg(windows)]
                            pointer_looks: 0,
                            _ai_server,
                            files_dragged: false,
                            last_caps: None,
                            _activation,
                            _visibility,
                        }
                    })
                },
            );
            if let Err(e) = handle {
                // design-lint: allow(ui-blocking-io) PRJ-031: startup failure before a usable window; no interactive callback remains.
                eprintln!("could not open the window: {e:#}");
                cx.quit();
            }
        });
    // A file still auditioned is let go while its threads run: left to the end of the process,
    // its output would wait for a thread the OS has already ended, and the exit would abort.
    crate::audition::close();
    end_process();
}

/// Ends the process once the window's run is over and the close's cleanup has finished (UI-282).
/// The DLLs' own ends are skipped: a graphics driver's end was seen to spin for good on a lock
/// of a thread the exit had already stopped, and the process never went. The installer of an
/// update waits for Xirius to go, and the stop that would end it ([`xirius_session::update::leave_within`]) is
/// one of the threads the exit stops. What is open closes with the process (the crash record's
/// pair, marked to go on close, among it). The standard error has no buffer, and the standard
/// output's is written at each line's end.
fn end_process() {
    #[cfg(windows)]
    // SAFETY: ends this process; nothing runs after it.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), 0);
    }
}

/// What a screen reader's increment, decrement or value set on a Slider asks for.
fn slider_turn(
    action: gpui::accesskit::Action,
    data: Option<&gpui::accesskit::ActionData>,
) -> Option<crate::a11y::Turn> {
    use crate::a11y::Turn;
    use gpui::accesskit::{Action, ActionData};
    Some(match (action, data) {
        (Action::Increment, _) => Turn::Up,
        (Action::Decrement, _) => Turn::Down,
        (_, Some(ActionData::NumericValue(v))) => Turn::To(*v),
        (_, Some(ActionData::Value(v))) => Turn::To(v.trim().parse().ok()?),
        _ => return None,
    })
}

#[cfg(test)]
impl Screen {
    /// A screen for a headless test's own window: the fields the opening path fills with
    /// the process's services are the defaults a scripted window would start with.
    pub(crate) fn for_test(
        studio: Rc<RefCell<Studio>>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> gpui::Entity<Screen> {
        let colors = Rc::new(Colors::new(THEME));
        let background =
            cx.new(|_| crate::roll::layer::Background::new(studio.clone(), colors.clone()));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.new(|cx| Screen {
            device_windows: Default::default(),
            loading_windows: Default::default(),
            pending_save_input: HeldInput::default(),
            context_touch: Default::default(),
            replaying_touch: false,
            studio,
            colors,
            focus,
            background,
            fixed_theme: None,
            #[cfg(windows)]
            pointer_window: None,
            #[cfg(windows)]
            pointer_looks: 0,
            _ai_server: None,
            files_dragged: false,
            last_caps: None,
            _activation: None,
            _visibility: cx.observe_window_visibility(window, |_, _, _, _| {}),
        })
    }
}

/// Gives the keys to the field of text that has them; Ctrl+C / X / V go through the clipboard.
/// True when the key was an editing key and is spent.
pub(crate) fn text_key_with_clipboard(
    studio: &mut Studio,
    key: &str,
    m: Mods,
    cx: &mut gpui::App,
) -> bool {
    use crate::interaction::TextKey;
    use gpui::ClipboardItem;
    match studio.text_key(key, m) {
        TextKey::Pass => false,
        TextKey::Used => true,
        TextKey::Copy(text) => {
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            true
        }
        TextKey::Paste => {
            if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                studio.text_paste(&text);
            }
            true
        }
    }
}
