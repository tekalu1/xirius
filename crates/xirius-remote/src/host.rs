//! The host: the device being operated (remote-host design § 5-1 to § 5-3).
//!
//! A connection is checked once, right after the TLS handshake, in [`Gate`]: on
//! `xirius-remote/1` the key must be registered and not revoked; `xirius-pair/1` is offered and
//! accepted only while a pairing code is open. A refused connection is closed by iroh before
//! the application sees it, so not one of its streams is accepted. A registered device then
//! sends `Hello`; a second device gets "busy", different versions get the host's versions.

use std::{
    fmt,
    future::Future,
    net::SocketAddr,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use iroh::{
    Endpoint, EndpointAddr, PublicKey,
    endpoint::{AfterHandshakeOutcome, Connection, EndpointHooks, WeakConnectionHandle},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::mpsc,
    task::{AbortHandle, JoinHandle},
    time::timeout,
};
use zeroize::Zeroize;

use crate::{
    code::{PairCode, Pairing, Redeem, Secret},
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT},
    hello::{Hello, HelloReply},
    net::{self, CloseCode, LinkError, Options, PAIR_ALPN, REMOTE_ALPN, Settings},
    session::{Session, close_after_answer},
    store::{Peer, PeerList, Standing, Store},
};

/// What the host tells the screen.
#[derive(Debug)]
pub enum HostEvent {
    /// A device redeemed the code and was registered ("〈名前〉を登録しました").
    Paired(Peer),
    /// A registered device connected and passed `Hello`.
    Session(Session),
}

/// How many connections the gate let through or refused, and how many streams the host
/// accepted (for tests: a refused key must leave the last at zero).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GateCounts {
    pub passed: u64,
    pub refused: u64,
    pub streams: u64,
}

/// The device's request on `xirius-pair/1`. The secret is wiped when dropped and hidden from
/// `Debug`.
#[derive(Serialize, Deserialize)]
pub(crate) struct PairRequest {
    /// The code's secret, base64url.
    pub secret: String,
    /// The device's name, shown on the host.
    pub name: String,
}

impl Drop for PairRequest {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl fmt::Debug for PairRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairRequest")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The host's answer on `xirius-pair/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub(crate) enum PairReply {
    /// Registered. `name` is the host's name, for the device's list of hosts.
    Accepted { name: String },
    /// Wrong, expired or used up.
    Refused,
}

#[derive(Debug, Default)]
struct HostState {
    allowed: PeerList,
    /// The open code, with a number so an old timer does not close a newer code.
    pairing: Option<(u64, Pairing)>,
    generation: u64,
    /// Connections of registered keys, so revoking closes them.
    conns: Vec<(PublicKey, WeakConnectionHandle)>,
    /// The device operating the host.
    active: Option<(PublicKey, WeakConnectionHandle)>,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<HostState>,
    passed: AtomicU64,
    refused: AtomicU64,
    streams: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn check(&self, conn: &Connection) -> Result<(), CloseCode> {
        let key = conn.remote_id();
        let mut st = self.lock();
        match conn.alpn() {
            REMOTE_ALPN => match st.allowed.standing(&key) {
                Standing::Allowed => {
                    st.conns.retain(|(_, w)| alive(w));
                    st.conns.push((key, conn.weak_handle()));
                    Ok(())
                }
                Standing::Revoked => Err(CloseCode::Revoked),
                Standing::Unknown => Err(CloseCode::UnknownKey),
            },
            PAIR_ALPN => match (&st.pairing, st.allowed.standing(&key)) {
                (_, Standing::Revoked) => Err(CloseCode::Revoked),
                (Some((_, p)), _) if p.live() => Ok(()),
                _ => Err(CloseCode::PairingClosed),
            },
            _ => Err(CloseCode::Protocol),
        }
    }
}

fn alive(w: &WeakConnectionHandle) -> bool {
    w.upgrade().is_some_and(|c| c.close_reason().is_none())
}

/// The check right after the handshake (§ 5-3). Holds no endpoint, so no reference cycle.
#[derive(Debug)]
struct Gate(Arc<Shared>);

impl EndpointHooks for Gate {
    fn after_handshake<'a>(
        &'a self,
        conn: &'a Connection,
    ) -> impl Future<Output = AfterHandshakeOutcome> + Send + 'a {
        let outcome = match self.0.check(conn) {
            Ok(()) => {
                self.0.passed.fetch_add(1, Ordering::Relaxed);
                AfterHandshakeOutcome::Accept
            }
            Err(code) => {
                self.0.refused.fetch_add(1, Ordering::Relaxed);
                AfterHandshakeOutcome::Reject {
                    error_code: code.var(),
                    reason: Vec::new(),
                }
            }
        };
        async move { outcome }
    }
}

struct Ctx {
    endpoint: Endpoint,
    shared: Arc<Shared>,
    store: Store,
    events: mpsc::Sender<HostEvent>,
    options: Options,
    name: String,
}

/// The host's endpoint. Dropping it stops accepting; [`Host::close`] also closes every link.
pub struct Host {
    ctx: Arc<Ctx>,
    events: mpsc::Receiver<HostEvent>,
    accept_task: JoinHandle<()>,
    timer: Mutex<Option<AbortHandle>>,
    relay: Option<iroh::RelayUrl>,
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("id", &self.ctx.endpoint.id().fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

impl Host {
    /// Starts accepting. With `remote.preview` off this returns [`LinkError::Disabled`] before
    /// the key, the folder or any socket is made. `name` is this host's name, shown on paired
    /// devices.
    pub async fn start(
        settings: &Settings,
        store: Store,
        name: &str,
        options: Options,
    ) -> Result<Host, LinkError> {
        if !settings.enabled {
            return Err(LinkError::Disabled);
        }
        let key = store.device_key_or_create()?;
        let shared = Arc::new(Shared::default());
        shared.lock().allowed = store.allowed()?;
        let endpoint = net::bind(
            settings,
            key,
            vec![REMOTE_ALPN.to_vec()],
            Some(Gate(shared.clone())),
        )
        .await?;
        let (tx, rx) = mpsc::channel(16);
        let ctx = Arc::new(Ctx {
            endpoint,
            shared,
            store,
            events: tx,
            options,
            name: crate::store::clean_name(name),
        });
        let accept_task = tokio::spawn(accept_loop(ctx.clone()));
        Ok(Host {
            ctx,
            events: rx,
            accept_task,
            timer: Mutex::new(None),
            relay: settings.code_relay(),
        })
    }

    /// This device's key.
    pub fn id(&self) -> PublicKey {
        self.ctx.endpoint.id()
    }

    /// Where this host can be reached now.
    pub fn addr(&self) -> EndpointAddr {
        self.ctx.endpoint.addr()
    }

    /// The sockets the endpoint listens on (127.0.0.1 with [`Settings::loopback`]).
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.ctx.endpoint.bound_sockets()
    }

    /// The registered devices.
    pub fn allowed(&self) -> PeerList {
        self.ctx.shared.lock().allowed.clone()
    }

    pub fn counts(&self) -> GateCounts {
        let s = &self.ctx.shared;
        GateCounts {
            passed: s.passed.load(Ordering::Relaxed),
            refused: s.refused.load(Ordering::Relaxed),
            streams: s.streams.load(Ordering::Relaxed),
        }
    }

    /// Opens a pairing code: 10 minutes, one use, closed by 5 wrong secrets, by
    /// [`Host::close_pairing`] or by opening another. `xirius-pair/1` is offered only meanwhile.
    pub fn open_pairing(&self) -> Result<PairCode, LinkError> {
        let secret = Secret::generate()
            .map_err(|e| LinkError::Store(std::io::Error::other(e.to_string())))?;
        let lifetime = self.ctx.options.code_lifetime;
        let generation = {
            let mut st = self.ctx.shared.lock();
            st.generation += 1;
            let g = st.generation;
            st.pairing = Some((g, Pairing::new(secret.clone(), lifetime)));
            g
        };
        self.ctx
            .endpoint
            .set_alpns(vec![REMOTE_ALPN.to_vec(), PAIR_ALPN.to_vec()]);
        let ctx = self.ctx.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(lifetime).await;
            ctx.end_pairing(Some(generation));
        });
        if let Some(old) = self
            .timer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(timer.abort_handle())
        {
            old.abort();
        }
        Ok(PairCode::new(self.id(), secret, self.relay.clone()))
    }

    /// Closes the open code (the screen showing it was closed).
    pub fn close_pairing(&self) {
        if let Some(t) = self.timer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.abort();
        }
        self.ctx.end_pairing(None);
    }

    /// Revokes a device: it is kept in the list, marked, and its open links are closed now.
    /// `false` if it was not registered.
    pub fn revoke(&self, key: &PublicKey) -> Result<bool, LinkError> {
        let mut st = self.ctx.shared.lock();
        if !st.allowed.revoke(key) {
            return Ok(false);
        }
        let saved = self.ctx.store.save_allowed(&st.allowed);
        let conns = std::mem::take(&mut st.conns);
        for (k, w) in conns {
            if k == *key {
                if let Some(c) = w.upgrade() {
                    c.close(CloseCode::Revoked.var(), b"");
                }
            } else {
                st.conns.push((k, w));
            }
        }
        if st.active.as_ref().is_some_and(|(k, _)| k == key) {
            st.active = None;
        }
        saved?;
        Ok(true)
    }

    /// The next pairing or session. `None` once the host is closed.
    pub async fn next_event(&mut self) -> Option<HostEvent> {
        self.events.recv().await
    }

    /// Closes every link and the endpoint.
    pub async fn close(self) {
        self.close_pairing();
        self.accept_task.abort();
        self.ctx.endpoint.close().await;
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.accept_task.abort();
        if let Some(t) = self.timer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.abort();
        }
    }
}

impl Ctx {
    /// Ends the open code (only `generation`'s, if given) and stops offering `xirius-pair/1`.
    fn end_pairing(&self, generation: Option<u64>) {
        let mut st = self.shared.lock();
        let ended = match (&st.pairing, generation) {
            (Some((g, _)), Some(want)) => *g == want,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if ended {
            st.pairing = None;
            drop(st);
            self.endpoint.set_alpns(vec![REMOTE_ALPN.to_vec()]);
        }
    }

    async fn handle(self: Arc<Self>, conn: Connection) {
        match conn.alpn() {
            REMOTE_ALPN => self.handle_remote(conn).await,
            PAIR_ALPN => self.handle_pair(conn).await,
            _ => conn.close(CloseCode::Protocol.var(), b""),
        }
    }

    async fn first_stream(
        &self,
        conn: &Connection,
    ) -> Option<(
        FrameWriter<iroh::endpoint::SendStream>,
        FrameReader<iroh::endpoint::RecvStream>,
    )> {
        match timeout(self.options.handshake_timeout, conn.accept_bi()).await {
            Ok(Ok((send, recv))) => {
                self.shared.streams.fetch_add(1, Ordering::Relaxed);
                Some((
                    FrameWriter::new(send, HANDSHAKE_LIMIT),
                    FrameReader::new(recv, HANDSHAKE_LIMIT),
                ))
            }
            _ => {
                conn.close(CloseCode::Protocol.var(), b"");
                None
            }
        }
    }

    async fn handle_remote(&self, conn: Connection) {
        let key = conn.remote_id();
        let wait = self.options.handshake_timeout;
        let Some((mut tx, mut rx)) = self.first_stream(&conn).await else {
            return;
        };
        let hello = match timeout(wait, rx.read_json::<Hello>()).await {
            Ok(Ok(Some(hello))) => hello,
            _ => {
                conn.close(CloseCode::Protocol.var(), b"");
                return;
            }
        };
        if !self.options.hello.matches(&hello) {
            let reply = HelloReply::Version {
                host: self.options.hello.clone(),
            };
            let _ = tx.write_json(&reply).await;
            let _ = tx.get_mut().finish();
            close_after_answer(&conn, CloseCode::Version, wait).await;
            return;
        }

        enum Decision {
            Refuse(CloseCode),
            Busy,
            Take(Option<WeakConnectionHandle>),
        }
        let decision = {
            let mut st = self.shared.lock();
            match st.allowed.standing(&key) {
                Standing::Revoked => Decision::Refuse(CloseCode::Revoked),
                Standing::Unknown => Decision::Refuse(CloseCode::UnknownKey),
                Standing::Allowed => {
                    let previous = match &st.active {
                        Some((k, w)) if alive(w) => Some((*k, w.clone())),
                        _ => None,
                    };
                    match previous {
                        Some((k, _)) if k != key => Decision::Busy,
                        previous => {
                            st.active = Some((key, conn.weak_handle()));
                            st.allowed.touch(&key);
                            // Only the last time seen is lost if this fails.
                            let _ = self.store.save_allowed(&st.allowed);
                            Decision::Take(previous.map(|(_, w)| w))
                        }
                    }
                }
            }
        };
        match decision {
            Decision::Refuse(code) => conn.close(code.var(), b""),
            Decision::Busy => {
                let _ = tx.write_json(&HelloReply::Busy).await;
                let _ = tx.get_mut().finish();
                close_after_answer(&conn, CloseCode::Busy, wait).await;
            }
            Decision::Take(previous) => {
                if let Some(old) = previous.and_then(|w| w.upgrade()) {
                    old.close(CloseCode::Replaced.var(), b"");
                }
                let reply = HelloReply::Ok {
                    host: self.options.hello.clone(),
                };
                if tx.write_json(&reply).await.is_err() {
                    return;
                }
                let session = Session::new(conn, tx, rx, hello);
                let _ = self.events.send(HostEvent::Session(session)).await;
            }
        }
    }

    async fn handle_pair(&self, conn: Connection) {
        let key = conn.remote_id();
        let wait = self.options.handshake_timeout;
        let Some((mut tx, mut rx)) = self.first_stream(&conn).await else {
            return;
        };
        let request = match timeout(wait, rx.read_json::<PairRequest>()).await {
            Ok(Ok(Some(r))) => r,
            _ => {
                conn.close(CloseCode::Protocol.var(), b"");
                return;
            }
        };
        let mut secret = data_encoding::BASE64URL_NOPAD
            .decode(request.secret.as_bytes())
            .unwrap_or_default();

        let (paired, ended) = {
            let mut st = self.shared.lock();
            let revoked = st.allowed.standing(&key) == Standing::Revoked;
            let redeemed = match st.pairing.as_mut() {
                None => Redeem::Closed,
                Some(_) if revoked => Redeem::Wrong,
                Some((_, p)) => p.redeem(&secret),
            };
            match redeemed {
                Redeem::Accepted => {
                    st.pairing = None;
                    let peer = st
                        .allowed
                        .add(key, &request.name, None)
                        .then(|| st.allowed.get(&key).cloned())
                        .flatten();
                    let saved = self.store.save_allowed(&st.allowed);
                    (peer.filter(|_| saved.is_ok()), true)
                }
                Redeem::Wrong => (None, false),
                Redeem::Closed => {
                    st.pairing = None;
                    (None, true)
                }
            }
        };
        secret.zeroize();
        if ended {
            self.end_pairing(None);
        }
        let reply = match &paired {
            Some(_) => PairReply::Accepted {
                name: self.name.clone(),
            },
            None => PairReply::Refused,
        };
        let _ = tx.write_json(&reply).await;
        let _ = tx.get_mut().finish();
        close_after_answer(&conn, CloseCode::Normal, wait).await;
        if let Some(peer) = paired {
            let _ = self.events.send(HostEvent::Paired(peer)).await;
        }
    }
}

async fn accept_loop(ctx: Arc<Ctx>) {
    while let Some(incoming) = ctx.endpoint.accept().await {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            // A refused connection ends here: the gate closed it during `incoming`.
            if let Ok(conn) = incoming.await {
                ctx.handle(conn).await;
            }
        });
    }
}
