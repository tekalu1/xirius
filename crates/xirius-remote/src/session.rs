//! An open link between a host and a registered device, after `Hello`.
//!
//! - the operation stream: one bidirectional stream of frames, in order ([`Session::tx`],
//!   [`Session::rx`]);
//! - latest-only values: a unidirectional stream on which only the newest value waits to be
//!   sent ([`Link::latest`]);
//! - large items: one unidirectional stream each ([`Link::send_bulk`]);
//! - datagrams, not resent ([`Link::send_datagram`]).
//!
//! What the frames hold is left to the next work.

use std::{fmt, sync::Arc, time::Duration};

use bytes::Bytes;
use iroh::{
    PublicKey,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use tokio::{
    sync::{Mutex, mpsc, watch},
    task::{AbortHandle, JoinHandle},
    time::timeout,
};

use crate::{
    frame::{FrameReader, FrameWriter, SESSION_LIMIT},
    hello::Hello,
    net::{CloseCode, LinkError},
};

const KIND_LATEST: u8 = 1;
const KIND_BULK: u8 = 2;
/// Unidirectional streams of another kind, without a kind in time, or broken, are stopped with
/// this code.
const STOP_UNREAD: u32 = 1;
/// How long a new unidirectional stream may take to send its kind.
const KIND_WAIT: Duration = Duration::from_secs(10);
/// Streams sorted but not yet taken by [`Link::accept`].
const INBOUND_QUEUE: usize = 16;

/// The streams the other side opened, sorted by a task of the link's own so that one stream
/// slow to send its kind holds up no other.
struct Incoming {
    rx: Mutex<mpsc::Receiver<Inbound>>,
    sorter: AbortHandle,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        // The sorter holds the connection; once no link is left it must let go of it.
        self.sorter.abort();
    }
}

/// The connection under a session. Cloned freely; the link stays open while any clone or the
/// session exists, until [`Link::close`].
#[derive(Clone)]
pub struct Link {
    conn: Connection,
    incoming: Arc<Incoming>,
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link")
            .field("peer", &self.conn.remote_id().fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

async fn sort_streams(conn: Connection, tx: mpsc::Sender<Inbound>) {
    while let Ok(mut recv) = conn.accept_uni().await {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut kind = [0u8; 1];
            let mut tag = [0u8; 8];
            let read = timeout(KIND_WAIT, async {
                recv.read_exact(&mut kind).await?;
                if kind[0] == KIND_BULK {
                    recv.read_exact(&mut tag).await?;
                }
                Ok::<(), iroh::endpoint::ReadExactError>(())
            })
            .await;
            let inbound = match read {
                Ok(Ok(())) if kind[0] == KIND_LATEST => Inbound::Latest(LatestReceiver {
                    rx: FrameReader::new(recv, SESSION_LIMIT),
                }),
                Ok(Ok(())) if kind[0] == KIND_BULK => Inbound::Bulk(BulkReceiver {
                    tag: u64::from_be_bytes(tag),
                    rx: FrameReader::new(recv, SESSION_LIMIT),
                }),
                _ => {
                    let _ = recv.stop(VarInt::from_u32(STOP_UNREAD));
                    return;
                }
            };
            let _ = tx.send(inbound).await;
        });
    }
}

impl Link {
    pub(crate) fn new(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel(INBOUND_QUEUE);
        let sorter = tokio::spawn(sort_streams(conn.clone(), tx)).abort_handle();
        Link {
            conn,
            incoming: Arc::new(Incoming {
                rx: Mutex::new(rx),
                sorter,
            }),
        }
    }

    /// The other device's key.
    pub fn peer(&self) -> PublicKey {
        self.conn.remote_id()
    }

    /// Sends a datagram (sound, meters). Not resent; may be dropped on the way.
    pub fn send_datagram(&self, data: Bytes) -> Result<(), LinkError> {
        self.conn.send_datagram(data).map_err(|_| LinkError::Closed)
    }

    /// The next datagram.
    pub async fn read_datagram(&self) -> Result<Bytes, LinkError> {
        self.conn
            .read_datagram()
            .await
            .map_err(|_| LinkError::Closed)
    }

    /// Whether the path used now goes through the relay server.
    pub fn relayed(&self) -> bool {
        self.conn
            .paths()
            .iter()
            .find(|p| p.is_selected())
            .is_some_and(|p| p.is_relay())
    }

    /// The round trip of the path in use, as the connection measured it; `None` while no path
    /// is chosen.
    pub fn rtt(&self) -> Option<std::time::Duration> {
        self.conn
            .paths()
            .iter()
            .find(|p| p.is_selected())
            .map(|p| p.rtt())
    }

    /// The largest datagram the path takes now, if datagrams are possible.
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.conn.max_datagram_size()
    }

    /// Opens a stream of values where only the newest waits to be sent (values changed while
    /// dragging). Dropping the sender ends the stream.
    pub async fn latest(&self) -> Result<LatestSender, LinkError> {
        let mut send = self.conn.open_uni().await.map_err(|_| LinkError::Closed)?;
        send.write_all(&[KIND_LATEST])
            .await
            .map_err(|_| LinkError::Closed)?;
        let (tx, mut rx) = watch::channel::<Option<Bytes>>(None);
        let task = tokio::spawn(async move {
            let mut w = FrameWriter::new(send, SESSION_LIMIT);
            while rx.changed().await.is_ok() {
                let value = rx.borrow_and_update().clone();
                if let Some(value) = value
                    && w.write(&value).await.is_err()
                {
                    return;
                }
            }
            let _ = w.get_mut().finish();
        });
        Ok(LatestSender { tx, task })
    }

    /// Sends one large item (the whole song, a plug-in's state) on a stream of its own, with
    /// `tag` ahead of it: the other side has the tag before the item, to tell what is arriving
    /// ([`BulkReceiver::tag`]). Not cancel-safe, like [`FrameWriter::write`]: call it from a
    /// task of its own.
    pub async fn send_bulk(&self, tag: u64, body: &[u8]) -> Result<(), LinkError> {
        let mut send = self.conn.open_uni().await.map_err(|_| LinkError::Closed)?;
        let mut head = [0u8; 9];
        head[0] = KIND_BULK;
        head[1..].copy_from_slice(&tag.to_be_bytes());
        send.write_all(&head).await.map_err(|_| LinkError::Closed)?;
        let mut w = FrameWriter::new(send, SESSION_LIMIT);
        w.write(body).await?;
        w.get_mut().finish().map_err(|_| LinkError::Closed)?;
        Ok(())
    }

    /// The next stream the other side opened with [`Link::latest`] or [`Link::send_bulk`].
    /// Returns as soon as the stream's kind is known; a large item is read afterwards with
    /// [`BulkReceiver::read`]. Streams of an unknown kind are stopped and skipped.
    /// Cancel-safe.
    pub async fn accept(&self) -> Result<Inbound, LinkError> {
        self.incoming
            .rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(LinkError::Closed)
    }

    /// Waits until the link closes, and says why.
    pub async fn closed(&self) -> Closed {
        Closed::from(&self.conn.closed().await)
    }

    /// Closes the link for both sides.
    pub fn close(&self) {
        self.close_with(CloseCode::Normal);
    }

    /// Closes the link for both sides, saying why. A link closed already keeps the reason it
    /// closed with: closing it again here would turn the other side's code into "closed
    /// here" for whoever reads it next.
    pub fn close_with(&self, code: CloseCode) {
        if self.conn.close_reason().is_none() {
            self.conn.close(code.var(), b"");
        }
    }
}

/// Why a link closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// By the other side, with one of the link's codes.
    By(CloseCode),
    /// By this side.
    Locally,
    /// The path was lost (timeout, reset, another code).
    Lost,
}

impl From<&iroh::endpoint::ConnectionError> for Closed {
    fn from(e: &iroh::endpoint::ConnectionError) -> Self {
        use iroh::endpoint::ConnectionError;
        match (e, CloseCode::of(e)) {
            (_, Some(code)) => Closed::By(code),
            (ConnectionError::LocallyClosed, _) => Closed::Locally,
            _ => Closed::Lost,
        }
    }
}

/// The sending half of a latest-only stream.
#[derive(Debug)]
pub struct LatestSender {
    tx: watch::Sender<Option<Bytes>>,
    task: JoinHandle<()>,
}

impl LatestSender {
    /// Replaces whatever was waiting to be sent.
    pub fn send(&self, value: impl Into<Bytes>) {
        self.tx.send_replace(Some(value.into()));
    }

    /// Whether the stream still sends (false once the link closed).
    pub fn is_open(&self) -> bool {
        !self.task.is_finished()
    }
}

/// The receiving half of a latest-only stream.
#[derive(Debug)]
pub struct LatestReceiver {
    rx: FrameReader<RecvStream>,
}

impl LatestReceiver {
    /// The next value, or `None` once the sender ended the stream. Cancel-safe: a value read
    /// halfway is finished by the next call.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        Ok(self.rx.read().await?)
    }
}

/// A stream the other side opened.
#[derive(Debug)]
pub enum Inbound {
    Latest(LatestReceiver),
    Bulk(BulkReceiver),
}

/// One large item on its way. [`BulkReceiver::read`] takes as long as up to 64 MiB takes to
/// arrive: call it from a task of its own, not from the loop that reads the operation stream.
#[derive(Debug)]
pub struct BulkReceiver {
    tag: u64,
    rx: FrameReader<RecvStream>,
}

impl BulkReceiver {
    /// What the sender said the item is ([`Link::send_bulk`]).
    pub fn tag(&self) -> u64 {
        self.tag
    }

    /// The whole item. `seen` is told how much of it has arrived, as sent, and of how much,
    /// each time more of it does.
    pub async fn read(mut self, seen: impl FnMut(usize, usize)) -> Result<Vec<u8>, LinkError> {
        match self.rx.read_seen(seen).await {
            Ok(Some(body)) => Ok(body),
            Ok(None) => Err(LinkError::Closed),
            Err(e) => {
                let _ = self.rx.get_mut().stop(VarInt::from_u32(STOP_UNREAD));
                Err(e.into())
            }
        }
    }
}

/// A link that passed `Hello`: the other device is registered and runs the same versions.
pub struct Session {
    /// Writes the operation stream.
    pub tx: FrameWriter<SendStream>,
    /// Reads the operation stream.
    pub rx: FrameReader<RecvStream>,
    link: Link,
    hello: Hello,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("link", &self.link)
            .field("hello", &self.hello)
            .finish_non_exhaustive()
    }
}

impl Session {
    pub(crate) fn new(
        conn: Connection,
        mut tx: FrameWriter<SendStream>,
        mut rx: FrameReader<RecvStream>,
        hello: Hello,
    ) -> Self {
        tx.set_limit(SESSION_LIMIT);
        rx.set_limit(SESSION_LIMIT);
        Session {
            tx,
            rx,
            link: Link::new(conn),
            hello,
        }
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// The other device's key.
    pub fn peer(&self) -> PublicKey {
        self.link.peer()
    }

    /// The versions the other device sent.
    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    /// Splits the session so the two halves of the operation stream can be used by different
    /// tasks.
    pub fn into_parts(self) -> (Link, FrameWriter<SendStream>, FrameReader<RecvStream>) {
        (self.link, self.tx, self.rx)
    }
}

/// Waits for the other side to close after a last answer, so the answer is not dropped with
/// the connection; closes anyway after `wait`.
pub(crate) async fn close_after_answer(conn: &Connection, code: CloseCode, wait: Duration) {
    let _ = tokio::time::timeout(wait, conn.closed()).await;
    conn.close(code.var(), b"");
}
