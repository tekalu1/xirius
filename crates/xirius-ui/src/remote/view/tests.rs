//! The remote control screens (UI-391): off, nothing changes; on, the keys, the paste, the cards
//! and what a screen reader is told.

use super::bar::{Button, Card, Spot};
use super::home::Part;
use super::stage::{self, LAPTOP, STUDIO, Stage};
use crate::home::{Focus, HomeLayout};
use crate::interaction::ImeTarget;
use crate::remote::LinkState;
use crate::settings::Section;
use crate::song::Song;
use crate::studio::{Geometry, Hit, Studio};

fn geometry(s: &Studio) -> Geometry {
    s.geometry(
        1280.0,
        800.0 - xirius_design::Layout::TOP_BAR_H - xirius_design::Layout::BOTTOM_BAR_H,
    )
}

/// The start screen with this PC's songs; remote control on with the studio PC when `on`.
fn start(on: bool) -> (crate::shot::TestFolder, Studio, Geometry) {
    let folder = crate::shot::TestFolder::lent("xirius-startup-shots-");
    let mut s = Studio::new(Song::empty());
    let g = geometry(&s);
    crate::startup_shots::home(&mut s, &g, crate::startup_shots::RIG, true);
    if on {
        let mut st = Stage::on();
        st.hosts.push(stage::sample_peer(0, STUDIO, Some(0)));
        st.songs = stage::sample_songs();
        s.remote_view.stage = Some(st);
        s.home_tick();
    }
    (folder, s, g)
}

fn stage(s: &mut Studio) -> &mut Stage {
    s.remote_view.stage.as_mut().unwrap()
}

/// A song of the studio PC being edited here.
fn editing() -> (Studio, Geometry) {
    let mut s = Studio::sample();
    let g = geometry(&s);
    s.resized(&g);
    let mut st = Stage::on();
    st.hosts.push(stage::sample_peer(0, STUDIO, Some(0)));
    st.linked(stage::sample_id(0), LinkState::Ready);
    s.remote_view.stage = Some(st);
    let _ = s.remote_tick();
    (s, g)
}

/// Off (the default): the start screen, the settings and the top bar are the ones without
/// remote control, and nothing of it takes a press or a key.
#[test]
fn off_nothing_is_added_and_nothing_is_taken() {
    let (_folder, mut s, g) = start(false);
    assert!(!s.remote_shown());
    let l = s.home_layout(&g).unwrap();
    assert!(l.remote.is_none() && l.shown.is_none());
    let plain = HomeLayout::of(s.home.as_ref().unwrap(), &g, !s.has_audio_device());
    assert_eq!(l.buttons, plain.buttons);
    assert_eq!(l.rows, plain.rows);
    assert_eq!(l.search, plain.search);
    assert!(l.offs.iter().all(Option::is_none));
    assert!(!s.remote_tick());
    assert_eq!(s.remote_hit(&g, 10.0, 10.0), None);
    assert!(!s.remote_bar_key("enter"));
    assert!(
        crate::a11y::marks(&s, &g)
            .iter()
            .all(|m| !m.key.starts_with("remote"))
    );
    s.open_settings(Section::General);
    let scene = s.settings_scene(&g);
    assert!(!scene.has_text(super::settings::HEADING));
    assert!(!scene.has_text(super::settings::LOGIN));
    let (mut song, g) = editing();
    song.remote_view.stage = None;
    let w = g.size.0;
    assert_eq!(
        song.bar_layout(w),
        crate::topbar::BarLayout::of_save(
            w,
            &song.project().name,
            song.tool_area() == crate::tools::Area::Arrange,
            song.draw_length_text().is_some(),
            song.save_mark() == crate::keep::SaveMark::Failed,
            &song.grid_text(),
        )
    );
}

/// A pasted code takes the field's place whole: its line breaks and spaces go, and a second
/// paste replaces the first.
#[test]
fn a_pasted_code_replaces_the_field_whole_without_its_line_breaks() {
    let (_folder, mut s, _g) = start(true);
    s.remote_home_press(Part::Add);
    assert_eq!(s.ime_target(), Some(ImeTarget::Remote));
    s.ime_replace(None, "abc", false);
    s.text_paste("xirius-pair:1:AB\r\nCD  EF\n");
    let card = s.remote_view.add.as_ref().unwrap();
    assert_eq!(card.code(), "xirius-pair:1:ABCDEF");
    s.text_paste("xirius-pair:1:ZZ");
    assert_eq!(
        s.remote_view.add.as_ref().unwrap().code(),
        "xirius-pair:1:ZZ"
    );
    // Typed spaces do not go in either.
    s.ime_replace(None, " Y", false);
    assert_eq!(
        s.remote_view.add.as_ref().unwrap().code(),
        "xirius-pair:1:ZZY"
    );
    // The code is not in a Debug.
    let shown = format!("{:?}", s.remote_view.add);
    assert!(!shown.contains("ZZY"), "{shown}");
}

/// The card's keys: Tab walks the field, 「やめる」 and 「追加」; Enter adds; Esc closes it.
#[test]
fn the_card_walks_with_tab_adds_with_enter_and_closes_with_escape() {
    let (_folder, mut s, g) = start(true);
    s.remote_home_press(Part::Add);
    assert!(s.home_key(&g, "tab", Default::default()));
    assert_eq!(s.remote_view.add.as_ref().unwrap().focus, 1);
    assert_eq!(s.ime_target(), None, "the field lets the keys go");
    s.home_key(&g, "tab", Default::default());
    s.home_key(&g, "tab", Default::default());
    assert_eq!(s.ime_target(), Some(ImeTarget::Remote));
    s.text_paste(stage::SAMPLE_CODE);
    s.home_key(&g, "enter", Default::default());
    assert!(s.remote_src().pairing());
    assert_eq!(stage(&mut s).asked, ["pair"]);
    s.home_key(&g, "escape", Default::default());
    assert!(s.remote_view.add.is_none());
}

/// Tab reaches the chosen PC first, then the buttons with 「ほかの PC を追加…」 before 設定; the
/// arrows choose another PC and keep the keys on the switch.
#[test]
fn tab_reaches_the_pcs_and_the_add_button_and_the_arrows_choose() {
    let (_folder, mut s, g) = start(true);
    let mut seen = Vec::new();
    for _ in 0..8 {
        s.home_key(&g, "tab", Default::default());
        seen.push(s.home.as_ref().unwrap().focus);
    }
    let at = |f: Focus| seen.iter().position(|x| *x == f);
    let pc = at(Focus::Remote(Part::Pc(None))).expect("this PC");
    let add = at(Focus::Remote(Part::Add)).expect("the add button");
    let settings = at(Focus::Button(crate::home::Button::Settings)).unwrap();
    assert!(add < settings && pc != add);
    while s.home.as_ref().unwrap().focus != Focus::Remote(Part::Pc(None)) {
        s.home_key(&g, "tab", Default::default());
    }
    s.home_key(&g, "right", Default::default());
    let home = s.home.as_ref().unwrap();
    assert_eq!(home.host, Some(stage::sample_id(0)));
    assert_eq!(
        home.focus,
        Focus::Remote(Part::Pc(Some(stage::sample_id(0))))
    );
    // Being reached: 開く and DAWproject cannot be pressed, and say why.
    let l = s.home_layout(&g).unwrap();
    assert_eq!(
        l.off(crate::home::Button::Open),
        Some(super::home::ONLY_HERE)
    );
    assert!(s.home_typing().is_none(), "nothing to search yet");
}

/// The host's card takes every press and key until 「ここで操作する」.
#[test]
fn the_hosts_card_takes_every_press_and_key() {
    let (mut s, g) = editing();
    stage(&mut s).operator = Some(LAPTOP.into());
    assert!(matches!(
        s.remote_card(),
        Some(Card::Using { host: true, .. })
    ));
    assert_eq!(s.hit(&g, 5.0, -20.0), Hit::Remote(Spot::Away));
    assert_eq!(s.hit(&g, 5.0, g.size.1 + 5.0), Hit::Remote(Spot::Away));
    assert!(s.remote_bar_key("a"));
    assert!(s.remote_bar_key("delete"));
    let (x, y) = s
        .center_of(&g, Hit::Remote(Spot::Button(Button::TakeBack)))
        .unwrap();
    assert_eq!(s.hit(&g, x, y), Hit::Remote(Spot::Button(Button::TakeBack)));
    assert!(s.press(&g, Hit::Remote(Spot::Button(Button::TakeBack))));
    assert!(s.remote_card().is_none());
    assert!(stage(&mut s).asked.contains(&"take back".to_string()));
}

/// A link lost: nothing for a second, then 「つなぎ直しています」, then the choice; another PC
/// taking the song asks too. The mark takes no press while the link is cut.
#[test]
fn a_lost_link_waits_a_second_then_says_so_and_then_asks() {
    let (mut s, g) = editing();
    let id = stage::sample_id(0);
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    assert!(
        s.remote_card().is_none(),
        "a short loss only turns the mark"
    );
    s.remote_view.lost_since = Some(std::time::Instant::now() - super::CARD_AFTER);
    assert!(matches!(s.remote_card(), Some(Card::Again { .. })));
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert!(tag.cut());
    s.remote_bar_press(&g, Spot::Tag);
    assert!(!s.remote_view.menu);
    s.remote_view.lost_since = Some(std::time::Instant::now() - super::GIVE_UP);
    assert!(matches!(
        s.remote_card(),
        Some(Card::Lost { retry: true, .. })
    ));
    // Enter presses 「もう一度」, which has the keys.
    assert!(s.remote_bar_key("enter"));
    assert_eq!(
        stage(&mut s).link.as_ref().unwrap().state,
        LinkState::Connecting
    );
    // Back: 「つながりました」.
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 2 });
    let _ = s.remote_tick();
    stage(&mut s).linked(id, LinkState::Ready);
    let _ = s.remote_tick();
    assert!(
        s.toast
            .as_ref()
            .is_some_and(|t| t.done && t.text.contains(STUDIO))
    );
}

/// A screen reader reads the mark as a button with a menu, and the card alone while it shows.
#[test]
fn a_screen_reader_reads_the_mark_and_the_card() {
    let (mut s, g) = editing();
    let marks = crate::a11y::marks(&s, &g);
    let tag = marks.iter().find(|m| m.key == "remote-tag").unwrap();
    assert_eq!(tag.node.label(), Some(STUDIO));
    assert!(crate::a11y::press(&mut s, &g, tag.press.unwrap()));
    assert!(s.remote_view.menu);
    let marks = crate::a11y::marks(&s, &g);
    assert!(marks.iter().any(|m| m.key == "remote-menu"));
    assert!(s.remote_bar_key("escape"));
    stage(&mut s).linked(
        stage::sample_id(0),
        LinkState::Offline(crate::remote::OfflineReason::Busy),
    );
    let _ = s.remote_tick();
    let marks = crate::a11y::marks(&s, &g);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].children.len(), 2, "切断 and ここで操作する");
}
