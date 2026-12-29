//! What two linked devices say once a session is open (ARC-063, ARC-064): the same types on
//! both sides, for each of the four streams.
//!
//! - The operation stream (ordered, nothing lost): [`ToHost`] one way, [`ToNear`] the other.
//! - The latest-only stream: [`Heard`], the song as a drag sounds it; only the newest counts.
//! - The bulk streams: [`Bulk`], one per message: a whole song, the long texts it left out,
//!   a clip's peaks.
//! - The datagrams: [`Datagram`], the host's sound (with its position) and its meters.
//!
//! The near side keeps the song as the host last confirmed it and the edits not answered
//! yet. Each edit carries its number and how many of the host's own changes the near side had
//! seen; the host runs it only when that is still the count, and otherwise answers
//! [`ToNear::Retry`], the near side having its own changes on the way to it.
//!
//! The link may be lost and made again (ARC-065). The near side keeps what was not answered,
//! and the host keeps, across links, the last edit it took ([`Ran`]): the whole song it sends
//! says so, and the near side sends again only the edits after it. None runs twice. The whole
//! song also says which song it is ([`Bulk::Song`]'s `song_mark`): when the host opened
//! another song meanwhile, or started again and forgot what it took, the near side sends
//! nothing again, and says how many it did not send; the host runs no edit made on another
//! song.
//!
//! A message that does not parse, is too large or is not one of these closes the session:
//! [`decode`] returns an error and never panics.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use xirius_core::{
    delta::SongDelta,
    error::{CmdError, CmdResult},
    model::Project,
    time::Tick,
};

/// The near side's edit number.
pub type Seq = u64;

/// A mark no other has, even one the same device made before: of a new copy of a host's song
/// on a near side (each edit carries it, [`ToHost::Run`]), or of a song opened on a host
/// ([`Bulk::Song`]).
pub fn new_mark() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        // No randomness: the moment, which another copy shares only by chance.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = (nanos as u64).to_le_bytes();
    }
    u64::from_le_bytes(bytes)
}

/// The last edit the host took (ran, or answered with an error), of the copy marked `copy`:
/// it and every edit of that copy before it are in the host's song, or were refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    pub copy: u64,
    pub seq: Seq,
}

/// How often each side says it is there when it says nothing else.
pub const HERE_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the host waits without a word before it takes the song back.
pub const GONE_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the near side waits without a word from the host before it says the host does
/// not answer, and takes no edit until it does: the link may still be up (the host's screen
/// held up by something long), or about to be found lost.
pub const SILENT_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// Near to host, on the operation stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToHost {
    /// Runs a command: its arguments as the near side filled them, so the host fills nothing.
    /// `seen` counts the host's own changes the near side had taken when it sent this;
    /// `copy` marks the near side's copy the edit was made on ([`new_mark`]), and `song_mark`
    /// the host's song it is a copy of ([`Bulk::Song`]): an edit of a song no longer open
    /// there is not run.
    Run {
        copy: u64,
        song_mark: u64,
        seq: Seq,
        seen: u64,
        name: String,
        args: Map<String, Value>,
    },
    /// A transport button.
    Play(Play),
    /// The host's recent songs, answered with [`ToNear::Songs`].
    Songs,
    /// Opens the song numbered so in the last [`ToNear::Songs`]; the song open there already
    /// is used as it is. Until this, [`ToHost::New`] or [`ToHost::Resend`], the host's song
    /// and sound stay the host's: a link only lists the songs.
    Open { number: u32 },
    /// Opens a new song.
    New,
    /// Answers [`ToNear::Question`].
    Answer { choice: Answer },
    /// Answers [`Elsewhere::Open`]: that PC closes the song and it is gone on with here
    /// (`go`), or it is left there and nothing opens.
    TakeOver { go: bool },
    /// A clip's peaks, by its id: answered on a bulk stream.
    Peaks { clip: String },
    /// The near side's fingerprint of the confirmed song, after a quiet second: the host sends
    /// the whole song when its own differs.
    Check { seen: u64, hash: String },
    /// The near side lost its copy (it reconnected): the whole song, please, the one open
    /// there now. With none open, the answer is [`ToNear::NoSong`].
    Resend,
    /// After [`ToNear::NoSong`]: opens the song the near side still shows, by its number in
    /// [`ToNear::Songs`], or a new one again. A song somebody opened there meanwhile is used as
    /// it is.
    Reopen { number: Option<u32> },
    /// Nothing else to say: the near side is still there. Sent every [`HERE_EVERY`] that
    /// nothing else is; the host gives the song back after [`GONE_AFTER`] without a word.
    Here,
    /// What the screen shows of the host beyond the song ([`crate::more`]).
    More(crate::more::Ask),
}

/// A transport button, as the near side's screen pressed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Play {
    Play { at: Tick },
    Pause,
    Seek { at: Tick },
    Loop { on: bool },
    Metronome { on: bool },
}

/// The answer to 「変更を保存しますか」.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Cancel,
    Discard,
    Save,
}

/// What the near side shows of the host's history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    /// The history's position.
    pub cursor: u64,
    pub can_undo: bool,
    pub can_redo: bool,
    /// The name of the step at the cursor.
    pub label: Option<String>,
    pub unsaved: bool,
    /// The song's name.
    pub name: String,
    /// The mark of where the song is kept ([`SongEntry::place`]); none for one not kept yet.
    pub place: Option<u64>,
    /// What the host's top bar says of saving it, for the near side to say the same.
    pub mark: SaveState,
}

/// What the host's top bar says of saving the song.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveState {
    /// Nothing: a new song with nothing in it.
    #[default]
    Hidden,
    Unsaved,
    /// Just saved.
    Saving,
    Saved,
    /// Keeping or saving it failed there.
    Failed,
}

/// The transport, as the near side shows it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playing {
    pub playing: bool,
    pub looping: bool,
    pub metronome: bool,
    /// Somebody turned the metronome on or off since Xirius started there. `false`: it is only
    /// as Xirius starts with it, and a device linked again puts it as it was.
    pub metronome_set: bool,
    /// Where it plays, when no sound says so: told when it changes and every half second.
    pub at: Tick,
    /// The tracks that make no sound, and why.
    pub unavailable: Vec<(String, String)>,
    /// Why play could not start, once.
    pub refused: Option<String>,
}

/// Host to near, on the operation stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToNear {
    /// The edit `seq` ran: how the song changed, and the history after. An error made no change.
    Done {
        seq: Seq,
        result: Result<Value, CmdError>,
        delta: SongDelta,
        head: Head,
    },
    /// The edit `seq` was not run: the host's song changed by itself first. The near side
    /// takes the changes sent before this and sends it again.
    Retry { seq: Seq },
    /// The host's own change (a plugin's state, a finished job): `seen` is its count.
    Changed {
        seen: u64,
        delta: SongDelta,
        head: Head,
    },
    /// The history or the saving changed without the song (a save that ended).
    Head(Head),
    /// The transport changed.
    Playing(Playing),
    /// The recent songs: names, times and numbers, never their paths.
    Songs { songs: Vec<SongEntry> },
    /// No song is open there (Xirius started again, and is on its start screen): there is
    /// none to answer [`ToHost::Resend`] with.
    NoSong,
    /// Opening a song: how far it has come.
    Opening { stage: Stage },
    /// The host's song has unsaved changes and would be replaced.
    Question { name: String, new_song: bool },
    /// The song asked for is open on a third PC, or on the near side's own (PRJ-036).
    Elsewhere(Elsewhere),
    /// Something the near side asked for could not be done: why, without the host's paths.
    Refused { reason: String },
    /// A song never saved was saved as the near side asked: the last name of the folder it is
    /// in (none for a drive's top), never its path, and the name it was given there.
    Saved {
        folder: Option<String>,
        name: String,
    },
    /// The whole song `serial` goes on a bulk stream now: what follows on this stream is
    /// taken after it, whichever arrives first.
    Whole { serial: u64 },
    /// What the screen shows of the host beyond the song ([`crate::more`]).
    More(crate::more::Told),
    /// Nothing else to say: the host is still there. Sent every [`HERE_EVERY`] that nothing
    /// else is; the near side says the host does not answer after [`SILENT_AFTER`] without a
    /// word.
    Here,
}

/// A song of the host's recent list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongEntry {
    pub number: u32,
    pub name: String,
    /// When it was last saved, in seconds since the Unix epoch.
    pub saved: u64,
    /// The mark of where it is kept, never the path: the same each time Xirius starts there,
    /// and another for each song, whatever its name.
    pub place: u64,
}

/// How far opening a song has come on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum Stage {
    /// The host opens it.
    Opening,
    /// It is open; its body is on the way (`bytes` of it).
    Sending { bytes: u64 },
    /// The body arrived; the long texts follow, `bytes` of them.
    Extras { bytes: u64 },
    /// Everything arrived.
    Done,
    /// It did not open.
    Failed,
}

/// What the near side is told of a song that is open on another PC than the host (PRJ-036).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum Elsewhere {
    /// The question before it is taken from there, answered with [`ToHost::TakeOver`]. `here`:
    /// that PC is the near side's own. `why`: it was asked, and does not close the song now.
    Open {
        name: String,
        pc: String,
        here: bool,
        why: Option<String>,
    },
    /// That PC is being reached, then closing the song (`closing`).
    Waits { pc: String, closing: bool },
    /// The song is open, and something of it is to be told.
    Opened(Arrived),
}

/// What a song that came from another PC does not show by itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arrived {
    /// It goes on from a draft of this time (milliseconds), or a save (`true`), that may not be
    /// the last of that PC's.
    pub older: Option<(u64, bool)>,
    /// The version that keeps what was not saved there, which the song does not go on from.
    pub aside: Option<String>,
}

/// One message on a bulk stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Bulk {
    /// The whole song: the change from an empty song, its long texts left out and named in
    /// `later`. `song_mark` marks the song: new each time the host opens or makes a song, and
    /// each time Xirius starts there ([`new_mark`]). `seen` is the count of the host's own
    /// changes it includes; `ran`, the last edit of a near side's copy the host took, whatever
    /// link it came by.
    Song {
        serial: u64,
        song_mark: u64,
        seen: u64,
        song: SongDelta,
        later: Vec<String>,
        head: Head,
        ran: Option<Ran>,
    },
    /// Long texts the song named and left out, by their hash.
    Texts { texts: Vec<(String, String)> },
    /// A clip's peaks, as the near side's peak store keeps them.
    Peaks { clip: String, peaks: Vec<u8> },
}

/// The drag's sound: the song as a drag sounds it, as a change from the confirmed song the
/// near side had seen `seen` of the host's changes in. Only the newest is sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Heard {
    pub seen: u64,
    pub delta: SongDelta,
}

/// The first byte of a datagram says what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Datagram {
    /// The rest is an audio packet (`remote_audio::Packet`).
    Sound = 1,
    /// The rest is the meters ([`crate::more::Meters`]).
    Meters = 2,
}

impl Datagram {
    pub fn of(first: u8) -> Option<Datagram> {
        match first {
            1 => Some(Datagram::Sound),
            2 => Some(Datagram::Meters),
            _ => None,
        }
    }
}

/// A whole song as [`Bulk::Song`] carries it: the change from an empty song.
pub fn whole(song: &Project) -> CmdResult<SongDelta> {
    SongDelta::between(&Project::new(""), song)
}

/// The song [`whole`] was taken from, `known` giving the long texts it left out.
pub fn from_whole(song: &SongDelta, known: impl Fn(&str) -> Option<String>) -> CmdResult<Project> {
    song.apply_with(&Project::new(""), known)
}

/// Why a message was not taken: the session closes.
#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("相手から読めないメッセージが届きました")
    }
}

impl std::error::Error for Malformed {}

/// A message's body, as the frames carry it.
pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    // The types here serialize without failing: maps with string keys, no floats as keys.
    serde_json::to_vec(message).unwrap_or_default()
}

/// A message from its body; anything else (broken, unknown, too deep) is [`Malformed`].
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Malformed> {
    serde_json::from_slice(body).map_err(|_| Malformed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_comes_back_as_it_went() {
        let asks = [
            ToHost::Run {
                copy: 7,
                song_mark: 9,
                seq: 3,
                seen: 1,
                name: "track.add.audio".into(),
                args: serde_json::json!({"name": "a"})
                    .as_object()
                    .unwrap()
                    .clone(),
            },
            ToHost::Play(Play::Seek { at: 960 }),
            ToHost::Open { number: 2 },
            ToHost::Reopen { number: None },
            ToHost::Answer {
                choice: Answer::Discard,
            },
            ToHost::TakeOver { go: true },
            ToHost::Check {
                seen: 4,
                hash: "00ff".into(),
            },
            ToHost::More(crate::more::Ask::Plugins),
            ToHost::More(crate::more::Ask::Peaks {
                clips: vec!["clp7".into()],
            }),
        ];
        for a in asks {
            assert_eq!(decode::<ToHost>(&encode(&a)).unwrap(), a);
        }
        let told = ToNear::Done {
            seq: 3,
            result: Err(CmdError::invalid("x")),
            delta: SongDelta::default(),
            head: Head::default(),
        };
        assert_eq!(decode::<ToNear>(&encode(&told)).unwrap(), told);
        let more = ToNear::More(crate::more::Told::Answer {
            id: 2,
            result: Ok(serde_json::json!({"rows": []})),
        });
        assert_eq!(decode::<ToNear>(&encode(&more)).unwrap(), more);
        let open = |why: Option<&str>| {
            ToNear::Elsewhere(Elsewhere::Open {
                name: "夜の散歩".into(),
                pc: "スタジオの PC".into(),
                here: false,
                why: why.map(Into::into),
            })
        };
        for told in [
            open(None),
            open(Some("録音中のため")),
            ToNear::Elsewhere(Elsewhere::Waits {
                pc: "スタジオの PC".into(),
                closing: true,
            }),
            ToNear::Elsewhere(Elsewhere::Opened(Arrived {
                older: Some((3, false)),
                aside: Some("v4-b83e55".into()),
            })),
            ToNear::Elsewhere(Elsewhere::Opened(Arrived::default())),
        ] {
            assert_eq!(decode::<ToNear>(&encode(&told)), Ok(told));
        }
        for told in [ToNear::Here, ToNear::NoSong] {
            assert_eq!(decode::<ToNear>(&encode(&told)), Ok(told));
        }
        assert_eq!(
            decode::<ToHost>(br#"{"t":"more","m":"format_disk"}"#),
            Err(Malformed)
        );
    }

    #[test]
    fn what_is_not_a_message_is_refused_without_a_panic() {
        for body in [
            &b""[..],
            b"{",
            b"null",
            b"{\"t\":\"format_disk\"}",
            b"{\"t\":\"run\",\"seq\":-1}",
            &[0xff; 64],
            "[".repeat(100_000).as_bytes(),
        ] {
            assert_eq!(decode::<ToHost>(body), Err(Malformed));
            assert_eq!(decode::<ToNear>(body), Err(Malformed));
            assert_eq!(decode::<Bulk>(body), Err(Malformed));
        }
        assert_eq!(Datagram::of(0), None);
        assert_eq!(Datagram::of(9), None);
    }
}
