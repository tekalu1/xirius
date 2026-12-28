//! The remote control screens (UI-391): with no other PC, what everybody sees; with one, the
//! keys, the paste, the cards and what a screen reader is told.

use super::bar::{Button, Card, Spot};
use super::home::Part;
use super::stage::{self, LAPTOP, STUDIO, Stage};
use crate::home::{Button as HomeButton, Focus};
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

/// The start screen with this PC's songs, and the studio PC registered when `on`.
fn start(on: bool) -> (crate::shot::TestFolder, Studio, Geometry) {
    let folder = crate::shot::TestFolder::lent("xirius-startup-shots-");
    let mut s = Studio::new(Song::empty());
    let g = geometry(&s);
    crate::startup_shots::home(&mut s, &g, crate::startup_shots::RIG, true);
    if on {
        let mut st = Stage::default();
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
    let mut st = Stage::default();
    st.hosts.push(stage::sample_peer(0, STUDIO, Some(0)));
    st.linked(stage::sample_id(0), LinkState::Ready);
    s.remote_view.stage = Some(st);
    let _ = s.remote_tick();
    (s, g)
}

/// With no other PC: the start screen has 「ほかの PC を追加…」 over 設定 and nothing more (no
/// switch, no card, every button and row this PC's), the settings the section with the switches
/// off, and the top bar is as without other PCs.
#[test]
fn with_no_other_pc_only_the_way_to_add_one_and_the_switches_show() {
    let (_folder, mut s, g) = start(false);
    let l = s.home_layout(&g).unwrap();
    assert!(l.remote.pcs.is_empty() && l.remote.message.is_empty() && l.remote.card.is_none());
    assert_eq!(l.remote.tray, crate::studio::Rect::default());
    let (add, dawproject, settings) = (
        l.remote.add,
        l.button(HomeButton::Dawproject),
        l.button(HomeButton::Settings),
    );
    assert!(dawproject.bottom() < add.y && add.bottom() < settings.y);
    assert!(l.offs.iter().all(Option::is_none));
    assert!(!l.rows.is_empty() && l.search.is_some());
    assert!(!s.remote_tick());
    assert_eq!(s.remote_hit(&g, 10.0, 10.0), None);
    assert!(!s.remote_bar_key("enter"));
    let told: Vec<_> = crate::a11y::marks(&s, &g)
        .into_iter()
        .map(|m| m.key)
        .filter(|key| key.starts_with("remote"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    s.open_settings(Section::General);
    let scene = s.settings_scene(&g);
    assert!(scene.has_text(super::settings::HEADING));
    assert!(scene.has_text(super::settings::ALLOW));
    assert!(scene.has_text(super::settings::LOGIN));
    assert!(!scene.has_text(super::settings::CODE));
    assert!(!scene.has_text(super::settings::ALLOWED));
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

/// The code shown is said 「使用済み」 once a PC registered with it, and 「期限切れ」 once its time
/// ran out: either way it is gone, and a new one is made with 「作成」.
#[test]
fn a_code_used_is_told_apart_from_one_run_out() {
    use super::CodeEnd;
    use super::settings::{Act, EXPIRED, USED};
    let (_folder, mut s, g) = start(true);
    stage(&mut s).accepting = true;
    s.open_settings(Section::General);
    let section = |s: &Studio| super::settings::Section::of(s, std::time::Instant::now());
    s.remote_settings_do(Act::MakeCode);
    assert!(section(&s).code.is_some());
    assert_eq!(section(&s).ended, None);
    // A PC registers with it: the host takes the code off as it does.
    stage(&mut s).code = None;
    stage(&mut s)
        .new_devices
        .push(stage::sample_peer(1, LAPTOP, None));
    assert!(s.remote_tick());
    assert!(section(&s).code.is_none());
    assert_eq!(section(&s).ended, Some(CodeEnd::Used));
    let scene = s.settings_scene(&g);
    assert!(scene.has_text(USED) && !scene.has_text(EXPIRED));
    // Another one, whose time runs out.
    s.remote_settings_do(Act::MakeCode);
    assert_eq!(section(&s).ended, None);
    stage(&mut s).code.as_mut().unwrap().1 = std::time::Duration::ZERO;
    assert!(s.remote_tick());
    assert!(section(&s).code.is_none());
    assert_eq!(section(&s).ended, Some(CodeEnd::Expired));
    let scene = s.settings_scene(&g);
    assert!(scene.has_text(EXPIRED) && !scene.has_text(USED));
}

/// A code the host did not take says whether it was wrong, ran out or was used.
#[test]
fn a_code_not_taken_says_whether_it_was_wrong_ran_out_or_used() {
    use super::home::{NOT_SAVED, OLD, USED, WRONG, why};
    use crate::remote::RemoteError::Pair;
    use xirius_remote::PairError;
    assert_eq!(why(&Pair(PairError::Wrong)), (WRONG, true));
    assert_eq!(why(&Pair(PairError::Expired)), (OLD, true));
    assert_eq!(why(&Pair(PairError::Used)), (USED, true));
    assert_eq!(why(&Pair(PairError::NotSaved)), (NOT_SAVED, false));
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

/// A request from outside while a code is being typed in the card (PRJ-031): a change is
/// refused, a look is answered, and the code typed, the letters not yet made too, stays.
#[test]
fn a_request_from_outside_keeps_a_code_half_typed_in_the_card() {
    let (_folder, mut s, _g) = start(true);
    s.remote_home_press(Part::Add);
    assert_eq!(s.ime_target(), Some(ImeTarget::Remote));
    s.ime_replace(None, "xirius-pair:1:AB", false);
    s.ime_replace(None, "CD", true);
    let before = s.ime_field().cloned().unwrap();
    assert_eq!(before.marked, "CD");
    s.bind_window_io();
    crate::review_io_tests::held(&mut s);
    assert_eq!(s.ime_field().cloned().unwrap(), before);
    s.remote_view.add = None;
    assert!(!s.human_interaction_active());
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
    stage(&mut s).operator = Some(stage::operator(1, LAPTOP));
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

/// What a press on a card must leave as it was under it: the song, what is chosen in it, the
/// settings, the palette, a menu and the start screen.
fn under(s: &mut Studio) -> String {
    let chosen = s.song.run("select.get", serde_json::json!({}));
    format!(
        "{} {chosen:?} {:?} {} {} {} {}",
        s.project().content_hash(),
        s.settings.as_ref().map(|v| v.section),
        s.palette.is_some(),
        s.popup.is_some(),
        s.home.is_some(),
        s.recovery.is_some(),
    )
}

/// The middle of a card's button.
fn button_middle(s: &Studio, g: &Geometry, b: Button) -> (f32, f32) {
    s.center_of(g, Hit::Remote(Spot::Button(b))).unwrap()
}

/// This PC operated from another one, as the window has it: the card covers the screen and the
/// screen takes no edit (`input_blocked`).
fn operated(s: &mut Studio) {
    stage(s).operator = Some(stage::operator(1, LAPTOP));
    s.remote.in_use = true;
    assert!(s.input_blocked());
    assert!(matches!(
        s.remote_card(),
        Some(Card::Using { host: true, .. })
    ));
}

/// A click on 「ここで操作する」, from the window's own entry (the order the screen hands a
/// press on), takes the song back over the settings, the song and the start screen, and
/// nothing under the card changes.
#[test]
fn a_click_on_the_hosts_card_takes_the_song_back_over_whatever_is_open() {
    let failed: Vec<_> = ["settings", "song", "start"]
        .into_iter()
        .filter(|case| std::panic::catch_unwind(|| click_takes_back(case)).is_err())
        .collect();
    assert!(failed.is_empty(), "not taken back over: {failed:?}");
}

fn click_takes_back(case: &str) {
    {
        let (_folder, mut s, g) = if case == "start" {
            let (folder, s, g) = start(true);
            (Some(folder), s, g)
        } else {
            let (s, g) = editing();
            (None, s, g)
        };
        if case == "settings" {
            s.open_settings(Section::General);
        }
        operated(&mut s);
        let before = under(&mut s);
        let (x, y) = button_middle(&s, &g, Button::TakeBack);
        let out = s.screen_press(&g, x, y, 1, Default::default(), None);
        assert!(out.notify, "{case}: the window shows the change");
        assert!(
            stage(&mut s).asked.contains(&"take back".to_string()),
            "{case}: the card's button was pressed"
        );
        assert!(s.remote_card().is_none(), "{case}");
        s.remote.in_use = false;
        assert_eq!(
            under(&mut s),
            before,
            "{case}: nothing under the card changed"
        );
    }
}

/// A song opened while another PC operates this one: its audio clips get their waves on this
/// screen too, and the picture of the song is painted again for them.
#[test]
fn an_audio_clip_opened_while_operated_gets_its_wave_on_this_screen_too() {
    use crate::roll::layer::Key;
    use crate::wave::{self, Look};
    let folder = crate::shot::TestFolder::new("xirius-operated-wave-");
    let wav = folder.path().join("take.wav");
    xirius_session::export::write_wav(&wav, &[0.5; 4_800], &[0.5; 4_800], 48_000, 16).unwrap();
    let mut song = Song::empty();
    song.save_as(&folder.path().join("song")).unwrap();
    let track = song
        .run("track.add.audio", serde_json::json!({"name": "pad"}))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    song.run(
        "clip.import",
        serde_json::json!({"file": wav, "track": track}),
    )
    .unwrap();
    let mut s = Studio::new(song);
    let g = geometry(&s);
    s.resized(&g);
    let mut st = Stage::default();
    st.hosts.push(stage::sample_peer(0, STUDIO, Some(0)));
    s.remote_view.stage = Some(st);
    operated(&mut s);
    let project = s.project();
    let file = project
        .tracks
        .values()
        .flat_map(|t| &t.clips)
        .find_map(|c| match &c.body {
            xirius_core::model::ClipBody::Audio { file, .. } => Some(file.clone()),
            _ => None,
        })
        .unwrap();
    let path = wave::source(s.song().dir().as_deref(), &file).unwrap();
    let store = s.song().peak_store();
    let drawn = Key::of(&s, &project, g);
    // As the picture of the song paints the clip: hatched, its peaks asked for.
    {
        let _cache = crate::opening::PaintScope::enter(s.paints_from_caches());
        assert!(matches!(wave::look(&path, &store), Look::Making));
    }
    xirius_session::peaks::wait();
    assert!(wave::poll(), "the peaks came");
    assert!(Key::of(&s, &project, g) != drawn, "painted again for them");
    let _cache = crate::opening::PaintScope::enter(s.paints_from_caches());
    assert!(matches!(wave::look(&path, &store), Look::Ready(_)));
}

/// A click on the card's veil, away from its buttons, does nothing under it.
#[test]
fn a_click_beside_the_hosts_card_reaches_nothing_under_it() {
    let (mut s, g) = editing();
    operated(&mut s);
    let before = under(&mut s);
    for (x, y) in [
        (40.0, 40.0),
        (g.size.0 / 2.0, g.size.1 - 40.0),
        (5.0, -20.0),
    ] {
        s.screen_press(&g, x, y, 1, Default::default(), None);
        s.screen_press(&g, x, y, 2, Default::default(), None);
    }
    assert!(stage(&mut s).asked.is_empty());
    assert!(s.remote_card().is_some());
    assert_eq!(under(&mut s), before);
}

/// The card after a crash (下書きから復元しました) is up when another PC takes the song: the
/// remote card is drawn over it and takes the click; once the song is back here, the card
/// under it is answered as before.
#[test]
fn the_hosts_card_is_over_the_card_after_a_crash_and_both_are_answered() {
    let (mut s, g) = editing();
    s.recovery = Some(crate::recovery_card::Card {
        steps: 3,
        last: None,
        at_ms: 0,
        draft: false,
        hover: None,
    });
    operated(&mut s);
    let (x, y) = button_middle(&s, &g, Button::TakeBack);
    s.screen_press(&g, x, y, 1, Default::default(), None);
    assert!(stage(&mut s).asked.contains(&"take back".to_string()));
    assert!(
        s.recovery.is_some(),
        "the card under it waits for its answer"
    );
    s.remote.in_use = false;
    let cont = s.recovery.as_ref().unwrap().layout(g.size).cells[0].rect;
    s.screen_press(
        &g,
        cont.x + cont.w / 2.0,
        cont.y + cont.h / 2.0,
        1,
        Default::default(),
        None,
    );
    assert!(s.recovery.is_none(), "「続ける」 answered it");
}

/// The near side's card (the link lost) takes a click over the settings too; the top bar stays
/// the near side's.
#[test]
fn a_click_on_the_near_sides_card_is_taken_over_the_settings() {
    let (mut s, g) = editing();
    let id = stage::sample_id(0);
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    s.remote_view.lost_since = Some(std::time::Instant::now() - super::GIVE_UP);
    s.open_settings(Section::General);
    assert!(matches!(
        s.remote_card(),
        Some(Card::Lost { retry: true, .. })
    ));
    let before = under(&mut s);
    let (x, y) = button_middle(&s, &g, Button::Cut);
    s.screen_press(&g, x, y, 1, Default::default(), None);
    assert!(stage(&mut s).asked.contains(&"disconnect".to_string()));
    assert_eq!(under(&mut s), before);
}

/// What the AI is told while this PC waits for the host's song, and while it asks whether to
/// save: why it waits, not 「保存中です」.
#[test]
fn the_ai_is_told_why_it_waits_for_the_hosts_song_or_a_question() {
    let ask = |s: &mut Studio, name: &str| {
        let (job, answer) = xirius_mcp::Job::new(
            name,
            serde_json::Map::new(),
            xirius_core::session::RunOptions::human(),
        );
        s.ai_job(job);
        answer.try_recv().expect("answered at once")
    };
    let (mut s, _g) = editing();
    stage(&mut s).opening = Some(super::Opening::Asked);
    assert!(s.remote_opening_holds());
    for name in ["track.list", "track.add.audio"] {
        let refused = ask(&mut s, name).expect_err(name);
        assert_eq!(refused.message, crate::opening::TITLE, "{name}");
    }
    let (mut s, _g) = editing();
    s.ask_save(crate::unsaved::After::Close, false, Default::default());
    assert!(s.unsaved.is_some());
    for name in ["track.list", "track.add.audio"] {
        let refused = ask(&mut s, name).expect_err(name);
        assert_eq!(refused.message, crate::ai::ASKING_SAVE, "{name}");
    }
}

/// Two PCs of one name: the one operating this PC is told by its id, so only it is 「接続中」. A
/// side that gives no id falls back to the name.
#[test]
fn of_two_pcs_with_one_name_only_the_one_connected_is_marked() {
    let one = stage::sample_peer(1, LAPTOP, Some(0));
    let two = stage::sample_peer(2, LAPTOP, Some(0));
    let by_id = stage::operator(2, LAPTOP);
    assert!(!by_id.is(&one) && by_id.is(&two));
    let by_name = super::Operator {
        id: None,
        name: LAPTOP.into(),
    };
    assert!(by_name.is(&one) && by_name.is(&two));

    let (_folder, mut s, _g) = start(true);
    stage(&mut s).devices = vec![one, two];
    stage(&mut s).operator = Some(by_id);
    let section = super::settings::Section::of(&s, std::time::Instant::now());
    let live: Vec<_> = section
        .peers
        .iter()
        .map(|p| (p.live, p.when == super::settings::LIVE))
        .collect();
    assert_eq!(live, [(false, false), (true, true)]);
}

/// The update's own comparison of versions: a release is later than its pre-releases.
#[test]
fn which_side_is_older_is_the_updates_comparison() {
    use super::Phase;
    let hello = |app: &str| xirius_remote::Hello {
        protocol: 1,
        format: 1,
        app: app.into(),
    };
    let of = |host: &str, local: &str| {
        Phase::of(&LinkState::Version {
            host: hello(host),
            local: hello(local),
        })
    };
    assert_eq!(of("1.1.0", "1.1.0-beta.60"), Phase::OlderHere);
    assert_eq!(of("1.1.0-beta.60", "1.1.0"), Phase::OlderThere);
    assert_eq!(of("1.10.0", "1.9.3"), Phase::OlderHere);
    assert_eq!(of("1.2.0", "1.10.0"), Phase::OlderThere);
}

/// The host's song has changes not saved: the card 「変更を保存しますか」 shows here, says
/// which PC's song it is, and the answer goes to the host. It goes with a lost link.
#[test]
fn the_hosts_unsaved_song_is_asked_here() {
    use crate::remote::Question;
    use crate::unsaved::{After, Choice};
    let (mut s, _g) = editing();
    stage(&mut s).question = Some(Question::Unsaved {
        name: "夜の散歩".into(),
        new_song: false,
    });
    assert!(s.remote_tick());
    let ask = s.save_question().expect("the card shows");
    assert!(matches!(&ask.after, After::Remote { pc } if pc == STUDIO));
    let lines = crate::unsaved::save_lines(ask, |name, _| name.into());
    assert_eq!(
        lines[0],
        format!("{STUDIO}{}", crate::unsaved::FAR_SONG_TAIL)
    );
    // Asked once: another frame does not ask again.
    assert!(!s.remote_tick());
    s.answer_save(Choice::Discard);
    assert!(s.unsaved.is_none());
    assert_eq!(
        stage(&mut s).asked.last().map(String::as_str),
        Some("answer Discard")
    );
    assert!(!s.remote_tick());
    assert!(s.unsaved.is_none());

    // Asked again, then the link is lost: the card goes, and nothing is answered.
    stage(&mut s).question = Some(Question::Unsaved {
        name: "夜の散歩".into(),
        new_song: true,
    });
    let _ = s.remote_tick();
    assert!(s.save_question().is_some());
    let id = stage::sample_id(0);
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    assert!(s.unsaved.is_none());
    assert_eq!(
        stage(&mut s).asked.last().map(String::as_str),
        Some("answer Discard")
    );
}

/// A song asked of the host: the screen takes nothing until it shows, the card 「曲を開いて
/// います」 comes after its wait, and what arrives after the song stops nothing.
#[test]
fn a_song_of_the_host_holds_the_screen_until_it_shows() {
    use crate::remote::Opening;
    let (mut s, _g) = editing();
    s.remote_asked_open("朝のスケッチ".into());
    stage(&mut s).opening = Some(Opening::Asked);
    assert!(s.remote_tick());
    assert!(s.input_blocked());
    let since = s
        .remote_view
        .far_open
        .as_ref()
        .and_then(|f| f.since)
        .unwrap();
    assert_eq!(
        s.remote_opening_card(since),
        None,
        "it waits as this PC's own"
    );
    let later = since + crate::wait::OVERLAY_AFTER;
    assert_eq!(
        s.remote_opening_card(later),
        Some(("朝のスケッチ".into(), format!("{STUDIO} で読み込み")))
    );
    stage(&mut s).opening = Some(Opening::Song {
        received: 512 * 1024,
        total: 2 * 1024 * 1024,
    });
    let (_, detail) = s.remote_opening_card(later).unwrap();
    assert!(detail.starts_with("受け取り "), "{detail}");
    // The song shows: its plug-ins' states still arrive, and the song can be edited.
    stage(&mut s).opening = Some(Opening::Extras {
        received: 0,
        total: 10,
    });
    let _ = s.remote_tick();
    assert!(!s.input_blocked());
    assert!(!s.opening_key("a"));
    assert!(s.remote_view.far_open.is_none());

    // A link lost meanwhile does not hold the screen.
    s.remote_asked_open("朝のスケッチ".into());
    stage(&mut s).opening = Some(Opening::Asked);
    let _ = s.remote_tick();
    assert!(s.input_blocked());
    stage(&mut s).linked(stage::sample_id(0), LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    assert!(!s.remote_opening_holds());
}

/// On the start screen with another PC chosen: a song opened there takes the start screen's
/// place once it shows.
#[test]
fn a_song_opened_from_the_start_screen_takes_its_place() {
    use crate::remote::Opening;
    let (_folder, mut s, _g) = start(true);
    let id = stage::sample_id(0);
    s.remote_choose(Some(id));
    stage(&mut s).linked(id, LinkState::Ready);
    s.remote_asked_open(stage::sample_songs()[1].name.clone());
    stage(&mut s).opening = Some(Opening::Asked);
    let _ = s.remote_tick();
    assert!(
        s.home.is_some(),
        "the start screen stays while the song comes"
    );
    stage(&mut s).opening = None;
    stage(&mut s).came += 1;
    assert!(s.remote_tick());
    assert!(s.home.is_none());
}

/// Remote control on but not started: said once, and again only when the reason changes.
#[test]
fn a_remote_control_that_could_not_start_is_told_once() {
    let mut s = Studio::sample();
    s.remote_view.stage = Some(Stage {
        failure: Some("ポートを開けません".into()),
        ..Stage::default()
    });
    assert!(s.remote_tick());
    let toast = s.toast.take().expect("told");
    assert!(toast.alert);
    assert_eq!(
        toast.text,
        format!("{}ポートを開けません", super::FAILED_TO_START)
    );
    assert!(!s.remote_tick());
    assert!(s.toast.is_none(), "once");
    stage(&mut s).failure = Some("フォルダーを使えません".into());
    assert!(s.remote_tick());
    assert!(s.toast.is_some());
}

/// A host that cannot be asked for a link is said, by name.
#[test]
fn a_link_refused_at_once_is_said() {
    let (_folder, mut s, _g) = start(true);
    stage(&mut s).refuse = true;
    s.remote_choose(Some(stage::sample_id(0)));
    let toast = s.toast.as_ref().expect("told");
    assert!(toast.alert);
    assert!(
        toast
            .text
            .starts_with(&format!("{STUDIO}{}", super::CANNOT_CONNECT)),
        "{}",
        toast.text
    );
}

/// On the start screen, a link lost by itself is 「つなぎ中」 while it is asked for again, and why
/// once that attempt failed; the attempts after it change nothing until the link is back. The
/// mark on the switch follows, and the buttons are pressed where they are drawn.
#[test]
fn a_link_lost_on_the_start_screen_says_why_once_an_attempt_failed() {
    use super::home::{Part, Shown, pc_icon};
    let (_folder, mut s, g) = start(true);
    let id = stage::sample_id(0);
    let part = |s: &Studio, p| s.home_rect(&g, crate::home::Spot::Remote(p));
    let r = part(&s, Part::Pc(Some(id))).unwrap();
    s.screen_press(&g, r.x + 8.0, r.y + 8.0, 1, Default::default(), None);
    stage(&mut s).linked(id, LinkState::Ready);
    let _ = s.remote_tick();
    let _ = s.home_tick();
    assert_eq!(Shown::of(&s).dead(), None);
    let mut icons = Vec::new();
    for attempt in 0..4 {
        stage(&mut s).linked(id, LinkState::Reconnecting { attempt });
        let _ = s.remote_tick();
        let _ = s.home_tick();
        icons.push(pc_icon(Shown::of(&s).dead()));
        assert_eq!(part(&s, Part::Retry).is_some(), attempt > 0, "{attempt}");
        assert_eq!(part(&s, Part::Drop).is_some(), attempt > 0, "{attempt}");
        let home = s.home.as_ref().unwrap();
        assert_eq!(home.placeholder(), attempt == 0, "{attempt}");
    }
    assert_eq!(icons, ["spinner", "unlink", "unlink", "unlink"]);
    let r = part(&s, Part::Retry).unwrap();
    s.screen_press(&g, r.x + 8.0, r.y + 8.0, 1, Default::default(), None);
    let _ = s.home_tick();
    assert_eq!(Shown::of(&s).dead(), Some(super::Phase::Connecting));
    assert!(s.home.as_ref().unwrap().placeholder());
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
    let card = s.remote_card().expect("the card");
    assert!(matches!(card, Card::Lost { retry: true, .. }));
    assert_eq!(card.title_text(), format!("{STUDIO} につながりません"));
    // The host's song has the changes, saved or in its draft: where they are is not said.
    assert_eq!(card.body(), "変更は、相手の PC に残っています");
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

/// 「ここで操作する」 on the card of a song the host took back long ago: the screen is covered at
/// once (only the veil for the first second, so a link made at once flashes no card), then
/// 「つなぎ直しています」 counted from the press; that attempt failing says 「つながりません」 at
/// once, not after the half minute a lost link is tried for. 「もう一度」 does the same.
#[test]
fn a_press_on_take_covers_the_song_at_once_and_counts_from_the_press() {
    use std::time::{Duration, Instant};
    let (mut s, g) = editing();
    let id = stage::sample_id(0);
    stage(&mut s).linked(
        id,
        LinkState::Offline(crate::remote::OfflineReason::TakenBack),
    );
    let _ = s.remote_tick();
    s.remote_view.lost_since = Some(Instant::now() - super::GIVE_UP * 2);
    assert!(matches!(
        s.remote_card(),
        Some(Card::Using { host: false, .. })
    ));
    let (x, y) = button_middle(&s, &g, Button::Take);
    s.screen_press(&g, x, y, 1, Default::default(), None);
    assert_eq!(
        stage(&mut s).link.as_ref().unwrap().state,
        LinkState::Connecting
    );
    assert!(s.remote_tick(), "the screen changed");
    let since = s.remote_view.lost_since.expect("counted");
    assert!(
        since.elapsed() < super::CARD_AFTER,
        "counted from the press"
    );
    // The first second: the veil alone, and the song takes nothing.
    let card = s.remote_card().expect("covered at once");
    assert_eq!(card, Card::Veil);
    assert!(card.buttons().is_empty());
    assert!(s.remote_card_holds());
    assert_eq!(
        s.remote_card_at(&g, 40.0, g.size.1 - 40.0),
        Some(Spot::Away)
    );
    assert!(s.remote_bar_key("delete"), "the keys are taken");
    // After it: 「つなぎ直しています」, counted from the press.
    s.remote_view.lost_since = Some(Instant::now() - Duration::from_secs(2));
    let card = s.remote_card().expect("the card");
    assert!(matches!(card, Card::Again { secs: 2, .. }), "{card:?}");
    assert_eq!(card.title_text(), format!("{STUDIO} につなぎ直しています"));
    // The attempt failed: 「つながりません」 at once, though the link goes on trying.
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    assert!(matches!(
        s.remote_card(),
        Some(Card::Lost { retry: true, .. })
    ));
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert_eq!(tag.icon(), "unlink");
    // 「もう一度」: the same again.
    let (x, y) = button_middle(&s, &g, Button::Again);
    s.screen_press(&g, x, y, 1, Default::default(), None);
    let _ = s.remote_tick();
    assert_eq!(s.remote_card(), Some(Card::Veil));
    // Back: the card goes, and it is said.
    stage(&mut s).linked(id, LinkState::Ready);
    let _ = s.remote_tick();
    assert!(s.remote_card().is_none());
    assert!(
        s.toast
            .as_ref()
            .is_some_and(|t| t.done && t.text.contains(STUDIO))
    );
    // Lost later by itself: a second of nothing, and the half minute of trying, as before.
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    assert!(
        s.remote_card().is_none(),
        "a short loss only turns the mark"
    );
    s.remote_view.lost_since = Some(Instant::now() - super::CARD_AFTER);
    assert!(matches!(s.remote_card(), Some(Card::Again { .. })));
}

/// 「つながりません」 with edits not answered when the link was cut (the history's moves too):
/// how many may not have reached the host, in place of where the changes are; none, as before.
/// Two figures and three still fit the card's width, as it is.
#[test]
fn a_lost_card_says_how_many_edits_may_not_have_reached_the_host() {
    let (mut s, g) = editing();
    let id = stage::sample_id(0);
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    s.remote_view.lost_since = Some(std::time::Instant::now() - super::GIVE_UP);
    let card = s.remote_card().expect("the card");
    assert_eq!(card.body(), "変更は、相手の PC に残っています");
    for (n, said) in [
        (1, "最後の変更 1 件は届いていないかもしれません"),
        (12, "最後の変更 12 件は届いていないかもしれません"),
        (999, "最後の変更 999 件は届いていないかもしれません"),
    ] {
        stage(&mut s).unsent = n;
        let card = s.remote_card().expect("the card");
        assert!(matches!(card, Card::Lost { retry: true, .. }));
        assert_eq!(card.body(), said);
        // The body's room on the card: its width less the padding each side.
        let room = super::bar::card_rects(&g, &card).0.w - 32.0;
        let w = crate::browser::text_width(&card.body(), xirius_design::FontSize::Body);
        assert!(w <= room, "{said}: {w} of {room}");
    }
}

/// The link up and the host saying nothing for some seconds (ARC-065): 「〈名前〉 から応答があり
/// ません」 at once, counted from its last word, with 「切断」; the link then found lost goes on
/// counting from there to 「つなぎ直しています」; a host that answers again is said to be there.
#[test]
fn a_host_that_does_not_answer_is_said_at_once_and_counted_from_its_last_word() {
    let (mut s, g) = editing();
    let id = stage::sample_id(0);
    let last = std::time::Instant::now() - std::time::Duration::from_secs(6);
    stage(&mut s).link.as_mut().unwrap().silent_since = Some(last);
    assert!(s.remote_tick());
    assert_eq!(s.remote_view.lost_since, Some(last));
    let card = s.remote_card().expect("said at once");
    assert!(matches!(card, Card::Silent { secs: 6, .. }), "{card:?}");
    assert_eq!(card.title_text(), format!("{STUDIO} から応答がありません"));
    assert_eq!(card.body(), "応答があるまで編集できません");
    assert_eq!(card.buttons(), vec![super::bar::Button::Cut]);
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert_eq!(tag.icon(), "spinner");
    // Found lost: trying again, still counted from the last word.
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    let _ = s.remote_tick();
    assert_eq!(s.remote_view.lost_since, Some(last));
    assert!(matches!(s.remote_card(), Some(Card::Again { secs: 6, .. })));
    // It answers again: the card goes, and it is said.
    stage(&mut s).linked(id, LinkState::Ready);
    let _ = s.remote_tick();
    assert!(s.remote_card().is_none());
    assert!(
        s.toast
            .as_ref()
            .is_some_and(|t| t.done && t.text.contains(STUDIO))
    );
}

/// The menu says the round trip the link measured (here a link of 100 ms each way), above
/// 「切断」; a link that has none, or is not ready, says nothing of it. The row takes no press.
#[test]
fn the_menu_says_the_round_trip_the_link_measured() {
    use crate::remote::wire::Wire;
    let (mut s, g) = editing();
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert_eq!(tag.latency(), None);
    let spots: Vec<Spot> = super::bar::menu(&tag).1.iter().map(|(s, _)| *s).collect();
    assert_eq!(spots, vec![Spot::MenuCut], "no measure, no row");
    let (near, _host) = crate::remote::wire::pair(std::time::Duration::from_millis(100));
    stage(&mut s).link.as_mut().unwrap().rtt = near.rtt();
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert_eq!(tag.latency().as_deref(), Some("200 ms"));
    let spots: Vec<Spot> = super::bar::menu(&tag).1.iter().map(|(s, _)| *s).collect();
    assert_eq!(spots, vec![Spot::MenuLatency, Spot::MenuCut]);
    s.remote_bar_press(&g, Spot::Tag);
    assert!(s.remote_view.menu);
    let row = s.remote_rect(&g, Spot::MenuLatency).unwrap();
    let (x, y) = (row.x + row.w / 2.0, row.y + row.h / 2.0);
    assert_eq!(s.remote_hit(&g, x, y), Some(Hit::Remote(Spot::MenuLatency)));
    s.remote_bar_press(&g, Spot::MenuLatency);
    assert!(s.remote_view.menu, "the row only says");
    assert!(stage(&mut s).link.is_some());
    let marks = crate::a11y::marks(&s, &g);
    let menu = marks.iter().find(|m| m.key == "remote-menu").unwrap();
    let row = menu
        .children
        .iter()
        .find(|m| m.key == "remote-menu-latency")
        .unwrap();
    assert_eq!(row.node.value(), Some("200 ms"));
    // Under a millisecond is still measured.
    stage(&mut s).link.as_mut().unwrap().rtt = Some(std::time::Duration::from_micros(300));
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert_eq!(tag.latency().as_deref(), Some("1 ms"));
    // Not ready: nothing said.
    let id = stage::sample_id(0);
    stage(&mut s).linked(id, LinkState::Reconnecting { attempt: 1 });
    stage(&mut s).link.as_mut().unwrap().rtt = Some(std::time::Duration::from_millis(40));
    let tag = super::bar::tag(&s, &s.bar_layout(g.size.0)).unwrap();
    assert_eq!(tag.latency(), None);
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
