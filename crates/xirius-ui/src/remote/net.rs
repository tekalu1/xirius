//! The network side of [`super::Remote`]: the device (its key, its endpoint), the host's
//! events, the link to a host, and each session's streams as a [`Wire`]. Made only on a PC that
//! uses it (see [`super`]); its threads are its own, and the screen's thread only polls.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use xirius_remote::close::{CloseState, Handed};
use xirius_remote::{
    Device, Inbound, LatestSender, LinkError, LinkHandle, Options, PairError, Peer, Resume,
    Session, Settings, Store,
};

use super::wire::{Event, Frame, SoundIn, SoundOut, Wire};

/// What starting the device gives: the device, and the note an update asked from another
/// device left (ARC-066).
type Started = Result<(Device, Option<Resume>), LinkError>;

/// The link's threads; given away whole when the device closes ([`Net`]'s `drop`).
struct Threads(Option<Runtime>);

impl std::ops::Deref for Threads {
    type Target = Runtime;
    fn deref(&self) -> &Runtime {
        self.0
            .as_ref()
            .expect("the threads are there until the device closes")
    }
}

/// The device starting, then running.
pub(crate) struct Net {
    rt: Threads,
    starting: Option<mpsc::Receiver<Started>>,
    pub(crate) device: Option<Arc<Device>>,
    /// The folder of the keys, where an update's note is left.
    store: Store,
    /// The note an update asked from another device left, until it is taken (ARC-066).
    pub(crate) resumed: Option<Resume>,
    /// The code being redeemed.
    pub(crate) pairing: Option<mpsc::Receiver<Result<Peer, PairError>>>,
    /// The link to the host this device operates.
    pub(crate) link: Option<(xirius_remote::PublicKey, LinkHandle)>,
    /// Where hosts on this machine listen, told to the device as it comes up.
    #[cfg(test)]
    pub(crate) direct: Vec<(xirius_remote::PublicKey, std::net::SocketAddr)>,
    /// What [`Net::save`] ran, as it ends.
    saved: (mpsc::Sender<Saved>, mpsc::Receiver<Saved>),
}

/// The end of a change saved on the link's threads: `Err` when it was not saved, with what
/// it was.
pub(crate) type Saved = Result<(), (List, LinkError)>;

/// Another PC being asked to close a song. Dropped, it is given up, unless that PC has begun
/// to close it.
pub(crate) struct Asking {
    state: tokio::sync::watch::Receiver<CloseState>,
    pub(crate) end: mpsc::Receiver<Ended>,
    _waits: tokio::sync::oneshot::Sender<()>,
}

impl Asking {
    /// Whether that PC took the ask and is closing the song.
    pub(crate) fn closing(&self) -> bool {
        !matches!(*self.state.borrow(), CloseState::Connecting)
    }
}

/// How asking another PC to close a song ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The song stays open there: why.
    Refused(String),
    /// It is opened from what is in its folder, what that PC handed over among it.
    Done,
}

/// What this device keeps on its disk of the PCs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum List {
    /// The PCs that may operate this one.
    Allowed,
    /// The PCs this one may operate.
    Hosts,
    /// Whether the PCs allowed may operate this one now (「ほかの PC からの操作を許可」).
    Accepting,
}

impl Net {
    /// Starts the device on threads of its own; [`Net::device`] is there once it started.
    pub(crate) fn start(settings: Settings, store: Store, name: String) -> std::io::Result<Net> {
        Net::start_with(settings, store, name, Options::default())
    }

    /// As [`Net::start`], with the link's options (tests give other versions).
    pub(crate) fn start_with(
        settings: Settings,
        store: Store,
        name: String,
        options: Options,
    ) -> std::io::Result<Net> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("remote")
            .enable_all()
            .build()?;
        let (tx, rx) = mpsc::channel();
        let kept = store.clone();
        rt.spawn(async move {
            let started = Device::start(&settings, store.clone(), &name, options)
                .await
                // The note is read by the Xirius that holds the folder, once.
                .map(|device| (device, store.take_resume(xirius_remote::store::now_secs())));
            let _ = tx.send(started);
        });
        Ok(Net {
            rt: Threads(Some(rt)),
            starting: Some(rx),
            device: None,
            store: kept,
            resumed: None,
            pairing: None,
            link: None,
            #[cfg(test)]
            direct: Vec::new(),
            saved: mpsc::channel(),
        })
    }

    /// Takes the device once it started: true on the call that took it. `Err` when it could
    /// not start.
    pub(crate) fn poll_start(&mut self) -> Result<bool, LinkError> {
        let Some(rx) = &self.starting else {
            return Ok(false);
        };
        match rx.try_recv() {
            Ok(started) => {
                self.starting = None;
                let (device, resumed) = started?;
                #[cfg(test)]
                for (host, addr) in &self.direct {
                    device.guest().add_direct_address(*host, *addr);
                }
                self.device = Some(Arc::new(device));
                self.resumed = resumed;
                Ok(true)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.starting = None;
                Err(LinkError::Closed)
            }
        }
    }

    pub(crate) fn pair(&mut self, code: xirius_remote::PairCode) {
        let Some(device) = &self.device else {
            return;
        };
        let guest = device.guest().clone();
        let (tx, rx) = mpsc::channel();
        self.rt.spawn(async move {
            let _ = tx.send(guest.pair(&code).await);
        });
        self.pairing = Some(rx);
    }

    pub(crate) fn connect(&mut self, host: xirius_remote::PublicKey) {
        let Some(device) = &self.device else {
            return;
        };
        let _guard = self.rt.enter();
        let handle = device.guest().connect(host);
        self.link = Some((host, handle));
    }

    /// Asks `host`, whose version differs, to update itself, or watches its update (ARC-066).
    pub(crate) fn update(
        &self,
        host: xirius_remote::PublicKey,
        ask: xirius_remote::update::Ask,
    ) -> Option<xirius_remote::UpdateHandle> {
        let device = self.device.as_ref()?;
        let _guard = self.rt.enter();
        Some(device.guest().update(host, ask))
    }

    /// Asks `host` to close the song it has open as `opening`, which is opened here instead
    /// (PRJ-036). What it hands over goes to `keep` on the link's threads, whether the screen
    /// still waits or not: that PC has closed the song by then.
    pub(crate) fn close_song(
        &self,
        host: xirius_remote::PublicKey,
        opening: &str,
        keep: impl FnOnce(Handed) + Send + 'static,
    ) -> Option<Asking> {
        let device = self.device.as_ref()?;
        let _guard = self.rt.enter();
        let handle = device.guest().close_song(host, opening);
        let mut state = handle.watch();
        let shown = handle.watch();
        let (done, end) = mpsc::channel();
        let (waits, mut gone) = tokio::sync::oneshot::channel::<()>();
        self.rt.spawn(async move {
            loop {
                let now = state.borrow_and_update().clone();
                if now.is_last() {
                    break;
                }
                // Given up here before that PC took the ask: it is not asked.
                let connecting = matches!(now, CloseState::Connecting);
                tokio::select! {
                    changed = state.changed() => if changed.is_err() {
                        break;
                    },
                    _ = &mut gone, if connecting => return,
                }
            }
            let ended = match handle.state() {
                CloseState::Refused { why } => Ended::Refused(why),
                CloseState::Handed(handed) => {
                    let _ = tokio::task::spawn_blocking(move || keep(handed)).await;
                    Ended::Done
                }
                _ => Ended::Done,
            };
            let _ = done.send(ended);
        });
        Some(Asking {
            state: shown,
            end,
            _waits: waits,
        })
    }

    /// Leaves the note this Xirius reads as it starts again after an update another device
    /// asked for, or throws it away (`None`), on the link's threads (ARC-066).
    pub(crate) fn note_resume(&self, note: Option<Resume>) {
        let store = self.store.clone();
        self.rt.spawn_blocking(move || {
            let _ = match note {
                Some(note) => store.save_resume(&note),
                None => store.drop_resume(),
            };
        });
    }

    /// Runs `f` where the link's tasks may be started (a pairing code's timer, a revocation's
    /// closing).
    pub(crate) fn within<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.rt.enter();
        f()
    }

    /// Changes a list of PCs (or saves whether they may connect) on the link's threads, where
    /// it waits for the disk: the device saves it while it holds it, so the last save has
    /// every change. `f` says whether it was saved; [`Net::take_saved`] tells how it ended.
    pub(crate) fn save(
        &self,
        list: List,
        f: impl FnOnce(&Device) -> Result<bool, LinkError> + Send + 'static,
    ) {
        let Some(device) = self.device.clone() else {
            return;
        };
        let tx = self.saved.0.clone();
        self.rt.spawn_blocking(move || {
            let _ = tx.send(f(&device).map(|_| ()).map_err(|e| (list, e)));
        });
    }

    /// How a change of a list ended, once each.
    pub(crate) fn take_saved(&self) -> Option<Saved> {
        self.saved.1.try_recv().ok()
    }

    /// A session's streams for the screen's thread.
    pub(crate) fn wire(&self, session: Session) -> NetWire {
        NetWire::start(&self.rt, session)
    }
}

#[cfg(test)]
impl Net {
    /// The device goes as it does with a killed process: its threads stop where they are, and
    /// nobody is told.
    pub(crate) fn kill(&mut self) {
        let device = self.device.take();
        if let Some(rt) = self.rt.0.take() {
            rt.shutdown_timeout(std::time::Duration::from_secs(10));
        }
        drop(device);
    }
}

impl Drop for Net {
    /// The device says goodbye and its threads end on the application FIFO, which leaving
    /// waits for: the screen's thread does not wait for the network.
    fn drop(&mut self) {
        let device = self.device.take();
        let Some(rt) = self.rt.0.take() else {
            return;
        };
        // Refused (the FIFO is gone), the threads stop where they are and the folder's lock
        // goes with the device.
        let _ = crate::ancillary_io::dispatch(move || {
            if let Some(device) = device {
                rt.block_on(device.close());
            }
            drop(rt);
            Ok(())
        });
    }
}

/// A session over the network: each stream read and written on the link's threads.
pub(crate) struct NetWire {
    out: UnboundedSender<Frame>,
    inn: mpsc::Receiver<Event>,
    relayed: Arc<AtomicBool>,
    /// The round trip in microseconds, [`NO_RTT`] while there is none; kept by a task of the
    /// link's own, so the screen's thread only reads it.
    rtt: Arc<AtomicU64>,
    link: xirius_remote::Link,
    /// The sound as it arrives, until the near side's sound thread takes it.
    sound: Option<mpsc::Receiver<Vec<u8>>>,
}

const NO_RTT: u64 = u64::MAX;
/// How often the round trip is read off the connection.
const RTT_EVERY: Duration = Duration::from_millis(500);

impl NetWire {
    fn start(rt: &Runtime, session: Session) -> NetWire {
        let (link, mut tx, mut rx) = session.into_parts();
        let (out, mut out_rx) = unbounded_channel::<Frame>();
        let (in_tx, inn) = mpsc::channel();
        let relayed = Arc::new(AtomicBool::new(link.relayed()));
        // What this side says, in its order; a bulk item on a stream of its own.
        let writer = link.clone();
        let path = relayed.clone();
        rt.spawn(async move {
            let mut latest: Option<LatestSender> = None;
            while let Some(frame) = out_rx.recv().await {
                path.store(writer.relayed(), Ordering::Relaxed);
                let ok = match frame {
                    // design-lint: allow(ui-blocking-io) ARC-063: on the link's own tokio thread, never the screen's.
                    Frame::Op(body) => tx.write(&body).await.is_ok(),
                    Frame::Latest(body) => {
                        if latest.as_ref().is_none_or(|l| !l.is_open()) {
                            latest = writer.latest().await.ok();
                        }
                        latest.as_ref().inspect(|l| l.send(body)).is_some()
                    }
                    Frame::Bulk { tag, body } => {
                        let bulk = writer.clone();
                        tokio::spawn(async move {
                            let _ = bulk.send_bulk(tag, &body).await;
                        });
                        true
                    }
                    // Sent at once by [`NetWire::send`], never queued here.
                    Frame::Datagram(_) => true,
                };
                if !ok {
                    break;
                }
            }
            writer.close();
        });
        // The operation stream.
        let ops = in_tx.clone();
        let reader = link.clone();
        rt.spawn(async move {
            // design-lint: allow(ui-blocking-io) ARC-063: on the link's own tokio thread, never the screen's.
            while let Ok(Some(body)) = rx.read().await {
                if ops.send(Event::Frame(Frame::Op(body))).is_err() {
                    break;
                }
            }
            let _ = ops.send(Event::Closed);
            reader.close();
        });
        // The datagrams: the sound straight to the sound thread, the rest to the screen's.
        let grams = in_tx.clone();
        let (sound_tx, sound) = mpsc::channel();
        let reader = link.clone();
        rt.spawn(async move {
            while let Ok(body) = reader.read_datagram().await {
                let sent = match body.split_first() {
                    Some((&kind, rest))
                        if xirius_remote::proto::Datagram::of(kind)
                            == Some(xirius_remote::proto::Datagram::Sound) =>
                    {
                        // Not listened to (no output here): dropped, as a lost datagram is.
                        let _ = sound_tx.send(rest.to_vec());
                        true
                    }
                    _ => grams
                        .send(Event::Frame(Frame::Datagram(body.to_vec())))
                        .is_ok(),
                };
                if !sent {
                    break;
                }
            }
        });
        // The streams the other side opens: the latest-only one and each bulk item.
        let reader = link.clone();
        rt.spawn(async move {
            while let Ok(inbound) = reader.accept().await {
                let to = in_tx.clone();
                match inbound {
                    Inbound::Latest(mut latest) => {
                        tokio::spawn(async move {
                            while let Ok(Some(body)) = latest.next().await {
                                if to.send(Event::Frame(Frame::Latest(body))).is_err() {
                                    break;
                                }
                            }
                        });
                    }
                    Inbound::Bulk(bulk) => {
                        tokio::spawn(async move {
                            let tag = bulk.tag();
                            let seen = to.clone();
                            let mut told = 0;
                            let arriving = move |got: usize, of: usize| {
                                // Told every hundredth of it, not each piece that arrives.
                                if got < of && got - told >= of / 100 {
                                    told = got;
                                    let _ = seen.send(Event::Arriving {
                                        tag,
                                        got: got as u64,
                                        of: of as u64,
                                    });
                                }
                            };
                            // design-lint: allow(ui-blocking-io) ARC-063: on the link's own tokio thread, never the screen's.
                            if let Ok(body) = bulk.read(arriving).await {
                                let _ = to.send(Event::Frame(Frame::Bulk { tag, body }));
                            }
                        });
                    }
                }
            }
        });
        // The round trip: read on the link's thread until the wire is gone.
        let rtt = Arc::new(AtomicU64::new(rtt_micros(link.rtt())));
        let keep = Arc::downgrade(&rtt);
        let reader = link.clone();
        rt.spawn(async move {
            loop {
                tokio::time::sleep(RTT_EVERY).await;
                let Some(rtt) = keep.upgrade() else {
                    break;
                };
                rtt.store(rtt_micros(reader.rtt()), Ordering::Relaxed);
            }
        });
        NetWire {
            out,
            inn,
            relayed,
            rtt,
            link,
            sound: Some(sound),
        }
    }
}

/// The sound arriving over the network.
struct NetSoundIn(mpsc::Receiver<Vec<u8>>);

impl SoundIn for NetSoundIn {
    fn next(&mut self, wait: Duration) -> Option<Vec<u8>> {
        // A sleep, not a wait on the channel: a timed wait may round up to the system's
        // timer tick (about 16 ms on Windows), most of what the output keeps queued.
        match self.0.try_recv() {
            Ok(packet) => Some(packet),
            Err(mpsc::TryRecvError::Empty) if wait.is_zero() => None,
            Err(_) => {
                // design-lint: allow(ui-blocking-io) ENG-082: called on the near side's sound thread, not the screen's.
                std::thread::sleep(wait);
                self.0.try_recv().ok()
            }
        }
    }
}

/// The sound going out over the network, from the host's sound thread.
struct NetSoundOut(xirius_remote::Link);

impl SoundOut for NetSoundOut {
    fn send(&self, datagram: Vec<u8>) {
        // Lost on the way or not sent, the next one carries on.
        let _ = self.0.send_datagram(datagram.into());
    }
}

impl Wire for NetWire {
    fn send(&mut self, frame: Frame, _now: Instant) {
        if let Frame::Datagram(body) = frame {
            // The sound goes at once: it never waits behind what the operation stream writes.
            // Lost on the way or not sent, the next one carries on.
            let _ = self.link.send_datagram(body.into());
            return;
        }
        let _ = self.out.send(frame);
    }

    fn recv(&mut self, _now: Instant) -> Option<Event> {
        match self.inn.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Event::Closed),
        }
    }

    fn relayed(&self) -> bool {
        self.relayed.load(Ordering::Relaxed)
    }

    fn rtt(&self) -> Option<Duration> {
        match self.rtt.load(Ordering::Relaxed) {
            NO_RTT => None,
            us => Some(Duration::from_micros(us)),
        }
    }

    fn close(&mut self, why: xirius_remote::CloseCode) {
        self.link.close_with(why);
    }

    fn sound_in(&mut self) -> Option<Box<dyn SoundIn>> {
        self.sound
            .take()
            .map(|rx| Box::new(NetSoundIn(rx)) as Box<dyn SoundIn>)
    }

    fn sound_out(&self) -> Arc<dyn SoundOut> {
        Arc::new(NetSoundOut(self.link.clone()))
    }
}

/// A round trip as kept in [`NetWire::rtt`]: a zero one is no measure yet.
fn rtt_micros(rtt: Option<Duration>) -> u64 {
    rtt.filter(|d| !d.is_zero()).map_or(NO_RTT, |d| {
        u64::try_from(d.as_micros()).unwrap_or(NO_RTT - 1)
    })
}
