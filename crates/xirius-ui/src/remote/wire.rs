//! The four streams of a session as the screen's thread sees them: frames to send, frames
//! that arrived. [`Wire`] is the network's (iroh) or, in the tests, [`pair`]'s, which delays
//! every frame by a set time on a clock the test moves.

#[cfg(test)]
use std::cell::RefCell;
#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::rc::Rc;
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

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

/// Both ends of a session in memory: each frame arrives `one_way` after it was sent, by the
/// clock the test passes. Nothing goes over a network.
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
    (
        TestWire {
            out: a.clone(),
            inn: b.clone(),
            one_way,
            slower,
            rate,
            heard: Rc::default(),
        },
        TestWire {
            out: b,
            inn: a,
            one_way,
            slower,
            rate,
            heard: Rc::default(),
        },
    )
}

/// A clone is the same end: the test keeps one to look at what the session did with it.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestWire {
    out: Rc<RefCell<Lane>>,
    inn: Rc<RefCell<Lane>>,
    one_way: Duration,
    slower: Duration,
    /// Bytes a second, when the link has a set speed.
    rate: Option<u64>,
    /// A copy of every datagram this end received, for the test to look at.
    heard: Rc<RefCell<Vec<Vec<u8>>>>,
}

#[cfg(test)]
impl TestWire {
    pub(crate) fn heard(&self) -> Rc<RefCell<Vec<Vec<u8>>>> {
        self.heard.clone()
    }

    /// Why the other end closed the link, once it did.
    pub(crate) fn closed_by_them(&self) -> Option<CloseCode> {
        self.inn.borrow().why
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
                self.heard.borrow_mut().push(d.clone());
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
}
