//! Pairing, connecting, reconnecting and revoking between two endpoints on this machine
//! (remote-host design § 6, W3).

use std::time::Duration;

use iroh::{
    EndpointAddr, RelayMode,
    endpoint::{NetReportConfig, PortmapperConfig, presets},
};
use tempfile::TempDir;
use tokio::time::timeout;
use xirius_remote::{
    CloseCode, Closed, Guest, Hello, Host, HostEvent, Inbound, LinkError, LinkHandle, LinkState,
    Network, OfflineReason, Options, PairCode, PairError, Peer, Session, Settings, Store,
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT, SESSION_LIMIT},
    net::REMOTE_ALPN,
};

const WAIT: Duration = Duration::from_secs(20);

fn device() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("remote"));
    (dir, store)
}

fn fast() -> Options {
    Options {
        handshake_timeout: Duration::from_secs(5),
        connect_timeout: Duration::from_secs(5),
        retry_first: Duration::from_millis(50),
        retry_max: Duration::from_millis(400),
        ..Options::default()
    }
}

async fn host_with(store: &Store, options: Options) -> Host {
    Host::start(&Settings::loopback(), store.clone(), "studio", options)
        .await
        .unwrap()
}

async fn guest_with(store: &Store, name: &str, options: Options) -> Guest {
    Guest::start(&Settings::loopback(), store.clone(), name, options)
        .await
        .unwrap()
}

fn point(guest: &Guest, host: &Host) {
    for addr in host.local_addrs() {
        guest.add_direct_address(host.id(), addr);
    }
}

/// Pairs `guest` with `host` through the code's text, as pasted.
async fn pair(guest: &Guest, host: &mut Host) -> Peer {
    let code = host.open_pairing().unwrap();
    let pasted = PairCode::parse(&format!("{}\n", code.to_text())).unwrap();
    let on_guest = guest.pair(&pasted).await.unwrap();
    assert_eq!(on_guest.name, "studio");
    match timeout(WAIT, host.next_event()).await.unwrap() {
        Some(HostEvent::Paired(peer)) => {
            assert_eq!(peer.key, guest.id());
            peer
        }
        other => panic!("expected a pairing, got {other:?}"),
    }
}

async fn host_session(host: &mut Host) -> Session {
    match timeout(WAIT, host.next_event()).await.unwrap() {
        Some(HostEvent::Session(s)) => s,
        other => panic!("expected a session, got {other:?}"),
    }
}

async fn until(link: &LinkHandle, want: impl Fn(&LinkState) -> bool) -> LinkState {
    let mut rx = link.watch();
    timeout(WAIT, rx.wait_for(|s| want(s)))
        .await
        .unwrap_or_else(|_| panic!("state stayed {:?}", link.state()))
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_made_while_remote_is_off() {
    let (dir, store) = device();
    let off = Settings {
        enabled: false,
        network: Network::Loopback,
    };
    assert!(matches!(
        Host::start(&off, store.clone(), "studio", fast()).await,
        Err(LinkError::Disabled)
    ));
    assert!(matches!(
        Guest::start(&off, store.clone(), "laptop", fast()).await,
        Err(LinkError::Disabled)
    ));
    let public_off = Settings::from_values(false, "").unwrap();
    assert!(matches!(
        Host::start(&public_off, store.clone(), "studio", fast()).await,
        Err(LinkError::Disabled)
    ));
    assert!(!store.dir().exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert!(store.device_key().unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_pairs_and_uses_every_kind_of_flow() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let mut host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);

    let peer = pair(&guest, &mut host).await;
    assert_eq!(peer.name, "laptop");
    assert!(!peer.revoked);
    // Both lists are saved: a host started again knows the device.
    assert_eq!(host_store.allowed().unwrap().peers().len(), 1);
    assert_eq!(
        guest_store.hosts().unwrap().get(&host.id()).unwrap().name,
        "studio"
    );

    let mut link = guest.connect(host.id());
    let mut on_host = host_session(&mut host).await;
    let mut on_guest = timeout(WAIT, link.next_session()).await.unwrap().unwrap();
    assert_eq!(link.state(), LinkState::Ready);
    assert_eq!(link.state().name(), "ready");
    assert_eq!(on_host.peer(), guest.id());
    assert_eq!(on_guest.peer(), host.id());
    assert_eq!(on_host.hello(), &Hello::current());
    assert!(host_store.allowed().unwrap().peers()[0].last_seen.is_some());

    // The operation stream, both ways; after Hello a frame may be far over 4 KiB.
    on_guest.tx.write(b"{\"cmd\":\"track.add\"}").await.unwrap();
    assert_eq!(
        on_host.rx.read().await.unwrap().unwrap(),
        b"{\"cmd\":\"track.add\"}"
    );
    let song = "note ".repeat(400_000).into_bytes();
    on_host.tx.write(&song).await.unwrap();
    assert_eq!(on_guest.rx.read().await.unwrap().unwrap(), song);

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

    // A large item on a stream of its own.
    let state = vec![7u8; 3 * 1024 * 1024];
    on_host.link().send_bulk(&state).await.unwrap();
    match on_guest.link().accept().await.unwrap() {
        Inbound::Bulk(body) => assert_eq!(body, state),
        Inbound::Latest(_) => panic!("expected a large item"),
    }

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

    assert_eq!(host.counts().refused, 0);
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
    let mut host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &mut host).await;

    let mut link = guest.connect(host.id());
    let first = host_session(&mut host).await;
    timeout(WAIT, link.next_session()).await.unwrap().unwrap();

    // The link drops (closed without a final code): the guest tries again by itself.
    first.link().close();
    let mut second = host_session(&mut host).await;
    let mut on_guest = timeout(WAIT, link.next_session()).await.unwrap().unwrap();
    on_guest.tx.write(b"again").await.unwrap();
    assert_eq!(second.rx.read().await.unwrap().unwrap(), b"again");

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
    let mut host = host_with(&host_store, fast()).await;
    assert_eq!(host.id(), id);
    point(&guest, &host);
    let mut third = host_session(&mut host).await;
    let mut on_guest = timeout(WAIT, link.next_session()).await.unwrap().unwrap();
    assert_eq!(
        until(&link, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );
    third.tx.write(b"back").await.unwrap();
    assert_eq!(on_guest.rx.read().await.unwrap().unwrap(), b"back");
    link.stop();
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_closes_the_open_link_and_refuses_the_key_afterwards() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let mut host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &mut host).await;

    let link = guest.connect(host.id());
    let on_host = host_session(&mut host).await;
    assert_eq!(
        until(&link, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );

    assert!(host.revoke(&guest.id()).unwrap());
    assert_eq!(on_host.link().closed().await, Closed::Locally);
    assert_eq!(until(&link, LinkState::is_final).await, LinkState::Refused);
    let saved = host_store.allowed().unwrap();
    assert!(saved.get(&guest.id()).unwrap().revoked);

    // Trying again is refused at the handshake, without a stream.
    let streams = host.counts().streams;
    let again = guest.connect(host.id());
    assert_eq!(until(&again, LinkState::is_final).await, LinkState::Refused);
    assert_eq!(again.state().name(), "refused");
    assert_eq!(host.counts().streams, streams);

    // A new code does not register a revoked key again.
    let code = host.open_pairing().unwrap();
    assert!(matches!(guest.pair(&code).await, Err(PairError::Refused)));
    assert!(host.allowed().get(&guest.id()).unwrap().revoked);
    assert_eq!(host.counts().streams, streams);
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_key_is_closed_before_any_stream() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let stranger = guest_with(&guest_store, "stranger", fast()).await;
    point(&stranger, &host);

    let link = stranger.connect(host.id());
    assert_eq!(until(&link, LinkState::is_final).await, LinkState::Refused);

    // No code is open: the pairing protocol is not even offered.
    let made_up = PairCode::parse(&made_up_code(&host)).unwrap();
    assert!(matches!(
        stranger.pair(&made_up).await,
        Err(PairError::Refused)
    ));

    let counts = host.counts();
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
    let mut host = host_with(&host_store, short.clone()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    let other = guest_with(&other_store, "tablet", fast()).await;
    point(&guest, &host);
    point(&other, &host);

    let expired = host.open_pairing().unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(matches!(
        guest.pair(&expired).await,
        Err(PairError::Refused)
    ));
    assert_eq!(host.counts().streams, 0);

    // Used once, then closed.
    let code = host.open_pairing().unwrap();
    guest.pair(&code).await.unwrap();
    assert!(matches!(
        host.next_event().await,
        Some(HostEvent::Paired(_))
    ));
    let streams = host.counts().streams;
    assert_eq!(streams, 1);
    assert!(matches!(other.pair(&code).await, Err(PairError::Refused)));
    assert!(matches!(guest.pair(&code).await, Err(PairError::Refused)));
    assert_eq!(host.counts().streams, streams);
    assert!(host.allowed().get(&other.id()).is_none());

    // Closed from the screen.
    let closed = host.open_pairing().unwrap();
    host.close_pairing();
    assert!(matches!(other.pair(&closed).await, Err(PairError::Refused)));
    assert_eq!(host.counts().streams, streams);
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn five_wrong_secrets_close_the_code() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);

    let code = host.open_pairing().unwrap();
    let wrong = PairCode::parse(&with_other_secret(&code.to_text())).unwrap();
    for _ in 0..5 {
        assert!(matches!(guest.pair(&wrong).await, Err(PairError::Refused)));
    }
    assert!(matches!(guest.pair(&code).await, Err(PairError::Refused)));
    assert_eq!(host.counts().streams, 5);
    assert!(host.allowed().peers().is_empty());
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_device_is_told_another_is_operating() {
    let (_h, host_store) = device();
    let (_a, a_store) = device();
    let (_b, b_store) = device();
    let mut host = host_with(&host_store, fast()).await;
    let a = guest_with(&a_store, "laptop", fast()).await;
    let b = guest_with(&b_store, "tablet", fast()).await;
    point(&a, &host);
    point(&b, &host);
    pair(&a, &mut host).await;
    pair(&b, &mut host).await;

    let first = a.connect(host.id());
    let _on_host = host_session(&mut host).await;
    assert_eq!(
        until(&first, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );

    let second = b.connect(host.id());
    assert_eq!(
        until(&second, LinkState::is_final).await,
        LinkState::Offline(OfflineReason::Busy)
    );
    assert_eq!(second.state().name(), "offline");
    assert_eq!(first.state(), LinkState::Ready);

    // Once the first lets go, the second can connect.
    first.stop();
    until(&first, LinkState::is_final).await;
    drop(_on_host);
    let third = b.connect(host.id());
    let _ = host_session(&mut host).await;
    assert_eq!(
        until(&third, |s| *s == LinkState::Ready).await,
        LinkState::Ready
    );
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn different_versions_show_both_and_do_not_connect() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let mut host = host_with(&host_store, fast()).await;
    let newer = Options {
        hello: Hello {
            app: "9.9.9".into(),
            ..Hello::current()
        },
        ..fast()
    };
    let guest = guest_with(&guest_store, "laptop", newer).await;
    point(&guest, &host);
    pair(&guest, &mut host).await;

    let link = guest.connect(host.id());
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
        timeout(Duration::from_millis(300), host.next_event())
            .await
            .is_err()
    );
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_and_broken_hellos_close_the_link_without_panicking() {
    let (_h, host_store) = device();
    let (_g, guest_store) = device();
    let mut host = host_with(&host_store, fast()).await;
    let guest = guest_with(&guest_store, "laptop", fast()).await;
    point(&guest, &host);
    pair(&guest, &mut host).await;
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
    host_session(&mut host).await;
    raw.close().await;
    host.close().await;
}

/// A code for `host` with a secret it never made.
fn made_up_code(host: &Host) -> String {
    let mut bytes = host.id().as_bytes().to_vec();
    bytes.extend_from_slice(&[9u8; 16]);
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
