//! Pairing, connecting, reconnecting, accepting and revoking between endpoints on this machine.

use std::time::Duration;

use iroh::{
    EndpointAddr, RelayMode,
    endpoint::{NetReportConfig, PortmapperConfig, presets},
};
use tempfile::TempDir;
use tokio::time::timeout;
use xirius_remote::{
    CloseCode, Closed, Device, Hello, HostEvent, Inbound, Kept, LinkError, LinkHandle, LinkState,
    OfflineReason, Options, PairCode, PairError, Peer, Session, Settings, Store,
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT, SESSION_LIMIT},
    net::REMOTE_ALPN,
};

pub(crate) const WAIT: Duration = Duration::from_secs(20);

pub(crate) fn device() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("remote"));
    (dir, store)
}

pub(crate) fn fast() -> Options {
    Options {
        handshake_timeout: Duration::from_secs(5),
        connect_timeout: Duration::from_secs(5),
        retry_first: Duration::from_millis(50),
        retry_max: Duration::from_millis(400),
        ..Options::default()
    }
}

pub(crate) async fn start(store: &Store, name: &str, options: Options) -> Device {
    Device::start(&Settings::loopback(), store.clone(), name, options)
        .await
        .unwrap()
}

/// A device that accepts, named "studio".
pub(crate) async fn host_with(store: &Store, options: Options) -> Device {
    let d = start(store, "studio", options).await;
    d.host().set_accepting(true);
    d
}

/// A device that only operates others.
pub(crate) async fn guest_with(store: &Store, name: &str, options: Options) -> Device {
    start(store, name, options).await
}

pub(crate) fn point(from: &Device, to: &Device) {
    for addr in to.local_addrs() {
        from.guest().add_direct_address(to.id(), addr);
    }
}

/// Pairs `guest` with `host` through the code's text, as pasted.
pub(crate) async fn pair(guest: &Device, host: &Device) -> Peer {
    let code = host.host().open_pairing().unwrap();
    let pasted = PairCode::parse(&format!("{}\n", code.to_text())).unwrap();
    let on_guest = guest.guest().pair(&pasted).await.unwrap();
    assert_eq!(on_guest.key, host.id());
    match timeout(WAIT, host.host().next_event()).await.unwrap() {
        Some(HostEvent::Paired(peer)) => {
            assert_eq!(peer.key, guest.id());
            peer
        }
        other => panic!("expected a pairing, got {other:?}"),
    }
}

async fn host_session(host: &Device) -> Session {
    match timeout(WAIT, host.host().next_event()).await.unwrap() {
        Some(HostEvent::Session(s)) => s,
        other => panic!("expected a session, got {other:?}"),
    }
}

async fn guest_session(link: &mut LinkHandle) -> Session {
    timeout(WAIT, link.next_session()).await.unwrap().unwrap()
}

async fn until(link: &LinkHandle, want: impl Fn(&LinkState) -> bool) -> LinkState {
    let mut rx = link.watch();
    timeout(WAIT, rx.wait_for(|s| want(s)))
        .await
        .unwrap_or_else(|_| panic!("state stayed {:?}", link.state()))
        .unwrap()
        .clone()
}

/// One frame from `from` arrives at `to`.
async fn passes(from: &mut Session, to: &mut Session, what: &[u8]) {
    from.tx.write(what).await.unwrap();
    let got = timeout(WAIT, to.rx.read()).await.unwrap().unwrap().unwrap();
    assert_eq!(got, what);
}

/// Whether the link opens as Xirius starts is only read: nothing is made where it is not used.
/// It is used while devices may connect or a host is registered, and no more once neither is so,
/// though the key and the devices allowed are still there.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_made_where_remote_is_not_used() {
    let (dir, store) = device();
    assert_eq!(store.kept(), Kept::default());
    assert!(!store.kept().used());
    assert!(!store.dir().exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert!(store.device_key().unwrap().is_none());

    // The host's side: used while devices may connect.
    let host = host_with(&store, fast()).await;
    host.host().save_accepting().unwrap();
    assert!(store.kept().accepting && store.kept().used());
    let (_d, near) = device();
    let guest = guest_with(&near, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &host).await;
    host.host().set_accepting(false);
    host.host().save_accepting().unwrap();
    assert!(!store.allowed().unwrap().peers().is_empty());
    assert!(!store.kept().used(), "a device allowed cannot connect now");

    // The other side: used while a host is registered.
    let on_guest = near.kept();
    assert!(on_guest.hosts && !on_guest.accepting && on_guest.used());
    guest.guest().forget(&host.id()).unwrap();
    assert!(!near.kept().used());

    // A list that cannot be read is somebody's: the link opens, and says why it cannot.
    std::fs::write(near.dir().join("hosts.json"), "{").unwrap();
    assert!(near.kept().used());
    host.close().await;
    guest.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_xirius_on_the_same_folder_is_told_it_is_in_use() {
    let (_d, store) = device();
    let first = host_with(&store, fast()).await;
    let second = Device::start(&Settings::loopback(), store.clone(), "studio", fast()).await;
    let Err(e) = second else {
        panic!("a second device opened the same folder");
    };
    assert!(matches!(e, LinkError::InUse));
    assert_eq!(e.to_string(), "ほかの Xirius が遠隔の接続を使っています");
    // The first is untouched and still accepts.
    assert!(first.host().is_accepting());
    first.close().await;
    let again = start(&store, "studio", fast()).await;
    assert_eq!(again.id(), first.id());
    again.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_pairs_and_uses_every_kind_of_flow() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);

    let peer = pair(&guest, &host).await;
    assert_eq!(peer.name, "laptop");
    assert!(!peer.revoked);
    // Both lists are saved: a host started again knows the device.
    assert_eq!(host_store.allowed().unwrap().peers().len(), 1);
    assert_eq!(
        guest_store.hosts().unwrap().get(&host.id()).unwrap().name,
        "studio"
    );

    let mut link = guest.guest().connect(host.id());
    let mut on_host = host_session(&host).await;
    let mut on_guest = guest_session(&mut link).await;
    assert_eq!(link.state(), LinkState::Ready);
    assert_eq!(link.state().name(), "ready");
    assert_eq!(on_host.peer(), guest.id());
    assert_eq!(on_guest.peer(), host.id());
    assert_eq!(on_host.hello(), &Hello::current());
    assert!(host_store.allowed().unwrap().peers()[0].last_seen.is_some());

    // The operation stream, both ways; after Hello a frame may be far over 4 KiB.
    passes(&mut on_guest, &mut on_host, b"{\"cmd\":\"track.add\"}").await;
    let song = "note ".repeat(400_000).into_bytes();
    passes(&mut on_host, &mut on_guest, &song).await;

    // Latest-only values: the last one sent always arrives.
    let latest = on_guest.link().latest().await.unwrap();
    for v in 0..50u32 {
        latest.send(format!("{{\"volume_db\":{v}}}").into_bytes());
    }
    let Inbound::Latest(mut values) = on_host.link().accept().await.unwrap() else {
        panic!("expected the latest-only stream");
    };
    let mut last = Vec::new();
    while last != b"{\"volume_db\":49}" {
        last = timeout(WAIT, values.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    // A large item on a stream of its own, its tag ahead of it; `accept` returns before it is
    // read, and the reader is told how much of it has arrived as it does.
    let state = vec![7u8; 3 * 1024 * 1024];
    let sender = on_host.link().clone();
    let sent = {
        let state = state.clone();
        tokio::spawn(async move { sender.send_bulk(42, &state).await })
    };
    match timeout(WAIT, on_guest.link().accept())
        .await
        .unwrap()
        .unwrap()
    {
        Inbound::Bulk(item) => {
            assert_eq!(item.tag(), 42);
            let (body, seen) = tokio::spawn(async move {
                let mut seen: Vec<(usize, usize)> = Vec::new();
                let body = item.read(|got, of| seen.push((got, of))).await;
                (body, seen)
            })
            .await
            .unwrap();
            assert_eq!(body.unwrap(), state);
            let (got, of) = *seen.last().expect("told as it arrived");
            assert_eq!(got, of);
            assert!(seen.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 == of));
        }
        Inbound::Latest(_) => panic!("expected a large item"),
    }
    sent.await.unwrap().unwrap();

    // Datagrams.
    assert!(on_host.link().max_datagram_size().unwrap() >= 1000);
    let mut got = None;
    for _ in 0..50 {
        on_host
            .link()
            .send_datagram(bytes::Bytes::from_static(b"meter"))
            .unwrap();
        if let Ok(Ok(d)) =
            timeout(Duration::from_millis(100), on_guest.link().read_datagram()).await
        {
            got = Some(d);
            break;
        }
    }
    assert_eq!(got.as_deref(), Some(&b"meter"[..]));

    assert_eq!(host.host().counts().refused, 0);
    link.stop();
    assert_eq!(
        until(&link, LinkState::is_final).await,
        LinkState::Offline(OfflineReason::Stopped)
    );
    assert_eq!(on_host.link().closed().await, Closed::By(CloseCode::Normal));
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_link_comes_back_after_it_is_lost_and_after_the_host_restarts() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &host).await;

    let mut link = guest.guest().connect(host.id());
    let first = host_session(&host).await;
    guest_session(&mut link).await;

    // The link drops (closed without a final code): the guest tries again by itself.
    first.link().close();
    let mut second = host_session(&host).await;
    let mut on_guest = guest_session(&mut link).await;
    passes(&mut on_guest, &mut second, b"again").await;

    // The host goes away: the guest keeps trying, waiting longer each time.
    let id = host.id();
    host.close().await;
    drop(second);
    let state = until(
        &link,
        |s| matches!(s, LinkState::Reconnecting { attempt } if *attempt >= 2),
    )
    .await;
    assert_eq!(state.name(), "reconnecting");

    // It comes back with the same key and list, on another port.
    let host = host_with(&host_store, fast()).await;
    assert_eq!(host.id(), id);
    point(&guest, &host);
    let mut third = host_session(&host).await;
    let mut on_guest = guest_session(&mut link).await;
    assert_eq!(
        until(&link, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );
    passes(&mut third, &mut on_guest, b"back").await;
    link.stop();
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_closes_the_open_link_and_a_new_code_registers_the_device_again() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    let first = pair(&guest, &host).await;

    let link = guest.guest().connect(host.id());
    let on_host = host_session(&host).await;
    assert_eq!(
        until(&link, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );

    assert!(host.host().revoke(&guest.id()).unwrap());
    assert_eq!(on_host.link().closed().await, Closed::Locally);
    assert_eq!(until(&link, LinkState::is_final).await, LinkState::Refused);
    let saved = host_store.allowed().unwrap();
    assert!(saved.get(&guest.id()).unwrap().revoked);

    // Trying again is refused at the handshake, without a stream.
    let streams = host.host().counts().streams;
    let again = guest.guest().connect(host.id());
    assert_eq!(until(&again, LinkState::is_final).await, LinkState::Refused);
    assert_eq!(again.state().name(), "refused");
    assert_eq!(host.host().counts().streams, streams);

    // A new code from the host registers the device again, from today.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let peer = pair(&guest, &host).await;
    assert!(!peer.revoked);
    assert!(peer.added > first.added);
    let saved = host_store.allowed().unwrap();
    assert!(!saved.get(&guest.id()).unwrap().revoked);
    assert_eq!(saved.peers().len(), 1);
    let mut back = guest.guest().connect(host.id());
    let mut on_host = host_session(&host).await;
    let mut on_guest = guest_session(&mut back).await;
    passes(&mut on_guest, &mut on_host, b"registered again").await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_that_could_not_be_saved_registers_nothing() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);

    // A folder where the list should be: writing the list fails.
    let blocker = host_store.dir().join("allowed.json");
    std::fs::create_dir_all(blocker.join("x")).unwrap();
    let code = host.host().open_pairing().unwrap();
    assert!(matches!(
        guest.guest().pair(&code).await,
        Err(PairError::NotSaved)
    ));
    assert!(host.host().allowed().peers().is_empty());
    assert!(guest.guest().hosts().peers().is_empty());
    let link = guest.guest().connect(host.id());
    assert_eq!(until(&link, LinkState::is_final).await, LinkState::Refused);

    // Once the list can be written, a new code works.
    std::fs::remove_dir_all(&blocker).unwrap();
    pair(&guest, &host).await;
    assert_eq!(host_store.allowed().unwrap().peers().len(), 1);
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_key_is_closed_before_any_stream() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let stranger = guest_with(&guest_store, "stranger", fast()).await;
    point(&stranger, &host);

    let link = stranger.guest().connect(host.id());
    assert_eq!(until(&link, LinkState::is_final).await, LinkState::Refused);

    // No code is open: the pairing protocol is not even offered.
    let made_up = PairCode::parse(&made_up_code(&host)).unwrap();
    assert!(matches!(
        stranger.guest().pair(&made_up).await,
        Err(PairError::Used)
    ));

    let counts = host.host().counts();
    assert_eq!(counts.streams, 0);
    assert!(counts.refused >= 1, "{counts:?}");
    assert_eq!(counts.passed, 0);
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_code_and_a_used_code_are_closed_before_any_stream() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let (_o, other_store) = device();
    let short = Options {
        code_lifetime: Duration::from_millis(300),
        ..fast()
    };
    let host = host_with(&host_store, short.clone()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    let other = guest_with(&other_store, "tablet", fast()).await;
    point(&guest, &host);
    point(&other, &host);

    let expired = host.host().open_pairing().unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(matches!(
        guest.guest().pair(&expired).await,
        Err(PairError::Expired)
    ));
    assert_eq!(host.host().counts().streams, 0);

    // Used once, then closed.
    let code = host.host().open_pairing().unwrap();
    guest.guest().pair(&code).await.unwrap();
    assert!(matches!(
        host.host().next_event().await,
        Some(HostEvent::Paired(_))
    ));
    let streams = host.host().counts().streams;
    assert_eq!(streams, 1);
    assert!(matches!(
        other.guest().pair(&code).await,
        Err(PairError::Used)
    ));
    assert!(matches!(
        guest.guest().pair(&code).await,
        Err(PairError::Used)
    ));
    assert_eq!(host.host().counts().streams, streams);
    assert!(host.host().allowed().get(&other.id()).is_none());

    // Closed from the screen.
    let closed = host.host().open_pairing().unwrap();
    host.host().close_pairing();
    assert!(matches!(
        other.guest().pair(&closed).await,
        Err(PairError::Used)
    ));
    assert_eq!(host.host().counts().streams, streams);
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn five_wrong_secrets_close_the_code() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);

    let code = host.host().open_pairing().unwrap();
    let wrong = PairCode::parse(&with_other_secret(&code.to_text())).unwrap();
    for _ in 0..5 {
        assert!(matches!(
            guest.guest().pair(&wrong).await,
            Err(PairError::Wrong)
        ));
    }
    assert!(matches!(
        guest.guest().pair(&code).await,
        Err(PairError::Used)
    ));
    assert_eq!(host.host().counts().streams, 5);
    assert!(host.host().allowed().peers().is_empty());
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_device_is_told_another_is_operating() {
    let (_h, host_store) = device();
    let (_a, a_store) = device();
    let (_b, b_store) = device();
    let host = host_with(&host_store, fast()).await;
    let a = guest_with(&a_store, "laptop", fast()).await;
    let b = guest_with(&b_store, "tablet", fast()).await;
    point(&a, &host);
    point(&b, &host);
    pair(&a, &host).await;
    pair(&b, &host).await;

    let first = a.guest().connect(host.id());
    let on_host = host_session(&host).await;
    assert_eq!(
        until(&first, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );

    let second = b.guest().connect(host.id());
    assert_eq!(
        until(&second, LinkState::is_final).await,
        LinkState::Offline(OfflineReason::Busy)
    );
    assert_eq!(second.state().name(), "offline");
    assert_eq!(first.state(), LinkState::Ready);

    // Once the first lets go, the second can connect.
    first.stop();
    until(&first, LinkState::is_final).await;
    drop(on_host);
    let third = b.guest().connect(host.id());
    let _ = host_session(&host).await;
    assert_eq!(
        until(&third, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );
    host.close().await;
}

/// Two devices registered with each other, both accepting, each operating the other.
struct BothWays {
    a: Device,
    b: Device,
    /// A operating B: A's link, A's session and B's.
    ab: LinkHandle,
    ab_on_a: Session,
    ab_on_b: Session,
    /// B operating A.
    ba: LinkHandle,
    ba_on_b: Session,
    ba_on_a: Session,
}

async fn both_ways(a_store: &Store, b_store: &Store) -> BothWays {
    let a = start(a_store, "studio a", fast()).await;
    let b = start(b_store, "studio b", fast()).await;
    a.host().set_accepting(true);
    b.host().set_accepting(true);
    point(&a, &b);
    point(&b, &a);
    pair(&a, &b).await;
    pair(&b, &a).await;

    let mut ab = a.guest().connect(b.id());
    let ab_on_b = host_session(&b).await;
    let ab_on_a = guest_session(&mut ab).await;
    // With A's link to B open, B links to A through the same endpoints.
    let mut ba = b.guest().connect(a.id());
    let ba_on_a = host_session(&a).await;
    let ba_on_b = guest_session(&mut ba).await;
    BothWays {
        a,
        b,
        ab,
        ab_on_a,
        ab_on_b,
        ba,
        ba_on_b,
        ba_on_a,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_operate_each_other_at_once() {
    let (_a, a_store) = device();
    let (_b, b_store) = device();
    let mut w = both_ways(&a_store, &b_store).await;
    assert_eq!(w.ab.state(), LinkState::Ready);
    assert_eq!(w.ba.state(), LinkState::Ready);
    for _ in 0..3 {
        passes(&mut w.ab_on_a, &mut w.ab_on_b, b"a to b").await;
        passes(&mut w.ba_on_b, &mut w.ba_on_a, b"b to a").await;
        passes(&mut w.ab_on_b, &mut w.ab_on_a, b"b answers a").await;
        passes(&mut w.ba_on_a, &mut w.ba_on_b, b"a answers b").await;
    }
    // Each saw only the other's incoming connection at its gate.
    assert_eq!(w.a.host().counts().passed, 2);
    assert_eq!(w.b.host().counts().passed, 2);
    assert_eq!(w.a.host().counts().refused, 0);
    w.a.close().await;
    w.b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_accepting_off_closes_incoming_links_and_keeps_outgoing_ones() {
    let (_a, a_store) = device();
    let (_b, b_store) = device();
    let mut w = both_ways(&a_store, &b_store).await;

    w.a.host().set_accepting(false);
    assert!(!w.a.host().is_accepting());
    // B operating A is closed now, and B is told why.
    assert_eq!(w.ba_on_a.link().closed().await, Closed::Locally);
    assert_eq!(
        until(&w.ba, LinkState::is_final).await,
        LinkState::Offline(OfflineReason::NotAccepting)
    );
    // A operating B goes on.
    assert_eq!(w.ab.state(), LinkState::Ready);
    passes(&mut w.ab_on_a, &mut w.ab_on_b, b"still here").await;
    passes(&mut w.ab_on_b, &mut w.ab_on_a, b"still here too").await;
    w.a.close().await;
    w.b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_accepted_while_accepting_is_off() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let (_s, stranger_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    let stranger = guest_with(&stranger_store, "stranger", fast()).await;
    point(&guest, &host);
    point(&stranger, &host);
    pair(&guest, &host).await;

    host.host().set_accepting(false);
    assert!(matches!(
        host.host().open_pairing(),
        Err(LinkError::NotAccepting)
    ));
    let before = host.host().counts();

    // The registered device does not get in; it keeps trying.
    let mut link = guest.guest().connect(host.id());
    let state = until(
        &link,
        |s| matches!(s, LinkState::Reconnecting { attempt } if *attempt >= 3),
    )
    .await;
    assert_eq!(state.name(), "reconnecting");
    // Nor does anyone pairing.
    let made_up = PairCode::parse(&made_up_code(&host)).unwrap();
    assert!(matches!(
        stranger.guest().pair(&made_up).await,
        Err(PairError::Used)
    ));
    assert!(
        timeout(Duration::from_millis(300), host.host().next_event())
            .await
            .is_err()
    );
    // Not one reached the gate or opened a stream.
    assert_eq!(host.host().counts(), before);

    // A device that never turned accepting on is reached by no one either.
    let link_to_guest = host.guest().connect(guest.id());
    point(&host, &guest);
    until(
        &link_to_guest,
        |s| matches!(s, LinkState::Reconnecting { attempt } if *attempt >= 2),
    )
    .await;
    assert_eq!(guest.host().counts(), Default::default());
    link_to_guest.stop();

    // Turned on again, the waiting link connects.
    host.host().set_accepting(true);
    let mut on_host = host_session(&host).await;
    let mut on_guest = guest_session(&mut link).await;
    passes(&mut on_guest, &mut on_host, b"accepting again").await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn different_versions_show_both_and_do_not_connect() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let newer = Options {
        hello: Hello {
            app: "9.9.9".into(),
            ..Hello::current()
        },
        ..fast()
    };
    let guest = guest_with(&guest_store, "laptop", newer).await;
    point(&guest, &host);
    pair(&guest, &host).await;

    let link = guest.guest().connect(host.id());
    match until(&link, LinkState::is_final).await {
        LinkState::Version {
            host: theirs,
            local,
        } => {
            assert_eq!(theirs, Hello::current());
            assert_eq!(local.app, "9.9.9");
            assert_eq!(
                format!("ホスト {theirs} / 手元 {local}"),
                format!("ホスト {} / 手元 9.9.9", env!("CARGO_PKG_VERSION"))
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(link.state().name(), "version");
    assert!(
        timeout(Duration::from_millis(300), host.host().next_event())
            .await
            .is_err()
    );
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_and_broken_hellos_close_the_link_without_panicking() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &host).await;
    let key = guest_store.device_key().unwrap().unwrap();
    guest.close().await;

    // The registered key, speaking without the crate's guest.
    let raw = iroh::Endpoint::builder(presets::Minimal)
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
        .unwrap();
    let addr = EndpointAddr::new(host.id()).with_ip_addr(host.local_addrs()[0]);
    let bodies: [&[u8]; 4] = [
        // Claims 2 GiB - 1.
        &[0x7f, 0xff, 0xff, 0xff],
        // Claims one byte over the 4 KiB allowed before the device is confirmed.
        &((HANDSHAKE_LIMIT as u32 + 1).to_be_bytes()),
        // Not JSON.
        &[0, 0, 0, 3, b'{', b'{', b'{'],
        // Marked compressed, not zlib.
        &[0x80, 0, 0, 2, 1, 2],
    ];
    for body in bodies {
        let conn = raw.connect(addr.clone(), REMOTE_ALPN).await.unwrap();
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        send.write_all(body).await.unwrap();
        let why = timeout(WAIT, conn.closed()).await.unwrap();
        assert_eq!(Closed::from(&why), Closed::By(CloseCode::Protocol));
    }
    // A Hello inflating past 4 KiB.
    let conn = raw.connect(addr.clone(), REMOTE_ALPN).await.unwrap();
    let (send, _recv) = conn.open_bi().await.unwrap();
    let padded = format!(
        "{{\"protocol\":1,\"format\":1,\"app\":\"{}\"}}",
        "x".repeat(HANDSHAKE_LIMIT * 4)
    );
    let mut w = FrameWriter::new(send, SESSION_LIMIT);
    w.write(padded.as_bytes()).await.unwrap();
    let why = timeout(WAIT, conn.closed()).await.unwrap();
    assert_eq!(Closed::from(&why), Closed::By(CloseCode::Protocol));

    // The host still works.
    let conn = raw.connect(addr, REMOTE_ALPN).await.unwrap();
    let (send, recv) = conn.open_bi().await.unwrap();
    let mut w = FrameWriter::new(send, HANDSHAKE_LIMIT);
    let mut r = FrameReader::new(recv, HANDSHAKE_LIMIT);
    w.write_json(&Hello::current()).await.unwrap();
    let reply: xirius_remote::HelloReply = r.read_json().await.unwrap().unwrap();
    assert!(matches!(reply, xirius_remote::HelloReply::Ok { .. }));
    let on_host = host_session(&host).await;

    // A stream that never sends its kind holds up no other: the next one is taken at once.
    let mut silent = conn.open_uni().await.unwrap();
    silent.write_all(&[]).await.unwrap();
    let mut latest = conn.open_uni().await.unwrap();
    latest.write_all(&[1]).await.unwrap();
    let mut w = FrameWriter::new(latest, SESSION_LIMIT);
    w.write(b"{\"volume_db\":-3}").await.unwrap();
    match timeout(Duration::from_secs(3), on_host.link().accept())
        .await
        .expect("held up by the silent stream")
        .unwrap()
    {
        Inbound::Latest(mut values) => {
            assert_eq!(values.next().await.unwrap().unwrap(), b"{\"volume_db\":-3}");
        }
        Inbound::Bulk(_) => panic!("expected the latest-only stream"),
    }
    drop(silent);
    raw.close().await;
    host.close().await;
}

/// A code for `host` with a secret it never made.
fn made_up_code(host: &Device) -> String {
    let mut bytes = host.id().as_bytes().to_vec();
    bytes.extend_from_slice(&[9u8; 16]);
    // Good for ten minutes from now.
    let until = std::time::SystemTime::now() + xirius_remote::code::CODE_LIFETIME;
    let until = until
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    bytes.extend_from_slice(&until.to_be_bytes());
    format!(
        "{}{}",
        xirius_remote::code::CODE_PREFIX,
        data_encoding::BASE64URL_NOPAD.encode(&bytes)
    )
}

/// The same code with each byte of the secret changed.
fn with_other_secret(text: &str) -> String {
    let prefix = xirius_remote::code::CODE_PREFIX;
    let mut bytes = data_encoding::BASE64URL_NOPAD
        .decode(&text.as_bytes()[prefix.len()..])
        .unwrap();
    for b in &mut bytes[32..48] {
        *b ^= 0x5a;
    }
    format!("{prefix}{}", data_encoding::BASE64URL_NOPAD.encode(&bytes))
}
