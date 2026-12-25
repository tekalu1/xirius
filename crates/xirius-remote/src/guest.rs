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
    code::PairCode,
    frame::{FrameReader, FrameWriter, HANDSHAKE_LIMIT},
    hello::{Hello, HelloReply},
    host::{PairReply, PairRequest},
    net::{CloseCode, LinkError, Options, PAIR_ALPN, REMOTE_ALPN},
    session::{Closed, Session},
    state::{LinkState, OfflineReason},
    store::{DirLock, Peer, PeerList, Store},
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

    async fn attempt(&self, host: PublicKey) -> Attempt {
        let addr = self.addr_of(host, None);
        let conn = match timeout(
            self.options.connect_timeout,
            self.endpoint.connect(addr, REMOTE_ALPN),
        )
        .await
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(e)) => return Attempt::from_code(CloseCode::of_connect(&e)),
            Err(_) => return Attempt::Failed,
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
            Ok(Ok((_, _, Some(HelloReply::Version { host: theirs })))) => {
                conn.close(CloseCode::Normal.var(), b"");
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
    let mut attempt: u32 = 0;
    let end = loop {
        state.send_replace(if attempt == 0 {
            LinkState::Connecting
        } else {
            LinkState::Reconnecting { attempt }
        });
        let outcome = tokio::select! {
            o = inner.attempt(host) => o,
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
            Attempt::Failed => {}
        }
        attempt += 1;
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
