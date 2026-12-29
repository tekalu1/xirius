//! Updating a host from the device operating it, while their versions differ (ARC-066): what
//! the device may ask, who may ask it, and what a device or host without this work still sees.

use std::time::Duration;

use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey,
    endpoint::{NetReportConfig, PortmapperConfig, presets},
};
use tokio::time::timeout;
use xirius_remote::{
    CloseCode, Closed, Device, Hello, HelloReply, HostEvent, LinkState, Options,
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT},
    net::REMOTE_ALPN,
    proto::Answer,
    update::{Ask, Offer, Step, UpdateLink, UpdateState},
};

use crate::link::{WAIT, device, fast, guest_with, host_with, pair, point};

/// A device of another version than this build.
fn newer() -> Options {
    Options {
        hello: Hello {
            app: "9.9.9".into(),
            ..Hello::current()
        },
        ..fast()
    }
}

async fn update_link(host: &Device) -> UpdateLink {
    match timeout(WAIT, host.host().next_event()).await.unwrap() {
        Some(HostEvent::Update(link)) => link,
        other => panic!("expected an update's ask, got {other:?}"),
    }
}

/// The host has nothing more to tell for a while.
async fn quiet(host: &Device) {
    assert!(
        timeout(Duration::from_millis(300), host.host().next_event())
            .await
            .is_err(),
        "the host was told something"
    );
}

async fn state_until(
    h: &xirius_remote::UpdateHandle,
    want: impl Fn(&UpdateState) -> bool,
) -> UpdateState {
    let mut rx = h.watch();
    timeout(WAIT, rx.wait_for(|s| want(s)))
        .await
        .unwrap_or_else(|_| panic!("the update stayed {:?}", h.state()))
        .unwrap()
        .clone()
}

fn ended(s: &UpdateState) -> bool {
    !matches!(
        s,
        UpdateState::Connecting | UpdateState::Taken(_) | UpdateState::Step(_)
    )
}

/// An endpoint holding `key`, speaking without the crate's guest.
pub(crate) async fn raw(key: SecretKey) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .bind()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_offering_the_update_still_shows_both_versions_and_does_not_connect() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    host.host().set_update_offer(Some(Offer::default()));
    let guest = guest_with(&guest_store, "laptop", newer()).await;
    point(&guest, &host);
    pair(&guest, &host).await;

    // A device connecting as before: the versions, and no link.
    let link = guest.guest().connect(host.id());
    match timeout(WAIT, link.watch().wait_for(LinkState::is_final))
        .await
        .unwrap()
        .unwrap()
        .clone()
    {
        LinkState::Version {
            host: theirs,
            local,
        } => {
            assert_eq!(theirs, Hello::current());
            assert_eq!(local.app, "9.9.9");
        }
        other => panic!("{other:?}"),
    }
    // It learnt the host can be updated from here.
    assert_eq!(
        guest.guest().update_offer(&host.id()),
        Some(Offer::default())
    );
    quiet(&host).await;

    // The offer as it stands is what the next device is told.
    let busy = Offer {
        cannot: Some("書き出し中です".into()),
        ..Default::default()
    };
    host.host().set_update_offer(Some(busy.clone()));
    let again = guest.guest().connect(host.id());
    timeout(WAIT, again.watch().wait_for(LinkState::is_final))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(guest.guest().update_offer(&host.id()), Some(busy));
    host.close().await;
}

/// A host that does not offer it (one without this work answers the same: it reads the ask
/// as a plain `Hello` and sends its versions).
#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_the_offer_answers_an_ask_with_its_versions_only() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", newer()).await;
    point(&guest, &host);
    pair(&guest, &host).await;

    let h = guest.guest().update(host.id(), Ask::Start);
    match state_until(&h, ended).await {
        UpdateState::NotOffered { host: theirs } => assert_eq!(theirs, Hello::current()),
        other => panic!("{other:?}"),
    }
    assert_eq!(guest.guest().update_offer(&host.id()), None);
    quiet(&host).await;

    // A host of the same version has nothing to update.
    let (_s, same_store) = device();
    let same = guest_with(&same_store, "same", fast()).await;
    point(&same, &host);
    pair(&same, &host).await;
    host.host().set_update_offer(Some(Offer::default()));
    let h = same.guest().update(host.id(), Ask::Start);
    assert!(matches!(
        state_until(&h, ended).await,
        UpdateState::Current { .. }
    ));
    quiet(&host).await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_s_steps_reach_the_device_and_its_answer_reaches_the_host() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    host.host().set_update_offer(Some(Offer::default()));
    let guest = guest_with(&guest_store, "laptop", newer()).await;
    point(&guest, &host);
    pair(&guest, &host).await;

    let h = guest.guest().update(host.id(), Ask::Start);
    let mut link = update_link(&host).await;
    assert_eq!(link.ask(), Ask::Start);
    assert_eq!(link.peer().name, "laptop");
    assert!(matches!(
        state_until(&h, |s| matches!(s, UpdateState::Taken(_))).await,
        UpdateState::Taken(_)
    ));
    link.tell(Step::Downloading {
        got: 5,
        total: Some(10),
    });
    state_until(&h, |s| {
        matches!(s, UpdateState::Step(Step::Downloading { got: 5, .. }))
    })
    .await;
    link.tell(Step::Unsaved {
        name: "夜の曲".into(),
        new_song: false,
    });
    state_until(&h, |s| matches!(s, UpdateState::Step(Step::Unsaved { .. }))).await;
    assert!(h.answer(Answer::Save));
    let got = timeout(WAIT, async {
        loop {
            if let Some(a) = link.answer() {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(got, Answer::Save);

    // The last step ends the stream; the device keeps it to know the host went to restart.
    link.tell(Step::Restarting {
        song: Some("夜の曲".into()),
    });
    match state_until(&h, ended).await {
        UpdateState::Ended { last: Some(step) } => assert_eq!(step.song(), Some("夜の曲")),
        other => panic!("{other:?}"),
    }
    quiet(&host).await;
    host.close().await;
}

/// The version before this one, whose link spoke protocol 2, and this one, both ways round
/// (the device or the host the older): the two do not connect, the device shows both versions,
/// and the update is asked and its steps come back.
#[tokio::test(flavor = "multi_thread")]
async fn protocol_2_and_this_one_show_both_versions_and_the_update_goes_through() {
    let before = || Options {
        hello: Hello {
            protocol: 2,
            app: "1.1.0-beta.54".into(),
            ..Hello::current()
        },
        ..fast()
    };
    for (host_options, guest_options) in [(before(), fast()), (fast(), before())] {
        let (_h, host_store) = device();
        let (_g, guest_store) = device();
        let host = host_with(&host_store, host_options.clone()).await;
        host.host().set_update_offer(Some(Offer::default()));
        let guest = guest_with(&guest_store, "laptop", guest_options.clone()).await;
        point(&guest, &host);
        pair(&guest, &host).await;

        let link = guest.guest().connect(host.id());
        match timeout(WAIT, link.watch().wait_for(LinkState::is_final))
            .await
            .unwrap()
            .unwrap()
            .clone()
        {
            LinkState::Version {
                host: theirs,
                local,
            } => {
                assert_eq!(theirs, host_options.hello);
                assert_eq!(local, guest_options.hello);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            guest.guest().update_offer(&host.id()),
            Some(Offer::default())
        );

        let h = guest.guest().update(host.id(), Ask::Start);
        let link = update_link(&host).await;
        assert_eq!(link.ask(), Ask::Start);
        state_until(&h, |s| matches!(s, UpdateState::Taken(_))).await;
        link.tell(Step::Restarting { song: None });
        match state_until(&h, ended).await {
            UpdateState::Ended {
                last: Some(Step::Restarting { .. }),
            } => {}
            other => panic!("{other:?}"),
        }
        host.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unregistered_or_revoked_device_cannot_ask_for_an_update() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let (_s, stranger_store) = device();
    let host = host_with(&host_store, fast()).await;
    host.host().set_update_offer(Some(Offer::default()));

    // Never registered: refused at the handshake, before any stream.
    let stranger = guest_with(&stranger_store, "stranger", newer()).await;
    point(&stranger, &host);
    let h = stranger.guest().update(host.id(), Ask::Start);
    assert_eq!(state_until(&h, ended).await, UpdateState::Refused);
    assert_eq!(host.host().counts().streams, 0);

    // Registered, then revoked.
    let guest = guest_with(&guest_store, "laptop", newer()).await;
    point(&guest, &host);
    pair(&guest, &host).await;
    assert!(host.host().revoke(&guest.id()).unwrap());
    let h = guest.guest().update(host.id(), Ask::Start);
    assert_eq!(state_until(&h, ended).await, UpdateState::Refused);
    quiet(&host).await;

    // Revoked while it watches: its stream is closed.
    let (_t, other_store) = device();
    let other = guest_with(&other_store, "tablet", newer()).await;
    point(&other, &host);
    pair(&other, &host).await;
    let h = other.guest().update(host.id(), Ask::Watch);
    let link = update_link(&host).await;
    link.tell(Step::Checking);
    state_until(&h, |s| matches!(s, UpdateState::Step(Step::Checking))).await;
    host.host().revoke(&other.id()).unwrap();
    state_until(&h, ended).await;
    assert!(link.is_closed());
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn broken_or_flooding_asks_close_the_update_s_stream_without_panicking() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    host.host().set_update_offer(Some(Offer::default()));
    let guest = guest_with(&guest_store, "laptop", newer()).await;
    point(&guest, &host);
    pair(&guest, &host).await;
    let key = guest_store.device_key().unwrap().unwrap();
    guest.close().await;
    let raw = raw(key).await;
    let addr = EndpointAddr::new(host.id()).with_ip_addr(host.local_addrs()[0]);
    let hello = |ask: &str| {
        let mut v = serde_json::to_value(newer().hello).unwrap();
        v["update"] = serde_json::from_str(ask).unwrap();
        v
    };

    // An answer in the first message, or an ask naming what to install.
    for first in [
        hello(r#"{"ask":"answer","choice":"save"}"#),
        hello(r#"{"ask":"install","url":"https://example.org/x.exe"}"#),
    ] {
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
    quiet(&host).await;

    // After the host took the ask: a frame not JSON, another start, and a flood of answers.
    let bodies: [&[u8]; 3] = [
        &[0, 0, 0, 3, b'{', b'{', b'{'],
        br#"{"ask":"start"}"#,
        br#"{"ask":"answer","choice":"discard"}"#,
    ];
    for (i, body) in bodies.into_iter().enumerate() {
        let conn = raw.connect(addr.clone(), REMOTE_ALPN).await.unwrap();
        let (send, recv) = conn.open_bi().await.unwrap();
        let mut w = FrameWriter::new(send, HANDSHAKE_LIMIT);
        let mut r = FrameReader::new(recv, HANDSHAKE_LIMIT);
        w.write_json(&hello(r#"{"ask":"start"}"#)).await.unwrap();
        let reply: HelloReply = r.read_json().await.unwrap().unwrap();
        assert!(matches!(
            reply,
            HelloReply::Version {
                update: Some(_),
                ..
            }
        ));
        let link = update_link(&host).await;
        if i == 0 {
            w.get_mut().write_all(body).await.unwrap();
        } else {
            for _ in 0..40 {
                if w.write(body).await.is_err() {
                    break;
                }
            }
        }
        let why = timeout(WAIT, conn.closed()).await.unwrap();
        assert_eq!(Closed::from(&why), Closed::By(CloseCode::Protocol), "{i}");
        assert!(link.is_closed());
    }

    // The host still takes a good ask.
    let conn = raw.connect(addr, REMOTE_ALPN).await.unwrap();
    let (send, recv) = conn.open_bi().await.unwrap();
    let mut w = FrameWriter::new(send, HANDSHAKE_LIMIT);
    let mut r = FrameReader::new(recv, HANDSHAKE_LIMIT);
    w.write_json(&hello(r#"{"ask":"watch"}"#)).await.unwrap();
    let _: HelloReply = r.read_json().await.unwrap().unwrap();
    let link = update_link(&host).await;
    assert_eq!(link.ask(), Ask::Watch);
    link.tell(Step::Idle);
    let step: Step = r.read_json().await.unwrap().unwrap();
    assert_eq!(step, Step::Idle);
    raw.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_press_and_a_cut_link_each_come_as_their_own_ask() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    host.host().set_update_offer(Some(Offer::default()));
    let guest = guest_with(&guest_store, "laptop", newer()).await;
    point(&guest, &host);
    pair(&guest, &host).await;

    // Two presses: two asks, which the screen makes one update of; each is told the steps.
    let first = guest.guest().update(host.id(), Ask::Start);
    let one = update_link(&host).await;
    let second = guest.guest().update(host.id(), Ask::Start);
    let two = update_link(&host).await;
    for link in [&one, &two] {
        link.tell(Step::Verifying);
    }
    for h in [&first, &second] {
        state_until(h, |s| matches!(s, UpdateState::Step(Step::Verifying))).await;
    }

    // Cut mid-way: the device sees the last step it had, the host sees the link gone.
    first.stop();
    match state_until(&first, ended).await {
        UpdateState::Ended { last } => assert_eq!(last, Some(Step::Verifying)),
        other => panic!("{other:?}"),
    }
    timeout(WAIT, async {
        while !one.is_closed() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // It watches again, without starting another.
    let again = guest.guest().update(host.id(), Ask::Watch);
    let three = update_link(&host).await;
    assert_eq!(three.ask(), Ask::Watch);
    three.tell(Step::Closing {
        song: Some("夜の曲".into()),
    });
    state_until(&again, |s| {
        matches!(s, UpdateState::Step(Step::Closing { .. }))
    })
    .await;
    // The host let go without a last step (it closed to install): the stream ends.
    drop(three);
    match state_until(&again, ended).await {
        UpdateState::Ended { last } => assert_eq!(
            last,
            Some(Step::Closing {
                song: Some("夜の曲".into())
            })
        ),
        other => panic!("{other:?}"),
    }
    drop(two);
    host.close().await;
}
