//! Operating hosts: this device's side of the links it opens.

use std::{
    collections::HashMap,
    fmt,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::SystemTime,
};

use iroh::{
    Endpoint, EndpointAddr, PublicKey,
    endpoint::{ConnectError, ConnectingError, Connection, ConnectionError},
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

use crate::{
    close::{self, CloseHandle, CloseState, Without},
    code::PairCode,
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT},
    hello::{Hello, HelloReply},
    host::{PairReply, PairRequest},
    net::{CloseCode, LinkError, Options, PAIR_ALPN, REMOTE_ALPN},
    proto::Answer,
    session::{Closed, Session},
    state::{LinkState, OfflineReason},
    store::{DirLock, Peer, PeerList, Store},
    update::{Ask, Greeting, Offer, Step, UpdateState},
};

/// Why redeeming a pairing code failed. Holds none of the code.
#[derive(Debug)]
pub enum PairError {
    /// The host has a code open, and this is not it.
    Wrong,
    /// The code ran out (by when it says it stops).
    Expired,
    /// The host has no code open before this one ran out: it was used, closed on the host
    /// (another made, the screen left) or closed by wrong secrets, or the host is not accepting.
    Used,
    /// The code was right, and the host could not register this device.
    NotSaved,
    /// The host could not be reached.
    Unreachable,
    Link(LinkError),
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairError::Wrong => f.write_str(
                "接続コードが違います。ホストに出ている接続コードを確かめてください",
            ),
            PairError::Expired => f.write_str(
                "接続コードの期限が切れています。ホストで新しいコードを作ってください",
            ),
            PairError::Used => f.write_str(
                "接続コードは使用済みか、ホストで閉じられています。ホストで新しいコードを作ってください",
            ),
            PairError::NotSaved => f.write_str(
                "ホストでこの PC を登録できませんでした。ホストで新しいコードを作ってください",
            ),
            PairError::Unreachable => f.write_str("ホストにつながりません"),
            PairError::Link(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PairError {}

impl From<LinkError> for PairError {
    fn from(e: LinkError) -> Self {
        PairError::Link(e)
    }
}

struct Inner {
    endpoint: Endpoint,
    store: Store,
    hosts: Mutex<PeerList>,
    direct: Mutex<HashMap<PublicKey, Vec<SocketAddr>>>,
    /// What each host whose version differs last said of its update from here.
    offers: Mutex<HashMap<PublicKey, Option<Offer>>>,
    options: Options,
    name: String,
    _lock: Arc<DirLock>,
}

/// The side of a [`crate::Device`] that operates hosts. Cloned freely.
#[derive(Clone)]
pub struct Guest {
    inner: Arc<Inner>,
}

impl fmt::Debug for Guest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guest")
            .field("id", &self.inner.endpoint.id().fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Guest {
    /// `name` is sent to hosts when pairing.
    pub(crate) fn new(
        endpoint: Endpoint,
        store: Store,
        hosts: PeerList,
        options: Options,
        name: String,
        lock: Arc<DirLock>,
    ) -> Guest {
        Guest {
            inner: Arc::new(Inner {
                endpoint,
                store,
                hosts: Mutex::new(hosts),
                direct: Mutex::new(HashMap::new()),
                offers: Mutex::new(HashMap::new()),
                options,
                name,
                _lock: lock,
            }),
        }
    }

    /// The hosts this device can operate.
    pub fn hosts(&self) -> PeerList {
        lock(&self.inner.hosts).clone()
    }

    /// Takes a host off the list. `false` if it was not on it.
    pub fn forget(&self, host: &PublicKey) -> Result<bool, LinkError> {
        let mut hosts = lock(&self.inner.hosts);
        let before = hosts.clone();
        if !hosts.remove(host) {
            return Ok(false);
        }
        if let Err(e) = self.inner.store.save_hosts(&hosts) {
            *hosts = before;
            return Err(e.into());
        }
        Ok(true)
    }

    /// Adds a direct address to try for a host (same network, tests).
    pub fn add_direct_address(&self, host: PublicKey, addr: SocketAddr) {
        let mut direct = lock(&self.inner.direct);
        let list = direct.entry(host).or_default();
        if !list.contains(&addr) {
            list.push(addr);
        }
    }

    /// Redeems a pairing code and adds the host to the list.
    pub async fn pair(&self, code: &PairCode) -> Result<Peer, PairError> {
        let inner = &self.inner;
        let addr = inner.addr_of(code.host(), code.relay().cloned());
        let wait = inner.options.handshake_timeout;
        // The host keeps no code that ended: when this one says it stops tells why.
        let ended = || {
            if code.ran_out(SystemTime::now()) {
                PairError::Expired
            } else {
                PairError::Used
            }
        };
        let conn = match timeout(
            inner.options.connect_timeout,
            inner.endpoint.connect(addr, PAIR_ALPN),
        )
        .await
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(e)) if refused(&e) => return Err(ended()),
            _ => return Err(PairError::Unreachable),
        };
        let request = PairRequest {
            secret: data_encoding::BASE64URL_NOPAD.encode(code.secret().as_bytes()),
            name: inner.name.clone(),
        };
        let answer = timeout(wait, async {
            let (send, recv) = conn.open_bi().await.map_err(|_| LinkError::Closed)?;
            let mut tx = FrameWriter::new(send, HANDSHAKE_LIMIT);
            let mut rx = FrameReader::new(recv, HANDSHAKE_LIMIT);
            tx.write_json(&request).await?;
            Ok::<_, LinkError>(rx.read_json::<PairReply>().await?)
        })
        .await;
        drop(request);
        let closed_by_host = conn.close_reason().as_ref().and_then(CloseCode::of);
        conn.close(CloseCode::Normal.var(), b"");
        match answer {
            Ok(Ok(Some(PairReply::Accepted { name }))) => {
                let mut hosts = lock(&inner.hosts);
                let before = hosts.clone();
                let peer = hosts.add(code.host(), &name, code.relay().cloned()).clone();
                if let Err(e) = inner.store.save_hosts(&hosts) {
                    *hosts = before;
                    return Err(LinkError::from(e).into());
                }
                Ok(peer)
            }
            // A code was open: this one is not it, unless it ran out on the way.
            Ok(Ok(Some(PairReply::Refused))) => Err(match ended() {
                PairError::Expired => PairError::Expired,
                _ => PairError::Wrong,
            }),
            Ok(Ok(Some(PairReply::NotSaved))) => Err(PairError::NotSaved),
            _ => match closed_by_host {
                Some(CloseCode::PairingClosed | CloseCode::Revoked) => Err(ended()),
                _ => Err(PairError::Unreachable),
            },
        }
    }

    /// Starts linking to a registered host, reconnecting until stopped, refused or the versions
    /// differ. Sessions arrive on [`LinkHandle::next_session`].
    pub fn connect(&self, host: PublicKey) -> LinkHandle {
        let (state_tx, state_rx) = watch::channel(LinkState::Connecting);
        let (session_tx, session_rx) = mpsc::channel(1);
        let (stop_tx, stop_rx) = watch::channel(false);
        let (retry_tx, retry_rx) = watch::channel(None);
        tokio::spawn(run(
            self.inner.clone(),
            host,
            state_tx,
            retry_tx,
            session_tx,
            stop_rx,
        ));
        LinkHandle {
            state: state_rx,
            retry: retry_rx,
            sessions: session_rx,
            stop: stop_tx,
        }
    }

    /// What `host` said of its update from here when it last answered that its version
    /// differs: `None` before it did, or from a host that cannot be updated from here.
    pub fn update_offer(&self, host: &PublicKey) -> Option<Offer> {
        lock(&self.inner.offers).get(host).cloned().flatten()
    }

    /// Asks `host`, whose version differs, to update itself ([`Ask::Start`]), or watches the
    /// update going on there ([`Ask::Watch`]). One attempt, not retried: the screen decides
    /// whether to ask again.
    pub fn update(&self, host: PublicKey, ask: Ask) -> UpdateHandle {
        let (state_tx, state_rx) = watch::channel(UpdateState::Connecting);
        let (answer_tx, answer_rx) = mpsc::channel(1);
        let (stop_tx, stop_rx) = watch::channel(false);
        tokio::spawn(run_update(
            self.inner.clone(),
            host,
            ask,
            state_tx,
            answer_rx,
            stop_rx,
        ));
        UpdateHandle {
            state: state_rx,
            answers: answer_tx,
            stop: stop_tx,
        }
    }

    /// Asks `host` to close the song it has open as `opening` (its mark in the song's folder
    /// says so) and to hand it over ([`crate::close`]). One attempt, given up after
    /// [`Options::attempt_timeout`] while the host is not reached, and once it is after
    /// [`Options::handshake_timeout`] without a word: the song is then opened from what is in
    /// the folder.
    pub fn close_song(&self, host: PublicKey, opening: &str) -> CloseHandle {
        let (state_tx, state) = watch::channel(CloseState::Connecting);
        let (stop, mut stop_rx) = watch::channel(false);
        let inner = self.inner.clone();
        let ask = close::Ask {
            opening: opening.to_owned(),
        };
        tokio::spawn(async move {
            let end = tokio::select! {
                end = inner.close_song(host, ask, &state_tx) => end,
                _ = stopped(&mut stop_rx) => CloseState::Without(Without::Stopped),
            };
            state_tx.send_replace(end);
        });
        CloseHandle { state, stop }
    }
}

/// An update asked of a host, or watched there.
#[derive(Debug)]
pub struct UpdateHandle {
    state: watch::Receiver<UpdateState>,
    answers: mpsc::Sender<Answer>,
    stop: watch::Sender<bool>,
}

impl UpdateHandle {
    /// Where it is now.
    pub fn state(&self) -> UpdateState {
        self.state.borrow().clone()
    }

    /// The state, to wait on changes.
    pub fn watch(&self) -> watch::Receiver<UpdateState> {
        self.state.clone()
    }

    /// Answers the host's [`Step::Unsaved`]. `false` if it could not go (the link is gone, or
    /// an answer is still on its way).
    pub fn answer(&self, choice: Answer) -> bool {
        self.answers.try_send(choice).is_ok()
    }

    /// Stops watching; the host goes on with an update it started.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}

impl Drop for UpdateHandle {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

async fn run_update(
    inner: Arc<Inner>,
    host: PublicKey,
    ask: Ask,
    state: watch::Sender<UpdateState>,
    mut answers: mpsc::Receiver<Answer>,
    mut stop: watch::Receiver<bool>,
) {
    let addr = inner.addr_of(host, None);
    let conn = tokio::select! {
        c = timeout(inner.options.connect_timeout, inner.endpoint.connect(addr, REMOTE_ALPN)) => c,
        _ = stopped(&mut stop) => return,
    };
    let conn = match conn {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) => {
            state.send_replace(match CloseCode::of_connect(&e) {
                Some(CloseCode::UnknownKey | CloseCode::Revoked) => UpdateState::Refused,
                _ => UpdateState::Ended { last: None },
            });
            return;
        }
        Err(_) => {
            state.send_replace(UpdateState::Ended { last: None });
            return;
        }
    };
    let greeting = Greeting {
        hello: inner.options.hello.clone(),
        update: Some(ask),
        close: None,
    };
    let answer = timeout(inner.options.handshake_timeout, async {
        let (send, recv) = conn.open_bi().await.map_err(|_| LinkError::Closed)?;
        let mut tx = FrameWriter::new(send, HANDSHAKE_LIMIT);
        let mut rx = FrameReader::new(recv, HANDSHAKE_LIMIT);
        tx.write_json(&greeting).await?;
        let reply = rx.read_json::<HelloReply>().await?;
        Ok::<_, LinkError>((tx, rx, reply))
    })
    .await;
    let (mut tx, mut rx) = match answer {
        Ok(Ok((
            tx,
            rx,
            Some(HelloReply::Version {
                update: Some(offer),
                ..
            }),
        ))) => {
            lock(&inner.offers).insert(host, Some(offer.clone()));
            state.send_replace(UpdateState::Taken(offer));
            (tx, rx)
        }
        other => {
            let closed_by = conn.close_reason().as_ref().and_then(CloseCode::of);
            conn.close(CloseCode::Normal.var(), b"");
            state.send_replace(match other {
                Ok(Ok((_, _, Some(HelloReply::Version { host: theirs, .. })))) => {
                    lock(&inner.offers).insert(host, None);
                    UpdateState::NotOffered { host: theirs }
                }
                // A host of this version: there is nothing to update.
                Ok(Ok((_, _, Some(HelloReply::Current { host: theirs }))))
                | Ok(Ok((_, _, Some(HelloReply::Ok { host: theirs })))) => {
                    UpdateState::Current { host: theirs }
                }
                _ => match closed_by {
                    Some(CloseCode::UnknownKey | CloseCode::Revoked) => UpdateState::Refused,
                    _ => UpdateState::Ended { last: None },
                },
            });
            return;
        }
    };
    // The host's steps are read by a task of their own, so an answer sent meanwhile never
    // cuts a frame in half.
    let (step_tx, mut step_rx) = mpsc::channel::<Option<Step>>(8);
    let reader = tokio::spawn(async move {
        loop {
            match rx.read_json::<Step>().await {
                Ok(Some(step)) => {
                    if step_tx.send(Some(step)).await.is_err() {
                        return;
                    }
                }
                _ => {
                    let _ = step_tx.send(None).await;
                    return;
                }
            }
        }
    });
    let mut last: Option<Step> = None;
    loop {
        tokio::select! {
            step = step_rx.recv() => match step.flatten() {
                Some(step) => {
                    last = Some(step.clone());
                    state.send_replace(UpdateState::Step(step));
                }
                None => break,
            },
            Some(choice) = answers.recv() => {
                if tx.write_json(&Ask::Answer { choice }).await.is_err() {
                    break;
                }
            }
            _ = stopped(&mut stop) => break,
        }
    }
    reader.abort();
    conn.close(CloseCode::Normal.var(), b"");
    state.send_replace(UpdateState::Ended { last });
}

/// Whether the host itself turned the connection down (rather than not being reached).
fn refused(e: &ConnectError) -> bool {
    let conn_err = match e {
        ConnectError::Connection { source, .. }
        | ConnectError::Connecting {
            source: ConnectingError::ConnectionError { source, .. },
            ..
        } => source,
        _ => return false,
    };
    matches!(
        conn_err,
        ConnectionError::ConnectionClosed(_) | ConnectionError::ApplicationClosed(_)
    )
}

impl Inner {
    fn addr_of(&self, host: PublicKey, relay: Option<iroh::RelayUrl>) -> EndpointAddr {
        let mut addr = EndpointAddr::new(host);
        let relay = relay.or_else(|| lock(&self.hosts).get(&host).and_then(|p| p.relay.clone()));
        if let Some(relay) = relay {
            addr = addr.with_relay_url(relay);
        }
        for ip in lock(&self.direct).get(&host).into_iter().flatten() {
            addr = addr.with_ip_addr(*ip);
        }
        addr
    }

    /// One ask to close a song, to its end.
    async fn close_song(
        &self,
        host: PublicKey,
        ask: close::Ask,
        state: &watch::Sender<CloseState>,
    ) -> CloseState {
        let without = |code: Option<CloseCode>| {
            CloseState::Without(match code {
                Some(CloseCode::UnknownKey | CloseCode::Revoked) => Without::NotRegistered,
                _ => Without::NotReached,
            })
        };
        let greeting = Greeting {
            hello: self.options.hello.clone(),
            update: None,
            close: Some(ask),
        };
        // Reaching the host is bounded as one attempt of a link is, its answer included.
        let reached = timeout(self.options.attempt_timeout, async {
            let conn = match self
                .endpoint
                .connect(self.addr_of(host, None), REMOTE_ALPN)
                .await
            {
                Ok(conn) => Leaving(conn),
                Err(e) => return Err(without(CloseCode::of_connect(&e))),
            };
            let answer = async {
                let (send, recv) = conn.0.open_bi().await.map_err(|_| LinkError::Closed)?;
                let mut tx = FrameWriter::new(send, HANDSHAKE_LIMIT);
                let mut rx = FrameReader::new(recv, HANDSHAKE_LIMIT);
                tx.write_json(&greeting).await?;
                let reply = rx.read_json::<HelloReply>().await?;
                Ok::<_, LinkError>((tx, rx, reply))
            }
            .await;
            match answer {
                Ok((tx, rx, Some(HelloReply::Closing { .. }))) => Ok((conn, tx, rx)),
                Ok((_, _, Some(HelloReply::Version { .. }))) => {
                    Err(CloseState::Without(Without::Version))
                }
                _ => Err(without(
                    conn.0.close_reason().as_ref().and_then(CloseCode::of),
                )),
            }
        })
        .await;
        // `tx` is only held: a stream let go would tell the host the device left.
        let (_conn, _tx, mut rx) = match reached {
            Ok(Ok(reached)) => reached,
            Ok(Err(end)) => return end,
            Err(_) => return CloseState::Without(Without::NotReached),
        };
        state.send_replace(CloseState::Closing);
        close::take(&mut rx, self.options.handshake_timeout, state).await
    }

    async fn attempt(&self, host: PublicKey) -> Attempt {
        let addr = self.addr_of(host, None);
        // The whole attempt is bounded by the caller ([`Options::attempt_timeout`]).
        let conn = match self.endpoint.connect(addr, REMOTE_ALPN).await {
            Ok(conn) => conn,
            Err(e) => return Attempt::from_code(CloseCode::of_connect(&e)),
        };
        let hello = self.options.hello.clone();
        let answer = timeout(self.options.handshake_timeout, async {
            let (send, recv) = conn.open_bi().await.map_err(|_| LinkError::Closed)?;
            let mut tx = FrameWriter::new(send, HANDSHAKE_LIMIT);
            let mut rx = FrameReader::new(recv, HANDSHAKE_LIMIT);
            tx.write_json(&hello).await?;
            let reply = rx.read_json::<HelloReply>().await?;
            Ok::<_, LinkError>((tx, rx, reply))
        })
        .await;
        match answer {
            Ok(Ok((tx, rx, Some(HelloReply::Ok { host: theirs })))) => {
                {
                    let mut hosts = lock(&self.hosts);
                    hosts.touch(&host);
                    // Only the last time seen is lost if this fails.
                    let _ = self.store.save_hosts(&hosts);
                }
                let link = conn.clone();
                Attempt::Ready(Box::new(Session::new(conn, tx, rx, theirs)), link)
            }
            Ok(Ok((
                _,
                _,
                Some(HelloReply::Version {
                    host: theirs,
                    update,
                }),
            ))) => {
                conn.close(CloseCode::Normal.var(), b"");
                lock(&self.offers).insert(host, update);
                Attempt::Version(theirs)
            }
            Ok(Ok((_, _, Some(HelloReply::Busy)))) => {
                conn.close(CloseCode::Normal.var(), b"");
                Attempt::Busy
            }
            _ => {
                let code = conn.close_reason().as_ref().and_then(CloseCode::of);
                conn.close(CloseCode::Normal.var(), b"");
                Attempt::from_code(code)
            }
        }
    }
}

/// A connection closed however the work on it ends, given up in the middle included.
struct Leaving(Connection);

impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.close(CloseCode::Normal.var(), b"");
    }
}

enum Attempt {
    Ready(Box<Session>, Connection),
    Refused,
    Version(Hello),
    Busy,
    Failed,
}

impl Attempt {
    fn from_code(code: Option<CloseCode>) -> Attempt {
        match code {
            Some(CloseCode::UnknownKey | CloseCode::Revoked) => Attempt::Refused,
            Some(CloseCode::Busy) => Attempt::Busy,
            _ => Attempt::Failed,
        }
    }
}

/// A link to one host: its state for the screen, and its sessions.
#[derive(Debug)]
pub struct LinkHandle {
    state: watch::Receiver<LinkState>,
    retry: watch::Receiver<Option<std::time::Instant>>,
    sessions: mpsc::Receiver<Session>,
    stop: watch::Sender<bool>,
}

impl LinkHandle {
    /// The state now.
    pub fn state(&self) -> LinkState {
        self.state.borrow().clone()
    }

    /// When the next attempt starts, while [`LinkState::Reconnecting`] waits for it.
    pub fn retry_at(&self) -> Option<std::time::Instant> {
        *self.retry.borrow()
    }

    /// The state, to wait on changes.
    pub fn watch(&self) -> watch::Receiver<LinkState> {
        self.state.clone()
    }

    /// The next session: the first, and one after each reconnection. `None` once the link has
    /// stopped trying.
    pub async fn next_session(&mut self) -> Option<Session> {
        self.sessions.recv().await
    }

    /// The next session if one is waiting, without waiting (for a screen's timer).
    pub fn try_session(&mut self) -> Option<Session> {
        self.sessions.try_recv().ok()
    }

    /// Stops trying and closes the link.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

async fn run(
    inner: Arc<Inner>,
    host: PublicKey,
    state: watch::Sender<LinkState>,
    retry: watch::Sender<Option<std::time::Instant>>,
    sessions: mpsc::Sender<Session>,
    mut stop: watch::Receiver<bool>,
) {
    let first = inner.options.retry_first;
    let mut delay = first;
    // The attempts that failed since the link was up, or was asked for.
    let mut attempt: u32 = 0;
    let end = loop {
        // One attempt has a bound, Hello and its answer included: a host that is back is
        // reached by the next one, not after a long wait on one made while it was gone.
        let outcome = tokio::select! {
            o = timeout(inner.options.attempt_timeout, inner.attempt(host)) => {
                o.unwrap_or(Attempt::Failed)
            }
            _ = stopped(&mut stop) => break LinkState::Offline(OfflineReason::Stopped),
        };
        match outcome {
            Attempt::Ready(session, conn) => {
                attempt = 0;
                delay = first;
                state.send_replace(LinkState::Ready);
                if sessions.send(*session).await.is_err() {
                    conn.close(CloseCode::Normal.var(), b"");
                    break LinkState::Offline(OfflineReason::Stopped);
                }
                let why = tokio::select! {
                    e = conn.closed() => Closed::from(&e),
                    _ = stopped(&mut stop) => {
                        conn.close(CloseCode::Normal.var(), b"");
                        break LinkState::Offline(OfflineReason::Stopped);
                    }
                };
                match why {
                    Closed::By(CloseCode::UnknownKey | CloseCode::Revoked) => {
                        break LinkState::Refused;
                    }
                    Closed::By(CloseCode::Replaced) => {
                        break LinkState::Offline(OfflineReason::Replaced);
                    }
                    Closed::By(CloseCode::NotAccepting) => {
                        break LinkState::Offline(OfflineReason::NotAccepting);
                    }
                    Closed::By(CloseCode::TakenBack) => {
                        break LinkState::Offline(OfflineReason::TakenBack);
                    }
                    // The host operates another device now.
                    Closed::By(CloseCode::Busy) => break LinkState::Offline(OfflineReason::Busy),
                    Closed::Locally => break LinkState::Offline(OfflineReason::Stopped),
                    _ => {}
                }
            }
            Attempt::Refused => break LinkState::Refused,
            Attempt::Version(theirs) => {
                break LinkState::Version {
                    host: theirs,
                    local: inner.options.hello.clone(),
                };
            }
            Attempt::Busy => break LinkState::Offline(OfflineReason::Busy),
            // A host not accepting offers no protocol, which looks like any failed attempt:
            // it is tried again, and connects once the host accepts again. Only a link that
            // was open is told the host stopped accepting.
            Attempt::Failed if inner.endpoint.is_closed() => {
                break LinkState::Offline(OfflineReason::Stopped);
            }
            Attempt::Failed => attempt += 1,
        }
        state.send_replace(LinkState::Reconnecting { attempt });
        retry.send_replace(Some(std::time::Instant::now() + delay));
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stopped(&mut stop) => break LinkState::Offline(OfflineReason::Stopped),
        }
        retry.send_replace(None);
        delay = (delay * 2).min(inner.options.retry_max);
    };
    state.send_replace(end);
}
