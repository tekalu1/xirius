//! Updating the host from the device that operates it, while their versions differ (ARC-066).
//!
//! The device asks; the host does the rest itself. The ask names no installer, URL or
//! version: the host takes the latest its own release feed offers (stable or beta, as it is
//! set), checks its signature, and installs that or nothing. Until the versions match, an
//! update and its progress are all the link carries: no song, no list of songs.
//!
//! The exchange rides the operation stream's first message ([`crate::hello`]): the device
//! sends its versions with an [`Ask`], the host answers `Version` with an [`Offer`], and the
//! stream then carries the host's [`Step`]s one way and the device's answer to an unsaved
//! song's question the other, within the handshake's frame limit. A device or host without
//! this work reads the same messages without the added fields, and is shown the versions as
//! before.

use std::{fmt, time::Duration};

use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::{
    frame::{FrameReader, FrameWriter},
    hello::Hello,
    net::CloseCode,
    proto::Answer,
    session::close_after_answer,
    store::Peer,
};

/// What the device asks of a host whose version differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// Update now: the host's own latest release, from its own feed.
    Start,
    /// Show how the update going on now is doing, without starting one (after the link was
    /// cut, or from a second press).
    Watch,
    /// The answer to [`Step::Unsaved`]. Only after the stream opened, never in the first
    /// message.
    Answer { choice: Answer },
}

/// Where the host's update is, as the device shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Asking its release feed for the latest version.
    Checking,
    /// Downloading the installer: `got` of `total` bytes (`total` unknown until the feed
    /// says).
    Downloading { got: u64, total: Option<u64> },
    /// Checking the installer's signature.
    Verifying,
    /// The song open there has changes not saved: the device answers with [`Ask::Answer`].
    /// `name` is the song's name; `new_song`: it was never saved.
    Unsaved { name: String, new_song: bool },
    /// Closing to install. `song` is the song's name, opened again after.
    Closing { song: Option<String> },
    /// The installer runs and starts the host again.
    Restarting { song: Option<String> },
    /// Nothing newer than what it runs.
    Latest,
    /// No update running now (a [`Ask::Watch`] with nothing to watch).
    Idle,
    /// Could not update, or stopped: why, as shown.
    Failed { why: String },
}

impl Step {
    /// Whether nothing follows on the stream.
    pub fn is_last(&self) -> bool {
        matches!(
            self,
            Step::Restarting { .. } | Step::Latest | Step::Idle | Step::Failed { .. }
        )
    }

    /// The song to open again once the host is back.
    pub fn song(&self) -> Option<&str> {
        match self {
            Step::Closing { song } | Step::Restarting { song } => song.as_deref(),
            _ => None,
        }
    }
}

/// What a host with this work tells a device whose version differs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// Why it cannot update now (recording, exporting, ...), shown on the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cannot: Option<String>,
    /// Why its last update did not take, after it started again with the version it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// An update is going on now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub running: bool,
}

/// The device's first message: its versions and, to a host whose version differs, its ask, or
/// the song it asks a host of its own version to close ([`crate::close`]). Without an ask it is
/// exactly a [`Hello`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Greeting {
    #[serde(flatten)]
    pub hello: Hello,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<Ask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close: Option<crate::close::Ask>,
}

/// How many answers a device may send on one update's stream: one question is asked at a
/// time, so more is a device misbehaving.
pub(crate) const ASKS_MAX: usize = 8;

/// What the device sees of an update it asked for or watches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    /// Reaching the host.
    Connecting,
    /// The host took the ask; no step yet.
    Taken(Offer),
    /// The last step the host told.
    Step(Step),
    /// The host's version differs and it cannot be updated from here (a version without this
    /// work, or one that does not install updates itself).
    NotOffered { host: Hello },
    /// The versions match now: connect as usual.
    Current { host: Hello },
    /// The host refused this device (not registered, or revoked).
    Refused,
    /// The stream ended. `last` is the last step told, so the device knows whether the host
    /// went to restart or the link was cut.
    Ended { last: Option<Step> },
}

/// An update's stream on the host, from a registered device: what it asked, and the way to
/// tell it the steps. Dropping it ends the stream after the last step told.
pub struct UpdateLink {
    peer: Peer,
    ask: Ask,
    conn: Connection,
    steps: watch::Sender<Option<Step>>,
    answers: mpsc::Receiver<Answer>,
}

impl fmt::Debug for UpdateLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateLink")
            .field("peer", &self.peer.name)
            .field("ask", &self.ask)
            .finish_non_exhaustive()
    }
}

impl UpdateLink {
    /// The device that asked.
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    /// [`Ask::Start`] or [`Ask::Watch`].
    pub fn ask(&self) -> Ask {
        self.ask
    }

    /// Tells the device where the update is. Only the newest step waits to be sent, so a
    /// slow link never holds the host up; a last step ([`Step::is_last`]) ends the stream.
    pub fn tell(&self, step: Step) {
        self.steps.send_replace(Some(step));
    }

    /// The device's answer to [`Step::Unsaved`], once it came.
    pub fn answer(&mut self) -> Option<Answer> {
        self.answers.try_recv().ok()
    }

    /// Whether the link is gone (the device left, was revoked, or broke the stream).
    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }
}

/// Serves an update's stream: the host's steps go out, the device's answers come in. Anything
/// else from the device, more than [`ASKS_MAX`] answers, or more than the host takes in time
/// closes the link as a protocol error.
pub(crate) fn serve(
    conn: Connection,
    tx: FrameWriter<SendStream>,
    rx: FrameReader<RecvStream>,
    peer: Peer,
    ask: Ask,
    wait: Duration,
) -> UpdateLink {
    let (steps, step_rx) = watch::channel(None);
    let (answer_tx, answers) = mpsc::channel(2);
    tokio::spawn(read_asks(conn.clone(), rx, answer_tx));
    tokio::spawn(write_steps(conn.clone(), tx, step_rx, wait));
    UpdateLink {
        peer,
        ask,
        conn,
        steps,
        answers,
    }
}

async fn read_asks(
    conn: Connection,
    mut rx: FrameReader<RecvStream>,
    answers: mpsc::Sender<Answer>,
) {
    let mut count = 0;
    loop {
        match rx.read_json::<Ask>().await {
            Ok(Some(Ask::Answer { choice })) => {
                count += 1;
                if count > ASKS_MAX || answers.try_send(choice).is_err() {
                    conn.close(CloseCode::Protocol.var(), b"");
                    return;
                }
            }
            // The device finished its side, or the link is gone.
            Ok(None) => return,
            Err(_) if conn.close_reason().is_some() => return,
            // Another ask on the stream, or a broken frame.
            Ok(Some(_)) | Err(_) => {
                conn.close(CloseCode::Protocol.var(), b"");
                return;
            }
        }
    }
}

async fn write_steps(
    conn: Connection,
    mut tx: FrameWriter<SendStream>,
    mut steps: watch::Receiver<Option<Step>>,
    wait: Duration,
) {
    loop {
        let changed = tokio::select! {
            c = steps.changed() => c,
            _ = conn.closed() => return,
        };
        if changed.is_err() {
            // The host let go of the link: nothing more to tell.
            break;
        }
        let step = steps.borrow_and_update().clone();
        let Some(step) = step else { continue };
        if tx.write_json(&step).await.is_err() {
            return;
        }
        if step.is_last() {
            break;
        }
    }
    let _ = tx.get_mut().finish();
    close_after_answer(&conn, CloseCode::Normal, wait).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_greeting_without_an_ask_is_a_hello_and_reads_as_one() {
        let hello = Hello::current();
        let plain = Greeting {
            hello: hello.clone(),
            update: None,
            close: None,
        };
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            serde_json::to_value(&hello).unwrap()
        );
        // A greeting with an ask reads as the same Hello on a version without this work.
        let asked = Greeting {
            hello: hello.clone(),
            update: Some(Ask::Start),
            close: None,
        };
        // So does one that asks to close a song.
        let close = Greeting {
            hello: hello.clone(),
            update: None,
            close: Some(crate::close::Ask {
                opening: "9d0c5f0e6a7b4c1f8e2d3a4b5c6d7e8f".into(),
            }),
        };
        for asked in [asked, close] {
            let text = serde_json::to_string(&asked).unwrap();
            assert_eq!(serde_json::from_str::<Hello>(&text).unwrap(), hello);
            assert_eq!(serde_json::from_str::<Greeting>(&text).unwrap(), asked);
        }
        // An old Hello reads as a greeting without an ask.
        let old = serde_json::to_string(&hello).unwrap();
        assert_eq!(serde_json::from_str::<Greeting>(&old).unwrap(), plain);
    }

    #[test]
    fn steps_and_asks_read_back_and_unknown_ones_are_errors() {
        for step in [
            Step::Checking,
            Step::Downloading {
                got: 3,
                total: Some(9),
            },
            Step::Verifying,
            Step::Unsaved {
                name: "曲".into(),
                new_song: false,
            },
            Step::Closing {
                song: Some("曲".into()),
            },
            Step::Restarting { song: None },
            Step::Latest,
            Step::Idle,
            Step::Failed { why: "x".into() },
        ] {
            let text = serde_json::to_string(&step).unwrap();
            assert_eq!(serde_json::from_str::<Step>(&text).unwrap(), step);
        }
        for ask in [
            Ask::Start,
            Ask::Watch,
            Ask::Answer {
                choice: Answer::Save,
            },
        ] {
            let text = serde_json::to_string(&ask).unwrap();
            assert_eq!(serde_json::from_str::<Ask>(&text).unwrap(), ask);
        }
        for bad in [
            r#"{"ask":"install","url":"https://example.org/x.exe"}"#,
            r#"{"ask":"answer"}"#,
            r#"{"ask":"answer","choice":"later"}"#,
        ] {
            assert!(serde_json::from_str::<Ask>(bad).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Step>(r#"{"step":"songs"}"#).is_err());
    }

    #[test]
    fn an_offer_with_nothing_to_say_is_empty() {
        assert_eq!(serde_json::to_string(&Offer::default()).unwrap(), "{}");
        assert_eq!(
            serde_json::from_str::<Offer>("{}").unwrap(),
            Offer::default()
        );
    }
}
