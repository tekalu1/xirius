//! A song that is open on another PC (PRJ-036): it is taken over from there, so that no two PCs
//! have it open at once.
//!
//! Opening a song first looks, off this thread, whether another PC has it. If one does, the
//! person is asked before anything of the song open here is touched; that PC is then asked to
//! close it once the song open here may go, and the song goes on from what it left. One that
//! cannot be reached is taken over all the same, from what has come to the folder.
//!
//! The other side of it: a song open here that another PC asks for, or has taken, is let go. What
//! is not saved stays as a draft, the start screen comes back and says why.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use xirius_core::error::CmdResult;
use xirius_core::session::holder::{Mark, open_elsewhere};
use xirius_core::session::opening::OpenRequest;
use xirius_core::session::{Leaving, Left, Source, keep_received};
use xirius_design::{FontSize, Weight};
use xirius_remote::CloseLink;
use xirius_remote::proto::Arrived;

use crate::draw::around;
use crate::opening::Opening;
use crate::remote::net::{Asking, Ended};
use crate::studio::Studio;
use crate::toast::Toast;
use crate::unsaved::Pending;

pub const CLOSE_AND_OPEN: &str = "閉じてから開く";
/// The PC the person is at, as the question names it when a song of another PC is asked for from
/// here.
pub const THIS_PC: &str = "この PC";
const STILL_OPEN: &str = " で開いたままです";
const BODY: &str = " で曲を閉じ、編集の続きから開きます";
/// Why an AI waits while that is asked.
const ASKING: &str = "閉じてから開くかを聞いています";
const REACHING: &str = " につないでいます";
const CLOSING: &str = " で曲を閉じています";
const MAY_BE_OLDER: &str = "最新とは限りません";

pub const RECORDING: &str = "録音中のため、いまは閉じられません";
pub const EXPORTING: &str = "書き出し中のため、いまは閉じられません";
pub const OPENING: &str = "別の曲を開く途中のため、いまは閉じられません";
pub const UNWRITTEN: &str = "下書きを保存できないため、いまは閉じられません";
pub const UNCOLLECTED: &str = "プラグインの編集を取り出せないため、いまは閉じられません";

/// The width the notice of a song let go of is cut to: the start screen's list and buttons.
const NOTICE_W: f32 = 592.0;
/// A PC that waits for a song here takes silence for a lost link: it is told again this often.
const TELL_EVERY: Duration = Duration::from_secs(3);
/// A song that could not be let go of is tried again after this long.
const AGAIN_AFTER: Duration = Duration::from_secs(10);

// ---- opening a song here ------------------------------------------------------

/// What comes ahead of reading a song.
pub(crate) enum Ahead {
    /// Nothing: it is read next.
    Clear,
    /// The marks in its folder are being read.
    Looking(mpsc::Receiver<CmdResult<Option<Mark>>>),
    /// Another PC has it open. Once the person agrees and the song open here may go, that PC is
    /// asked to close it.
    Agreed(Mark),
    Asking(Mark, Asking),
}

impl Ahead {
    /// Looks whether another PC has the song `request` opens. The folder may be one a service
    /// has yet to bring: it is read on a thread of its own, which the open can be called off
    /// without.
    pub(crate) fn of(request: &OpenRequest, s: &Studio) -> Ahead {
        let OpenRequest::Song(dir) = request else {
            return Ahead::Clear;
        };
        let (dir, pc) = (dir.clone(), s.song.session().pc().id);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(open_elsewhere(&dir, pc));
        });
        Ahead::Looking(rx)
    }

    /// What the card says of the other PC, its name first: (the name, the rest).
    pub(crate) fn line(&self) -> Option<(&str, &'static str)> {
        match self {
            Ahead::Asking(mark, asking) => Some((&mark.name, waits_text(asking.closing()))),
            _ => None,
        }
    }

    /// The PC it waits for, as another one is told: its name, and whether it is closing the song.
    pub(crate) fn waits(&self) -> Option<(String, bool)> {
        match self {
            Ahead::Asking(mark, asking) => Some((mark.name.clone(), asking.closing())),
            _ => None,
        }
    }
}

/// What a PC that is reached for, or is closing the song (`closing`), is said to do.
pub(crate) fn waits_text(closing: bool) -> &'static str {
    if closing { CLOSING } else { REACHING }
}

/// 「「夜の散歩」は スタジオの PC で開いたままです」, and what waits for the answer.
pub(crate) struct ElsewhereAsk {
    /// The song's name.
    pub name: String,
    /// The PC that has it open.
    pub pc: String,
    /// That PC was asked, and does not close it now: why.
    pub refused: Option<String>,
    /// What goes on. `None`: a song of the PC this one operates, which waits there.
    pub open: Option<Box<Opening>>,
}

impl ElsewhereAsk {
    /// Which device has it, for another that operates this PC.
    pub(crate) fn device(&self) -> Option<&str> {
        match &self.open.as_ref()?.ahead {
            Ahead::Agreed(mark) => mark.device.as_deref(),
            _ => None,
        }
    }

    /// What an AI is told while it is asked: the question as the screen words it.
    pub(crate) fn told(&self) -> String {
        let (name, pc) = (&self.name, &self.pc);
        let why = self.refused.as_deref().unwrap_or(ASKING);
        format!("「{name}」は{pc}{STILL_OPEN}。{why}")
    }

    /// The two lines of the title, a long name cut on its own side.
    pub(crate) fn title(&self, w: f32, mut measure: impl FnMut(&str) -> f32) -> [String; 2] {
        [
            around("「", &self.name, "」は", w, &mut measure),
            around("", &self.pc, STILL_OPEN, w, &mut measure),
        ]
    }

    pub(crate) fn body(&self, w: f32, measure: impl FnMut(&str) -> f32) -> String {
        match &self.refused {
            Some(why) => why.clone(),
            None => around("", &self.pc, BODY, w, measure),
        }
    }
}

/// What the person cannot tell from the song that opened.
pub(crate) fn arrived_text(now_ms: u64, told: &Arrived) -> String {
    let older = told.older.map(|(at_ms, saved)| {
        let at = crate::local_time::clock(now_ms, at_ms);
        let from = if saved { "保存" } else { "下書き" };
        format!("{at} の{from}から開きました。{MAY_BE_OLDER}")
    });
    let aside = told.aside.as_ref();
    let aside = aside.map(|id| format!("未保存だった編集は、バージョン {id} に残っています"));
    let said: Vec<String> = older.into_iter().chain(aside).collect();
    said.join("。")
}

/// What the person is told of a song let go of, its name cut to leave the rest whole.
fn left_text(name: &str, pc: &str) -> String {
    let tail = format!("」は{pc} で開いたため、閉じました");
    around("「", name, &tail, NOTICE_W, |t| {
        crate::fonts::measure(t, FontSize::Small, Weight::Regular)
    })
}

/// What the person is told of a song another PC has, which stays for an edit in its plug-ins.
fn held_text(plugins: &str, pc: &str) -> String {
    format!("{plugins}の編集を取り出せないため、曲を閉じられません。この曲は{pc} で開かれています")
}

/// How this device is told from the others a PC may operate, in a song's marks: the hash of its
/// public key, never the key.
pub(crate) fn device_mark(key: &xirius_remote::PublicKey) -> String {
    xirius_core::store::sha256_hex(key.as_bytes())
}

impl Studio {
    /// The song's name before it is read: as the recent songs have it, or its folder's.
    fn name_before_open(&self, dir: &Path) -> String {
        let known = self.keep.listed().iter().find(|r| r.dir == dir);
        known.map_or_else(
            || {
                dir.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            |r| r.name.clone(),
        )
    }

    /// Whether another PC has the song being opened is known, or not yet: true while the open
    /// waits, for the answer or for the person's.
    pub(crate) fn poll_look(&mut self) -> bool {
        let Some(open) = &mut self.opening else {
            return true;
        };
        let Ahead::Looking(marks) = &open.ahead else {
            return false;
        };
        let found = match marks.try_recv() {
            Err(TryRecvError::Empty) => return true,
            // The thread is gone: opening the song finds out, and says why it cannot.
            Err(TryRecvError::Disconnected) => Ok(None),
            Ok(found) => found,
        };
        open.ahead = Ahead::Clear;
        match found {
            Ok(None) => {
                self.leave_for_open();
                false
            }
            Ok(Some(mark)) => {
                let mut open = self.opening.take().expect("checked above");
                open.ahead = Ahead::Agreed(mark);
                self.ask_elsewhere(open, None);
                true
            }
            Err(e) => {
                self.open_not_begun(&format!("曲を開けません（{e}）"));
                true
            }
        }
    }

    /// Asks whether the song is taken from the PC that has it open, or says why (`refused`) it
    /// is not closed there.
    fn ask_elsewhere(&mut self, open: Opening, refused: Option<String>) {
        let Ahead::Agreed(mark) = &open.ahead else {
            return self.abandon_state_open(open);
        };
        let ask = ElsewhereAsk {
            name: open
                .dir()
                .map_or_else(String::new, |d| self.name_before_open(d)),
            pc: mark.name.clone(),
            refused,
            open: Some(Box::new(open)),
        };
        self.ask_unsaved(Pending::Elsewhere(ask));
    }

    /// 「閉じてから開く」 (`go`) or 「やめる」.
    pub(crate) fn answer_elsewhere(&mut self, ask: ElsewhereAsk, go: bool) {
        let go = go && ask.refused.is_none();
        match ask.open {
            // The PC operated from here has the open that waits.
            None => self.remote_src_mut().take_over(go),
            Some(mut open) if go => {
                open.take_over();
                self.opening = Some(*open);
                self.leave_for_open();
            }
            Some(open) => self.abandon_state_open(*open),
        }
    }

    /// The song open here may go: the PC that has the other one is asked to close it. True while
    /// the open waits for that PC, or for the person after it refused.
    pub(crate) fn poll_ask(&mut self) -> bool {
        let Some(open) = &mut self.opening else {
            return true;
        };
        match std::mem::replace(&mut open.ahead, Ahead::Clear) {
            Ahead::Clear | Ahead::Looking(_) => false,
            Ahead::Agreed(mark) => {
                let Some(dir) = open.dir().map(Path::to_path_buf) else {
                    return false;
                };
                let pc = self.song.session().pc().id;
                // A PC this one may not operate cannot be asked: the song is opened from what
                // is in its folder.
                let Some(asking) = self.remote.ask_to_close(&dir, &mark, pc) else {
                    return false;
                };
                let name = self.name_before_open(&dir);
                let open = self.opening.as_mut().expect("checked above");
                open.show_ahead(Ahead::Asking(mark, asking), PathBuf::from(name));
                true
            }
            Ahead::Asking(mark, asking) => match asking.end.try_recv() {
                Err(TryRecvError::Empty) => {
                    let name = std::mem::take(&mut open.status.current);
                    open.show_ahead(Ahead::Asking(mark, asking), name);
                    true
                }
                Ok(Ended::Refused(why)) => {
                    let mut open = self.opening.take().expect("checked above");
                    open.ahead = Ahead::Agreed(mark);
                    self.ask_elsewhere(open, Some(why));
                    true
                }
                Ok(Ended::Done) | Err(TryRecvError::Disconnected) => false,
            },
        }
    }

    /// What is to be told of a song just opened, when there is something.
    pub(crate) fn arrived(&self) -> Option<Arrived> {
        let a = self.song.session().arrival()?;
        let told = Arrived {
            older: (!a.whole).then_some((a.at_ms, a.source == Source::Saved)),
            aside: a.aside.clone(),
        };
        (told != Arrived::default()).then_some(told)
    }

    /// The song that just opened may be the one the notice says was closed here.
    pub(crate) fn drop_closed_notice(&mut self) {
        let closed = self.toast.as_ref().and_then(|t| t.closed.as_deref());
        let open = self.song.dir();
        if let (Some(closed), Some(open)) = (closed, open)
            && crate::tidy::same_folder(closed, &open)
        {
            self.toast = None;
        }
    }

    pub(crate) fn tell_arrival(&mut self) {
        if let Some(told) = self.arrived() {
            self.warn(arrived_text(xirius_core::store::now_ms(), &told), None);
        }
    }
}

// ---- letting a song of this PC go ---------------------------------------------

/// The PCs that wait for the song open here.
#[derive(Default)]
pub(crate) struct Handing {
    /// Asks that came in.
    pub(crate) asked: Vec<CloseLink>,
    told: Option<Instant>,
    /// The last time it could not be let go of, which is not said again by itself.
    pub(crate) failed: Option<Instant>,
    /// The opening another PC took whose plug-ins hold an edit, which the person was told.
    held: Option<String>,
}

/// The song being let go of.
#[derive(Clone, Debug)]
pub(crate) struct Going {
    how: Leaving,
    /// The opening of it that ends.
    opening: Option<String>,
    /// The PC it goes to.
    pc: String,
    dir: Option<PathBuf>,
    /// What was left, once the session has let it go.
    left: Arc<Mutex<Option<Left>>>,
}

impl Going {
    /// On the song's own worker: it writes the draft and the mark.
    pub(crate) fn let_go(&self, session: &mut xirius_core::Session) -> CmdResult<()> {
        let left = session.leave(self.how)?;
        // design-lint: allow(ui-blocking-io) PRJ-036: runs on the song's worker, and the mutex holds memory only.
        *self.left.lock().unwrap_or_else(PoisonError::into_inner) = Some(left);
        Ok(())
    }
}

impl Studio {
    /// Why the song cannot be let go of now: what is going on would be cut off. It is let go of
    /// once that ends when another PC has taken it.
    fn cannot_let_go(&self) -> Option<&'static str> {
        if self.transport.take.is_some() || self.transport.recording {
            Some(RECORDING)
        } else if self.export.running() || self.dawproject.is_some() {
            Some(EXPORTING)
        } else if self.opening.is_some() {
            Some(OPENING)
        } else {
            None
        }
    }

    /// Whether another PC asks for the song open here, or has taken it: it is let go of once the
    /// work it is in the middle of ends. Costs nothing while there is none: the marks are looked
    /// at on a thread of the session's own.
    pub(crate) fn poll_elsewhere(&mut self) -> bool {
        if self.song.shadow().is_some() {
            // A song of another PC: this one has none to close.
            self.handing.asked.drain(..).for_each(CloseLink::not_here);
            return false;
        }
        // The session is away, or another is on its way in: whoever asks waits. While this PC
        // itself waits for one to close a song, they are refused: two that wait for each other
        // would never end.
        let comes = |o: &Opening| o.ahead.waits().is_none();
        let away = self.saving.is_some() || self.opening.as_ref().is_some_and(comes);
        if away || self.transport.finishing_take {
            self.keep_waiting();
            return false;
        }
        let session = self.song.session();
        let taken = session.taken();
        let mine = session.opening().map(str::to_string);
        // One another PC has taken goes to that one.
        let asked = std::mem::take(&mut self.handing.asked);
        let (ours, others): (Vec<_>, Vec<_>) = asked
            .into_iter()
            .partition(|a| taken.is_none() && mine.as_deref() == Some(a.opening()));
        others.into_iter().for_each(CloseLink::not_here);
        let (how, pc) = match (&taken, ours.first()) {
            (Some(mark), _) => (Leaving::Taken, mark.name.clone()),
            (None, Some(link)) => (Leaving::Asked, link.peer().name.clone()),
            (None, None) => return false,
        };
        if let Some(why) = self.cannot_let_go() {
            for link in ours {
                link.refuse(why);
            }
            return false;
        }
        let lately = |at: Instant| at.elapsed() < AGAIN_AFTER;
        if how == Leaving::Taken && self.handing.failed.is_some_and(lately) {
            return false;
        }
        // The plug-ins asked for their edits have not answered: asking again would only hold the
        // person up. What they say goes in the song by itself, and the song goes after it.
        let waits = self.late_pull.as_ref().is_some_and(|p| !p.ready());
        if how == Leaving::Taken
            && waits
            && self.handing.held.is_some()
            && self.handing.held == mine
        {
            return false;
        }
        self.handing.asked = ours;
        if self.sound_preparing() {
            // As for a song another PC opens here: nobody may be at this PC to choose.
            self.prepare_continue();
            self.drop_failed_preparation();
            self.keep_waiting();
            return true;
        }
        if self.unsaved.is_some() {
            // What was asked here was about a song that goes: as 「やめる」.
            self.answer_unsaved(false);
            return true;
        }
        self.take_back_to_close();
        let going = Going {
            how,
            opening: mine,
            pc,
            dir: self.song.dir(),
            left: Arc::default(),
        };
        self.launch_handing(going);
        true
    }

    fn keep_waiting(&mut self) {
        let h = &mut self.handing;
        if !h.asked.is_empty() && h.told.is_none_or(|t| t.elapsed() >= TELL_EVERY) {
            h.told = Some(Instant::now());
            h.asked.iter().for_each(CloseLink::closing);
        }
    }

    /// The session let the song go, or could not: the PCs that asked get it, and the start
    /// screen comes back.
    pub(crate) fn song_let_go(&mut self, going: Going, done: CmdResult<()>) {
        // design-lint: allow(ui-blocking-io) PRJ-036: the worker is done with it, and never held it over I/O.
        let left = std::mem::take(&mut *going.left.lock().unwrap_or_else(PoisonError::into_inner));
        match (done, left) {
            (Ok(()), Some(left)) => {
                self.handing.failed = None;
                self.handing.held = None;
                let text = left_text(&left.song.name, &going.pc);
                for link in self.asked_for(&going) {
                    if going.how == Leaving::Asked {
                        link.hand(left.clone());
                    }
                }
                self.home_after_leaving(Toast {
                    alert: true,
                    closed: going.dir,
                    ..Toast::plain(text)
                });
            }
            (done, _) => {
                self.song_stays(&going, UNWRITTEN);
                if let Err(e) = done {
                    self.save_failed(&e);
                }
            }
        }
    }

    /// The PCs that asked for the song `going` is about. One that came meanwhile may ask for
    /// another, and is answered next.
    fn asked_for(&mut self, going: &Going) -> Vec<CloseLink> {
        let asked = std::mem::take(&mut self.handing.asked);
        let (asked, others) = asked
            .into_iter()
            .partition(|a| going.opening.as_deref() == Some(a.opening()));
        self.handing.asked = others;
        asked
    }

    /// The song stays: what is not saved would be lost with it. Closing the window asks first,
    /// as for any song that could not be written (UI-288).
    fn song_stays(&mut self, going: &Going, why: &str) {
        self.handing.failed = Some(Instant::now());
        for link in self.asked_for(going) {
            link.refuse(why);
        }
    }

    /// The song stays for an edit that is in its plug-ins alone. The PC that asked says so
    /// there; of one that has the song already, the person here is told, once.
    pub(crate) fn song_held(&mut self, going: &Going, left: &crate::left_out::Left) {
        self.song_stays(going, UNCOLLECTED);
        if going.how == Leaving::Taken && self.handing.held != going.opening {
            self.handing.held.clone_from(&going.opening);
            self.warn(held_text(&left.held_by(), &going.pc), None);
        }
    }

    fn home_after_leaving(&mut self, notice: Toast) {
        // A file asked for just before was for that song. A window for one that is open already
        // answers for it alone ([`Studio::accept_picker`]).
        self.file_request = None;
        if !self.request_open(crate::opening::Request::New) {
            self.toast = Some(notice);
            return;
        }
        if let Some(open) = &mut self.opening {
            // The session has no song any more: nothing of it is asked about or taken in.
            open.song_gone();
        }
        self.after_open(|s| {
            s.home = Some(crate::home::Home::default());
            s.poll_io();
            s.toast = Some(notice);
        });
    }
}

/// Keeps what `pc` was handed until it has opened the song: the open called off loses nothing.
pub(crate) fn keep(
    dir: &Path,
    pc: xirius_core::session::holder::PcId,
    opening: &str,
    handed: xirius_remote::Handed,
) {
    // Not kept (a folder that cannot be written), the song is opened from what the other PC left
    // in it, and says that it may not be the last.
    let _ = keep_received(dir, pc, opening, &handed.into());
}

#[cfg(test)]
#[path = "elsewhere_tests.rs"]
mod tests;
