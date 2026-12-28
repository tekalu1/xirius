//! The host: this device, operated from another one.
//!
//! The device's one endpoint offers no protocol until [`Host::set_accepting`] turns accepting
//! on, so a device that only operates others is reached by no one. While accepting,
//! `xirius-remote/1` is offered, and `xirius-pair/1` too while a pairing code is open.
//!
//! An incoming connection is checked once, right after the TLS handshake, in [`Gate`]: on
//! `xirius-remote/1` the key must be registered and not revoked; on `xirius-pair/1` a code must
//! be open. A refused connection is closed by iroh before the application sees it, so not one of
//! its streams is accepted. Connections this device opens to its hosts are not checked here. A
//! registered device then sends `Hello`; a second device gets "busy", different versions get
//! the host's versions.

use std::{
    fmt,
    future::Future,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use iroh::{
    Endpoint, PublicKey, RelayUrl,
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
    close::{self, CloseLink},
    code::{PairCode, Pairing, Redeem, Secret},
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT},
    hello::HelloReply,
    net::{CloseCode, LinkError, Options, PAIR_ALPN, REMOTE_ALPN},
    session::{Session, close_after_answer},
    store::{DirLock, Peer, PeerList, Standing, Store},
    update::{self, Ask, Greeting, Offer, UpdateLink},
};

/// What the host tells the screen.
#[derive(Debug)]
pub enum HostEvent {
    /// A device redeemed the code and was registered ("〈名前〉を登録しました").
    Paired(Peer),
    /// A registered device connected and passed `Hello`.
    Session(Session),
    /// A registered device whose version differs asked to update this one, or to watch the
    /// update going on ([`crate::update`]). Only while the screen offers it
    /// ([`Host::set_update_offer`]).
    Update(UpdateLink),
    /// A registered device asks this one to close a song, to go on with it there
    /// ([`crate::close`]). It takes no place: a device operating this one goes on meanwhile.
    Close(CloseLink),
}

/// How many incoming connections the gate let through or refused, and how many streams the
/// host accepted (for tests: a refused key must leave the last at zero).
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
    /// The code was right, and the host could not write its list: nothing was registered,
    /// and the code is used up.
    NotSaved,
}

#[derive(Debug, Default)]
struct HostState {
    allowed: PeerList,
    /// Whether remote links are accepted at all.
    accepting: bool,
    /// The open code, with a number so an old timer does not close a newer code.
    pairing: Option<(u64, Pairing)>,
    generation: u64,
    /// Incoming connections of registered keys, so revoking or turning accepting off closes
    /// them.
    conns: Vec<(PublicKey, WeakConnectionHandle)>,
    /// The device operating the host.
    active: Option<(PublicKey, WeakConnectionHandle)>,
    /// Whether, and how, this device can be updated from a device whose version differs;
    /// `None`: not offered (the screen sets it).
    offer: Option<Offer>,
}

impl HostState {
    /// The protocols offered to new incoming connections.
    fn alpns(&self) -> Vec<Vec<u8>> {
        match (self.accepting, self.pairing.is_some()) {
            (false, _) => Vec::new(),
            (true, false) => vec![REMOTE_ALPN.to_vec()],
            (true, true) => vec![REMOTE_ALPN.to_vec(), PAIR_ALPN.to_vec()],
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Shared {
    state: Mutex<HostState>,
    passed: AtomicU64,
    refused: AtomicU64,
    streams: AtomicU64,
}

impl Shared {
    pub(crate) fn new(allowed: PeerList) -> Self {
        let shared = Shared::default();
        shared.lock().allowed = allowed;
        shared
    }

    fn lock(&self) -> MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn check(&self, conn: &Connection) -> Result<(), CloseCode> {
        let key = conn.remote_id();
        let mut st = self.lock();
        if !st.accepting {
            return Err(CloseCode::NotAccepting);
        }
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
            // Any key with the open code may pair, a revoked one included: it is registered
            // again.
            PAIR_ALPN => match &st.pairing {
                Some((_, p)) if p.live() => Ok(()),
                _ => Err(CloseCode::PairingClosed),
            },
            _ => Err(CloseCode::Protocol),
        }
    }
}

fn alive(w: &WeakConnectionHandle) -> bool {
    w.upgrade().is_some_and(|c| c.close_reason().is_none())
}

/// The check right after the handshake. Holds no endpoint, so no reference cycle.
#[derive(Debug)]
pub(crate) struct Gate(pub(crate) Arc<Shared>);

impl EndpointHooks for Gate {
    fn after_handshake<'a>(
        &'a self,
        conn: &'a Connection,
    ) -> impl Future<Output = AfterHandshakeOutcome> + Send + 'a {
        // iroh calls this for the connections this device opens too; those are its own
        // choice of host and are checked by the host at the other end.
        let outcome = if conn.side().is_client() {
            AfterHandshakeOutcome::Accept
        } else {
            match self.0.check(conn) {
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
    _lock: Arc<DirLock>,
}

/// The host side of a [`crate::Device`]. Accepting is off until [`Host::set_accepting`], or
/// on from the start when it was on as last saved ([`Host::save_accepting`]).
pub struct Host {
    ctx: Arc<Ctx>,
    events: tokio::sync::Mutex<mpsc::Receiver<HostEvent>>,
    accept_task: JoinHandle<()>,
    timer: Mutex<Option<AbortHandle>>,
    relay: Option<RelayUrl>,
    /// Held while whether devices may connect is saved: one save at a time.
    saving: Mutex<()>,
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("id", &self.ctx.endpoint.id().fmt_short().to_string())
            .field("accepting", &self.is_accepting())
            .finish_non_exhaustive()
    }
}

impl Host {
    pub(crate) fn new(
        endpoint: Endpoint,
        shared: Arc<Shared>,
        store: Store,
        options: Options,
        name: String,
        relay: Option<RelayUrl>,
        lock: Arc<DirLock>,
    ) -> Host {
        let (tx, rx) = mpsc::channel(16);
        let ctx = Arc::new(Ctx {
            endpoint,
            shared,
            store,
            events: tx,
            options,
            name,
            _lock: lock,
        });
        let accept_task = tokio::spawn(accept_loop(ctx.clone()));
        Host {
            ctx,
            events: tokio::sync::Mutex::new(rx),
            accept_task,
            timer: Mutex::new(None),
            relay,
            saving: Mutex::new(()),
        }
    }

    /// Whether remote links are accepted now.
    pub fn is_accepting(&self) -> bool {
        self.ctx.shared.lock().accepting
    }

    /// Turns accepting on or off with the endpoint left open. Off: no protocol is offered, so
    /// no device connects, registered or not; the open code is closed, and every incoming
    /// link is closed now. The links this device has to its own hosts stay open.
    pub fn set_accepting(&self, on: bool) {
        let closing = {
            let mut st = self.ctx.shared.lock();
            st.accepting = on;
            let closing = if on {
                Vec::new()
            } else {
                st.pairing = None;
                st.active = None;
                std::mem::take(&mut st.conns)
            };
            self.ctx.endpoint.set_alpns(st.alpns());
            closing
        };
        if !on {
            self.stop_timer();
        }
        for (_, w) in closing {
            if let Some(c) = w.upgrade() {
                c.close(CloseCode::NotAccepting.var(), b"");
            }
        }
    }

    /// Saves whether devices may connect, for the next start ([`crate::Device::start`]). It
    /// saves the state as it is once the save before it ended, so the last save written has
    /// the last change. It waits for the disk: not for the screen's thread.
    pub fn save_accepting(&self) -> Result<bool, LinkError> {
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        self.ctx.store.save_accepting(self.is_accepting())?;
        Ok(true)
    }

    /// Offers the update from a device whose version differs, telling how it stands; `None`
    /// withdraws it (that device is then shown only the versions, as by a host without it).
    pub fn set_update_offer(&self, offer: Option<Offer>) {
        self.ctx.shared.lock().offer = offer;
    }

    /// The registered devices.
    pub fn allowed(&self) -> PeerList {
        self.ctx.shared.lock().allowed.clone()
    }

    /// The device operating this one now, while one is connected.
    pub fn operator(&self) -> Option<Peer> {
        let st = self.ctx.shared.lock();
        match &st.active {
            Some((key, w)) if alive(w) => st.allowed.get(key).cloned(),
            _ => None,
        }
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
    /// [`Host::close_pairing`], by opening another or by turning accepting off.
    /// `xirius-pair/1` is offered only meanwhile. [`LinkError::NotAccepting`] while accepting is
    /// off.
    pub fn open_pairing(&self) -> Result<PairCode, LinkError> {
        let secret = Secret::generate()
            .map_err(|e| LinkError::Store(std::io::Error::other(e.to_string())))?;
        let lifetime = self.ctx.options.code_lifetime;
        let generation = {
            let mut st = self.ctx.shared.lock();
            if !st.accepting {
                return Err(LinkError::NotAccepting);
            }
            st.generation += 1;
            let g = st.generation;
            st.pairing = Some((g, Pairing::new(secret.clone(), lifetime)));
            self.ctx.endpoint.set_alpns(st.alpns());
            g
        };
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
        Ok(PairCode::new(
            self.ctx.endpoint.id(),
            secret,
            std::time::SystemTime::now() + lifetime,
            self.relay.clone(),
        ))
    }

    /// Closes the open code (the screen showing it was closed).
    pub fn close_pairing(&self) {
        self.stop_timer();
        self.ctx.end_pairing(None);
    }

    fn stop_timer(&self) {
        if let Some(t) = self.timer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.abort();
        }
    }

    /// Revokes a device: it is kept in the list, marked, and its open links are closed now. It
    /// can connect again only after redeeming a new code. `false` if it was not registered.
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

    /// The next pairing or session. `None` once the device is closed. Cancel-safe.
    pub async fn next_event(&self) -> Option<HostEvent> {
        self.events.lock().await.recv().await
    }

    /// The next event if one is waiting, without waiting (for a screen's timer).
    pub fn try_event(&self) -> Option<HostEvent> {
        self.events.try_lock().ok()?.try_recv().ok()
    }

    /// Stops accepting for good, before the endpoint is closed. Open links are left to the
    /// endpoint's close: the devices on them see the host go away and keep trying, rather than
    /// being told it stopped accepting.
    pub(crate) fn shut_down(&self) {
        {
            let mut st = self.ctx.shared.lock();
            st.accepting = false;
            st.pairing = None;
            self.ctx.endpoint.set_alpns(st.alpns());
        }
        self.stop_timer();
        self.accept_task.abort();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.accept_task.abort();
        self.stop_timer();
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
            self.endpoint.set_alpns(st.alpns());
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
        let (hello, ask, closing) = match timeout(wait, rx.read_json::<Greeting>()).await {
            // An answer belongs on an update's stream, never in the first message; one thing is
            // asked at a time; and what names no opening is no ask to close a song.
            Ok(Ok(Some(g)))
                if matches!(g.update, Some(Ask::Answer { .. }))
                    || (g.update.is_some() && g.close.is_some())
                    || g.close.as_ref().is_some_and(|c| !c.is_one()) =>
            {
                conn.close(CloseCode::Protocol.var(), b"");
                return;
            }
            Ok(Ok(Some(g))) => (g.hello, g.update, g.close),
            _ => {
                conn.close(CloseCode::Protocol.var(), b"");
                return;
            }
        };
        // Checked again here: the device may have been revoked since the gate.
        let standing = || {
            let st = self.shared.lock();
            match st.allowed.standing(&key) {
                _ if !st.accepting => Err(CloseCode::NotAccepting),
                Standing::Revoked => Err(CloseCode::Revoked),
                Standing::Unknown => Err(CloseCode::UnknownKey),
                Standing::Allowed => Ok((st.offer.clone(), st.allowed.get(&key).cloned())),
            }
        };
        if !self.options.hello.matches(&hello) {
            let (offer, peer) = match standing() {
                Ok(found) => found,
                Err(code) => {
                    conn.close(code.var(), b"");
                    return;
                }
            };
            let reply = HelloReply::Version {
                host: self.options.hello.clone(),
                update: offer.clone(),
            };
            if let (Some(ask), Some(_), Some(peer)) = (ask, offer, peer) {
                if tx.write_json(&reply).await.is_err() {
                    return;
                }
                let link = update::serve(conn, tx, rx, peer, ask, wait);
                let _ = self.events.send(HostEvent::Update(link)).await;
                return;
            }
            let _ = tx.write_json(&reply).await;
            let _ = tx.get_mut().finish();
            close_after_answer(&conn, CloseCode::Version, wait).await;
            return;
        }
        if ask.is_some() {
            // Nothing to update: the device connects again without asking.
            let reply = HelloReply::Current {
                host: self.options.hello.clone(),
            };
            let _ = tx.write_json(&reply).await;
            let _ = tx.get_mut().finish();
            close_after_answer(&conn, CloseCode::Normal, wait).await;
            return;
        }
        // Before the one operating device is looked at: this one does not operate the host, so
        // it neither finds it busy nor takes the other's place.
        if let Some(closing) = closing {
            let peer = match standing() {
                Ok((_, Some(peer))) => peer,
                Ok((_, None)) => return conn.close(CloseCode::UnknownKey.var(), b""),
                Err(code) => return conn.close(code.var(), b""),
            };
            let reply = HelloReply::Closing {
                host: self.options.hello.clone(),
            };
            if tx.write_json(&reply).await.is_err() {
                return;
            }
            let link = close::serve(conn, tx, rx, peer, closing);
            let _ = self.events.send(HostEvent::Close(link)).await;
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
                _ if !st.accepting => Decision::Refuse(CloseCode::NotAccepting),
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

        let paired = {
            let mut st = self.shared.lock();
            let redeemed = match st.pairing.as_mut() {
                None => Redeem::Closed,
                Some((_, p)) => p.redeem(&secret),
            };
            match redeemed {
                Redeem::Accepted => {
                    st.pairing = None;
                    // A revoked key that brought the code is registered again.
                    let before = st.allowed.clone();
                    let peer = st.allowed.add(key, &request.name, None).clone();
                    let saved = self.store.save_allowed(&st.allowed);
                    if saved.is_err() {
                        // Not saved, so not registered: the list on disk is the truth.
                        st.allowed = before;
                    }
                    self.endpoint.set_alpns(st.alpns());
                    saved.map(|()| peer).map_err(|_| PairReply::NotSaved)
                }
                Redeem::Wrong => Err(PairReply::Refused),
                Redeem::Closed => {
                    st.pairing = None;
                    self.endpoint.set_alpns(st.alpns());
                    Err(PairReply::Refused)
                }
            }
        };
        secret.zeroize();
        let reply = match &paired {
            Ok(_) => PairReply::Accepted {
                name: self.name.clone(),
            },
            Err(refused) => refused.clone(),
        };
        let _ = tx.write_json(&reply).await;
        let _ = tx.get_mut().finish();
        close_after_answer(&conn, CloseCode::Normal, wait).await;
        if let Ok(peer) = paired {
            let _ = self.events.send(HostEvent::Paired(peer)).await;
        }
    }
}

async fn accept_loop(ctx: Arc<Ctx>) {
    while let Some(incoming) = ctx.endpoint.accept().await {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            // A refused connection ends here: the gate closed it during `incoming`, or no
            // protocol was offered.
            if let Ok(conn) = incoming.await {
                ctx.handle(conn).await;
            }
        });
    }
}
