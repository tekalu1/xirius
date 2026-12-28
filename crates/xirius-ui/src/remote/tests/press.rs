//! What a person does with another PC's song, from the press or the key on (UI-391): two devices
//! paired over the loopback, each window's own buttons, menus and keys, and both sides polled as
//! their windows poll them. Nothing inside is called in a press's place.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;

use super::{folders, host_with_a_broken_song, host_with_a_new_song, loopback_with, track_named};
use crate::home::{Button, Spot as Home};
use crate::popup::Action;
use crate::remote::view::bar::{self, Card, Spot};
use crate::remote::view::home::Part;
use crate::remote::{DeviceId, LinkState, Opening};
use crate::studio::{FileRequest, Geometry, Rect, Studio};
use crate::tools::Mods;

const CTRL: Mods = Mods {
    ctrl: true,
    ..Mods::NONE
};
const CTRL_SHIFT: Mods = Mods {
    ctrl: true,
    shift: true,
    ..Mods::NONE
};
const NOT_OPENED: &str = "ほかの PC の曲を操作している間は、この PC の曲は開けません";
const NOT_SAVED: &str = "ほかの PC の曲を操作している間は、この PC には保存できません";
const NOT_RECORDED: &str = "ほかの PC の曲を操作している間は、録音はできません";

/// Both PCs, the near side's window at its start screen with the host chosen on it.
struct Two {
    host: Studio,
    near: Studio,
    id: DeviceId,
    g: Geometry,
}

impl Two {
    fn new(folder: &Path, host: Studio) -> Two {
        let (host, mut near, id) = loopback_with(folder, host);
        // The start screen lies over an empty song.
        near.song = crate::song::Song::empty();
        let g = near.geometry(1440.0, 860.0);
        let mut t = Two { host, near, id, g };
        t.until("the start screen's 「新規」", |_, n| {
            let g = n.geometry(1440.0, 860.0);
            n.home_layout(&g)
                .is_some_and(|l| l.off(Button::New).is_none())
        });
        t
    }

    /// The song open on the host, taken from the start screen: a new one when it has none.
    fn on_a_new_song(folder: &Path) -> Two {
        let mut t = Two::new(folder, Studio::new(crate::song::Song::empty()));
        t.button(Button::New);
        t.shown();
        t
    }

    /// One look of both windows, each with its timer's step.
    fn frame(&mut self) {
        for s in [&mut self.host, &mut self.near] {
            s.remote_step(Instant::now(), false);
            s.idle();
            s.home_tick();
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    /// Looks until `done`, for at most a minute.
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Studio, &mut Studio) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&mut self.host, &mut self.near) {
            assert!(
                Instant::now() < end,
                "never {what}: {:?} {:?} {:?}",
                self.near.toast,
                self.near.error,
                self.near.remote.link().map(|l| &l.state)
            );
            self.frame();
        }
    }

    /// The link's own work until `done`, the near side's window drawing nothing meanwhile: all
    /// of it comes between two of its frames.
    fn between_frames(&mut self, what: &str, mut done: impl FnMut(&Studio) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&self.near) {
            assert!(Instant::now() < end, "never {what}");
            self.host.remote_step(Instant::now(), false);
            self.host.idle();
            self.near.remote_step(Instant::now(), false);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The host's song shows here, whole and in place of the start screen.
    fn shown(&mut self) {
        self.until("the host's song", |h, n| {
            came(n) && !n.home_shown() && n.project().content_hash() == h.project().content_hash()
        });
    }

    fn press_at(&mut self, r: Rect) {
        press(&mut self.near, &self.g, r);
    }

    fn button(&mut self, b: Button) {
        let r = self.near.home_rect(&self.g, Home::Button(b)).unwrap();
        self.press_at(r);
    }

    /// A press on the row of the start screen's list that says `name`.
    fn row(&mut self, name: &str) {
        let songs = self.near.remote.songs().to_vec();
        let i = songs
            .iter()
            .position(|s| s.name == name)
            .unwrap_or_else(|| panic!("{name} in {songs:?}"));
        let l = self.near.home_layout(&self.g).unwrap();
        let r = l.rows.iter().find(|(k, _)| *k == i).unwrap().1;
        self.press_at(r);
    }

    fn key(&mut self, key: &str, mods: Mods) -> bool {
        key_on(&mut self.near, &self.g, key, mods)
    }

    /// The song's menu, opened from its name in the top bar, and its row `act` pressed.
    fn song_menu(&mut self, act: &Action) {
        let mut r = self.near.bar_layout(self.g.size.0).name;
        r.y -= xirius_design::Layout::TOP_BAR_H;
        self.press_at(r);
        let popup = self.near.popup.as_ref().expect("the song's menu");
        let cell = popup
            .layout(self.g.size)
            .cells
            .into_iter()
            .find(|c| c.action.as_ref() == Some(act))
            .unwrap_or_else(|| panic!("{act:?}"));
        self.press_at(cell.rect);
    }

    /// 「切断」 in the mark's menu.
    fn cut(&mut self) {
        let tag = self.near.remote_rect(&self.g, Spot::Tag).expect("the mark");
        self.press_at(tag);
        let cut = self.near.remote_rect(&self.g, Spot::MenuCut).unwrap();
        self.press_at(cut);
        self.until("cut", |h, n| {
            n.remote.link().is_none() && n.home_shown() && !h.remote.operated()
        });
    }

    /// The host chosen on the start screen, its songs listed.
    fn choose(&mut self) {
        let part = Home::Remote(Part::Pc(Some(self.id)));
        let r = self.near.home_rect(&self.g, part).unwrap();
        self.press_at(r);
        self.until("linked again", |_, n| {
            let g = n.geometry(1440.0, 860.0);
            n.home_layout(&g)
                .is_some_and(|l| l.off(Button::New).is_none())
        });
    }

    /// A track added here by its key, and on the host too. Returns how many the host has.
    fn add_track(&mut self) -> usize {
        let before = self.host.project().tracks.len();
        assert!(self.near.run_binding(&self.g, "track.add.audio"));
        self.until("the host's track", |h, n| {
            h.project().tracks.len() > before && n.song.shadow().unwrap().waiting() == 0
        });
        self.host.project().tracks.len()
    }
}

fn press(s: &mut Studio, g: &Geometry, r: Rect) {
    let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    s.screen_press(g, x, y, 1, Mods::NONE, None);
}

/// A key as the window hands it: the start screen's own first, then the key map.
fn key_on(s: &mut Studio, g: &Geometry, key: &str, mods: Mods) -> bool {
    s.home_key(g, key, mods) || s.mapped_key_code(g, key, None, mods, None)
}

/// The host's song is here, whole.
fn came(s: &Studio) -> bool {
    s.song.shadow().is_some_and(|c| !c.is_offline())
}

/// A host with the small song 「Small」 among its recent ones.
fn host_with_a_small_song(folder: &Path) -> Studio {
    let mut host = Studio::new(crate::song::Song::empty());
    host.keep = crate::keep::Keep::at(folder.join("keep"));
    let dir = folder.join("Songs").join("Small");
    let mut other = Studio::new(crate::song::Song::empty());
    other
        .song
        .run("track.add.audio", json!({"name": "In it"}))
        .unwrap();
    other.song.save_as(&dir).unwrap();
    host.keep
        .remember(&dir, "Small", false, xirius_core::store::now_ms());
    host.keep.settle_recent();
    host.keep.poll_recent();
    host
}

/// A song that opens and comes whole between two frames is never seen 「開いている途中」: the
/// start screen gives way to it all the same, from 「新規」 and from a row of the list.
#[test]
fn a_song_that_comes_between_two_frames_takes_the_start_screen_s_place() {
    for from_the_list in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut t = Two::new(folder.path(), host_with_a_small_song(folder.path()));
        if from_the_list {
            t.choose_listed();
            t.row("Small");
        } else {
            t.button(Button::New);
        }
        assert!(t.near.home_shown(), "it stays until the song is here");
        t.between_frames("the song", |n| came(n) && n.remote.opening().is_none());
        t.frame();
        assert!(!t.near.home_shown(), "list: {from_the_list}");
        assert!(t.near.remote_view.far_open.is_none());
        assert_eq!(track_named(&t.near, "In it").is_some(), from_the_list);
        assert!(t.near.remote_tag_link().is_some(), "the mark is on it");
    }
}

impl Two {
    /// The host's songs are on the start screen.
    fn choose_listed(&mut self) {
        self.until("the rows", |_, n| {
            let g = n.geometry(1440.0, 860.0);
            !n.remote.songs().is_empty()
                && n.home_layout(&g).is_some_and(|l| {
                    l.rows.len() == n.remote.songs().len() && l.off(Button::New).is_none()
                })
        });
    }
}

/// One that does not open leaves the start screen, however quickly it is said, and 「新規」
/// takes its next press.
#[test]
fn a_song_that_does_not_open_between_two_frames_leaves_the_start_screen() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::new(folder.path(), host_with_a_broken_song(folder.path()));
    t.choose_listed();
    t.row("Broken");
    t.between_frames("refused", |n| {
        n.remote.opening() == Some(Opening::Failed) && n.error.is_some()
    });
    for _ in 0..5 {
        t.frame();
    }
    assert!(t.near.home_shown());
    assert!(t.near.song.shadow().is_none());
    assert!(t.near.remote_view.far_open.is_none());
    t.button(Button::New);
    t.shown();
}

/// Ctrl+N and Ctrl+O on the start screen do what 「新規」 and 「開く…」 beside them do, with
/// another PC chosen: a new song there, and nothing.
#[test]
fn the_start_screen_s_keys_do_what_its_buttons_do_with_another_pc_chosen() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::new(folder.path(), Studio::sample());
    t.button(Button::Open);
    assert_eq!(t.near.file_request, None, "「開く…」 is off");
    t.key("o", CTRL);
    assert_eq!(t.near.file_request, None, "and so is its key");
    t.key("n", CTRL);
    assert!(t.near.opening.is_none(), "no new song on this PC");
    t.shown();
    assert!(t.near.project().tracks.len() < Studio::sample().project().tracks.len());

    // Being reached (or not reachable), 「新規」 is off, and so is its key.
    t.cut();
    t.choose();
    t.host.remote.set_accepting(false).unwrap();
    t.until("the link is lost", |_, n| {
        n.remote.link().is_some_and(|l| l.state != LinkState::Ready)
    });
    t.frame();
    t.key("n", CTRL);
    t.key("o", CTRL);
    assert!(t.near.opening.is_none() && t.near.file_request.is_none());
    assert!(t.near.home_shown());
}

/// On another PC's song, Ctrl+N and Ctrl+O say what 「新規」 and 「開く…」 of the song's menu say,
/// and no window opens to choose a file in vain.
#[test]
fn the_keys_and_the_song_s_menu_refuse_alike_on_another_pc_s_song() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::on_a_new_song(folder.path());
    let keys = [
        ("n", CTRL, Action::NewSong, NOT_OPENED),
        ("o", CTRL, Action::OpenSong, NOT_OPENED),
        ("s", CTRL_SHIFT, Action::SaveAs, NOT_SAVED),
    ];
    for (key, mods, act, why) in keys {
        t.near.toast = None;
        assert!(t.key(key, mods));
        let by_key = t.near.toast.take().map(|t| t.text);
        assert_eq!(by_key.as_deref(), Some(why), "Ctrl+{key}");
        assert_eq!(t.near.file_request, None, "Ctrl+{key}");
        t.song_menu(&act);
        let by_menu = t.near.toast.take().map(|t| t.text);
        assert_eq!(by_menu.as_deref(), Some(why), "{act:?}");
        assert_eq!(t.near.file_request, None, "{act:?}");
        assert_eq!(t.near.error, None);
        t.frame();
        assert!(came(&t.near), "the host's song stays");
    }
}

/// A song of this PC opened while another PC is chosen on the start screen has no mark of that
/// PC, no card and no link to it.
#[test]
fn this_pc_s_song_never_carries_the_other_pc_s_mark() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::new(folder.path(), Studio::sample());
    // The link was up, as the mark asks for.
    t.until("ready", |_, n| n.remote_view.was_ready);
    let mine = folder.path().join("Mine");
    let mut other = Studio::new(crate::song::Song::empty());
    other
        .song
        .run("track.add.audio", json!({"name": "Mine"}))
        .unwrap();
    other.song.save_as(&mine).unwrap();
    // Opened from this PC's file manager.
    t.near.start_file_request(FileRequest::Open, &mine);
    t.until("this PC's song", |_, n| {
        let l = n.bar_layout(1440.0);
        assert!(n.home_shown() || bar::tag(n, &l).is_none(), "no mark");
        assert!(n.remote_card().is_none());
        n.opening.is_none() && track_named(n, "Mine").is_some()
    });
    t.frame();
    assert!(t.near.song.shadow().is_none());
    assert!(t.near.remote.link().is_none(), "nothing left behind");
    assert!(track_named(&t.near, "Mine").is_some());
}

/// A new song saved from here for the first time is one of the host's recent songs, as one
/// saved there is: listed here at once, and it opens again after 「切断」. Where it went is said
/// once, by the folder's name, the host's window prepared or not.
#[test]
fn a_song_saved_from_here_is_listed_and_opens_again_and_says_where_it_went() {
    for windowed in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut host = host_with_a_small_song(folder.path());
        if windowed {
            super::windowed_host(&mut host);
        }
        let mut t = Two::new(folder.path(), host);
        t.button(Button::New);
        t.shown();
        let tracks = t.add_track();
        let name = xirius_session::export::sanitize(&t.host.project().name);
        t.near.toast = None;
        t.key("s", CTRL);
        assert_eq!(t.near.file_request, None, "no window here");
        t.until("said", |_, n| n.toast.is_some());
        let toast = t.near.toast.take().unwrap();
        let pc = t.near.remote_host_name(t.id).unwrap();
        assert_eq!(
            toast.text,
            format!("{pc} の「Songs」に「{name}」として保存しました")
        );
        assert!(toast.done && !toast.alert);
        let place = folder.path().file_name().unwrap().to_string_lossy();
        assert!(!toast.text.contains(&*place));
        let saved = folder.path().join("Songs").join(&name);
        assert_eq!(t.host.song.dir().as_deref(), Some(saved.as_path()));
        // On the host as on a save there: first, and the draft it was kept in gone.
        t.until("listed there", |h, _| {
            let l = h.keep.listed();
            l.len() == 2 && l[0].dir == saved && !l[0].draft
        });
        t.until("listed here", |h, n| {
            let here = n.remote.songs().iter().map(|s| &s.name);
            here.eq(h.keep.listed().iter().map(|r| &r.name))
        });
        assert_eq!(t.near.remote.songs()[0].name, name);
        // Saved again, nothing is said: it has its place.
        t.add_track();
        t.key("s", CTRL);
        t.until("saved again", |h, n| {
            !h.song.unsaved() && !h.busy() && n.song.shadow().unwrap().waiting() == 0
        });
        for _ in 0..20 {
            t.frame();
        }
        assert_eq!(t.near.toast, None, "said once");
        // Another song there, then the saved one from the list.
        t.cut();
        t.choose();
        t.button(Button::New);
        t.shown();
        t.until("the new song", |h, _| h.song.dir().is_none());
        t.cut();
        t.choose();
        t.choose_listed();
        t.row(&name);
        t.shown();
        assert_eq!(t.near.project().tracks.len(), tracks + 1);
        assert_eq!(t.host.song.dir().as_deref(), Some(saved.as_path()));
    }
}

/// 「保存」 to the question before another song replaces a new one says where it went too, on
/// the song that opened.
#[test]
fn a_new_song_saved_as_it_is_left_says_where_it_went() {
    let folder = tempfile::tempdir().unwrap();
    let host = host_with_a_new_song(folder.path());
    let name = xirius_session::export::sanitize(&host.project().name);
    let mut t = Two::new(folder.path(), host);
    t.button(Button::New);
    t.until("asked", |_, n| n.unsaved.is_some());
    t.key_of_the_question("enter");
    t.shown();
    t.until("said", |_, n| n.toast.is_some());
    let pc = t.near.remote_host_name(t.id).unwrap();
    assert_eq!(
        t.near.toast.take().unwrap().text,
        format!("{pc} の「Songs」に「{name}」として保存しました")
    );
    assert!(track_named(&t.near, "Unsaved").is_none(), "the next song");
    assert_eq!(
        folders(&folder.path().join("Songs")),
        ["Earlier".to_string(), name]
    );
}

impl Two {
    fn key_of_the_question(&mut self, key: &str) {
        let g = self.near.geometry(1440.0, 860.0);
        assert!(self.near.key(&g, key, false, false));
    }
}

/// The host's own keeping goes on while it is operated from here: an edit made here goes in a
/// draft there, then in its save points, and an edit that comes while the draft is being
/// written waits for it. The host's Xirius gone down, the song chosen from its list opens
/// again with all of it.
#[test]
fn the_host_keeps_a_draft_of_what_is_edited_from_here() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("keep");
    let mut host = Studio::new(crate::song::Song::empty());
    host.keep = crate::keep::Keep::at(root.clone());
    super::windowed_host(&mut host);
    let mut t = Two::new(folder.path(), host);
    t.button(Button::New);
    t.shown();
    // Left open on the host, where nobody is.
    t.host.open_settings(crate::settings::Section::General);
    t.add_track();
    // The draft is being written, off the host's thread: edits come meanwhile.
    t.until("a draft begun", |h, _| {
        h.song.is_draft() || h.saving.is_some()
    });
    for _ in 0..3 {
        assert!(t.near.run_binding(&t.g, "track.add.audio"));
        t.frame();
    }
    t.until("taken", |h, n| {
        let c = n.song.shadow().unwrap();
        c.waiting() == 0
            && h.saving.is_none()
            && h.project().content_hash() == n.project().content_hash()
    });
    assert!(t.host.remote.operated(), "still operated");
    assert_eq!(t.near.error, None, "none refused");
    let tracks = t.host.project().tracks.len();
    assert_eq!(tracks, 1 + 4, "none dropped");
    assert!(t.host.song.is_draft());
    let draft = t.host.song.record_dir().expect("kept");
    assert!(draft.starts_with(root.join("drafts")));
    assert_eq!(t.near.save_mark(), t.host.save_mark());
    // Time goes by: a save point of its own.
    assert_eq!(t.host.keep.autosaves, 0);
    let mut now = xirius_core::store::now_ms();
    let end = Instant::now() + Duration::from_secs(60);
    while t.host.keep.autosaves == 0 {
        assert!(Instant::now() < end, "no save point in a minute");
        now += 31_000;
        t.host.keep_beat(now);
        t.host.remote_step(Instant::now(), false);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(t.host.remote.operated());
    // The host's Xirius goes down.
    t.host.keep.settle_recent();
    let Two { mut host, .. } = t;
    let song = std::mem::replace(&mut host.song, crate::song::Song::empty());
    song.simulate_crash();
    std::fs::write(draft.join("session.lock"), u32::MAX.to_string()).unwrap();
    let mut again = Studio::new(crate::song::Song::empty());
    again.start_keeping(crate::keep::Keep::at(root));
    again.wait_for_open_for_test();
    assert!(again.home_shown() && again.song.record_dir().is_none());
    again.home_tick();
    let g = again.geometry(1440.0, 860.0);
    assert!(again.home_key(&g, "enter", Mods::NONE));
    again.wait_for_open_for_test();
    assert_eq!(again.song.record_dir(), Some(draft));
    assert_eq!(again.project().tracks.len(), tracks, "what was edited");
    again.remote_window_closed();
}

/// 「Browse」 of a Sampler and a Drum Kit on another PC's song is refused before a window
/// opens to choose a file, in the words a dropped file is.
#[test]
fn browse_on_another_pc_s_song_is_refused_before_a_file_is_chosen() {
    use crate::device::layout::Mark;
    use crate::instrument::window::Part as Window;
    for name in ["Sampler", "Drum Kit"] {
        let folder = tempfile::tempdir().unwrap();
        let mut host = Studio::sample();
        let track = host
            .project()
            .tracks
            .values()
            .find(|t| t.name == "Keys")
            .unwrap()
            .id;
        assert!(host.set_instrument(track, &crate::instrument::Pick::built_in(name)));
        let dir = folder.path().join("Songs").join("With it");
        host.song.save_as(&dir).unwrap();
        host.keep = crate::keep::Keep::at(folder.path().join("keep"));
        host.keep
            .remember(&dir, "With it", false, xirius_core::store::now_ms());
        host.keep.settle_recent();
        host.keep.poll_recent();
        let mut t = Two::new(folder.path(), host);
        t.choose_listed();
        t.row("With it");
        t.shown();
        let id = crate::instrument::current(&t.near.project().tracks[&track])
            .unwrap()
            .id;
        t.near.show_instrument(track, id);
        // The device's own window, as the screen opens it.
        t.near.instruments.detached.insert(id);
        t.near.instruments.detached_target = Some(id);
        let part = (0..200)
            .map(Window::Spot)
            .find(|part| {
                let Window::Spot(n) = *part else {
                    return false;
                };
                spot_mark(&t.near, &t.g, n) == Some(Mark::Browse)
            })
            .expect("「Browse」");
        let (x, y) = t.near.instrument_center(&t.g, id, part).expect("in sight");
        assert!(t.near.instrument_press(&t.g, x, y, 1, Mods::NONE));
        assert_eq!(t.near.file_request, None, "{name}: no window");
        let said = t.near.error_shown().map(str::to_string);
        assert_eq!(
            said.as_deref(),
            Some(crate::remote::more::near::NO_FILES),
            "{name}: in the device's window"
        );
        t.near.instruments.detached_target = None;
        t.near.clear_error();
        // A command that is not for it says so without its own name.
        t.near.run_command(
            "plugin.samples.load",
            json!({ "id": id.to_string(), "paths": [] }),
        );
        let why = t.near.error.take().expect("refused");
        assert_eq!(why, crate::remote::near::NOT_THERE);
        assert!(!why.contains("plugin."), "{why}");
    }
}

/// What the `n`th spot of the first open window is.
fn spot_mark(s: &Studio, g: &Geometry, n: usize) -> Option<crate::device::layout::Mark> {
    let w = s.instruments.open[0];
    let p = s.project();
    let plugin = crate::instrument::current(&p.tracks[&w.track])?;
    let def = s.instruments.def_of(plugin)?;
    let r = s.instruments.frame(0, g);
    let body = s.instruments.body(r, plugin, def);
    body.spots.get(n).map(|x| x.mark)
}

/// 「切断」 takes a press anywhere on it, over the edge that drags the browser too, with the
/// pointer never moved there first.
#[test]
fn cut_takes_a_press_over_the_browser_s_edge() {
    use crate::side_edge::Side;
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::on_a_new_song(folder.path());
    t.near.browser.open = true;
    // A window whose mark's menu lies over the edge.
    let mut over = None;
    for w in 960..1920 {
        let g = t.near.geometry(w as f32, 860.0);
        let tag = t.near.remote_rect(&g, Spot::Tag);
        if tag.is_none() {
            continue;
        }
        let l = t.near.bar_layout(g.size.0);
        let (_, rows) = bar::menu(&bar::tag(&t.near, &l).unwrap());
        let cut = rows.iter().find(|(s, _)| *s == Spot::MenuCut).unwrap().1;
        let edge = t.near.side_edge(&g, Side::Browser).unwrap();
        let (x, y) = (edge.x + edge.w / 2.0, cut.y + cut.h / 2.0);
        if cut.contains(x, y) && edge.contains(x, y) {
            over = Some((g, x, y));
            break;
        }
    }
    let (g, x, y) = over.expect("a window where 「切断」 lies over the edge");
    let tag = t.near.remote_rect(&g, Spot::Tag).unwrap();
    press(&mut t.near, &g, tag);
    assert!(t.near.remote_view.menu);
    assert_eq!(t.near.side_at(&g, x, y), None, "the edge is under it");
    press(&mut t.near, &g, Rect::new(x - 0.5, y - 0.5, 1.0, 1.0));
    assert!(t.near.remote.link().is_none(), "cut by the press");
    assert!(!t.near.remote_view.menu);
    t.until("the start screen", |h, n| {
        n.home_shown() && !h.remote.operated()
    });
}

/// 「ここで操作する」 pressed: the song is covered until the host's song has come, though the link
/// is up before it, and the host that closes just then (its Xirius going down as it took the
/// link) leaves no moment without a card.
#[test]
fn the_song_stays_covered_from_the_press_until_the_host_s_song_has_come() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::on_a_new_song(folder.path());
    for closes in [false, true] {
        let r = t
            .host
            .remote_rect(&t.g, Spot::Button(bar::Button::TakeBack));
        press(&mut t.host, &t.g, r.expect("「ここで操作する」 there"));
        t.until("taken back", |_, n| {
            matches!(n.remote_card(), Some(Card::Using { host: false, .. }))
        });
        let r = t.near.remote_rect(&t.g, Spot::Button(bar::Button::Take));
        t.press_at(r.unwrap());
        // The host's link threads answer; its window does nothing yet.
        let end = Instant::now() + Duration::from_secs(60);
        let ready = |n: &Studio| n.remote.link().is_some_and(|l| l.state == LinkState::Ready);
        let mut looks = 0;
        while looks < 20 {
            assert!(Instant::now() < end, "never ready");
            t.near.remote_step(Instant::now(), false);
            t.near.idle();
            assert!(t.near.remote_card().is_some(), "covered, {looks}");
            looks += usize::from(ready(&t.near));
            std::thread::sleep(Duration::from_millis(5));
        }
        if closes {
            t.host.remote_window_closed();
            let mut kinds: Vec<&str> = Vec::new();
            loop {
                t.near.remote_step(Instant::now(), false);
                t.near.idle();
                match t.near.remote_card().expect("covered all along") {
                    Card::Lost { .. } => break,
                    Card::Veil => kinds.push("veil"),
                    Card::Again { .. } => kinds.push("again"),
                    Card::Silent { .. } => kinds.push("silent"),
                    other => panic!("{other:?}"),
                }
                assert!(Instant::now() < end, "{kinds:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            t.near.toast = None;
            t.until("the song", |_, n| came(n));
            t.until("uncovered", |_, n| n.remote_card().is_none());
            let said = t.near.toast.take().expect("「つながりました」");
            assert!(said.done && said.text.ends_with("につながりました"));
        }
    }
}

/// A PC that is off is chosen on the start screen: 「つなぎ中」 for one attempt, then why it is not
/// there, with 「もう一度」 and 「一覧から外す」, and no turning back and forth while it is tried
/// again. 「もう一度」 tries at once, 「つなぎ中」 meanwhile. The PC started, its songs are listed
/// without a press. Linked before, or never since Xirius started, it is the same.
#[test]
fn a_pc_that_is_off_says_so_and_is_listed_once_it_is_on() {
    use crate::remote::view::Phase;
    for linked_before in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut t = Two::new(folder.path(), host_with_a_small_song(folder.path()));
        t.choose_listed();
        let other = Part::Pc(Some(t.id));
        if !linked_before {
            t.home_part(Part::Pc(None));
            t.until("let go", |h, _| h.remote.host.is_none());
        }
        t.host.remote_window_closed();
        if linked_before {
            t.until("closed there", |_, n| dead(n) == Some(Phase::Unreachable));
        } else {
            super::until_closed();
            t.home_part(other);
            t.tried_once("chosen");
        }
        // It says so and goes on saying so, tried again meanwhile.
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            t.frame();
            assert_eq!(dead(&t.near), Some(Phase::Unreachable), "it stays");
        }
        t.home_part(Part::Retry);
        t.tried_once("「もう一度」");
        super::start_again(&mut t.host, &mut t.near, folder.path(), "host");
        t.choose_listed();
        assert_eq!(dead(&t.near), None, "listed without a press");
    }
}

/// Why the chosen PC's songs are not on the start screen.
fn dead(s: &Studio) -> Option<crate::remote::view::Phase> {
    crate::remote::view::home::Shown::of(s).dead()
}

impl Two {
    /// A press on a part of the start screen that remote control adds.
    fn home_part(&mut self, part: Part) {
        let r = self.near.home_rect(&self.g, Home::Remote(part));
        self.press_at(r.unwrap_or_else(|| panic!("{part:?}")));
    }

    /// From a press that asks for the link: 「つなぎ中」 until one attempt has failed, then why.
    fn tried_once(&mut self, what: &str) {
        use crate::remote::view::Phase;
        let buttons = [Part::Retry, Part::Drop];
        let shown = |t: &Two| buttons.map(|b| t.near.home_rect(&t.g, Home::Remote(b)).is_some());
        let off = |t: &Two| {
            t.near
                .home_layout(&t.g)
                .unwrap()
                .off(Button::New)
                .map(str::to_string)
        };
        let from = Instant::now();
        self.frame();
        assert_eq!(dead(&self.near), Some(Phase::Connecting), "{what}");
        assert_eq!(shown(self), [false; 2], "{what}");
        assert!(off(self).unwrap().ends_with("につないでいます"), "{what}");
        self.until("said", |_, n| dead(n) != Some(Phase::Connecting));
        let took = from.elapsed();
        assert_eq!(dead(&self.near), Some(Phase::Unreachable), "{what}");
        assert_eq!(shown(self), [true; 2], "{what}");
        assert!(off(self).unwrap().ends_with("につながりません"), "{what}");
        // One attempt, and the looks after it.
        let bound = xirius_remote::Options::default().attempt_timeout + Duration::from_secs(3);
        assert!(took < bound, "{what}: {took:?}");
    }
}

/// 「別名で保存…」 refused, then the song saved with Ctrl+S: once the save is done, nothing is left
/// that says it could not be saved. What was said of something else stays, and so does a
/// refusal said after the save was asked for.
#[test]
fn a_save_that_is_done_takes_away_what_was_said_of_a_save_refused_before() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::on_a_new_song(folder.path());
    // The first save says where it went, in the place of anything said before.
    t.key("s", CTRL);
    t.until("saved", |h, n| h.song.dir().is_some() && n.toast.is_some());
    let said = |t: &Two| t.near.toast.as_ref().map(|t| t.text.clone());
    let cases = [
        ("s", CTRL_SHIFT, NOT_SAVED, None),
        ("o", CTRL, NOT_OPENED, Some(NOT_OPENED)),
        ("r", Mods::NONE, NOT_RECORDED, Some(NOT_RECORDED)),
    ];
    for (key, mods, why, left) in cases {
        t.near.toast = None;
        t.add_track();
        t.key(key, mods);
        assert_eq!(said(&t).as_deref(), Some(why));
        t.key("s", CTRL);
        assert_eq!(said(&t).as_deref(), Some(why), "not before it is saved");
        t.until("saved again", all_saved);
        assert_eq!(said(&t).as_deref(), left, "{why}");
    }
    // Refused while the save is on its way: that is still to be read.
    t.near.toast = None;
    t.add_track();
    t.key("s", CTRL);
    t.song_menu(&Action::SaveAs);
    t.until("saved again", all_saved);
    assert_eq!(said(&t).as_deref(), Some(NOT_SAVED));
}

/// The host's song is saved, and the near side has heard so.
fn all_saved(h: &mut Studio, n: &mut Studio) -> bool {
    !h.song.unsaved() && !h.busy() && n.song.shadow().unwrap().waiting() == 0
}

/// The documents are said as the system calls them, any other folder by its last name.
#[test]
fn a_folder_is_said_by_its_name_never_by_its_path() {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .unwrap();
    let documents = PathBuf::from(home).join("Documents");
    let name = if cfg!(target_os = "macos") {
        "書類"
    } else {
        "ドキュメント"
    };
    let shown = |p: PathBuf| crate::saving::folder_shown(&p);
    assert_eq!(shown(documents.join("曲")).as_deref(), Some(name));
    assert_eq!(
        shown(documents.join("曲集").join("曲")).as_deref(),
        Some("曲集")
    );
    let top = documents.ancestors().last().unwrap().to_path_buf();
    assert_eq!(shown(top.join("曲")), None, "a drive's top has no name");
    assert_eq!(
        crate::remote::link::saved_text("スタジオの PC", Some("ドキュメント"), "朝"),
        "スタジオの PC の「ドキュメント」に「朝」として保存しました"
    );
    assert_eq!(
        crate::remote::link::saved_text("スタジオの PC", None, "朝"),
        "スタジオの PC に「朝」として保存しました"
    );
}

impl Two {
    /// The host's Xirius goes down and is started again there, `first` done on it before this
    /// PC finds it.
    fn host_starts_again(&mut self, folder: &Path, first: impl FnOnce(&mut Studio)) {
        let mut gone = super::go_down(&mut self.host, folder.join("keep"));
        if let Some(net) = &mut gone.remote.net {
            net.kill();
        }
        drop(gone);
        first(&mut self.host);
        super::start_again(&mut self.host, &mut self.near, folder, "host");
    }

    /// The metronome turned on with the top bar's button here, and on there.
    fn press_metronome(&mut self) {
        use crate::{studio::Hit, topbar::BarButton};
        let at = Hit::Bar(BarButton::Metronome);
        let (x, y) = self.near.center_of(&self.g, at).unwrap();
        self.near.screen_press(&self.g, x, y, 1, Mods::NONE, None);
        self.until("the metronome", |h, _| h.transport.metronome);
        // What the host says of it is here.
        for _ in 0..50 {
            self.frame();
        }
    }

    /// The host's 「Small」, chosen on the start screen, with a track added here and not saved.
    fn on_small_edited(folder: &Path) -> Two {
        let mut t = Two::new(folder, host_with_a_small_song(folder));
        t.choose_listed();
        t.row("Small");
        t.shown();
        t.add_track();
        t
    }
}

/// The host's Xirius goes down while its song is edited from here, and is started again there:
/// its start screen shows (PRJ-012), and the song that was edited opens again from here without
/// a press, with every edit, the metronome as it was, and nothing said to be lost. A song saved
/// before, a draft never saved, and a new song nobody edited are the same.
#[test]
fn the_song_edited_here_opens_again_on_a_host_that_went_down() {
    for kind in ["saved", "draft", "new"] {
        let folder = tempfile::tempdir().unwrap();
        let mut t = if kind == "saved" {
            Two::on_small_edited(folder.path())
        } else {
            let mut t = Two::new(folder.path(), host_with_a_small_song(folder.path()));
            t.button(Button::New);
            t.shown();
            if kind == "draft" {
                t.add_track();
                t.until("a draft", |h, _| h.song.is_draft() && h.saving.is_none());
            }
            t
        };
        t.press_metronome();
        let dir = t.host.song.record_dir();
        assert_eq!(dir.is_none(), kind == "new");
        let song = t.host.project().content_hash();
        t.near.toast = None;
        t.host_starts_again(folder.path(), |_| {});
        t.until("the song again", |h, n| {
            assert!(!n.home_shown(), "{kind}: the song stays shown here");
            h.home.is_none() && came(n) && n.remote.opening().is_none() && h.transport.metronome
        });
        assert_eq!(t.host.song.record_dir(), dir, "{kind}: the same one");
        assert_eq!(t.host.recovery.is_some(), kind != "new", "{kind}");
        if kind != "new" {
            assert_eq!(t.host.project().content_hash(), song, "{kind}: every edit");
        }
        t.shown();
        assert_eq!(t.near.error, None, "{kind}");
        assert_eq!(t.near.remote.link().unwrap().dropped, 0, "{kind}");
        assert!(t.near.bar_view().metronome, "{kind}");
        // The host's card about what it brought back stops nothing here.
        t.add_track();
        assert!(t.near.remote_card().is_none() && t.near.remote_view.far_open.is_none());
        assert_eq!(t.near.error, None, "{kind}");
    }
}

/// Somebody at the host opened another song there meanwhile: it is not taken from them, and is
/// the one shown here.
#[test]
fn a_song_opened_at_the_host_after_it_went_down_stays_open_there() {
    let folder = tempfile::tempdir().unwrap();
    let mut t = Two::on_small_edited(folder.path());
    let other = folder.path().join("Songs").join("Other");
    let mut o = Studio::new(crate::song::Song::empty());
    assert!(o.run_command("track.add.audio", json!({"name": "Theirs"})));
    o.song.save_as(&other).unwrap();
    drop(o);
    t.host_starts_again(folder.path(), |h| super::opens(h, &other));
    t.until("their song", |_, n| track_named(n, "Theirs").is_some());
    for _ in 0..50 {
        t.frame();
    }
    t.shown();
    assert_eq!(t.host.song.record_dir(), Some(other));
    assert!(track_named(&t.near, "In it").is_none());
}

/// The song cannot be opened on the host again (its files broken, or it is gone from there):
/// this PC goes to the start screen with the host chosen, says it did not open, and opens
/// another from there at once.
#[test]
fn a_song_that_does_not_open_again_leaves_the_host_s_songs_on_the_start_screen() {
    for gone in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let mut t = Two::on_small_edited(folder.path());
        t.press_metronome();
        let dir = t.host.song.record_dir().unwrap();
        t.host_starts_again(folder.path(), |_| {
            if gone {
                return std::fs::remove_dir_all(&dir).unwrap();
            }
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    std::fs::write(&path, b"not a song").unwrap();
                }
            }
        });
        t.until("the start screen", |_, n| n.home_shown());
        assert!(t.near.song.shadow().is_none());
        let said = t.near.error.clone().expect("why");
        assert!(said.starts_with("曲を開けま"), "{said}");
        assert!(!said.contains(&*folder.path().to_string_lossy()), "{said}");
        assert!(!t.host.remote.operated() && t.host.home_shown());
        for _ in 0..50 {
            t.frame();
            assert!(t.near.home_shown() && t.near.remote_card().is_none());
        }
        assert!(dead(&t.near).is_none(), "still linked");
        t.button(Button::New);
        t.shown();
        t.add_track();
        t.until("the metronome said as it is there", |h, n| {
            h.transport.metronome == n.bar_view().metronome
        });
    }
}
