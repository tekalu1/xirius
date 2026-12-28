//! The host side (ARC-063): the device that has the song, operated from another.
//!
//! What the other device asks is run here on the screen's thread, one after another, and
//! answered with the change it made and the history after. Nothing it says is trusted: the
//! command's mark and every path it names are checked here again
//! ([`xirius_core::commands::remote::check_incoming`]); a command the song's own PC alone may
//! run (opening a file, recording, exporting) is refused, and no path of this device goes back,
//! in a list or in an error.
//!
//! A link alone only lists the songs: the host's song, its sound and its screen stay its own
//! until the other device uses a song (opens one, a new one, or the one open here). From then
//! on the sound goes to no device here (it is sent instead), this screen takes no edits, and
//! the song, the commands and the sound move on with nothing drawn.

use std::cell::Cell;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use xirius_core::command::Remote as Mark;
use xirius_core::delta::SongDelta;
use xirius_core::model::Project;
use xirius_core::session::{RunOptions, RunResult};
use xirius_core::time::Tick;
use xirius_core::{CmdError, ErrorCode};
use xirius_engine::tap::HeardTap;
use xirius_remote::more::Ask as More;
use xirius_remote::proto::{
    self, Bulk, Elsewhere, Head, Heard, Play, Playing, Ran, SaveState, Seq, SongEntry, Stage,
    ToHost, ToNear,
};
use xirius_session::output::OutputMode;
use xirius_session::recent::RecentSong;

use super::more::host::scrub_value;
use super::sound::HostSound;
use super::wire::SoundOut;
use crate::studio::Studio;

/// The position is told this often while no sound carries it.
const TELL_EVERY: Duration = Duration::from_millis(500);

/// What goes to the operating device.
#[derive(Debug)]
pub(crate) enum Outgoing {
    Op(ToNear),
    Bulk(Bulk),
    /// The whole song `serial`, already encoded (to know its size): its bulk stream is tagged
    /// with the serial, so the other side tells how much of it has arrived.
    Whole {
        serial: u64,
        body: Vec<u8>,
    },
    Datagram(Vec<u8>),
}

/// Where the host engine's heard audio is handed over when the player starts, with the
/// engine's rate: the transport fills it, the sound thread takes it.
pub(crate) type TapSlot = Arc<Mutex<Option<(HeardTap, u32)>>>;

/// The heard audio's ring: a second of frames, in up to this many spans.
const TAP_FRAMES: usize = 48_000;
const TAP_SPANS: usize = 1_024;

/// Gives a player's engine a heard tap for the sender, while another device operates this one.
pub(crate) fn hand_tap(slot: &Option<TapSlot>, audio: &mut xirius_engine::AudioEngine) {
    if let Some(slot) = slot {
        let tap = audio.set_heard_tap(TAP_FRAMES, TAP_SPANS);
        let rate = audio.setup().sample_rate as u32;
        // design-lint: allow(ui-blocking-io) ARC-063: the slot is memory only and held for a swap.
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((tap, rate));
    }
}

/// The host's state while another device operates it.
pub(crate) struct Operated {
    /// The song as last told.
    sent: Arc<Project>,
    /// The history and the saving as last told.
    head: Head,
    /// The host's own changes told.
    foreign: u64,
    /// The whole songs sent.
    wholes: u64,
    asks: VecDeque<ToHost>,
    /// The command the session's owner runs now, and its answer to come.
    job: Option<(Seq, mpsc::Receiver<Result<RunResult, CmdError>>)>,
    out: Vec<Outgoing>,
    told: Option<(Playing, Instant)>,
    /// The songs told of, by their number: a song keeps its number while the link lasts, so a
    /// list sent again never makes a press on the one before open another song.
    songs: Vec<PathBuf>,
    /// The recent songs as told last (once the other device asked), and as this PC's list was
    /// then.
    recent: Option<(Vec<SongEntry>, Vec<RecentSong>)>,
    /// A song is being opened for the other device.
    opening: bool,
    /// The question 「変更を保存しますか」 was sent.
    asked: bool,
    /// The PC that has the song being opened, as last told while it closes it (PRJ-036).
    waits: Option<(String, bool)>,
    /// The fingerprint the other device sent, and this side's being worked out.
    check: Option<(String, mpsc::Receiver<String>)>,
    /// The long texts the other device has.
    has: BTreeSet<String>,
    /// The long texts still to send, at a pace that leaves the sound and the edits room.
    texts: VecDeque<(String, String)>,
    next_text: Instant,
    /// Bytes a second for the long texts.
    text_rate: u64,
    /// The newest drag's sound.
    heard: Option<Heard>,
    /// An edit was sent back to be sent again ([`ToNear::Retry`]): this side's own changes are
    /// told once it comes, or after [`RESEND_WAIT`], so that it can land on a song that keeps
    /// changing.
    retried: bool,
    quiet_until: Option<Instant>,
    /// The output before the other device took over, to go back to: `Some` while the other
    /// device uses the song.
    output: Option<OutputMode>,
    /// Said when the song being opened for the other device is in.
    opened: Option<Rc<Cell<bool>>>,
    /// It is opened for the other device, not used as it was open here.
    fresh: bool,
    /// The other device used a song when it asked for this one: one that does not open
    /// leaves it using that.
    was_using: bool,
    tap: TapSlot,
    /// Where the sound goes: the link's, off this thread.
    pub(crate) sound_out: Option<Arc<dyn SoundOut>>,
    /// The sound's thread, while the other device uses the song.
    sound: Option<HostSound>,
    relayed: bool,
    /// A play asked while the player is prepared: where from. It plays once the player is
    /// ready, and is told as playing until then.
    held: Option<Tick>,
}

impl Operated {
    /// The host's own changes told so far: what an edit sent as it stands names as seen.
    #[cfg(test)]
    pub(crate) fn foreign(&self) -> u64 {
        self.foreign
    }

    pub(crate) fn take_out(&mut self) -> Vec<Outgoing> {
        std::mem::take(&mut self.out)
    }

    /// Something for the operating device, after what is said already.
    pub(crate) fn tell(&mut self, out: Outgoing) {
        self.out.push(out);
    }

    /// Takes a message of the operation stream, to run on the next step.
    pub(crate) fn ask(&mut self, ask: ToHost) {
        self.asks.push_back(ask);
    }

    /// The newest drag's sound (the latest-only stream).
    pub(crate) fn hear(&mut self, heard: Heard) {
        self.heard = Some(heard);
    }

    /// Whether the other device uses the song: the sound and the edits are its.
    pub(crate) fn using(&self) -> bool {
        self.output.is_some()
    }

    /// Whether everything asked is answered.
    #[cfg(test)]
    pub(crate) fn idle(&self) -> bool {
        self.asks.is_empty() && self.job.is_none()
    }

    /// The pace of the long texts: slow through a relay.
    pub(crate) fn set_relayed(&mut self, relayed: bool) {
        self.text_rate = if relayed { 8 * 1024 } else { 256 * 1024 };
        self.relayed = relayed;
        if let Some(sound) = &self.sound {
            sound.set_relayed(relayed);
        }
    }

    /// The sound's thread, for the tests.
    #[cfg(test)]
    pub(crate) fn sound(&self) -> Option<&HostSound> {
        self.sound.as_ref()
    }
}

/// How long this side's own changes wait for an edit sent back to come again.
const RESEND_WAIT: Duration = Duration::from_secs(1);

impl Studio {
    /// Another device linked to this one: it is told the songs it asks for, and nothing else
    /// changes here until it uses a song.
    pub(crate) fn begin_operated(&mut self, now: Instant) -> Operated {
        Operated {
            sent: self.project(),
            head: Head::default(),
            foreign: 0,
            wholes: 0,
            asks: VecDeque::new(),
            job: None,
            out: Vec::new(),
            told: None,
            songs: Vec::new(),
            recent: None,
            opening: false,
            asked: false,
            waits: None,
            check: None,
            has: BTreeSet::new(),
            texts: VecDeque::new(),
            next_text: now,
            text_rate: 256 * 1024,
            heard: None,
            retried: false,
            quiet_until: None,
            output: None,
            opened: None,
            fresh: false,
            was_using: false,
            tap: Arc::default(),
            sound_out: None,
            sound: None,
            relayed: false,
            held: None,
        }
    }

    /// The other device uses the song from now on: the player stops, and the sound goes
    /// nowhere here (it is sent).
    fn begin_use(&mut self, op: &mut Operated) {
        if op.using() {
            return;
        }
        if self.transport.playing {
            self.transport.pause();
        }
        op.output = Some(
            self.transport
                .switch_output(OutputMode::Silent { paced: true }, Some(op.tap.clone())),
        );
        // The sound goes on a thread of its own: this screen held up does not hold it up.
        op.sound = op
            .sound_out
            .clone()
            .map(|out| HostSound::start(op.tap.clone(), out, op.relayed));
    }

    /// The other device no longer uses the song (it is gone, or what it asked to open did not
    /// open): the sound goes back to the device it went to before, and this screen takes edits
    /// again.
    fn end_use(&mut self, op: &mut Operated) {
        let Some(output) = op.output.take() else {
            return;
        };
        if self.transport.playing {
            self.transport.pause();
        }
        self.transport.switch_output(output, None);
        // Stopped, and gone before this returns.
        op.sound = None;
        // design-lint: allow(ui-blocking-io) ARC-063: the slot is memory only and held for a swap.
        op.tap.lock().unwrap_or_else(|e| e.into_inner()).take();
        op.told = None;
    }

    /// The other device is gone: what it asked and was not run is dropped.
    pub(crate) fn end_operated(&mut self, mut op: Operated) {
        self.served_end();
        self.end_use(&mut op);
        self.remote.first_save = None;
        self.remote.saved = None;
    }

    /// The recent songs, each by its number.
    fn numbered(op: &mut Operated, recent: &[RecentSong]) -> Vec<SongEntry> {
        recent
            .iter()
            .map(|r| {
                let known = op.songs.iter().position(|d| *d == r.dir);
                let number = known.unwrap_or_else(|| {
                    op.songs.push(r.dir.clone());
                    op.songs.len() - 1
                });
                SongEntry {
                    number: number as u32,
                    name: r.name.clone(),
                    saved: r.at_ms / 1000,
                    place: place(&r.dir),
                }
            })
            .collect()
    }

    /// The recent songs changed (one saved for the first time, one opened): the other device's
    /// list follows.
    fn tell_recent(&mut self, op: &mut Operated) {
        let listed = self.keep.listed();
        let Some((told, seen)) = &op.recent else {
            return;
        };
        if seen.as_slice() == listed {
            return;
        }
        let (told, seen) = (told.clone(), listed.to_vec());
        let songs = Studio::numbered(op, &seen);
        if songs != told {
            op.out.push(Outgoing::Op(ToNear::Songs {
                songs: songs.clone(),
            }));
        }
        op.recent = Some((songs, seen));
    }

    /// A song never saved was saved from the other device: it is told where, once, after what
    /// that save was for (its answer, or the song opened next).
    fn tell_saved(&mut self, op: &mut Operated) {
        if op.opening || op.job.is_some() || self.busy() {
            return;
        }
        let Some(dir) = self.remote.saved.take() else {
            return;
        };
        let name = dir.file_name().unwrap_or_default();
        op.out.push(Outgoing::Op(ToNear::Saved {
            folder: crate::saving::folder_shown(&dir),
            name: name.to_string_lossy().into_owned(),
        }));
    }

    /// One step: the answer of the command running, the host's own changes, what was asked,
    /// the transport and the sound. Needs no window.
    pub(crate) fn operated_step(&mut self, op: &mut Operated, now: Instant) {
        if let Some((seq, rx)) = &op.job {
            match rx.try_recv() {
                Ok(result) => {
                    let seq = *seq;
                    op.job = None;
                    self.after_edit();
                    self.answer(op, seq, result);
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    let seq = *seq;
                    op.job = None;
                    self.answer(op, seq, Err(CmdError::conflict("実行できませんでした")));
                }
            }
        }
        if std::mem::take(&mut op.retried) {
            op.quiet_until = Some(now + RESEND_WAIT);
        }
        if op.quiet_until.is_some_and(|until| now >= until) {
            op.quiet_until = None;
        }
        if op.using() {
            self.play_held(op);
        }
        // The player that could not be started waits for a person here; another song asked
        // for from there replaces this one, nobody here needed.
        if op
            .asks
            .iter()
            .any(|a| matches!(a, ToHost::Open { .. } | ToHost::New | ToHost::Reopen { .. }))
        {
            self.drop_failed_preparation();
        }
        if op.job.is_none() && !self.busy() {
            // A song being opened goes whole once it is open ([`Studio::follow_open`]), not
            // first as a change.
            if op.using() && op.quiet_until.is_none() && !op.opening {
                self.tell_changes(op);
                self.tell_head_alone(op);
            }
            while op.job.is_none()
                && !self.busy()
                && let Some(ask) = op.asks.pop_front()
            {
                self.take_ask(op, ask);
            }
        }
        // While the player is prepared, playing, stopping and moving are taken as they come,
        // from among what waits: the last of them is what it does once it is ready.
        if op.using() && self.sound_preparing() {
            for ask in std::mem::take(&mut op.asks) {
                match ask {
                    ToHost::Play(play @ (Play::Play { .. } | Play::Pause | Play::Seek { .. })) => {
                        self.play_asked(op, play);
                    }
                    ask => op.asks.push_back(ask),
                }
            }
        }
        self.follow_open(op);
        self.tell_recent(op);
        self.tell_saved(op);
        if !op.using() {
            return;
        }
        self.hear_drag(op);
        self.tell_playing(op, now);
        self.finish_check(op);
        self.send_texts(op, now);
        self.served_step(op, now);
    }

    /// Whether the song is busy with something of its own (opening, saving, preparing). An
    /// AI's look counts: the session is away meanwhile, and what is asked waits for it.
    pub(crate) fn busy(&self) -> bool {
        self.opening.is_some()
            || self.transport.finishing_take
            || self.saving.is_some()
            || self.sound_preparing()
            || self.inserts_wait.is_some()
    }

    fn head(&self) -> Head {
        use crate::keep::SaveMark;
        Head {
            cursor: self.song.cursor(),
            can_undo: self.song.can_undo(),
            can_redo: self.song.can_redo(),
            label: self.song.current_label(),
            unsaved: self.song.unsaved(),
            name: self.project().name.clone(),
            place: self.song.record_dir().map(|dir| place(&dir)),
            mark: match self.save_mark() {
                SaveMark::Hidden => SaveState::Hidden,
                SaveMark::Unsaved => SaveState::Unsaved,
                SaveMark::Saving => SaveState::Saving,
                SaveMark::Saved => SaveState::Saved,
                SaveMark::Failed => SaveState::Failed,
            },
        }
    }

    /// The history and the saving, as told now with the song or a change.
    fn tell_head(&self, op: &mut Operated) -> Head {
        op.head = self.head();
        op.head.clone()
    }

    /// The history or the saving changed without the song (a save that ended): told alone.
    fn tell_head_alone(&self, op: &mut Operated) {
        let head = self.head();
        if head != op.head {
            op.head = head.clone();
            op.out.push(Outgoing::Op(ToNear::Head(head)));
        }
    }

    /// The song changed by itself (a plugin's state, a job that ended, an undo here).
    fn tell_changes(&mut self, op: &mut Operated) {
        let now = self.project();
        if Arc::ptr_eq(&now, &op.sent) {
            return;
        }
        let Ok(mut delta) = SongDelta::between(&op.sent, &now) else {
            self.send_whole(op, false);
            return;
        };
        op.sent = now;
        if delta.is_empty() {
            return;
        }
        op.foreign += 1;
        self.forget_had(op, &mut delta);
        let head = self.tell_head(op);
        op.out.push(Outgoing::Op(ToNear::Changed {
            seen: op.foreign,
            delta,
            head,
        }));
    }

    /// The long texts a change names go after it, on the bulk streams at their pace: the
    /// operation stream never carries megabytes of a plug-in's state ahead of the next edit.
    fn forget_had(&self, op: &mut Operated, delta: &mut SongDelta) {
        for (hash, text) in std::mem::take(&mut delta.blobs) {
            if !op.has.contains(&hash) && !op.texts.iter().any(|(h, _)| *h == hash) {
                op.texts.push_back((hash, text));
            }
        }
    }

    /// The whole song, its long texts to follow; `told`, its size is said first (the song
    /// being opened). Returns the size of the texts.
    fn send_whole(&mut self, op: &mut Operated, told: bool) -> u64 {
        let project = self.project();
        let Ok(mut song) = proto::whole(&project) else {
            refuse(op, "曲を送れませんでした");
            return 0;
        };
        let texts = std::mem::take(&mut song.blobs);
        let later: Vec<String> = texts
            .keys()
            .filter(|h| !op.has.contains(*h))
            .cloned()
            .collect();
        op.texts.retain(|(h, _)| texts.contains_key(h));
        for (hash, text) in texts {
            if !op.has.contains(&hash) && !op.texts.iter().any(|(h, _)| *h == hash) {
                op.texts.push_back((hash, text));
            }
        }
        op.sent = project;
        op.wholes += 1;
        let serial = op.wholes;
        let head = self.tell_head(op);
        let body = proto::encode(&Bulk::Song {
            serial,
            song_mark: self.remote.song_mark.0,
            seen: op.foreign,
            song,
            later,
            head,
            ran: self.remote.ran,
        });
        if told {
            op.out.push(Outgoing::Op(ToNear::Opening {
                stage: Stage::Sending {
                    bytes: body.len() as u64,
                },
            }));
        }
        op.out.push(Outgoing::Op(ToNear::Whole { serial }));
        op.out.push(Outgoing::Whole { serial, body });
        op.texts.iter().map(|(_, t)| t.len() as u64).sum()
    }

    fn send_texts(&mut self, op: &mut Operated, now: Instant) {
        if now < op.next_text {
            return;
        }
        let Some((hash, text)) = op.texts.pop_front() else {
            return;
        };
        let len = text.len() as u64;
        op.has.insert(hash.clone());
        op.out.push(Outgoing::Bulk(Bulk::Texts {
            texts: vec![(hash, text)],
        }));
        op.next_text = now + Duration::from_millis(len * 1000 / op.text_rate.max(1));
    }

    fn take_ask(&mut self, op: &mut Operated, ask: ToHost) {
        match ask {
            ToHost::Run {
                copy,
                song_mark,
                seq,
                seen,
                name,
                args,
            } => {
                // Made on a song no longer open here: its ids are not this song's. The other
                // side gets this song whole, and lets go of what it waited for then.
                if op.using() && song_mark != self.remote.song_mark.0 {
                    return;
                }
                if op.using() && seen != op.foreign {
                    op.out.push(Outgoing::Op(ToNear::Retry { seq }));
                    op.retried = true;
                    return;
                }
                // Taken: run or refused, it is never run again, whatever link it comes by.
                self.remote.ran = Some(Ran { copy, seq });
                if op.using() {
                    self.run_remote(op, seq, &name, args);
                } else {
                    self.answer(op, seq, Err(CmdError::conflict("曲を開いていません")));
                }
            }
            ToHost::Play(play) => {
                if op.using() {
                    self.play_asked(op, play);
                }
            }
            ToHost::Songs => {
                let songs = Studio::numbered(op, &self.keep.recent());
                op.recent = Some((songs.clone(), self.keep.listed().to_vec()));
                op.out.push(Outgoing::Op(ToNear::Songs { songs }));
            }
            ToHost::Open { number } => match op.songs.get(number as usize).cloned() {
                // The song open here is used as it is.
                Some(dir) if self.song.record_dir().as_deref() == Some(dir.as_path()) => {
                    self.open_asked(op, None);
                }
                Some(dir) => {
                    let request =
                        crate::opening::Request::File(crate::studio::FileRequest::Open, dir);
                    self.open_asked(op, Some(request));
                }
                None => refuse(op, "その曲は一覧にありません"),
            },
            ToHost::New => self.open_asked(op, Some(crate::opening::Request::New)),
            ToHost::Answer { choice } => {
                if op.asked {
                    op.asked = false;
                    let choice = match choice {
                        proto::Answer::Cancel => crate::unsaved::Choice::Cancel,
                        proto::Answer::Discard => crate::unsaved::Choice::Discard,
                        proto::Answer::Save => crate::unsaved::Choice::Save,
                    };
                    self.answer_save(choice);
                    if choice == crate::unsaved::Choice::Cancel {
                        // The song stays here as it was.
                        self.open_failed(op);
                    }
                }
            }
            ToHost::TakeOver { go } => {
                if op.asked && self.elsewhere_question().is_some() {
                    op.asked = false;
                    self.answer_unsaved(go);
                    if !go {
                        self.open_failed(op);
                    }
                }
            }
            ToHost::Peaks { clip } => self.served_ask(op, More::Peaks { clips: vec![clip] }),
            ToHost::More(ask) => self.served_ask(op, ask),
            ToHost::Check { seen, hash } => {
                // A change on its way to the other side is compared once it has it.
                if op.using() && seen == op.foreign && op.check.is_none() {
                    let song = self.project();
                    let (tx, rx) = mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = tx.send(song.content_hash());
                    });
                    op.check = Some((hash, rx));
                }
            }
            ToHost::Here => {}
            // Somebody here opened a song since: it stays, and is the one used.
            ToHost::Reopen { .. } if self.home.is_none() => self.open_asked(op, None),
            ToHost::Reopen { number: None } => self.take_ask(op, ToHost::New),
            ToHost::Reopen {
                number: Some(number),
            } => self.take_ask(op, ToHost::Open { number }),
            // The start screen: Xirius started again here, or the song was closed. The other
            // device asks for its song again.
            ToHost::Resend if self.home.is_some() => op.out.push(Outgoing::Op(ToNear::NoSong)),
            ToHost::Resend => {
                // A device linked again goes on with the song open here.
                self.begin_use(op);
                self.prepare_used();
                self.send_whole(op, false);
            }
        }
    }

    fn finish_check(&mut self, op: &mut Operated) {
        let Some((theirs, rx)) = &op.check else {
            return;
        };
        match rx.try_recv() {
            Ok(ours) => {
                let differ = ours != *theirs;
                op.check = None;
                if differ {
                    self.send_whole(op, false);
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => op.check = None,
        }
    }

    fn run_remote(&mut self, op: &mut Operated, seq: Seq, name: &str, args: Map<String, Value>) {
        let project = self.project();
        let checked = xirius_core::commands::remote::check_incoming(
            self.song.registry(),
            name,
            &args,
            &project,
        );
        if let Err(e) = checked.and_then(|()| self.served_plugin_check(name, &args)) {
            self.answer(op, seq, Err(e));
            return;
        }
        // What was sent again came: this side's changes are told again from now on.
        op.quiet_until = None;
        let registry = self.song.registry();
        let mut name = registry.canonical(name).to_string();
        let mark = registry.get(&name).and_then(|d| d.remote());
        let opts = RunOptions::human().filled();
        let mut args = args;
        self.served_knobs_clamp(&name, &mut args);
        if name == "project.save" && self.song.dir().is_none() {
            // Never saved: no window opens here, where nobody may be. It goes where the window
            // would start, under its name, numbered when that is taken.
            let path = self.remote_save_path();
            self.remote.first_save = Some(path.clone());
            name = "project.save-as".into();
            args = Map::from_iter([(
                "path".to_string(),
                Value::String(path.to_string_lossy().into_owned()),
            )]);
        }
        if mark == Some(Mark::Far) && self.transport.is_windowed() {
            let (job, answer) = xirius_mcp::Job::new(&name, args, opts);
            self.io_command_for_mcp(job);
            op.job = Some((seq, answer));
            return;
        }
        let draft = self
            .song
            .is_draft()
            .then(|| self.song.record_dir())
            .flatten();
        let result = if mark == Some(Mark::Far) {
            // design-lint: allow(ui-blocking-io) ARC-063: a headless host (no window) runs the session's command in place, as for the AI.
            xirius_mcp::persist::run_and_persist(self.song.session_mut(), &name, &args, &opts)
        } else {
            self.song.run_filled(&name, args)
        };
        if name == "project.save-as" && result.is_ok() {
            // Saved where the person can find it: a draft no longer (a window's save says so
            // as it puts the session back).
            self.song.mark_draft(false);
            if let Some(dir) = self.song.record_dir() {
                self.saved_in_place(&dir, draft);
            }
        }
        self.after_edit();
        self.answer(op, seq, result);
    }

    fn answer(&mut self, op: &mut Operated, seq: Seq, result: Result<RunResult, CmdError>) {
        let now = self.project();
        let mut delta = SongDelta::between(&op.sent, &now).unwrap_or_default();
        op.sent = now;
        self.forget_had(op, &mut delta);
        let head = self.tell_head(op);
        op.out.push(Outgoing::Op(ToNear::Done {
            seq,
            // A file of this PC is named by its last part alone, as in an error: a song never
            // saved is saved under a folder chosen here, and the answer would say which.
            result: result
                .map(|r| {
                    let left = crate::left_out::told_in(&r.events);
                    let mut data = scrub_value(r.data);
                    if let (Some(told), Some(data)) = (left, data.as_object_mut()) {
                        data.insert(crate::left_out::FAR.into(), told.into());
                    }
                    data
                })
                .map_err(scrub),
            delta,
            head,
        }));
    }

    /// The song open here is used as it is: its player, let go as the sound turned to the
    /// other device, is prepared again behind the scenes as after an open, so that the first
    /// play does not wait for it.
    fn prepare_used(&mut self) {
        if self.transport.is_windowed() {
            self.prepare_song();
        }
    }

    /// While the player is prepared: plug-ins that could not be are left out, as 「続ける」
    /// does (nobody may be here to choose; the other side sees them unavailable), and a play
    /// held plays once it is ready. One that cannot start is said there.
    fn play_held(&mut self, op: &mut Operated) {
        self.prepare_continue();
        let Some(at) = op.held else {
            return;
        };
        let failed = self
            .preparing
            .as_ref()
            .filter(|c| c.background && !c.cancelling)
            .and_then(|c| c.failure.clone());
        if let Some(why) = failed {
            op.held = None;
            refuse(op, &scrub_paths(&why));
            op.told = None;
        } else if !self.sound_preparing() {
            op.held = None;
            self.play_asked(op, Play::Play { at });
        }
    }

    fn play_asked(&mut self, op: &mut Operated, play: Play) {
        match play {
            Play::Play { at } => {
                if !self.transport.playing {
                    self.playhead = at.max(0);
                    if !self.sound_preparing() {
                        self.toggle_play();
                    }
                    if self.sound_preparing() {
                        // The player is being prepared, or began to be: it plays from here
                        // once it is ready ([`Studio::play_held`]).
                        op.held = Some(self.playhead);
                    } else if !self.transport.playing {
                        let why = self.error.clone();
                        refuse(
                            op,
                            &scrub_paths(why.as_deref().unwrap_or("再生を始められませんでした")),
                        );
                    }
                }
            }
            Play::Pause => {
                op.held = None;
                if self.transport.playing {
                    self.toggle_play();
                }
            }
            Play::Seek { at } => {
                // design-lint: allow(ui-blocking-io) PRJ-031: transport playhead seek updates memory and submits an engine command.
                self.seek(at);
                if op.held.is_some() {
                    op.held = Some(self.playhead);
                }
            }
            Play::Loop { on } => {
                if self.transport.looping != on {
                    self.toggle_loop();
                }
            }
            Play::Metronome { on } => {
                if self.transport.metronome != on {
                    self.toggle_metronome();
                }
            }
        }
        // What came of it is told, changed or not: the guess made there as it was pressed
        // goes.
        op.told = None;
    }

    /// The other device uses a song from now on: `request` opens it, `None` is the song open
    /// here as it is.
    fn open_asked(&mut self, op: &mut Operated, request: Option<crate::opening::Request>) {
        op.was_using = op.using();
        self.begin_use(op);
        op.opening = true;
        op.waits = None;
        op.out.push(Outgoing::Op(ToNear::Opening {
            stage: Stage::Opening,
        }));
        op.fresh = request.is_some();
        let opened = Rc::new(Cell::new(request.is_none()));
        op.opened = Some(opened.clone());
        if request.is_none() {
            self.prepare_used();
        }
        // Refused at once (busy, recording), it did not open: [`Studio::follow_open`] says so.
        if let Some(request) = request
            && self.request_open(request)
        {
            self.after_open(move |_| opened.set(true));
        }
    }

    /// The question before the song is replaced goes to the other side; the song opened goes
    /// whole, and one that did not open is said, with why.
    fn follow_open(&mut self, op: &mut Operated) {
        if !op.opening {
            return;
        }
        if let Some(ask) = self.save_question() {
            if !op.asked {
                op.asked = true;
                op.out.push(Outgoing::Op(ToNear::Question {
                    name: ask.name.clone(),
                    new_song: ask.new_song,
                }));
            }
            return;
        }
        if let Some(ask) = self.elsewhere_question() {
            if !op.asked {
                op.asked = true;
                op.out.push(Outgoing::Op(ToNear::Elsewhere(Elsewhere::Open {
                    name: ask.name.clone(),
                    pc: ask.pc.clone(),
                    here: self.remote.operator_is(ask.device()),
                    why: ask.refused.clone(),
                })));
            }
            return;
        }
        let waits = self.opening.as_ref().and_then(|o| o.ahead.waits());
        if waits.is_some() && waits != op.waits {
            op.waits.clone_from(&waits);
            if let Some((pc, closing)) = waits {
                op.out
                    .push(Outgoing::Op(ToNear::Elsewhere(Elsewhere::Waits {
                        pc,
                        closing,
                    })));
            }
        }
        if self.busy() {
            return;
        }
        op.opening = false;
        if !op.opened.take().is_some_and(|o| o.get()) {
            let why = self
                .toast
                .as_ref()
                .filter(|t| t.alert)
                .map_or_else(|| NOT_OPENED.into(), |t| scrub_paths(&t.text));
            refuse(op, &why);
            self.open_failed(op);
            return;
        }
        let extras = self.send_whole(op, true);
        if op.fresh
            && let Some((at_ms, saved)) = self.opened_older()
        {
            op.out
                .push(Outgoing::Op(ToNear::Elsewhere(Elsewhere::Opened {
                    at_ms,
                    saved,
                })));
        }
        op.out.push(Outgoing::Op(ToNear::Opening {
            stage: if extras > 0 {
                Stage::Extras { bytes: extras }
            } else {
                Stage::Done
            },
        }));
    }

    /// What the other device asked to open did not open: it is told so (the screen there tells
    /// it from a song that opened), and the song stays here as it was, used there only if it
    /// was before.
    fn open_failed(&mut self, op: &mut Operated) {
        op.opening = false;
        op.opened = None;
        op.out.push(Outgoing::Op(ToNear::Opening {
            stage: Stage::Failed,
        }));
        if !op.was_using {
            self.end_use(op);
        }
    }

    /// A drag on the other side sounds here as it goes, without a step of the history. One
    /// that names a file, a folder or a plug-in the song does not is dropped: no command
    /// checks it on its way.
    fn hear_drag(&mut self, op: &mut Operated) {
        let Some(heard) = op.heard.take() else {
            return;
        };
        if heard.seen != op.foreign || op.job.is_some() {
            return;
        }
        let now = self.project();
        if let Ok(song) = heard.delta.apply(&now)
            && xirius_core::commands::remote::within_song(&now, &song)
        {
            let dir = self.song.dir();
            self.transport.sync(&song, dir);
        }
    }

    fn tell_playing(&mut self, op: &mut Operated, now: Instant) {
        let playing = Playing {
            playing: self.transport.playing || op.held.is_some(),
            looping: self.transport.looping,
            metronome: self.transport.metronome,
            metronome_set: self.transport.metronome_set,
            at: self.playhead,
            unavailable: self
                .transport
                .readings()
                .unavailable
                .iter()
                .map(|(id, why)| (id.to_string(), why.clone()))
                .collect(),
            refused: None,
        };
        let due = match &op.told {
            None => true,
            Some((told, at)) => {
                *told != playing
                    || (!op.sound.as_ref().is_some_and(HostSound::sending)
                        && now.saturating_duration_since(*at) >= TELL_EVERY)
            }
        };
        if due {
            op.told = Some((playing.clone(), now));
            op.out.push(Outgoing::Op(ToNear::Playing(playing)));
        }
    }
}

/// Said of a song that did not open, with no more to say why.
pub(crate) const NOT_OPENED: &str = "曲を開けませんでした";

/// The mark of a song's folder: the other device knows the song by it again after Xirius
/// started again here, and learns no path.
fn place(dir: &Path) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    hasher.finish()
}

fn refuse(op: &mut Operated, reason: &str) {
    op.out.push(Outgoing::Op(ToNear::Refused {
        reason: reason.into(),
    }));
}

/// An error as the other side may read it: a path of this device is cut to its file's name.
pub(crate) fn scrub(mut e: CmdError) -> CmdError {
    e.message = scrub_paths(&e.message);
    e.os_message = None;
    if e.code == ErrorCode::Io {
        e.io_kind = None;
    }
    e
}

/// `text` with every absolute path in it cut to its last part.
pub(crate) fn scrub_paths(text: &str) -> String {
    const ENDS: &[char] = &[
        ' ', '\t', '\n', '"', '\'', '`', '「', '」', '『', '』', '(', ')', '（', '）', '<', '>',
        ',', '、', '。',
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.find(ENDS).unwrap_or(rest.len());
        if is_path(&rest[..end]) {
            // A folder with a space in its name: the path goes on while a separator follows.
            while rest[end..].starts_with(' ') {
                let after = &rest[end + 1..];
                let part = &after[..after.find(ENDS).unwrap_or(after.len())];
                if !part.contains(['/', '\\']) || is_path(part) {
                    break;
                }
                end += 1 + part.len();
            }
        }
        let (word, tail) = rest.split_at(end);
        if is_path(word) {
            let name = word
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default();
            out.push_str(name);
        } else {
            out.push_str(word);
        }
        let mut chars = tail.chars();
        if let Some(c) = chars.next() {
            out.push(c);
        }
        rest = chars.as_str();
    }
    out
}

fn is_path(word: &str) -> bool {
    let b = word.as_bytes();
    let drive =
        b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let unc = word.starts_with("\\\\");
    let unix = word.starts_with('/') && word[1..].contains('/');
    let home = word.starts_with("~/");
    drive || unc || unix || home
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_in_an_error_goes_as_its_file_name() {
        let cases = [
            (
                r"C:\Users\someone\Music\song\a.wav を開けません",
                "a.wav を開けません",
            ),
            (
                "「/home/someone/song/b.wav」がありません",
                "「b.wav」がありません",
            ),
            (r"\\server\share\c.wav: 読めません", "c.wav: 読めません"),
            ("~/Music/d.wav と /e", "d.wav と /e"),
            ("トラック 3 がありません", "トラック 3 がありません"),
            // Spaces in the folders' names: none of them is left.
            (
                r"C:\Users\Some One\Music\a.wav を開けません",
                "a.wav を開けません",
            ),
            (
                "「/home/Some One/My Songs/b c.wav」がありません",
                "「b c.wav」がありません",
            ),
            (
                r"\\server\Some Share\c.wav: 読めません",
                "c.wav: 読めません",
            ),
            (r"C:\a b\c.wav と D:\e f\g.wav", "c.wav と g.wav"),
            (r"C:\x\y.wav D:\Some One\z.wav", "y.wav z.wav"),
        ];
        for (from, to) in cases {
            assert_eq!(scrub_paths(from), to);
        }
    }
}
