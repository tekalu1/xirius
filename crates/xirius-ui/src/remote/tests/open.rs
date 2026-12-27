//! When the device opens (UI-391, ARC-061): only on a PC that uses it. Each window here is as
//! the person's: the settings and the folder are read in the background, polled as the screen
//! polls. The device is on this machine only, in a folder of the test's.

use std::cell::RefCell;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use xirius_remote::{PublicKey, Settings, Store};

use crate::remote::view::home::Part;
use crate::remote::view::settings::{Act, Section as Pcs};
use crate::remote::{AtStart, LinkState, RemoteError, Starter};
use crate::settings::Section;
use crate::studio::{Geometry, Studio};

const RELAY: &str = "https://relay.example.invalid";

/// Where the hosts of this machine listen, told to each device as it opens.
type Direct = Rc<RefCell<Vec<(PublicKey, SocketAddr)>>>;

struct Window {
    s: Studio,
    g: Geometry,
    /// The settings the device was started with, each time it was.
    starts: Rc<RefCell<Vec<Settings>>>,
    /// The window drives remote control (its timer runs).
    driven: usize,
    /// The folder of the keys, not made by the test.
    keys: PathBuf,
    prefs: PathBuf,
}

impl Window {
    /// Xirius opened at the start screen, with `prefs` in its settings file and the keys in
    /// `folder`/keys, as they were left there.
    fn open(folder: &Path, prefs: Option<&str>, direct: &Direct) -> Window {
        let settings = folder.join("settings");
        std::fs::create_dir_all(&settings).unwrap();
        let file = settings.join("prefs.toml");
        if let Some(text) = prefs {
            std::fs::write(&file, text).unwrap();
        }
        let mut s = Studio::new(crate::song::Song::empty());
        let g = s.geometry(1280.0, 720.0);
        crate::startup_shots::home(&mut s, &g, crate::startup_shots::RIG, true);
        s.song.bind_window_resources();
        s.song.load_settings(&settings);
        assert!(
            !s.song.settings().lock().unwrap().first_read_in(),
            "the window does not read on its thread"
        );
        let starts = Rc::new(RefCell::new(Vec::new()));
        let keys = folder.join("keys");
        let (told, direct) = (starts.clone(), direct.clone());
        s.start_remote_once_read_with(Starter {
            store: Ok(Store::new(&keys)),
            net: Box::new(move |settings, store| {
                told.borrow_mut().push(settings);
                let mut net =
                    crate::remote::net::Net::start(Settings::loopback(), store, "PC".into())
                        .map_err(|e| e.to_string())?;
                net.direct = direct.borrow().clone();
                Ok(net)
            }),
        });
        Window {
            s,
            g,
            starts,
            driven: 0,
            keys,
            prefs: file,
        }
    }

    /// As [`Window::open`], polled until whether the device opens is decided.
    fn decided(folder: &Path, prefs: Option<&str>, direct: &Direct) -> Window {
        let mut w = Window::open(folder, prefs, direct);
        w.until("decided", |s| {
            matches!(s.remote.opener.as_ref().unwrap().at_start, AtStart::Decided)
        });
        w
    }

    /// One poll of the window, and of its timer once it runs.
    fn poll(&mut self) {
        self.s.idle();
        self.driven += usize::from(self.s.remote_start_tick().started);
        if self.driven > 0 {
            self.s.remote_step(Instant::now(), false);
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Studio) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !done(&mut self.s) {
            assert!(Instant::now() < end, "never {what}");
            self.poll();
        }
    }

    /// Everything of remote control's that can be drawn without asking for the device: the
    /// start screen, the card to add a PC, every page of the settings, what a reader is told.
    fn draw_all(&mut self) {
        let l = self.s.home_layout(&self.g).expect("the start screen");
        assert!(l.remote.add.w > 0.0, "「ほかの PC を追加…」 is there");
        crate::a11y::marks(&self.s, &self.g);
        self.s.remote_home_press(Part::Add);
        self.poll();
        assert!(
            self.s
                .home_layout(&self.g)
                .unwrap()
                .remote
                .rect(Part::Submit)
                .is_some()
        );
        crate::a11y::marks(&self.s, &self.g);
        self.s.remote_card_key("escape", false);
        for section in Section::ALL {
            self.s.open_settings(section);
            self.poll();
            let scene = self.s.settings_scene(&self.g);
            assert_eq!(
                scene.has_text(crate::remote::view::settings::HEADING),
                section == Section::General
            );
        }
        self.s.settings = None;
        self.poll();
    }

    /// Nothing was made and nothing is said: no device, no timer, no folder.
    fn assert_untouched(&self, what: &str) {
        assert!(self.starts.borrow().is_empty(), "{what}: started");
        assert_eq!(self.driven, 0, "{what}: its timer runs");
        assert!(self.s.remote.net.is_none(), "{what}");
        assert!(self.s.remote.failure().is_none(), "{what}");
        assert!(self.s.toast.is_none(), "{what}: said something");
        assert!(!self.s.remote.accepting(), "{what}");
    }

    fn pcs(&self) -> Pcs {
        Pcs::of(&self.s, Instant::now())
    }

    fn tell_where(&self, direct: &Direct) {
        let device = self.s.remote.device().unwrap();
        let mut to = direct.borrow_mut();
        to.clear();
        to.extend(device.local_addrs().into_iter().map(|a| (device.id(), a)));
    }

    /// Closes as a window does, and waits for the device's folder to be free.
    fn close(mut self) {
        self.s.remote_window_closed();
        let end = Instant::now() + Duration::from_secs(60);
        while crate::ancillary_io::pending() {
            assert!(Instant::now() < end, "the device closed in a minute");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// 「ほかの PC からの操作を許可」 on, and a code made, as pressed one after the other.
fn allow_and_code(w: &mut Window) -> String {
    w.s.open_settings(Section::General);
    w.s.remote_settings_do(Act::Allow(true));
    assert!(w.pcs().accepting, "on from the press");
    w.s.remote_settings_do(Act::MakeCode);
    w.until("a code", |s| s.remote.code().is_some());
    w.s.remote.code().unwrap().text().to_string()
}

/// A PC that never used it, whatever is left of the tried-out `remote.preview` in its file (or
/// the file missing or broken): everything draws, and nothing is made, sent or said.
#[test]
fn nothing_is_made_until_it_is_asked_for_whatever_the_settings_file_says() {
    let folder = crate::shot::TestFolder::lent("xirius-remote-open-");
    for (name, prefs) in [
        ("missing", None),
        ("broken", Some("[remote\npreview = true\n")),
        ("true", Some("[remote]\npreview = true\n")),
        ("false", Some("[remote]\npreview = false\n")),
        (
            "relay",
            Some("[remote]\npreview = true\nrelay = \"not a relay\"\n"),
        ),
    ] {
        let dir = folder.path().join(name);
        let mut w = Window::decided(&dir, prefs, &Direct::default());
        if name != "broken" {
            let settings = w.s.song.settings().lock().unwrap();
            assert_eq!(settings.problems, Vec::<String>::new(), "{name}");
        }
        w.draw_all();
        for _ in 0..20 {
            w.poll();
        }
        w.assert_untouched(name);
        // Turned on and off again before it opened, or a code that is none: nothing either.
        w.s.remote.set_accepting(true).unwrap();
        w.s.remote.set_accepting(false).unwrap();
        w.poll();
        assert!(matches!(
            w.s.remote.pair("not a code"),
            Err(RemoteError::Code(_))
        ));
        w.poll();
        w.assert_untouched(name);
        assert!(!w.keys.exists(), "{name}: a folder");
        w.close();
    }
}

/// Turned on, the device opens with the file's relay and a code shows; turned off with no host
/// registered, Xirius started again opens nothing, though the key is there.
#[test]
fn letting_pcs_operate_this_one_opens_it_and_turned_off_the_next_start_does_not() {
    let folder = crate::shot::TestFolder::lent("xirius-remote-open-");
    let direct = Direct::default();
    let prefs = format!("[remote]\nrelay = \"{RELAY}\"\n");
    let mut w = Window::decided(folder.path(), Some(&prefs), &direct);
    allow_and_code(&mut w);
    assert!(w.pcs().accepting && w.pcs().code.is_some());
    assert!(w.keys.join("key").exists());
    assert_eq!(
        *w.starts.borrow(),
        [Settings::from_relay(RELAY).unwrap()],
        "once"
    );
    assert_eq!(w.driven, 1);
    let accepting = w.keys.join("accepting.json");
    w.until("saved on", |_| accepting.exists());
    w.close();

    // Left on: it opens by itself, and the switch shows it from then on.
    let mut w = Window::open(folder.path(), None, &direct);
    w.until("opening", |s| s.remote.net.is_some());
    assert!(w.pcs().accepting, "on while it comes up");
    w.until("up", |s| s.remote.available());
    assert!(w.s.remote.accepting());
    assert!(w.s.toast.is_none());
    w.s.remote_settings_do(Act::Allow(false));
    let store = Store::new(&w.keys);
    w.until("saved off", |_| !store.accepting());
    assert!(!w.pcs().accepting);
    w.close();

    // Turned off: nothing opens.
    let mut w = Window::decided(folder.path(), None, &direct);
    w.draw_all();
    w.assert_untouched("turned off");
    w.close();
}

/// 「追加」 opens the device for the first time and goes on to the PC the code names; opening
/// the card did not. The host stays registered: the next start opens and links to it.
#[test]
fn adding_a_pc_opens_it_and_the_next_start_reaches_that_pc() {
    let folder = crate::shot::TestFolder::lent("xirius-remote-open-");
    let direct = Direct::default();
    let mut host = Window::decided(&folder.path().join("host"), None, &direct);
    let code = allow_and_code(&mut host);
    host.tell_where(&direct);

    let near_dir = folder.path().join("near");
    let mut near = Window::decided(&near_dir, None, &direct);
    near.s.remote_home_press(Part::Add);
    assert!(near.s.remote_paste(&code));
    near.poll();
    near.assert_untouched("the card with a code in it");
    assert!(!near.keys.exists());
    near.s.remote_card_key("enter", false);
    assert!(near.s.remote.pairing(), "「確かめています」 from the press");
    assert!(near.s.remote_view.add.as_ref().unwrap().error.is_none());
    near.until("added", |s| {
        host.poll();
        !s.remote.hosts().is_empty() && s.remote_view.add.is_none()
    });
    assert_eq!(near.starts.borrow().len(), 1);
    let id = near.s.remote.hosts()[0].id;
    let ready = |s: &Studio| {
        s.remote
            .link()
            .is_some_and(|l| l.host == id && l.state == LinkState::Ready)
    };
    near.until("linked", |s| {
        host.poll();
        ready(s)
    });
    near.close();

    let mut near = Window::open(&near_dir, None, &direct);
    near.until("up", |s| s.remote.available());
    assert_eq!(near.s.remote.hosts().len(), 1);
    assert!(!near.s.remote.accepting(), "nobody may operate this PC");
    near.s.remote_home_press(Part::Pc(Some(id)));
    near.until("linked again", |s| {
        host.poll();
        ready(s)
    });
    // Taken off the list: the next start opens nothing.
    near.s.remote.forget_host(id).unwrap();
    let store = Store::new(&near.keys);
    near.until("saved", |_| !store.kept().used());
    near.close();
    let mut near = Window::decided(&near_dir, None, &direct);
    near.poll();
    near.assert_untouched("no host left");
    near.close();
    host.close();
}

/// A second Xirius on the PC: one that does not use remote control hears nothing of it; one
/// that does is told as before, and the switch goes back when it cannot open, each time.
#[test]
fn a_second_xirius_is_told_only_where_remote_control_is_used() {
    const IN_USE: &str = "ほかの Xirius が遠隔の接続を使っています";
    let folder = crate::shot::TestFolder::lent("xirius-remote-open-");
    let direct = Direct::default();
    let mut first = Window::decided(folder.path(), None, &direct);
    allow_and_code(&mut first);
    let store = Store::new(&first.keys);
    first.until("saved on", |_| store.accepting());

    let mut second = Window::open(folder.path(), None, &direct);
    second.until("told", |s| s.toast.is_some());
    let toast = second.s.toast.take().unwrap();
    assert!(toast.alert && toast.text.ends_with(IN_USE));
    assert!(!second.pcs().accepting);
    second.close();

    first.s.remote_settings_do(Act::Allow(false));
    first.until("saved off", |_| !store.accepting());
    let mut second = Window::decided(folder.path(), None, &direct);
    second.draw_all();
    second.assert_untouched("not used");
    // Asked for there: the settings' page says why it cannot, as often as it is tried.
    second.s.open_settings(Section::General);
    for _ in 0..2 {
        second.s.settings.as_mut().unwrap().toast = None;
        second.s.remote_settings_do(Act::Allow(true));
        assert!(second.pcs().accepting);
        second.until("told", |s| s.settings.as_ref().unwrap().toast.is_some());
        let scene = second.s.settings_scene(&second.g);
        assert!(scene.has_text(&format!("{}{IN_USE}", crate::remote::view::FAILED_TO_START)));
        assert!(!second.pcs().accepting, "back to off");
    }
    // A PC added there: the card takes the press again, and the reason is said.
    second.s.settings = None;
    second.s.remote_home_press(Part::Add);
    let code = {
        first.s.remote_settings_do(Act::Allow(true));
        first.s.remote_settings_do(Act::MakeCode);
        first.s.remote.code().unwrap().text().to_string()
    };
    second.s.remote_paste(&code);
    second.s.remote_card_key("enter", false);
    second.until("told", |s| s.toast.is_some());
    assert!(!second.s.remote.pairing());
    assert!(second.s.remote_view.add.is_some());
    // The first Xirius closed: it opens here, without a new start.
    first.close();
    second.s.remote_settings_do(Act::Allow(true));
    second.until("up", |s| s.remote.available());
    assert!(second.s.remote.accepting());
    assert_eq!(second.driven, 1, "one timer, however often it was tried");
    second.close();
}

/// The settings file broken or changed after the device opened changes nothing of it until the
/// next time it opens, and a relay that is none is said when it is asked for.
#[test]
fn a_relay_that_cannot_be_read_is_said_when_it_is_asked_for() {
    let folder = crate::shot::TestFolder::lent("xirius-remote-open-");
    let prefs = "[remote]\nrelay = \"not a relay\"\n";
    let mut w = Window::decided(folder.path(), Some(prefs), &Direct::default());
    w.assert_untouched("a wrong relay");
    w.s.remote.set_accepting(true).unwrap();
    w.until("told", |s| s.toast.is_some());
    let toast = w.s.toast.take().unwrap();
    assert!(toast.text.contains("remote.relay"), "{}", toast.text);
    assert!(!w.s.remote.accepting());
    assert!(!w.keys.exists());
    // Written right, it opens with it.
    std::fs::write(&w.prefs, format!("[remote]\nrelay = \"{RELAY}\"\n")).unwrap();
    w.until("read again", |s| {
        s.song.settings().lock().unwrap().prefs.text("remote.relay") == RELAY
    });
    w.s.remote.set_accepting(true).unwrap();
    w.until("up", |s| s.remote.available());
    assert_eq!(
        w.starts.borrow().last(),
        Some(&Settings::from_relay(RELAY).unwrap())
    );
    w.close();
}
