//! The stand-in for [`Remote`](crate::remote::Remote) a script of pictures and the tests put in:
//! made-up PCs, songs and a sample pairing code, so no picture holds a real device or a real
//! code, and no key, folder or socket is made.

use std::time::{Duration, Instant};

use super::{Operator, Source};
use crate::remote::{
    DeviceId, LinkState, LinkView, Opening, PeerRow, Question, RemoteError, SongRow,
};

/// The sample code the pictures show: as long as a real one, made up, of no device.
pub const SAMPLE_CODE: &str = "xirius-pair:1:SampleCodeForPicturesOnly-NotOfAnyDevice_SampleCodeForPicturesOnly-NotOfAnyDevice_Xi";
/// The made-up PCs of the pictures.
pub const STUDIO: &str = "スタジオの PC";
pub const LAPTOP: &str = "ノート PC";
pub const LIVING: &str = "リビングの PC";

/// A made-up device's id: the `n`th public key that the bytes `[i; 32]` make, counting from 0.
pub fn sample_id(n: usize) -> DeviceId {
    (0u8..=255)
        .filter_map(|i| xirius_remote::PublicKey::from_bytes(&[i; 32]).ok())
        .nth(n)
        .map(DeviceId)
        .expect("enough byte patterns are keys")
}

/// A made-up row: registered `added_days` ago, last seen `seen_days` ago.
pub fn sample_peer(n: usize, name: &str, seen_days: Option<u64>) -> PeerRow {
    let now = xirius_core::store::now_ms() / 1000;
    PeerRow {
        id: sample_id(n),
        name: name.to_string(),
        added: now.saturating_sub(30 * 86_400),
        last_seen: seen_days.map(|d| now.saturating_sub(d * 86_400)),
    }
}

/// The studio PC's recent songs, as the mock lists them.
pub fn sample_songs() -> Vec<SongRow> {
    let now = xirius_core::store::now_ms() / 1000;
    [
        ("夜の散歩", 20 * 60),
        ("朝のスケッチ", 86_400 + 3600),
        ("海辺のテーマ", 4 * 86_400),
        ("2026-10-09", 9 * 86_400),
        ("ワルツ 3", 14 * 86_400),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, ago))| SongRow {
        number: i as u32,
        name: name.to_string(),
        saved: now.saturating_sub(ago),
    })
    .collect()
}

/// Remote control as a script sets it.
#[derive(Default)]
pub struct Stage {
    pub available: bool,
    pub accepting: bool,
    /// The open code, and how long it says it stays good (fixed, so the picture is the same).
    pub code: Option<(String, Duration)>,
    pub devices: Vec<PeerRow>,
    pub new_devices: Vec<PeerRow>,
    pub operator: Option<Operator>,
    /// Why remote control could not start.
    pub failure: Option<String>,
    pub hosts: Vec<PeerRow>,
    pub pairing: bool,
    pub paired: Option<Result<PeerRow, RemoteError>>,
    pub link: Option<LinkView>,
    pub songs: Vec<SongRow>,
    pub opening: Option<Opening>,
    pub question: Option<Question>,
    /// A link asked for is refused at once.
    pub refuse: bool,
    /// What was asked of it, in order (the tests read it).
    pub asked: Vec<String>,
}

/// The PC `name` operating this one, known by its id.
pub fn operator(n: usize, name: &str) -> Operator {
    Operator {
        id: Some(sample_id(n)),
        name: name.to_string(),
    }
}

impl Stage {
    /// On, with nothing registered.
    pub fn on() -> Stage {
        Stage {
            available: true,
            ..Stage::default()
        }
    }

    /// A link to host `id` in `state`.
    pub fn linked(&mut self, id: DeviceId, state: LinkState) {
        self.link = Some(LinkView {
            host: id,
            state,
            retry_at: None,
            route: None,
            dropped: 0,
            rtt: None,
        });
    }
}

impl Source for Stage {
    fn available(&self) -> bool {
        self.available
    }
    fn failure(&self) -> Option<String> {
        self.failure.clone()
    }
    fn accepting(&self) -> bool {
        self.accepting
    }
    fn set_accepting(&mut self, on: bool) -> Result<(), RemoteError> {
        self.asked.push(format!("accept {on}"));
        self.accepting = on;
        if !on {
            self.code = None;
        }
        Ok(())
    }
    fn open_code(&mut self) -> Result<(), RemoteError> {
        self.asked.push("open code".into());
        self.code = Some((SAMPLE_CODE.into(), Duration::from_secs(9 * 60 + 58)));
        Ok(())
    }
    fn code(&self, _now: Instant) -> Option<(&str, Duration)> {
        self.code.as_ref().map(|(t, left)| (t.as_str(), *left))
    }
    fn close_code(&mut self) -> Result<(), RemoteError> {
        self.code = None;
        Ok(())
    }
    fn devices(&self) -> Vec<PeerRow> {
        self.devices.clone()
    }
    fn revoke(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        self.asked.push("revoke".into());
        self.devices.retain(|d| d.id != id);
        Ok(())
    }
    fn take_new_devices(&mut self) -> Vec<PeerRow> {
        std::mem::take(&mut self.new_devices)
    }
    fn operator(&self) -> Option<Operator> {
        self.operator.clone()
    }
    fn take_back(&mut self) {
        self.asked.push("take back".into());
        self.operator = None;
    }
    fn hosts(&self) -> Vec<PeerRow> {
        self.hosts.clone()
    }
    fn forget_host(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        self.asked.push("forget".into());
        self.hosts.retain(|h| h.id != id);
        if self.link.as_ref().is_some_and(|l| l.host == id) {
            self.link = None;
        }
        Ok(())
    }
    fn pair(&mut self, _text: &str) -> Result<(), RemoteError> {
        self.asked.push("pair".into());
        self.pairing = true;
        Ok(())
    }
    fn pairing(&self) -> bool {
        self.pairing
    }
    fn take_paired(&mut self) -> Option<Result<PeerRow, RemoteError>> {
        let out = self.paired.take();
        if out.is_some() {
            self.pairing = false;
        }
        out
    }
    fn connect(&mut self, id: DeviceId) -> Result<(), RemoteError> {
        self.asked.push("connect".into());
        if self.refuse {
            return Err(RemoteError::Off);
        }
        self.linked(id, LinkState::Connecting);
        Ok(())
    }
    fn disconnect(&mut self) {
        self.asked.push("disconnect".into());
        self.link = None;
    }
    fn link(&self) -> Option<LinkView> {
        self.link.clone()
    }
    fn songs(&self) -> Vec<SongRow> {
        self.songs.clone()
    }
    fn open_song(&mut self, number: u32) -> Result<(), RemoteError> {
        self.asked.push(format!("open song {number}"));
        Ok(())
    }
    fn new_song(&mut self) -> Result<(), RemoteError> {
        self.asked.push("new song".into());
        Ok(())
    }
    fn opening(&self) -> Option<Opening> {
        self.opening
    }
    fn question(&self) -> Option<Question> {
        self.question.clone()
    }
    fn answer(&mut self, choice: crate::unsaved::Choice) {
        if self.question.take().is_some() {
            self.asked.push(format!("answer {choice:?}"));
        }
    }
}
