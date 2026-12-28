//! Each side's step over a [`Wire`]: what arrived is taken, the side moves on, and what it
//! has to say is sent. A frame that is not one of the protocol's closes the session.

use std::collections::VecDeque;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use serde_json::{Map, Value};
use xirius_core::delta::SongDelta;
use xirius_core::model::Project;
use xirius_remote::proto::{self, Bulk, Elsewhere, Heard, Malformed, ToHost, ToNear};
use xirius_session::remote_audio::receive::{MAX_MS, RELAY_MAX_MS};

use super::host::{Operated, Outgoing};
use super::update::near::Wanted;
use super::wire::{Event, Frame, Wire};
use super::{DeviceId, Opening, Question, SongRow};
use crate::elsewhere::THIS_PC;
use crate::studio::Studio;

/// The host's end of a session.
pub(crate) struct HostLink {
    pub(crate) wire: Box<dyn Wire>,
    pub(crate) op: Operated,
    pub(crate) closed: bool,
    /// When the other side last said anything.
    pub(crate) heard_at: Instant,
    /// When this side last said something on the streams (the sound and the meters, lost on
    /// the way without a word, do not count).
    said_at: Instant,
}

impl HostLink {
    pub(crate) fn new(wire: Box<dyn Wire>, mut op: Operated, now: Instant) -> HostLink {
        op.sound_out = Some(wire.sound_out());
        HostLink {
            wire,
            op,
            closed: false,
            heard_at: now,
            said_at: now,
        }
    }
}

impl Studio {
    /// One step of the host's side. `Err` when the other side said something that is not
    /// the protocol's: the caller closes the session.
    pub(crate) fn host_step(&mut self, link: &mut HostLink, now: Instant) -> Result<(), Malformed> {
        link.op.set_relayed(link.wire.relayed());
        // design-lint: allow(ui-blocking-io) ARC-063: takes what the wire's threads queued, without waiting.
        while let Some(event) = link.wire.recv(now) {
            link.heard_at = now;
            match event {
                Event::Closed => {
                    link.closed = true;
                    break;
                }
                Event::Frame(Frame::Op(body)) => link.op.ask(proto::decode::<ToHost>(&body)?),
                Event::Frame(Frame::Latest(body)) => link.op.hear(proto::decode::<Heard>(&body)?),
                Event::Frame(Frame::Bulk { .. } | Frame::Datagram(_)) | Event::Arriving { .. } => {
                    return Err(Malformed);
                }
            }
        }
        if now.saturating_duration_since(link.heard_at) > proto::GONE_AFTER {
            // Gone without a word: the song comes back here as when it says goodbye.
            link.closed = true;
            return Ok(());
        }
        self.operated_step(&mut link.op, now);
        let mut out = link.op.take_out();
        // Nothing to say for a while: the other side is told this side is still there, so that
        // it can tell a host that does not answer.
        if now.saturating_duration_since(link.said_at) >= proto::HERE_EVERY
            && !out.iter().any(|o| !matches!(o, Outgoing::Datagram(_)))
        {
            out.push(Outgoing::Op(ToNear::Here));
        }
        for out in out {
            let frame = match out {
                Outgoing::Op(m) => Frame::Op(proto::encode(&m)),
                Outgoing::Bulk(b) => Frame::Bulk {
                    tag: 0,
                    body: proto::encode(&b),
                },
                Outgoing::Whole { serial, body } => Frame::Bulk { tag: serial, body },
                Outgoing::Datagram(d) => Frame::Datagram(d),
            };
            if !matches!(frame, Frame::Datagram(_)) {
                link.said_at = now;
            }
            link.wire.send(frame, now);
        }
        Ok(())
    }
}

/// Begins what is refused while this PC operates another's song.
pub(crate) const OPERATING: &str = "ほかの PC の曲を操作している間は、";

/// Said when the copy changed without being sent, and the host's song replaces it.
pub(crate) const STRAYED: &str =
    "この画面での変更が送られなかったため、ほかの PC の曲を受け取り直します";

/// Said when edits made here no longer apply to the host's song, which changed first.
pub(crate) fn dropped_text(dropped: usize) -> String {
    format!("ホストの曲が先に変わったため、この画面での変更 {dropped} 件は入りませんでした")
}

/// Said when edits made here were not sent again: the host's song came as another song
/// (opened there, or opened again as Xirius started again). Some may have reached it before
/// their answer was lost, so it is not said they are not in it.
pub(crate) fn reopened_text(count: usize) -> String {
    format!("ホストで曲が開き直されたため、この画面での変更 {count} 件は送り直しませんでした")
}

/// Said once a song never saved was saved from here: on which PC, in which folder and as what.
pub(crate) fn saved_text(pc: &str, folder: Option<&str>, name: &str) -> String {
    match folder {
        Some(folder) => format!("{pc} の「{folder}」に「{name}」として保存しました"),
        None => format!("{pc} に「{name}」として保存しました"),
    }
}

/// The copy changed without being sent: a test fails here; in use, the screen goes on.
fn stray_found() {
    #[cfg(test)]
    panic!("the host's song changed here without going through Song::run");
}

/// What the screen shows of the near side, to tell whether a step moved it.
#[derive(Clone, PartialEq)]
pub(crate) struct Seen {
    pub(crate) heard: u64,
    /// The host does not answer (see [`NearLink::silent_since`]).
    pub(crate) silent: bool,
    pub(crate) playhead: xirius_core::time::Tick,
    pub(crate) playing: bool,
    /// The host's play state as it told it last.
    pub(crate) told: Option<proto::Playing>,
}

/// The near side's end of a session.
pub(crate) struct NearLink {
    pub(crate) wire: Box<dyn Wire>,
    /// The host this link goes to.
    pub(crate) host: DeviceId,
    /// How many things have arrived: the screen is drawn again when this moves.
    pub(crate) heard: u64,
    /// This side's fingerprint being worked out off the screen's thread.
    check: Option<mpsc::Receiver<(u64, String)>>,
    pub(crate) songs: Vec<SongRow>,
    pub(crate) opening: Option<Opening>,
    pub(crate) question: Option<Question>,
    /// The PC the host waits for to close the song it opens: its name, and whether it was
    /// reached (PRJ-036).
    pub(crate) waits: Option<(String, bool)>,
    /// Edits dropped: the host's song changed first (by itself, or while the link was down),
    /// and they no longer applied.
    pub(crate) dropped: usize,
    pub(crate) closed: bool,
    /// What the screen asked of the host (open a song, an answer), not sent yet.
    pub(crate) asks: Vec<ToHost>,
    /// The whole song the operation stream waits for, what came on it since, and a whole song
    /// that came before the operation stream said it: the bulk streams have no order.
    awaiting: Option<u64>,
    held: VecDeque<ToNear>,
    early: Option<(u64, Bulk)>,
    /// When this side last said anything.
    said_at: Option<Instant>,
    /// When anything last arrived from the host (from the first step on).
    heard_at: Option<Instant>,
    /// Since when the host has said nothing, once that has gone on for
    /// [`proto::SILENT_AFTER`] while the link is up: it does not answer, and no edit is taken
    /// until it does. What waits for its answer stays, and is answered or goes again.
    pub(crate) silent_since: Option<Instant>,
    /// The metronome goes on as this side had it, on a link made again: see
    /// [`Metronome::told`].
    metronome: Metronome,
}

/// The metronome over a link made again. Xirius on the host does not keep it, and starts with
/// it off: it is put back as this side had it, unless somebody turned it on or off there since
/// (a person at the host may have, while the link was down), and then it is the host's.
#[derive(Clone, Copy, PartialEq)]
enum Metronome {
    /// As the host says it.
    Host,
    /// As this side had it when the link was lost, until the host says somebody set it.
    Kept {
        /// The host was told.
        sent: bool,
    },
}

impl Metronome {
    /// The host said how its metronome is, and this side shows it `on`: (how it is shown now,
    /// whether the host is to be told so).
    fn told(&mut self, playing: &proto::Playing, on: bool) -> (bool, bool) {
        let Metronome::Kept { sent } = self else {
            return (playing.metronome, false);
        };
        if playing.metronome_set {
            *self = Metronome::Host;
            return (playing.metronome, false);
        }
        let ask = playing.metronome != on && !std::mem::replace(sent, true);
        (on, ask)
    }
}

impl NearLink {
    pub(crate) fn new(wire: Box<dyn Wire>, host: DeviceId) -> NearLink {
        NearLink {
            wire,
            host,
            heard: 0,
            check: None,
            songs: Vec::new(),
            opening: None,
            question: None,
            waits: None,
            dropped: 0,
            closed: false,
            asks: vec![ToHost::Songs],
            awaiting: None,
            held: VecDeque::new(),
            early: None,
            said_at: None,
            heard_at: None,
            silent_since: None,
            metronome: Metronome::Host,
        }
    }

    /// The host's song is let go of here, the link kept, with `waiting` edits not answered. The
    /// metronome is as the host says it from now on: a press on its way there may be dropped.
    pub(crate) fn let_go(&mut self, waiting: usize) {
        self.dropped += waiting;
        self.metronome = Metronome::Host;
    }

    /// A link made again, the host's song still shown here.
    pub(crate) fn again(&mut self) {
        self.asks.push(ToHost::Resend);
        self.metronome = Metronome::Kept { sent: false };
    }

    /// Part of a bulk item arrived: `got` of the `of` bytes sent. Of the whole song being
    /// opened, the screen shows as much of the size the host said.
    fn arriving(&mut self, tag: u64, got: u64, of: u64) {
        // Tag 0 is anything but a whole song; once the operation stream named the song, only it.
        if tag == 0 || of == 0 || self.awaiting.is_some_and(|serial| serial != tag) {
            return;
        }
        if let Some(Opening::Song { received, total }) = &mut self.opening {
            let part = u128::from(*total) * u128::from(got.min(of)) / u128::from(of);
            *received = u64::try_from(part).unwrap_or(*total);
        }
    }
}

impl Studio {
    /// This device starts showing the host's song, as it first arrives whole: before that,
    /// this device's own song stays.
    pub(crate) fn begin_operating(&mut self, now: Instant) {
        // This PC's player lets go: the sound is the host's from now on.
        self.transport.reset();
        let song = crate::song::Song::empty_after(&self.song);
        self.song = song;
        self.song.show_remote(now);
        self.transport.far = Some(Box::default());
        // What the start screen said is not left on the song.
        self.toast = None;
        self.after_edit();
    }

    /// On a host's song, a command the window would run on a worker of its own (a save, an
    /// undo, an import) goes the way [`crate::song::Song::run`] sends it, or is refused there
    /// with why: the worker would change the copy only. True when the song is a host's.
    pub(crate) fn far_command(&mut self, command: &str, raw: Map<String, Value>) -> bool {
        if self.song.shadow().is_none() {
            return false;
        }
        // design-lint: allow(ui-blocking-io) ARC-064: on a host's song Song::run edits the copy in memory and sends the command, or refuses it.
        match self.song.run(command, Value::Object(raw)) {
            Ok(_) => self.after_edit(),
            Err(e) => self.error = Some(e),
        }
        true
    }

    /// On a host's song, what works on this PC's own song only (opening one, keeping a draft,
    /// writing the song) is refused, saying `why`. True when it is.
    pub(crate) fn far_refuses(&mut self, why: &str) -> bool {
        if self.song.shadow().is_none() {
            return false;
        }
        self.warn(format!("{OPERATING}{why}"), None);
        true
    }

    /// On a host's song, a take is refused, saying why: this PC records nowhere there. True
    /// when it is.
    pub(crate) fn far_refuses_record(&mut self) -> bool {
        self.far_refuses("録音はできません")
    }

    /// On a host's song, a track's arm (`track.arm` with `args`) is not turned on from here, as
    /// a take is not: refused with the same words. Taking arms off goes through. True when
    /// refused.
    pub(crate) fn far_refuses_arm(&mut self, args: &Value) -> bool {
        if self.song.shadow().is_none() {
            return false;
        }
        let flag = |name: &str| args.get(name).and_then(Value::as_bool) == Some(true);
        let on = if flag("off") {
            false
        } else if flag("on") {
            true
        } else {
            // Turned over as the command does it: by the first track's arm.
            let first = args
                .get("ids")
                .and_then(|ids| ids.get(0))
                .and_then(Value::as_str)
                .and_then(|id| id.parse::<xirius_core::id::TrackId>().ok());
            let p = self.project();
            !first
                .and_then(|id| p.tracks.get(&id))
                .is_some_and(|t| t.armed)
        };
        on && self.far_refuses_record()
    }

    /// One step of the near side. `Err` as for [`Studio::host_step`].
    pub(crate) fn near_step(&mut self, link: &mut NearLink, now: Instant) -> Result<(), Malformed> {
        if let Some((shadow, session)) = self.song.shadow_mut()
            && shadow.strayed(session)
        {
            // The copy changed by a way that does not send what it does: a fault here, which
            // a test must not pass. The host's song then replaces the copy.
            stray_found();
            shadow.saw(session);
            self.error = Some(STRAYED.into());
            link.wire
                .send(Frame::Op(proto::encode(&ToHost::Resend)), now);
        }
        let max_ms = if link.wire.relayed() {
            RELAY_MAX_MS
        } else {
            MAX_MS
        };
        // The host's sound plays on a thread of its own from the start: it comes beside the
        // frames, never through this thread.
        let mode = self.transport.mode;
        if let Some(far) = &mut self.transport.far {
            if !far.listening()
                && let Some(input) = link.wire.sound_in()
            {
                far.listen(input, mode, max_ms);
            }
            far.set(mode, max_ms);
        }
        // Closed, the wire says so on every call: it was heard once.
        link.heard_at.get_or_insert(now);
        while !link.closed
            // design-lint: allow(ui-blocking-io) ARC-063: takes what the wire's threads queued, without waiting.
            && let Some(event) = link.wire.recv(now)
        {
            link.heard_at = Some(now);
            match event {
                Event::Closed => {
                    link.heard += 1;
                    link.closed = true;
                    self.near_lost(link);
                    break;
                }
                Event::Frame(Frame::Op(body)) => {
                    let message = proto::decode::<ToNear>(&body)?;
                    // Said again now and then while no sound comes (and 「ここにいる」 while
                    // nothing else is): what it changes is in what is seen.
                    let again = matches!(message, ToNear::Playing(_) | ToNear::Here);
                    self.near_op(link, message, now);
                    if again {
                        continue;
                    }
                }
                Event::Frame(Frame::Bulk { body, .. }) => {
                    self.near_bulk_in(link, proto::decode::<Bulk>(&body)?, now);
                }
                Event::Arriving { tag, got, of } => link.arriving(tag, got, of),
                Event::Frame(Frame::Datagram(d)) => {
                    // The sound goes to the sound thread on the wire's own; the meters come here.
                    let (kind, rest) = d.split_first().ok_or(Malformed)?;
                    if proto::Datagram::of(*kind) == Some(proto::Datagram::Meters) {
                        self.far_meters(rest, now);
                    }
                }
                Event::Frame(Frame::Latest(_)) => return Err(Malformed),
            }
            link.heard += 1;
        }
        // The host has said nothing for a while: it does not answer, and no edit is taken
        // until it does. A link lost is said by the network side, and refuses edits itself.
        link.silent_since = link
            .heard_at
            .filter(|at| !link.closed && now.saturating_duration_since(*at) >= proto::SILENT_AFTER);
        if let Some((shadow, _)) = self.song.shadow_mut() {
            shadow.set_silent(link.silent_since.is_some());
        }
        self.near_send(link, now);
        Ok(())
    }

    /// A message of the operation stream, in its order with the whole songs.
    fn near_op(&mut self, link: &mut NearLink, message: ToNear, now: Instant) {
        if link.awaiting.is_some() {
            link.held.push_back(message);
            return;
        }
        if let ToNear::Whole { serial } = message {
            if self.song.shadow().is_none() {
                // The first song asked for: this device shows the host's from now on.
                self.begin_operating(now);
            }
            match link.early.take() {
                Some((s, song)) if s == serial => self.near_bulk(link, song, now),
                early => {
                    link.early = early;
                    link.awaiting = Some(serial);
                }
            }
            return;
        }
        self.near_told(link, message, now);
    }

    fn near_bulk_in(&mut self, link: &mut NearLink, bulk: Bulk, now: Instant) {
        let Bulk::Song { serial, .. } = &bulk else {
            self.near_bulk(link, bulk, now);
            return;
        };
        if link.awaiting != Some(*serial) {
            link.early = Some((*serial, bulk));
            return;
        }
        link.awaiting = None;
        self.near_bulk(link, bulk, now);
        while link.awaiting.is_none()
            && let Some(message) = link.held.pop_front()
        {
            self.near_op(link, message, now);
        }
    }

    pub(super) fn near_lost(&mut self, link: &mut NearLink) {
        // What was opening is not coming, and what the host asked is not waited for.
        link.opening = None;
        link.question = None;
        link.waits = None;
        if let Some((shadow, _)) = self.song.shadow_mut() {
            shadow.lose_link();
        }
        if let Some(far) = &mut self.transport.far {
            far.hang_up();
        }
        self.transport.playing = false;
        self.after_edit();
    }

    fn near_told(&mut self, link: &mut NearLink, message: ToNear, now: Instant) {
        match message {
            m @ (ToNear::Done { .. }
            | ToNear::Retry { .. }
            | ToNear::Changed { .. }
            | ToNear::Head(_)) => {
                if let ToNear::Done { result: Err(e), .. } = &m {
                    self.error = Some(e.message.clone());
                }
                // The host saved the song without a plug-in's last state (PRJ-035). A host of
                // an older version does not say so.
                let left_out = match &m {
                    ToNear::Done { result: Ok(r), .. } => {
                        r[crate::left_out::FAR].as_str().map(str::to_string)
                    }
                    _ => None,
                };
                let Some((shadow, session)) = self.song.shadow_mut() else {
                    return;
                };
                let taken = shadow.take(session, m, now);
                if shadow.take_saved() {
                    self.far_saved();
                }
                if let Some(told) = left_out {
                    self.toast = Some(crate::toast::Toast {
                        info: true,
                        ..crate::toast::Toast::plain(told)
                    });
                }
                self.near_dropped(link);
                if taken.is_err() {
                    // The copy went its own way: the host sends the song whole.
                    link.wire
                        .send(Frame::Op(proto::encode(&ToHost::Resend)), now);
                }
                self.after_edit();
            }
            ToNear::Playing(playing) => {
                let (metronome, ask) = link.metronome.told(&playing, self.transport.metronome);
                self.transport.playing = playing.playing;
                self.transport.looping = playing.looping;
                self.transport.metronome = metronome;
                self.transport.metronome_set |= playing.metronome_set;
                if let Some(far) = &mut self.transport.far {
                    if ask {
                        far.press(proto::Play::Metronome { on: metronome });
                    }
                    far.tell(playing);
                }
            }
            ToNear::Songs { songs } => {
                link.songs = songs
                    .into_iter()
                    .map(|s| SongRow {
                        number: s.number,
                        name: s.name,
                        saved: s.saved,
                        place: s.place,
                    })
                    .collect();
            }
            ToNear::Opening { stage } => {
                link.waits = None;
                link.opening = match stage {
                    proto::Stage::Opening => Some(Opening::Asked),
                    proto::Stage::Sending { bytes } => Some(Opening::Song {
                        received: 0,
                        total: bytes,
                    }),
                    proto::Stage::Extras { bytes } => Some(Opening::Extras {
                        received: 0,
                        total: bytes,
                    }),
                    proto::Stage::Done => None,
                    proto::Stage::Failed => Some(Opening::Failed),
                };
            }
            ToNear::Question { name, new_song } => {
                link.question = Some(Question::Unsaved { name, new_song });
            }
            ToNear::Elsewhere(told) => match told {
                Elsewhere::Open {
                    name,
                    pc,
                    here,
                    why,
                } => {
                    link.waits = None;
                    link.question = Some(Question::Elsewhere {
                        name,
                        pc: if here { THIS_PC.into() } else { pc },
                        why,
                    });
                }
                Elsewhere::Waits { pc, closing } => link.waits = Some((pc, closing)),
                Elsewhere::Opened { at_ms, saved } => {
                    let now = xirius_core::store::now_ms();
                    self.warn(crate::elsewhere::opened_text(now, at_ms, saved), None);
                }
            },
            ToNear::Refused { reason } => self.error = Some(reason),
            ToNear::Saved { folder, name } => {
                let pc = self
                    .remote_host_name(link.host)
                    .unwrap_or_else(|| "相手の PC".into());
                self.toast = Some(crate::toast::Toast {
                    done: true,
                    ..crate::toast::Toast::plain(saved_text(&pc, folder.as_deref(), &name))
                });
            }
            ToNear::NoSong => {
                // The song shown here is not open there any more: it is asked for again
                // ([`Studio::update_reopen`]), and takes no edit until it is.
                if let Some((shadow, _)) = self.song.shadow_mut() {
                    shadow.lose_link();
                    self.remote.reopen = Some((Wanted::Shown { asked: false }, now));
                }
            }
            ToNear::Whole { .. } | ToNear::Here => {}
            ToNear::More(told) => self.far_told(told, now),
        }
    }

    fn near_bulk(&mut self, link: &mut NearLink, bulk: Bulk, now: Instant) {
        if let Bulk::Peaks { clip, peaks } = &bulk {
            return self.far_peaks_came(clip, peaks);
        }
        if let (Bulk::Texts { texts }, Some(Opening::Extras { received, .. })) =
            (&bulk, &mut link.opening)
        {
            *received += texts.iter().map(|(_, t)| t.len() as u64).sum::<u64>();
        }
        let whole = matches!(bulk, Bulk::Song { .. });
        let Some((shadow, session)) = self.song.shadow_mut() else {
            return;
        };
        let taken = match bulk {
            Bulk::Song {
                song_mark,
                seen,
                song,
                head,
                ran,
                ..
            } => shadow
                .whole(&song)
                .and_then(|p| shadow.take_song(session, p, song_mark, seen, head, ran, now)),
            Bulk::Texts { texts } => shadow.add_texts(session, texts),
            Bulk::Peaks { .. } => Ok(()),
        };
        if !shadow.waits() && matches!(link.opening, Some(Opening::Extras { .. })) {
            link.opening = None;
        }
        let saved = shadow.take_saved();
        match taken {
            Ok(()) => self.remote.wholes += u64::from(whole),
            Err(e) => self.error = Some(e.message),
        }
        if saved {
            self.far_saved();
        }
        self.near_dropped(link);
        self.after_edit();
    }

    /// Edits of this side the host's song had changed under (by itself, or while the link was
    /// down) and that no longer apply, or not sent again as the host's song is another:
    /// counted, and said.
    fn near_dropped(&mut self, link: &mut NearLink) {
        let Some((shadow, _)) = self.song.shadow_mut() else {
            return;
        };
        let dropped = shadow.take_dropped();
        if dropped > 0 {
            link.dropped += dropped;
            self.error = Some(dropped_text(dropped));
        }
        let reopened = shadow.take_reopened();
        if reopened > 0 {
            link.dropped += reopened;
            self.error = Some(reopened_text(reopened));
        }
    }

    fn near_send(&mut self, link: &mut NearLink, now: Instant) {
        let mut out: Vec<Frame> = Vec::new();
        if let Some((shadow, _)) = self.song.shadow_mut() {
            out.extend(
                shadow
                    .take_outbox()
                    .into_iter()
                    .map(|m| Frame::Op(proto::encode(&m))),
            );
        }
        self.near_dropped(link);
        let project = self.project();
        let heard = self.song.shadow().map(|s| (s.seen(), s.base().clone()));
        if let Some(far) = &mut self.transport.far {
            out.extend(
                far.take_outbox()
                    .into_iter()
                    .map(|p| Frame::Op(proto::encode(&ToHost::Play(p)))),
            );
            if let Some(song) = far.take_heard(&project)
                && let Some((seen, base)) = &heard
                && let Ok(delta) = SongDelta::between(base, &song)
            {
                out.push(Frame::Latest(proto::encode(&Heard { seen: *seen, delta })));
            }
            match far.pump(&project) {
                Some(at) => self.playhead = at,
                None if !self.transport.playing || far.stats().is_none() => {
                    self.playhead = far.told().at;
                }
                None => {}
            }
        }
        self.far_send(&mut out, now);
        self.near_check(link, now, &mut out);
        let quiet = link
            .said_at
            .is_none_or(|at| now.saturating_duration_since(at) >= proto::HERE_EVERY);
        if out.is_empty() && quiet && !link.closed {
            out.push(Frame::Op(proto::encode(&ToHost::Here)));
        }
        if !out.is_empty() {
            link.said_at = Some(now);
        }
        for frame in out {
            link.wire.send(frame, now);
        }
    }

    /// After a quiet second, the fingerprint of the confirmed song goes to the host.
    fn near_check(&mut self, link: &mut NearLink, now: Instant, out: &mut Vec<Frame>) {
        if let Some(rx) = &link.check {
            match rx.try_recv() {
                Ok((seen, hash)) => {
                    link.check = None;
                    out.push(Frame::Op(proto::encode(&ToHost::Check { seen, hash })));
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => link.check = None,
            }
        }
        let due = self
            .song
            .shadow_mut()
            .and_then(|(shadow, _)| shadow.check_due(now));
        if let Some((seen, base)) = due {
            link.check = Some(fingerprint(seen, base));
        }
    }
}

/// The song's fingerprint, worked out on a thread of its own: it takes as long as the song is
/// large.
fn fingerprint(seen: u64, song: Arc<Project>) -> mpsc::Receiver<(u64, String)> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send((seen, song.content_hash()));
    });
    rx
}
