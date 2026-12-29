//! Asking a host to close a song it has open and taking the song from it (PRJ-036): who may
//! ask, what comes back, and that every way it can fail ends with a word the device can go on
//! from.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use iroh::EndpointAddr;
use serde_json::json;
use tokio::time::timeout;
use xirius_core::{
    Project, Registry, Session,
    session::{
        Leaving, Left, RunOptions, Source,
        holder::{Marks, Opened, Pc, PcId},
        keep_received,
    },
};
use xirius_remote::{
    CloseCode, CloseHandle, CloseLink, CloseState, Closed, Device, Hello, HostEvent, LinkState,
    Options, Without,
    frame::{FrameWriter, HANDSHAKE_LIMIT},
    net::REMOTE_ALPN,
};

use crate::{
    link::{WAIT, device, fast, guest_with, host_with, pair, point},
    update::raw,
};

const OPENING: &str = "9d0c5f0e6a7b4c1f8e2d3a4b5c6d7e8f";

async fn asked(host: &Device) -> CloseLink {
    match timeout(WAIT, host.host().next_event()).await.unwrap() {
        Some(HostEvent::Close(link)) => link,
        other => panic!("expected an ask to close a song, got {other:?}"),
    }
}

async fn nothing_asked(host: &Device) {
    assert!(
        timeout(Duration::from_millis(300), host.host().next_event())
            .await
            .is_err(),
        "the host was told something"
    );
}

async fn until(h: &CloseHandle, want: impl Fn(&CloseState) -> bool) -> CloseState {
    let mut rx = h.watch();
    timeout(WAIT, rx.wait_for(|s| want(s)))
        .await
        .unwrap_or_else(|_| panic!("the ask stayed {:?}", h.state()))
        .unwrap()
        .clone()
}

async fn end(h: &CloseHandle) -> CloseState {
    until(h, CloseState::is_last).await
}

fn pc(n: u32) -> Arc<Pc> {
    let id = PcId::parse(&format!("{n:06x}{n:06x}")).unwrap();
    Arc::new(Pc::new(id, format!("PC-{n}")))
}

fn add(s: &mut Session, name: &str) {
    s.run_value(
        "track.add.audio",
        json!({ "name": name }),
        &RunOptions::human(),
    )
    .unwrap();
}

/// A song with plug-ins whose states are long, `texts` of them, each a different one.
fn song(texts: usize) -> Project {
    let mut s = Session::from_project(Project::new("Night Walk"));
    for i in 0..texts {
        add(&mut s, &format!("t{i}"));
    }
    let tracks: Vec<_> = s
        .project()
        .tracks
        .values()
        .filter(|t| t.name != "Master")
        .map(|t| t.id)
        .collect();
    for id in &tracks {
        s.run_value(
            "plugin.add",
            json!({ "track": id.to_string(), "name": "Delay" }),
            &RunOptions::human(),
        )
        .unwrap();
    }
    let mut p = s.project().clone();
    for (i, id) in tracks.iter().enumerate() {
        let t = Arc::make_mut(p.tracks.get_mut(id).unwrap());
        t.inserts[0].state = Some(format!("{i:06}").repeat(100_000));
    }
    p
}

fn left(song: impl Into<Arc<Project>>) -> Left {
    Left {
        song: song.into(),
        draft: None,
        at_ms: 7,
        aside: None,
        base: Some("ee".repeat(32)),
    }
}

/// A device registered on a host, both on this machine.
struct Two {
    host: Device,
    guest: Device,
    _dirs: [tempfile::TempDir; 2],
}

async fn two(guest_options: Options) -> Two {
    let (h, host_store) = device();
    let (g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", guest_options).await;
    point(&guest, &host);
    pair(&guest, &host).await;
    Two {
        host,
        guest,
        _dirs: [h, g],
    }
}

/// The two PCs of the song's folders, before the service brought anything of what the first did.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() {
            copy(&e.path(), &to);
        } else if e.path().extension().is_none_or(|x| x != "lock") {
            std::fs::copy(e.path(), to).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_song_closed_on_the_host_goes_on_where_it_was_asked_for_with_what_was_not_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let (there, here) = (tmp.path().join("there"), tmp.path().join("here"));
    let mut s = Session::from_project(Project::new("Night Walk")).on_pc(pc(1));
    s.save_as(&there).unwrap();
    add(&mut s, "saved");
    s.save().unwrap();
    // The service brought this much, and nothing after.
    copy(&there, &here);
    add(&mut s, "not saved");
    let opening = s.opening().unwrap().to_string();

    let t = two(fast()).await;
    let h = t.guest.guest().close_song(t.host.id(), &opening);
    let link = asked(&t.host).await;
    assert_eq!(link.opening(), opening);
    assert_eq!(link.peer().name, "laptop");
    link.closing();
    until(&h, |s| *s == CloseState::Closing).await;
    let left = s.leave(Leaving::Asked).unwrap();
    link.hand(left.clone());
    let CloseState::Handed(handed) = end(&h).await else {
        panic!("{:?}", h.state());
    };
    assert_eq!(handed, left.into());

    // Kept first, so that giving up now loses nothing; then opened.
    keep_received(&here, pc(2).id, &opening, &handed.into()).unwrap();
    let mine = Session::open_as(&here, Arc::new(Registry::standard()), pc(2), None).unwrap();
    assert_eq!(mine.arrival().unwrap().source, Source::Received);
    assert!(mine.arrival().unwrap().whole);
    assert!(
        mine.project()
            .tracks
            .values()
            .any(|t| t.name == "not saved")
    );
    assert!(mine.is_dirty(), "not saved until a person does");
    let marks = Marks::read(&there).unwrap();
    assert_eq!(marks.of(pc(1).id).unwrap().state, Opened::Handed);
    t.host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_song_of_many_long_texts_arrives_as_it_was() {
    let t = two(fast()).await;
    let left = Left {
        aside: Some("v4-b83e55".into()),
        ..left(song(6))
    };
    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    asked(&t.host).await.hand(left.clone());
    assert_eq!(end(&h).await, CloseState::Handed(left.into()));
    t.host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_keeps_its_song_says_why_and_one_without_it_says_so() {
    let t = two(fast()).await;
    let ask = || t.guest.guest().close_song(t.host.id(), OPENING);

    let h = ask();
    asked(&t.host)
        .await
        .refuse("録音中のため、いまは閉じられません");
    assert_eq!(
        end(&h).await,
        CloseState::Refused {
            why: "録音中のため、いまは閉じられません".into()
        }
    );

    let h = ask();
    asked(&t.host).await.not_here();
    assert_eq!(end(&h).await, CloseState::Without(Without::NotHere));

    // One nobody answered.
    let h = ask();
    drop(asked(&t.host).await);
    assert_eq!(end(&h).await, CloseState::Without(Without::NotHere));
    t.host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_cut_or_silent_while_the_song_closes_ends_the_ask() {
    let quick = Options {
        handshake_timeout: Duration::from_millis(1500),
        ..fast()
    };
    let t = two(quick).await;

    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    let link = asked(&t.host).await;
    link.closing();
    until(&h, |s| *s == CloseState::Closing).await;

    // Said again, it is waited for longer than one silence.
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        link.closing();
        assert_eq!(h.state(), CloseState::Closing);
    }
    // Nothing more: given up.
    assert_eq!(end(&h).await, CloseState::Without(Without::Cut));
    timeout(WAIT, async {
        while !link.is_closed() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the host sees the device gone");
    // The host may hand the song over all the same: nobody is there, and nothing breaks.
    link.hand(left(song(1)));

    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    let link = asked(&t.host).await;
    until(&h, |s| *s == CloseState::Closing).await;
    t.host.close().await;
    assert_eq!(end(&h).await, CloseState::Without(Without::Cut));
    assert!(link.is_closed());
}

#[tokio::test(flavor = "multi_thread")]
async fn giving_up_ends_the_ask_at_once_and_the_host_sees_it() {
    let t = two(fast()).await;
    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    let link = asked(&t.host).await;
    h.stop();
    assert_eq!(end(&h).await, CloseState::Without(Without::Stopped));
    timeout(WAIT, async {
        while !link.is_closed() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    t.host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_registered_device_reaches_a_host_that_lets_devices_connect() {
    let t = two(fast()).await;
    // Never registered: refused before any stream.
    let (_s, stranger_store) = device();
    let stranger = guest_with(&stranger_store, "stranger", fast()).await;
    point(&stranger, &t.host);
    let streams = t.host.host().counts().streams;
    let h = stranger.guest().close_song(t.host.id(), OPENING);
    assert_eq!(end(&h).await, CloseState::Without(Without::NotRegistered));
    assert_eq!(t.host.host().counts().streams, streams);

    // Devices are not let in.
    t.host.host().set_accepting(false);
    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    assert_eq!(end(&h).await, CloseState::Without(Without::NotReached));
    t.host.host().set_accepting(true);

    // Revoked, while it asks and before.
    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    let link = asked(&t.host).await;
    until(&h, |s| *s == CloseState::Closing).await;
    assert!(t.host.host().revoke(&t.guest.id()).unwrap());
    assert_eq!(end(&h).await, CloseState::Without(Without::Cut));
    assert!(link.is_closed());
    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    assert_eq!(end(&h).await, CloseState::Without(Without::NotRegistered));
    nothing_asked(&t.host).await;

    // Gone: no longer than one attempt.
    let id = t.host.id();
    t.host.close().await;
    let begun = std::time::Instant::now();
    let h = t.guest.guest().close_song(id, OPENING);
    let last = end(&h).await;
    assert!(
        matches!(
            last,
            CloseState::Without(Without::NotReached | Without::NotRegistered)
        ),
        "{last:?}"
    );
    assert!(begun.elapsed() < fast().attempt_timeout + Duration::from_secs(3));
}

/// As with a version before this work, which does not know the ask: it reads a plain `Hello`.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_of_another_version_answers_with_its_versions_and_closes_nothing() {
    let t = two(Options {
        hello: Hello {
            app: "9.9.9".into(),
            ..Hello::current()
        },
        ..fast()
    })
    .await;
    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    assert_eq!(end(&h).await, CloseState::Without(Without::Version));
    nothing_asked(&t.host).await;
    t.host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_operating_the_host_goes_on_while_another_asks() {
    let t = two(fast()).await;
    let (_o, other_store) = device();
    let other = guest_with(&other_store, "tablet", fast()).await;
    point(&other, &t.host);
    pair(&other, &t.host).await;
    let mut link = other.guest().connect(t.host.id());
    let mut on_host = match timeout(WAIT, t.host.host().next_event()).await.unwrap() {
        Some(HostEvent::Session(s)) => s,
        other => panic!("{other:?}"),
    };
    let mut on_other = timeout(WAIT, link.next_session()).await.unwrap().unwrap();

    let h = t.guest.guest().close_song(t.host.id(), OPENING);
    let ask = asked(&t.host).await;
    ask.closing();
    until(&h, |s| *s == CloseState::Closing).await;
    assert_eq!(t.host.host().operator().unwrap().name, "tablet");
    on_other.tx.write(b"{\"still\":1}").await.unwrap();
    let got = timeout(WAIT, on_host.rx.read()).await.unwrap().unwrap();
    assert_eq!(got.unwrap(), b"{\"still\":1}");
    let song = Arc::new(song(1));
    ask.hand(left(song));
    assert!(matches!(end(&h).await, CloseState::Handed(_)));
    assert_eq!(link.state(), LinkState::Ready);
    t.host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_names_no_opening_or_asks_for_two_things_is_out_of_order() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &host).await;
    let key = guest_store.device_key().unwrap().unwrap();
    guest.close().await;
    let raw = raw(key).await;
    let addr = EndpointAddr::new(host.id()).with_ip_addr(host.local_addrs()[0]);
    for (field, more) in [
        (json!({ "opening": "../song" }), None),
        (json!({ "path": "C:/song" }), None),
        (json!({ "opening": OPENING }), Some(json!({"ask": "start"}))),
    ] {
        let mut first = serde_json::to_value(Hello::current()).unwrap();
        first["close"] = field;
        if let Some(update) = more {
            first["update"] = update;
        }
        let conn = raw.connect(addr.clone(), REMOTE_ALPN).await.unwrap();
        let (send, _recv) = conn.open_bi().await.unwrap();
        let mut w = FrameWriter::new(send, HANDSHAKE_LIMIT);
        w.write_json(&first).await.unwrap();
        let why = timeout(WAIT, conn.closed()).await.unwrap();
        assert_eq!(
            Closed::from(&why),
            Closed::By(CloseCode::Protocol),
            "{first}"
        );
    }
    nothing_asked(&host).await;
    raw.close().await;
    host.close().await;
}
