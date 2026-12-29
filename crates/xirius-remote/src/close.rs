//! Asking another PC to close a song it has open, and taking the song from it (PRJ-036).
//!
//! The song is kept in a folder a service copies between the PCs. The PC that opens it now asks
//! the one that has it open to close it, and gets the song as it was there without waiting for
//! the service. A song is named by its opening alone: 128 random bits only those who can read
//! the song's folder know. No path and no name of a song is sent.
//!
//! The exchange rides the operation stream's first message ([`crate::hello`]), as an update's
//! does ([`crate::update`]): the device adds [`Ask`] to its versions, the host answers
//! `Closing`, and [`Step`]s follow. It takes no device's place: one operating the host goes on
//! until its song closes. A host without this work has another version, reads the message as a
//! plain `Hello`, and answers with its versions.
//!
//! The host has written all it keeps to its own disk before it sends the song, so nothing is
//! lost when the link is cut: the device then goes on as with a host it could not reach.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use xirius_core::{
    delta::SongDelta,
    model::Project,
    session::{Left, holder::song_hash},
    store,
};

use crate::{
    frame::{FrameError, FrameReader, FrameWriter, SESSION_LIMIT},
    net::CloseCode,
    proto,
    store::Peer,
};

/// What the device asks: close the song of this opening.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    /// As the other PC's mark in the song's folder has it (`xirius_core::session::holder`).
    pub opening: String,
}

impl Ask {
    /// Whether it can be an opening at all: 32 hex digits.
    pub(crate) fn is_one(&self) -> bool {
        self.opening.len() == 32
            && self
                .opening
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    }
}

/// Host to device, after `Closing`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub(crate) enum Step {
    /// It is closing the song. Said again while that takes long.
    Closing,
    /// It does not close it (recording, exporting, its draft not written): why, as shown.
    Refused { why: String },
    /// That opening is not open there now.
    NotHere,
    /// Closed: the song as it was, its long texts left out and named in `later`. `at_ms` is
    /// when its last edit was made there, to be shown; `aside` the version that keeps there what
    /// the song does not go on from; `base` the hash of the saved file it goes on from.
    Song {
        at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aside: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        sha256: String,
        song: SongDelta,
        later: Vec<String>,
    },
    /// Long texts the song named, by their hash. The last one ends the exchange.
    Texts { texts: Vec<(String, String)> },
}

/// Texts are put together up to this much in a message.
const TEXTS_AT_ONCE: usize = 1024 * 1024;
/// How long the host waits, all sent, for the device to say it has the song by closing the
/// link. A link that is lost ends it sooner.
const TAKEN_WAIT: Duration = Duration::from_secs(120);

enum Out {
    Step(Step),
    Song(Handed),
}

/// A device's ask to close a song, on the host. Dropped without an answer, it tells the device
/// that the song is not here, and the device goes on as with a host it could not reach.
pub struct CloseLink {
    peer: Peer,
    opening: String,
    conn: Connection,
    out: mpsc::UnboundedSender<Out>,
}

impl fmt::Debug for CloseLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloseLink")
            .field("peer", &self.peer.name)
            .finish_non_exhaustive()
    }
}

impl CloseLink {
    /// The device that asked.
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    /// The opening it asks to close (`Session::opening`).
    pub fn opening(&self) -> &str {
        &self.opening
    }

    /// The song is closing. The device takes ten seconds without a word for a host that is
    /// gone, so this is said again while closing takes long.
    pub fn closing(&self) {
        let _ = self.out.send(Out::Step(Step::Closing));
    }

    /// The song stays open: `why`, as the device shows it, without a path.
    pub fn refuse(self, why: impl Into<String>) {
        let _ = self.out.send(Out::Step(Step::Refused { why: why.into() }));
    }

    /// That opening is not open here.
    pub fn not_here(self) {
        let _ = self.out.send(Out::Step(Step::NotHere));
    }

    /// Hands the song over. Called once the song is closed and its draft and its mark are on
    /// this disk (`Session::leave`).
    pub fn hand(self, left: Left) {
        let _ = self.out.send(Out::Song(left.into()));
    }

    /// Whether the link is gone (the device gave up, or was revoked). A song that is closing
    /// closes all the same: the device finds what it left in the folder.
    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }
}

/// Serves an ask the host answered `Closing`.
pub(crate) fn serve(
    conn: Connection,
    mut tx: FrameWriter<SendStream>,
    rx: FrameReader<RecvStream>,
    peer: Peer,
    ask: Ask,
) -> CloseLink {
    tx.set_limit(SESSION_LIMIT);
    let (out, told) = mpsc::unbounded_channel();
    tokio::spawn(write_steps(conn.clone(), tx, rx, told));
    CloseLink {
        peer,
        opening: ask.opening,
        conn,
        out,
    }
}

/// `rx` is only held: the device says nothing more, and a stream let go would tell it so.
async fn write_steps(
    conn: Connection,
    mut tx: FrameWriter<SendStream>,
    _rx: FrameReader<RecvStream>,
    mut told: mpsc::UnboundedReceiver<Out>,
) {
    loop {
        let out = tokio::select! {
            out = told.recv() => out,
            _ = conn.closed() => return,
        };
        let sent = match out {
            Some(Out::Step(Step::Closing)) => {
                if tx.write_json(&Step::Closing).await.is_err() {
                    return;
                }
                continue;
            }
            Some(Out::Step(last)) => tx.write_json(&last).await,
            None => tx.write_json(&Step::NotHere).await,
            Some(Out::Song(handed)) => send_song(&mut tx, handed).await,
        };
        if sent.is_err() {
            // Too large for a frame, or the link is gone: the device finds it in the folder.
            conn.close(CloseCode::Normal.var(), b"");
            return;
        }
        break;
    }
    let _ = tx.get_mut().finish();
    let _ = tokio::time::timeout(TAKEN_WAIT, conn.closed()).await;
    conn.close(CloseCode::Normal.var(), b"");
}

async fn send_song(
    tx: &mut FrameWriter<SendStream>,
    Handed {
        song,
        at_ms,
        aside,
        base,
    }: Handed,
) -> Result<(), FrameError> {
    // A song may be megabytes: not on the threads that carry the sound.
    let (body, texts) = tokio::task::spawn_blocking(move || {
        let mut whole = proto::whole(&song).map_err(|_| FrameError::Json)?;
        let texts = std::mem::take(&mut whole.blobs);
        let body = proto::encode(&Step::Song {
            at_ms,
            aside,
            base,
            sha256: song_hash(&song),
            song: whole,
            later: texts.keys().cloned().collect(),
        });
        Ok::<_, FrameError>((body, texts))
    })
    .await
    .map_err(|_| FrameError::Json)??;
    tx.write(&body).await?;
    let mut some = Vec::new();
    let mut size = 0;
    for (hash, text) in texts {
        size += text.len();
        some.push((hash, text));
        if size >= TEXTS_AT_ONCE {
            let texts = std::mem::take(&mut some);
            tx.write_json(&Step::Texts { texts }).await?;
            size = 0;
        }
    }
    if !some.is_empty() {
        tx.write_json(&Step::Texts { texts: some }).await?;
    }
    Ok(())
}

/// The song as the other PC left it.
#[derive(Clone, PartialEq, Debug)]
pub struct Handed {
    pub song: Arc<Project>,
    /// When its last edit was made, by that PC's clock.
    pub at_ms: u64,
    /// The version that keeps what was not saved there, when `song` does not go on from it.
    pub aside: Option<String>,
    /// The hash of the `project.json` there that `song` goes on from.
    pub base: Option<String>,
}

impl From<Left> for Handed {
    fn from(left: Left) -> Handed {
        Handed {
            song: left.song,
            at_ms: left.at_ms,
            aside: left.aside,
            base: left.base,
        }
    }
}

/// As it is kept until the song is opened (`xirius_core::session::keep_received`).
impl From<Handed> for Left {
    fn from(handed: Handed) -> Left {
        Left {
            song: handed.song,
            draft: None,
            at_ms: handed.at_ms,
            aside: handed.aside,
            base: handed.base,
        }
    }
}

/// Why no song came. The device goes on with what is in the folder, whichever it was.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Without {
    /// The host was not reached, or does not let devices connect.
    NotReached,
    /// The host has not registered this device, or revoked it.
    NotRegistered,
    /// The versions differ.
    Version,
    /// The host has the song open no more.
    NotHere,
    /// The host stopped answering, or the link was cut. It may have closed the song.
    Cut,
    /// The device gave up.
    Stopped,
}

/// How far an ask to close a song has come, on the device.
#[derive(Clone, PartialEq, Debug)]
pub enum CloseState {
    Connecting,
    /// The host took the ask.
    Closing,
    /// It closed the song, which is on its way.
    Taking,
    Handed(Handed),
    /// The song stays open there: why, as shown.
    Refused {
        why: String,
    },
    Without(Without),
}

impl CloseState {
    pub fn is_last(&self) -> bool {
        matches!(
            self,
            CloseState::Handed(_) | CloseState::Refused { .. } | CloseState::Without(_)
        )
    }
}

/// An ask to close a song ([`crate::Guest::close_song`]). Dropping it gives up; the host closes
/// the song all the same once it began to.
#[derive(Debug)]
pub struct CloseHandle {
    pub(crate) state: watch::Receiver<CloseState>,
    pub(crate) stop: watch::Sender<bool>,
}

impl CloseHandle {
    /// Where it is now.
    pub fn state(&self) -> CloseState {
        self.state.borrow().clone()
    }

    /// The state, to wait on changes.
    pub fn watch(&self) -> watch::Receiver<CloseState> {
        self.state.clone()
    }

    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}

impl Drop for CloseHandle {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

/// The next step, or none once nothing at all came for `quiet`: a large one on a slow link
/// takes as long as it keeps coming.
async fn next(rx: &mut FrameReader<RecvStream>, quiet: Duration) -> Option<Step> {
    let heard = Mutex::new(Instant::now());
    let last = || *heard.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let until = tokio::time::Instant::from_std(last() + quiet);
        let read = rx.read_seen(|_, _| {
            *heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        });
        match tokio::time::timeout_at(until, read).await {
            Ok(Ok(Some(body))) => return proto::decode(&body).ok(),
            Ok(_) => return None,
            Err(_) if last().elapsed() < quiet => {}
            Err(_) => return None,
        }
    }
}

/// Reads the host's steps to the end, once it answered `Closing`. `quiet`: how long without a
/// word it is taken for gone.
pub(crate) async fn take(
    rx: &mut FrameReader<RecvStream>,
    quiet: Duration,
    state: &watch::Sender<CloseState>,
) -> CloseState {
    rx.set_limit(SESSION_LIMIT);
    let cut = CloseState::Without(Without::Cut);
    let (at_ms, aside, base, sha256, song, later) = loop {
        match next(rx, quiet).await {
            Some(Step::Closing) => {}
            Some(Step::Refused { why }) => return CloseState::Refused { why },
            Some(Step::NotHere) => return CloseState::Without(Without::NotHere),
            Some(Step::Song {
                at_ms,
                aside,
                base,
                sha256,
                song,
                later,
            }) => break (at_ms, aside, base, sha256, song, later),
            Some(Step::Texts { .. }) | None => return cut,
        }
    };
    state.send_replace(CloseState::Taking);
    let mut wanted: BTreeSet<String> = later.into_iter().collect();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    while !wanted.is_empty() {
        let Some(Step::Texts { texts: some }) = next(rx, quiet).await else {
            return cut;
        };
        for (hash, text) in some {
            // One not asked for, or sent twice.
            if !wanted.remove(&hash) {
                return cut;
            }
            texts.insert(hash, text);
        }
    }
    let made = tokio::task::spawn_blocking(move || {
        if texts
            .iter()
            .any(|(hash, text)| store::sha256_hex(text.as_bytes()) != *hash)
        {
            return None;
        }
        let song = proto::from_whole(&song, |hash| texts.get(hash).cloned()).ok()?;
        // The song that PC left, whole, or none: its mark in the folder says the same hash.
        (song_hash(&song) == sha256).then_some(song)
    })
    .await;
    match made {
        Ok(Some(song)) => CloseState::Handed(Handed {
            song: Arc::new(song),
            at_ms,
            aside,
            base,
        }),
        _ => cut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_opening_is_asked_for() {
        let ask = |opening: &str| Ask {
            opening: opening.into(),
        };
        assert!(ask("9d0c5f0e6a7b4c1f8e2d3a4b5c6d7e8f").is_one());
        for bad in [
            "",
            "9d0c",
            "9D0C5F0E6A7B4C1F8E2D3A4B5C6D7E8F",
            "../../../../../../../../../etc/pw",
        ] {
            assert!(!ask(bad).is_one(), "{bad}");
        }
    }

    #[test]
    fn steps_read_back_and_unknown_ones_are_errors() {
        for step in [
            Step::Closing,
            Step::Refused {
                why: "録音中です".into(),
            },
            Step::NotHere,
            Step::Song {
                at_ms: 3,
                aside: Some("v4-b83e55".into()),
                base: Some("ee".into()),
                sha256: "00".into(),
                song: SongDelta::default(),
                later: vec!["ff".into()],
            },
            Step::Texts {
                texts: vec![("ff".into(), "long".into())],
            },
        ] {
            assert_eq!(proto::decode::<Step>(&proto::encode(&step)), Ok(step));
        }
        assert!(proto::decode::<Step>(br#"{"step":"open","path":"x"}"#).is_err());
    }
}
