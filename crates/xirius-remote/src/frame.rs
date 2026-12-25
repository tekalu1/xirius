//! Length-prefixed frames.
//!
//! Each frame starts with 4 bytes, big-endian: the top bit marks a zlib-compressed body, the low
//! 31 bits are the body's length as sent. Bodies over 1 KiB are compressed when that makes them
//! smaller. The length is checked against the reader's limit before any of the body is read, and
//! a compressed body is checked again while it is inflated, so neither a lying header nor a zip
//! bomb makes the reader hold more than its limit.
//!
//! Compressing or inflating more than 1 MiB runs on a blocking thread, so the async threads
//! keep sending the sound's datagrams meanwhile.

use std::{fmt, io};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    task::JoinHandle,
};

/// What is read before the other device is confirmed as registered.
pub const HANDSHAKE_LIMIT: usize = 4 * 1024;
/// What one frame may hold afterwards.
pub const SESSION_LIMIT: usize = 64 * 1024 * 1024;
/// Bodies longer than this are compressed.
pub const COMPRESS_OVER: usize = 1024;
/// Compressing or inflating more than this runs on a blocking thread.
const BLOCKING_OVER: usize = 1024 * 1024;
/// zlib inflates a body at most about 1032 times (deflate's limit), so a smaller body than
/// [`BLOCKING_OVER`] / 1032 cannot inflate past it.
const ZLIB_MAX_RATIO: usize = 1032;

const COMPRESSED: u32 = 1 << 31;
const LENGTH: u32 = COMPRESSED - 1;

/// Why a frame was not read or written. Never holds the frame's contents.
#[derive(Debug)]
pub enum FrameError {
    /// The stream failed or ended inside a frame.
    Io(io::Error),
    /// The frame is longer than the limit (`len` is what the header claimed, or the limit + 1
    /// for a compressed body that inflated past it).
    TooLarge { len: usize, limit: usize },
    /// The compressed body is not zlib.
    Corrupt,
    /// The body is not the JSON expected.
    Json,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "通信が切れました（{}）", e.kind()),
            FrameError::TooLarge { len, limit } => {
                write!(
                    f,
                    "受け取った物が大きすぎます（{len} バイト、上限 {limit} バイト）"
                )
            }
            FrameError::Corrupt => f.write_str("受け取った物が壊れています"),
            FrameError::Json => f.write_str("受け取った物の形が違います"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        FrameError::Io(e)
    }
}

fn joined(e: tokio::task::JoinError) -> FrameError {
    FrameError::Io(io::Error::other(e.to_string()))
}

/// Where the reader is inside the current frame.
enum ReadState {
    Head {
        buf: [u8; 4],
        got: usize,
    },
    Body {
        compressed: bool,
        len: usize,
        body: Vec<u8>,
    },
    Inflating(JoinHandle<Result<Vec<u8>, FrameError>>),
}

impl ReadState {
    fn start() -> Self {
        ReadState::Head {
            buf: [0; 4],
            got: 0,
        }
    }
}

/// Reads frames from a stream.
///
/// [`FrameReader::read`] may be cancelled (a `select!` branch that lost, a timeout): what was
/// read so far is kept, and the next call goes on from there. After an error the stream is out
/// of step and should be closed.
pub struct FrameReader<R> {
    inner: R,
    limit: usize,
    state: ReadState,
}

impl<R> fmt::Debug for FrameReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameReader")
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    /// A reader that accepts frames up to `limit` bytes (after inflating).
    pub fn new(inner: R, limit: usize) -> Self {
        FrameReader {
            inner,
            limit: limit.min(LENGTH as usize),
            state: ReadState::start(),
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Raises (or lowers) the limit, e.g. from [`HANDSHAKE_LIMIT`] to [`SESSION_LIMIT`] once the
    /// other device is confirmed. Applies from the next frame's header.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.min(LENGTH as usize);
    }

    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// The stream; a frame read halfway is dropped.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// The next frame's body, or `None` if the stream ended cleanly between frames.
    /// Cancel-safe: see [`FrameReader`].
    pub async fn read(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        self.read_seen(|_, _| {}).await
    }

    /// As [`FrameReader::read`], telling `seen` how much of the body has arrived, as sent, and
    /// of how much, each time more of it does.
    pub async fn read_seen(
        &mut self,
        mut seen: impl FnMut(usize, usize),
    ) -> Result<Option<Vec<u8>>, FrameError> {
        let result = self.step(&mut seen).await;
        if result.is_err() {
            self.state = ReadState::start();
        }
        result
    }

    async fn step(
        &mut self,
        seen: &mut impl FnMut(usize, usize),
    ) -> Result<Option<Vec<u8>>, FrameError> {
        let FrameReader {
            inner,
            limit,
            state,
        } = self;
        loop {
            match state {
                ReadState::Head { buf, got } => {
                    while *got < buf.len() {
                        // `read` is cancel-safe: nothing is lost if this is dropped here.
                        match inner.read(&mut buf[*got..]).await? {
                            0 if *got == 0 => return Ok(None),
                            0 => return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into())),
                            n => *got += n,
                        }
                    }
                    let head = u32::from_be_bytes(*buf);
                    let len = (head & LENGTH) as usize;
                    if len > *limit {
                        return Err(FrameError::TooLarge { len, limit: *limit });
                    }
                    *state = ReadState::Body {
                        compressed: head & COMPRESSED != 0,
                        len,
                        // Grows with what actually arrives, not with what the header claims.
                        body: Vec::with_capacity(len.min(64 * 1024)),
                    };
                }
                ReadState::Body {
                    compressed,
                    len,
                    body,
                } => {
                    while body.len() < *len {
                        let rest = (*len - body.len()) as u64;
                        // `read_buf` is cancel-safe and appends only what it read.
                        if (&mut *inner).take(rest).read_buf(body).await? == 0 {
                            return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into()));
                        }
                        seen(body.len(), *len);
                    }
                    let compressed = *compressed;
                    let body = std::mem::take(body);
                    let limit = *limit;
                    if !compressed {
                        *state = ReadState::start();
                        return Ok(Some(body));
                    }
                    if body.len().saturating_mul(ZLIB_MAX_RATIO).min(limit) <= BLOCKING_OVER {
                        *state = ReadState::start();
                        return inflate(&body, limit).map(Some);
                    }
                    *state = ReadState::Inflating(tokio::task::spawn_blocking(move || {
                        inflate(&body, limit)
                    }));
                }
                ReadState::Inflating(task) => {
                    // Awaiting the same handle after a cancel picks up the same result.
                    let out = task.await.map_err(joined)?;
                    *state = ReadState::start();
                    return out.map(Some);
                }
            }
        }
    }

    /// The next frame as JSON, or `None` if the stream ended cleanly between frames.
    /// Cancel-safe like [`FrameReader::read`].
    pub async fn read_json<T: DeserializeOwned>(&mut self) -> Result<Option<T>, FrameError> {
        match self.read().await? {
            Some(body) => serde_json::from_slice(&body)
                .map(Some)
                .map_err(|_| FrameError::Json),
            None => Ok(None),
        }
    }
}

/// Inflates a body, stopping one byte past the limit.
pub(crate) fn inflate(body: &[u8], limit: usize) -> Result<Vec<u8>, FrameError> {
    use std::io::Read;
    let mut out = Vec::with_capacity((body.len() * 4).min(limit));
    ZlibDecoder::new(body)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| FrameError::Corrupt)?;
    if out.len() > limit {
        return Err(FrameError::TooLarge {
            len: limit + 1,
            limit,
        });
    }
    Ok(out)
}

/// Writes frames to a stream.
///
/// Not cancel-safe: a [`FrameWriter::write`] dropped halfway leaves part of a frame on the
/// stream, and the other side can no longer read it. Do not use it as a `select!` branch; give
/// the writer a task of its own, or close the stream after a cancel.
#[derive(Debug)]
pub struct FrameWriter<W> {
    inner: W,
    limit: usize,
}

impl<W: AsyncWrite + Unpin> FrameWriter<W> {
    /// A writer that refuses bodies over `limit` bytes, the other side's limit.
    pub fn new(inner: W, limit: usize) -> Self {
        FrameWriter {
            inner,
            limit: limit.min(LENGTH as usize),
        }
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.min(LENGTH as usize);
    }

    pub fn get_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    pub fn into_inner(self) -> W {
        self.inner
    }

    /// Writes one frame, compressed if it is over [`COMPRESS_OVER`] and that makes it smaller.
    pub async fn write(&mut self, body: &[u8]) -> Result<(), FrameError> {
        let limit = self.limit;
        let framed = if body.len() > BLOCKING_OVER && body.len() <= limit {
            let owned = body.to_vec();
            tokio::task::spawn_blocking(move || encode(&owned, limit))
                .await
                .map_err(joined)??
        } else {
            encode(body, limit)?
        };
        self.inner.write_all(&framed).await?;
        self.inner.flush().await?;
        Ok(())
    }

    pub async fn write_json<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), FrameError> {
        let body = serde_json::to_vec(value).map_err(|_| FrameError::Json)?;
        self.write(&body).await
    }
}

/// A whole frame: header and body.
pub(crate) fn encode(body: &[u8], limit: usize) -> Result<Vec<u8>, FrameError> {
    if body.len() > limit {
        return Err(FrameError::TooLarge {
            len: body.len(),
            limit,
        });
    }
    let packed = (body.len() > COMPRESS_OVER)
        .then(|| {
            use std::io::Write;
            let mut z = ZlibEncoder::new(Vec::new(), Compression::new(6));
            z.write_all(body).ok()?;
            z.finish().ok()
        })
        .flatten()
        .filter(|z| z.len() < body.len());
    let (flag, data) = match &packed {
        Some(z) => (COMPRESSED, z.as_slice()),
        None => (0, body),
    };
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(flag | data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn reader(bytes: Vec<u8>, limit: usize) -> FrameReader<io::Cursor<Vec<u8>>> {
        FrameReader::new(io::Cursor::new(bytes), limit)
    }

    #[tokio::test]
    async fn frames_read_back_small_and_compressed() {
        let small = b"{\"a\":1}".to_vec();
        let large = "fader ".repeat(2000).into_bytes();
        let mut bytes = encode(&small, SESSION_LIMIT).unwrap();
        let packed = encode(&large, SESSION_LIMIT).unwrap();
        assert!(packed[0] & 0x80 != 0 && packed.len() < large.len() / 10);
        bytes.extend_from_slice(&packed);
        let mut r = reader(bytes, SESSION_LIMIT);
        assert_eq!(r.read().await.unwrap().unwrap(), small);
        assert_eq!(r.read().await.unwrap().unwrap(), large);
        assert!(r.read().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn bodies_over_a_mebibyte_go_through_the_blocking_threads() {
        // Varied enough that the compressed body could inflate past 1 MiB.
        let mut song = Vec::new();
        for i in 0..400_000u32 {
            song.extend_from_slice(format!("n{} ", i % 977).as_bytes());
        }
        assert!(song.len() > BLOCKING_OVER);
        let mut w = FrameWriter::new(Vec::new(), SESSION_LIMIT);
        w.write(&song).await.unwrap();
        let framed = w.into_inner();
        assert!(framed[0] & 0x80 != 0);
        assert!((framed.len() - 4) * ZLIB_MAX_RATIO > BLOCKING_OVER);
        let mut r = reader(framed, SESSION_LIMIT);
        assert_eq!(r.read().await.unwrap().unwrap(), song);
    }

    #[tokio::test]
    async fn a_read_cancelled_halfway_goes_on_where_it_stopped() {
        let first = b"{\"cmd\":\"track.add\"}".to_vec();
        let second = "fader ".repeat(5000).into_bytes();
        let mut bytes = encode(&first, SESSION_LIMIT).unwrap();
        bytes.extend_from_slice(&encode(&second, SESSION_LIMIT).unwrap());
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut r = FrameReader::new(rx, SESSION_LIMIT);
        // Send a byte or a few at a time, cancelling the read between every piece.
        let mut got = Vec::new();
        for piece in bytes.chunks(3) {
            tx.write_all(piece).await.unwrap();
            if let Ok(frame) = tokio::time::timeout(Duration::from_millis(1), r.read()).await {
                got.push(frame.unwrap().unwrap());
            }
        }
        drop(tx);
        while let Some(frame) = r.read().await.unwrap() {
            got.push(frame);
        }
        assert_eq!(got, vec![first, second]);
    }

    #[tokio::test]
    async fn incompressible_bodies_are_sent_as_they_are() {
        let mut noise = vec![0u8; 4000];
        getrandom::fill(&mut noise).unwrap();
        let framed = encode(&noise, SESSION_LIMIT).unwrap();
        assert_eq!(framed[0] & 0x80, 0);
        assert_eq!(framed.len(), noise.len() + 4);
    }

    #[tokio::test]
    async fn a_header_over_the_limit_is_refused_before_the_body_is_read() {
        // Claims 2 GiB - 1 with no body behind it: refused at once, nothing allocated.
        let mut r = reader(vec![0x7f, 0xff, 0xff, 0xff], HANDSHAKE_LIMIT);
        assert!(matches!(
            r.read().await,
            Err(FrameError::TooLarge {
                len: 0x7fff_ffff,
                limit: HANDSHAKE_LIMIT
            })
        ));
        let mut r = reader(
            ((HANDSHAKE_LIMIT + 1) as u32).to_be_bytes().to_vec(),
            HANDSHAKE_LIMIT,
        );
        assert!(matches!(r.read().await, Err(FrameError::TooLarge { .. })));
    }

    #[tokio::test]
    async fn a_zip_bomb_stops_at_the_limit() {
        // 8 MiB of zeros compress to about 8 KiB: the header passes a 64 KiB limit, and it is
        // the inflated size that stops the frame.
        let zeros = vec![0u8; 8 * 1024 * 1024];
        let framed = encode(&zeros, SESSION_LIMIT).unwrap();
        assert!(framed.len() < 64 * 1024);
        let mut r = reader(framed.clone(), 64 * 1024);
        assert!(matches!(
            r.read().await,
            Err(FrameError::TooLarge { limit: 65536, .. })
        ));
        // The same with a 4 MiB limit, inflated on a blocking thread.
        let mut r = reader(framed, 4 * 1024 * 1024);
        assert!(matches!(
            r.read().await,
            Err(FrameError::TooLarge { limit: 4194304, .. })
        ));
    }

    #[tokio::test]
    async fn broken_frames_are_errors_not_panics() {
        let cases: Vec<Vec<u8>> = vec![
            vec![0],
            vec![0, 0],
            vec![0, 0, 0, 10, 1, 2],
            // Marked compressed, but not zlib.
            vec![0x80, 0, 0, 4, 1, 2, 3, 4],
            // Marked compressed, empty.
            vec![0x80, 0, 0, 0],
            // Truncated zlib.
            {
                let mut f = encode(&"x".repeat(5000).into_bytes(), SESSION_LIMIT).unwrap();
                let keep = f.len() - 3;
                f.truncate(keep);
                let n = (keep - 4) as u32 | COMPRESSED;
                f[..4].copy_from_slice(&n.to_be_bytes());
                f
            },
        ];
        for case in cases {
            assert!(reader(case, SESSION_LIMIT).read().await.is_err());
        }
        // Valid frame, wrong JSON.
        let mut r = reader(encode(b"[1,2", SESSION_LIMIT).unwrap(), SESSION_LIMIT);
        assert!(matches!(
            r.read_json::<serde_json::Value>().await,
            Err(FrameError::Json)
        ));
    }

    #[tokio::test]
    async fn random_bytes_never_panic() {
        let mut seed = [0u8; 4096];
        for _ in 0..200 {
            getrandom::fill(&mut seed).unwrap();
            let len = (seed[0] as usize * 16).min(seed.len());
            let mut r = reader(seed[..len].to_vec(), HANDSHAKE_LIMIT);
            for _ in 0..8 {
                match r.read().await {
                    Ok(Some(_)) => {}
                    _ => break,
                }
            }
        }
    }

    #[tokio::test]
    async fn the_writer_refuses_bodies_over_its_limit() {
        let mut w = FrameWriter::new(Vec::new(), HANDSHAKE_LIMIT);
        assert!(matches!(
            w.write(&vec![b'a'; HANDSHAKE_LIMIT + 1]).await,
            Err(FrameError::TooLarge { .. })
        ));
        assert!(w.get_mut().is_empty());
        w.write(&vec![b'a'; HANDSHAKE_LIMIT]).await.unwrap();
    }
}
