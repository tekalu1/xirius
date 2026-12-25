//! An open link between a host and a registered device, after `Hello` (remote-host design
//! § 2-1).
//!
//! - the operation stream: one bidirectional stream of frames, in order ([`Session::tx`],
//!   [`Session::rx`]);
//! - latest-only values: a unidirectional stream on which only the newest value waits to be
//!   sent ([`Link::latest`]);
//! - large items: one unidirectional stream each ([`Link::send_bulk`]);
//! - datagrams, not resent ([`Link::send_datagram`]).
//!
//! What the frames hold is left to the next work.

use std::{fmt, time::Duration};

use bytes::Bytes;
use iroh::{
    PublicKey,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use tokio::{sync::watch, task::JoinHandle};

use crate::{
    frame::{FrameReader, FrameWriter, SESSION_LIMIT},
    hello::Hello,
    net::{CloseCode, LinkError},
};

const KIND_LATEST: u8 = 1;
const KIND_BULK: u8 = 2;
/// Unidirectional streams of another kind are stopped with this code.
const STOP_UNKNOWN_KIND: u32 = 1;

/// The connection under a session. Cloned freely; the link stays open while any clone or the
/// session exists, until [`Link::close`].
#[derive(Clone)]
pub struct Link {
    conn: Connection,
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link")
            .field("peer", &self.conn.remote_id().fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

impl Link {
    pub(crate) fn new(conn: Connection) -> Self {
        Link { conn }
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

    /// Sends one large item (the whole song, a plug-in's state) on a stream of its own.
    pub async fn send_bulk(&self, body: &[u8]) -> Result<(), LinkError> {
        let mut send = self.conn.open_uni().await.map_err(|_| LinkError::Closed)?;
        send.write_all(&[KIND_BULK])
            .await
            .map_err(|_| LinkError::Closed)?;
        let mut w = FrameWriter::new(send, SESSION_LIMIT);
        w.write(body).await?;
        w.get_mut().finish().map_err(|_| LinkError::Closed)?;
        Ok(())
    }

    /// The next stream the other side opened with [`Link::latest`] or [`Link::send_bulk`].
    /// Streams of an unknown kind are stopped and skipped.
    pub async fn accept(&self) -> Result<Inbound, LinkError> {
        loop {
            let mut recv = self
                .conn
                .accept_uni()
                .await
                .map_err(|_| LinkError::Closed)?;
            let mut kind = [0u8; 1];
            if recv.read_exact(&mut kind).await.is_err() {
                continue;
            }
            match kind[0] {
                KIND_LATEST => {
                    return Ok(Inbound::Latest(LatestReceiver {
                        rx: FrameReader::new(recv, SESSION_LIMIT),
                    }));
                }
                KIND_BULK => {
                    let mut r = FrameReader::new(recv, SESSION_LIMIT);
                    match r.read().await {
                        Ok(Some(body)) => return Ok(Inbound::Bulk(body)),
                        Ok(None) => continue,
                        Err(e) => {
                            let _ = r.get_mut().stop(VarInt::from_u32(STOP_UNKNOWN_KIND));
                            return Err(e.into());
                        }
                    }
                }
                _ => {
                    let _ = recv.stop(VarInt::from_u32(STOP_UNKNOWN_KIND));
                }
            }
        }
    }

    /// Waits until the link closes, and says why.
    pub async fn closed(&self) -> Closed {
        Closed::from(&self.conn.closed().await)
    }

    /// Closes the link for both sides.
    pub fn close(&self) {
        self.conn.close(CloseCode::Normal.var(), b"");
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
    /// The next value, or `None` once the sender ended the stream.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        Ok(self.rx.read().await?)
    }
}

/// A stream the other side opened.
#[derive(Debug)]
pub enum Inbound {
    Latest(LatestReceiver),
    Bulk(Vec<u8>),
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
