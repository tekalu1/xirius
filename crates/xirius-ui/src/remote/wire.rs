//! The four streams of a session as the screen's thread sees them: frames to send, frames
//! that arrived. [`Wire`] is the network's (iroh) or, in the tests, [`pair`]'s, which delays
//! every frame by a set time on a clock the test moves.
//!
//! The sound goes beside them, never through the screen's thread: the host's sound thread
//! sends it ([`SoundOut`]) and the near side's reads it ([`SoundIn`]) as it arrives, so a
//! screen held up does not hold the sound up.

#[cfg(test)]
use std::cell::RefCell;
#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::rc::Rc;
#[cfg(test)]
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xirius_remote::CloseCode;

/// A frame of one of the streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// The operation stream: in order, nothing lost.
    Op(Vec<u8>),
    /// The latest-only stream: a newer one replaces one not sent yet.
    Latest(Vec<u8>),
    /// A bulk stream of its own, `tag` ahead of it: the whole song's serial, 0 for anything
    /// else.
    Bulk { tag: u64, body: Vec<u8> },
    /// A datagram: may be lost.
    Datagram(Vec<u8>),
}

/// What came over the link.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Frame(Frame),
    /// Part of a bulk item tagged `tag` arrived: `got` of the `of` bytes sent. The item itself
    /// follows as a [`Frame::Bulk`].
    Arriving {
        tag: u64,
        got: u64,
        of: u64,
    },
    /// The link closed; nothing more comes.
    Closed,
}

/// The sound as it arrives, read on the near side's sound thread.
pub(crate) trait SoundIn: Send {
    /// The next packet of the sound (its datagram without the kind), waiting at most `wait`
    /// for one.
    fn next(&mut self, wait: Duration) -> Option<Vec<u8>>;
}

/// Where the host's sound thread sends the sound's datagrams (the kind first).
pub(crate) trait SoundOut: Send + Sync {
    fn send(&self, datagram: Vec<u8>);
}

/// One end of a session.
pub(crate) trait Wire {
    fn send(&mut self, frame: Frame, now: Instant);
    fn recv(&mut self, now: Instant) -> Option<Event>;
    /// Whether the link goes through a relay (a slower bit rate, a larger buffer).
    fn relayed(&self) -> bool;
    /// The round trip the link measured, when it has one.
    fn rtt(&self) -> Option<std::time::Duration>;
    /// Closes the link, saying why; the other end gets [`Event::Closed`].
    fn close(&mut self, why: CloseCode);
    /// The sound arriving, for the near side's sound thread; once (None after).
    fn sound_in(&mut self) -> Option<Box<dyn SoundIn>>;
    /// Where the host's sound thread sends the sound.
    fn sound_out(&self) -> std::sync::Arc<dyn SoundOut>;
}

/// A frame on its way in the tests: its first bytes arrive at `from`, the whole of it at `at`.
#[cfg(test)]
struct Sent {
    at: Instant,
    from: Instant,
    frame: Frame,
    /// How much of it the other end was told has arrived.
    told: u64,
}

#[cfg(test)]
#[derive(Default)]
struct Lane {
    frames: VecDeque<Sent>,
    closed: Option<Instant>,
    /// Why this side closed it.
    why: Option<CloseCode>,
    /// When the operation stream has written what it was given, on a link of a set speed.
    op_free: Option<Instant>,
}

/// The sound one way in the tests: each datagram is due `one_way` after it was sent, on the
/// real clock, as the sound's threads run on it.
#[cfg(test)]
#[derive(Default)]
struct SoundLane {
    packets: VecDeque<(Instant, Vec<u8>)>,
    /// The way holds everything until then, and gives it all at once after.
    held_until: Option<Instant>,
    /// When the last datagram was sent, and the longest the sender went without sending since
    /// the test last looked.
    last_sent: Option<Instant>,
    longest_quiet: Duration,
}

#[cfg(test)]
type Lanes = Arc<Mutex<SoundLane>>;

/// Both ends of a session in memory: each frame arrives `one_way` after it was sent, by the
/// clock the test passes; the sound, `one_way` after on the real clock. Nothing goes over a
/// network.
#[cfg(test)]
pub(crate) fn pair(one_way: Duration) -> (TestWire, TestWire) {
    pair_with(one_way, Duration::ZERO)
}

/// As [`pair`], with the bulk streams `slower` still: a bulk item may arrive after what was
/// sent after it, as over a network.
#[cfg(test)]
pub(crate) fn pair_with(one_way: Duration, slower: Duration) -> (TestWire, TestWire) {
    pair_of(one_way, slower, None)
}

/// As [`pair`], over a link of `rate` bytes a second each way: a frame takes its size's time
/// to go. The operation stream writes one frame after another; each bulk item and the
/// latest-only stream go beside it; a datagram does not wait for either.
#[cfg(test)]
pub(crate) fn pair_limited(one_way: Duration, rate: u64) -> (TestWire, TestWire) {
    pair_of(one_way, Duration::ZERO, Some(rate))
}

#[cfg(test)]
fn pair_of(one_way: Duration, slower: Duration, rate: Option<u64>) -> (TestWire, TestWire) {
    let a = Rc::new(RefCell::new(Lane::default()));
    let b = Rc::new(RefCell::new(Lane::default()));
    let (sound_a, sound_b) = (Lanes::default(), Lanes::default());
    (
        TestWire {
            out: a.clone(),
            inn: b.clone(),
            sound_out: sound_a.clone(),
            sound_in: sound_b.clone(),
            sound_taken: Rc::default(),
            one_way,
            slower,
            rate,
            heard: Arc::default(),
        },
        TestWire {
            out: b,
            inn: a,
            sound_out: sound_b,
            sound_in: sound_a,
            sound_taken: Rc::default(),
            one_way,
            slower,
            rate,
            heard: Arc::default(),
        },
    )
}

/// A clone is the same end: the test keeps one to look at what the session did with it.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestWire {
    out: Rc<RefCell<Lane>>,
    inn: Rc<RefCell<Lane>>,
    sound_out: Lanes,
    sound_in: Lanes,
    /// The sound coming in is given once, as over a network.
    sound_taken: Rc<std::cell::Cell<bool>>,
    one_way: Duration,
    slower: Duration,
    /// Bytes a second, when the link has a set speed.
    rate: Option<u64>,
    /// A copy of every datagram this end received, for the test to look at.
    heard: Heard,
}

/// Every datagram an end received, the sound's included, in the order they came.
#[cfg(test)]
pub(crate) type Heard = Arc<Mutex<Vec<Vec<u8>>>>;

#[cfg(test)]
impl TestWire {
    pub(crate) fn heard(&self) -> Heard {
        self.heard.clone()
    }

    /// The sound coming to this end stops on the way until `until`, then all of it comes at
    /// once, as through a relay that stalls.
    pub(crate) fn hold_sound(&self, until: Instant) {
        lock(&self.sound_in).held_until = Some(until);
    }

    /// The longest the other end went without sending this end a datagram of the sound,
    /// since the last call.
    pub(crate) fn take_longest_quiet(&self) -> Duration {
        std::mem::take(&mut lock(&self.sound_in).longest_quiet)
    }

    /// Why the other end closed the link, once it did.
    pub(crate) fn closed_by_them(&self) -> Option<CloseCode> {
        self.inn.borrow().why
    }

    /// The network goes at `now`, as a cable pulled: what has not arrived by then, either
    /// way, is lost (a whole song half there included), and each end hears the link closed
    /// once it has taken what had arrived.
    pub(crate) fn cut(&self, now: Instant) {
        for lane in [&self.out, &self.inn] {
            let mut lane = lane.borrow_mut();
            lane.frames.retain(|s| s.at <= now);
            lane.closed.get_or_insert(now);
        }
    }
}

#[cfg(test)]
impl Wire for TestWire {
    fn send(&mut self, frame: Frame, now: Instant) {
        let mut out = self.out.borrow_mut();
        if out.closed.is_some() {
            return;
        }
        if matches!(frame, Frame::Latest(_)) {
            // Only the newest of those not arrived yet goes on.
            out.frames
                .retain(|s| !matches!(s.frame, Frame::Latest(_)) || s.at <= now);
        }
        let size = match &frame {
            Frame::Op(b) | Frame::Latest(b) | Frame::Datagram(b) => b.len(),
            Frame::Bulk { body, .. } => body.len(),
        };
        let takes = self.rate.map_or(Duration::ZERO, |r| {
            Duration::from_secs_f64(size as f64 / r.max(1) as f64)
        });
        let written = match frame {
            Frame::Op(_) => {
                let done = out.op_free.map_or(now, |f| f.max(now)) + takes;
                out.op_free = Some(done);
                done
            }
            Frame::Bulk { .. } => now + takes + self.slower,
            Frame::Latest(_) => now + takes,
            Frame::Datagram(_) => now,
        };
        out.frames.push_back(Sent {
            at: written + self.one_way,
            from: now + self.one_way,
            frame,
            told: 0,
        });
    }

    fn recv(&mut self, now: Instant) -> Option<Event> {
        let mut inn = self.inn.borrow_mut();
        // Each stream's frames are due in their order; a slower bulk lets the others pass.
        if let Some(i) = inn.frames.iter().position(|s| s.at <= now) {
            let frame = inn.frames.remove(i).map(|s| s.frame);
            if let Some(Frame::Datagram(d)) = &frame {
                lock(&self.heard).push(d.clone());
            }
            return frame.map(Event::Frame);
        }
        // A bulk item partly here: as much as its time on the way says, once for each more.
        for s in inn.frames.iter_mut() {
            if let Frame::Bulk { tag, body } = &s.frame
                && now > s.from
            {
                let of = body.len() as u64;
                let part = now.duration_since(s.from).as_secs_f64()
                    / s.at.duration_since(s.from).as_secs_f64();
                let got = (of as f64 * part) as u64;
                if got > s.told {
                    s.told = got;
                    return Some(Event::Arriving { tag: *tag, got, of });
                }
            }
        }
        match inn.frames.front() {
            Some(_) => None,
            None => inn
                .closed
                .is_some_and(|at| at <= now)
                .then_some(Event::Closed),
        }
    }

    fn relayed(&self) -> bool {
        false
    }

    /// There and back on the test's clock.
    fn rtt(&self) -> Option<Duration> {
        Some(self.one_way * 2)
    }

    fn close(&mut self, why: CloseCode) {
        let mut out = self.out.borrow_mut();
        let at = out.frames.back().map(|s| s.at);
        out.closed = Some(at.unwrap_or_else(Instant::now));
        out.why.get_or_insert(why);
        self.inn
            .borrow_mut()
            .closed
            .get_or_insert_with(Instant::now);
    }

    fn sound_in(&mut self) -> Option<Box<dyn SoundIn>> {
        (!self.sound_taken.replace(true)).then(|| {
            Box::new(TestSoundIn {
                lane: self.sound_in.clone(),
                heard: self.heard.clone(),
            }) as Box<dyn SoundIn>
        })
    }

    fn sound_out(&self) -> std::sync::Arc<dyn SoundOut> {
        std::sync::Arc::new(TestSoundOut {
            lane: self.sound_out.clone(),
            one_way: self.one_way,
        })
    }
}

#[cfg(test)]
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
struct TestSoundOut {
    lane: Lanes,
    one_way: Duration,
}

#[cfg(test)]
impl SoundOut for TestSoundOut {
    fn send(&self, datagram: Vec<u8>) {
        let now = Instant::now();
        let mut lane = lock(&self.lane);
        if let Some(last) = lane.last_sent {
            lane.longest_quiet = lane.longest_quiet.max(now - last);
        }
        lane.last_sent = Some(now);
        lane.packets.push_back((now + self.one_way, datagram));
    }
}

#[cfg(test)]
struct TestSoundIn {
    lane: Lanes,
    heard: Heard,
}

#[cfg(test)]
impl TestSoundIn {
    /// The packet due now, or how long until one may be.
    fn due(&self) -> Result<Vec<u8>, Duration> {
        let now = Instant::now();
        let mut lane = lock(&self.lane);
        if let Some(until) = lane.held_until {
            if until > now {
                return Err(until - now);
            }
            lane.held_until = None;
        }
        match lane.packets.front() {
            Some((at, _)) if *at <= now => {
                let (_, d) = lane.packets.pop_front().expect("the front is there");
                lock(&self.heard).push(d.clone());
                Ok(d)
            }
            Some((at, _)) => Err(*at - now),
            None => Err(Duration::MAX),
        }
    }
}

#[cfg(test)]
impl SoundIn for TestSoundIn {
    fn next(&mut self, wait: Duration) -> Option<Vec<u8>> {
        let d = match self.due() {
            Ok(d) => d,
            Err(_) if wait.is_zero() => return None,
            Err(left) => {
                std::thread::sleep(left.min(wait));
                self.due().ok()?
            }
        };
        d.split_first().map(|(_, rest)| rest.to_vec())
    }
}
