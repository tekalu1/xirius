//! `--script clip-menu-rows`: オーディオ › and バウンス › on an audio clip (S02), MIDI
//! export on a MIDI clip (S03), and バウンス › on several clips (S04). Silent; no OS input.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, Window, point, px,
};
use xirius_design::Layout;

use crate::arrange::probe::{clip_mid, track};
use crate::context::layout::Category;
use crate::shot::{Act, Play, Shot};
use crate::studio::{Geometry, Studio};

const fn laid(n: u8) -> Act {
    Act::Stage(Play::Laid(play), n)
}

const fn window(n: u8) -> Act {
    Act::Stage(Play::Window(play_window), n)
}

pub const SHOTS: &[Shot] = &[
    // An audio clip: オーディオ › with ノーマライズ, 逆再生 and テンポを検出.
    Shot {
        name: "cmr01-audio-process",
        acts: &[Act::Reset, laid(0), laid(1)],
    },
    // An audio clip: バウンス › in place or onto a new track.
    Shot {
        name: "cmr02-audio-bounce",
        acts: &[laid(2)],
    },
    // A MIDI clip: its file export under 書き出し ›.
    Shot {
        name: "cmr03-midi-menu",
        acts: &[laid(3)],
    },
    // A MIDI clip and an audio clip: バウンス › for both.
    Shot {
        name: "cmr04-several-bounce",
        acts: &[laid(4)],
    },
    Shot {
        name: "cmr05-audio-root",
        acts: &[Act::Reset, laid(0), window(0)],
    },
    Shot {
        name: "cmr06-audio-name-edit",
        acts: &[window(1)],
    },
    Shot {
        name: "cmr07-midi-root",
        acts: &[Act::Reset, laid(0), window(2)],
    },
    Shot {
        name: "cmr08-several-root",
        acts: &[window(3)],
    },
];

fn play_window(n: u8, studio: &Rc<RefCell<Studio>>, window: &mut Window, cx: &mut App) {
    let (x, y, button) = {
        let mut s = studio.borrow_mut();
        let g = crate::screen::geometry(&s, window);
        if n == 1 {
            let layout = s.popup.as_ref().unwrap().layout(g.size);
            let name = layout
                .cells
                .iter()
                .find(|c| c.action == Some(crate::popup::Action::CtxName))
                .unwrap()
                .rect;
            (name.x + 10.0, name.y + name.h / 2.0, MouseButton::Left)
        } else {
            s.popup = None;
            s.ctx = None;
            if n == 3 {
                for name in ["Keys", "Vocal"] {
                    let track = track(&s, name);
                    let clip = s.project().tracks[&track].clips[0].id;
                    s.arrange.clips.insert((track, clip));
                }
            }
            let (x, y) = clip_mid(&s, &g, if n == 0 { "Vocal" } else { "Keys" }, 0);
            (x, y, MouseButton::Right)
        }
    };
    let position = point(px(x), px(y + Layout::TOP_BAR_H));
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
        }),
        cx,
    );
    let s = studio.borrow();
    assert!(s.context_open());
    assert_eq!(s.arrange.clips.len(), if n == 3 { 2 } else { 1 });
    if n == 1 {
        assert!(
            s.ctx
                .as_ref()
                .and_then(|state| state.ask.as_ref())
                .is_some_and(|ask| ask.inline_initial.is_some())
        );
    }
}

/// Right-clicks the first clip of the track `name`.
fn menu(s: &mut Studio, g: &Geometry, name: &str) {
    s.popup = None;
    s.ctx = None;
    let (x, y) = clip_mid(s, g, name, 0);
    assert!(s.scene_context(g, x, y), "no menu on {name}");
}

fn labels(s: &Studio) -> Vec<String> {
    s.context_rows()
        .into_iter()
        .filter(|r| !r.gap)
        .map(|r| r.label)
        .collect()
}

fn play(s: &mut Studio, g: &Geometry, n: u8) {
    if n == 0 {
        s.drawer_open = false;
        let g = &s.geometry(g.size.0, g.size.1);
        s.resized(g);
        return;
    }
    let g = &s.geometry(g.size.0, g.size.1);
    match n {
        1 => {
            menu(s, g, "Vocal");
            assert!(s.context_choose(g, Category::Audio.label()));
            let rows = labels(s);
            for label in [
                "ノーマライズ",
                "逆再生",
                "テンポを検出",
                crate::clip_ara::ADD,
            ] {
                assert!(rows.iter().any(|r| r == label), "{rows:?}");
            }
        }
        2 => {
            menu(s, g, "Vocal");
            assert!(s.context_choose(g, Category::Export.label()));
            assert!(s.context_choose(g, "バウンス"));
        }
        3 => {
            menu(s, g, "Keys");
            assert!(s.context_choose(g, Category::Export.label()));
            let rows = labels(s);
            assert!(rows.iter().any(|r| r == "バウンス"), "{rows:?}");
            assert!(rows.iter().any(|r| r == "MIDI ファイルとして書き出す…"));
        }
        _ => {
            menu(s, g, "Keys");
            s.popup = None;
            s.ctx = None;
            let vt = track(s, "Vocal");
            let vc = s.project().tracks[&vt].clips[0].id;
            s.arrange.clips.insert((vt, vc));
            menu(s, g, "Keys");
            assert_eq!(s.arrange.clips.len(), 2);
            assert!(s.context_choose(g, "バウンス"));
            assert_eq!(
                labels(s),
                ["戻る", "クリップをバウンス", "新しいトラックにバウンス"]
            );
        }
    }
}
