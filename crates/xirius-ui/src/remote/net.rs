//! The network side of [`super::Remote`]: the device (its key, its endpoint), the host's
//! events, the link to a host, and each session's streams as a [`Wire`]. Made only while
//! `remote.preview` is on; its threads are its own, and the screen's thread only polls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use xirius_remote::{
    Device, Inbound, LatestSender, LinkError, LinkHandle, Options, PairError, Peer, Session,
    Settings, Store,
};

use super::wire::{Event, Frame, Wire};

/// The device starting, then running.
pub(crate) struct Net {
    rt: Runtime,
    starting: Option<mpsc::Receiver<Result<Device, LinkError>>>,
    pub(crate) device: Option<Device>,
    /// The code being redeemed.
    pub(crate) pairing: Option<mpsc::Receiver<Result<Peer, PairError>>>,
    /// The link to the host this device operates.
    pub(crate) link: Option<(xirius_remote::PublicKey, LinkHandle)>,
}

impl Net {
    /// Starts the device on threads of its own; [`Net::device`] is there once it started.
    pub(crate) fn start(settings: Settings, store: Store, name: String) -> std::io::Result<Net> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("remote")
            .enable_all()
            .build()?;
        let (tx, rx) = mpsc::channel();
        rt.spawn(async move {
            let started = Device::start(&settings, store, &name, Options::default()).await;
            let _ = tx.send(started);
        });
        Ok(Net {
            rt,
            starting: Some(rx),
            device: None,
            pairing: None,
            link: None,
        })
    }

    /// Takes the device once it started. `Err` when it could not.
    pub(crate) fn poll_start(&mut self) -> Result<(), LinkError> {
        let Some(rx) = &self.starting else {
            return Ok(());
        };
        match rx.try_recv() {
            Ok(started) => {
                self.starting = None;
                self.device = Some(started?);
                Ok(())
            }
            Err(mpsc::TryRecvError::Empty) => Ok(()),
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

    /// Runs `f` where the link's tasks may be started (a pairing code's timer, a revocation's
    /// closing).
    pub(crate) fn within<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.rt.enter();
        f()
    }

    /// A session's streams for the screen's thread.
    pub(crate) fn wire(&self, session: Session) -> NetWire {
        NetWire::start(&self.rt, session)
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        if let Some(device) = self.device.take() {
            self.rt.block_on(device.close());
        }
    }
}

/// A session over the network: each stream read and written on the link's threads.
pub(crate) struct NetWire {
    out: UnboundedSender<Frame>,
    inn: mpsc::Receiver<Event>,
    relayed: Arc<AtomicBool>,
    link: xirius_remote::Link,
}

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
        // The datagrams.
        let grams = in_tx.clone();
        let reader = link.clone();
        rt.spawn(async move {
            while let Ok(body) = reader.read_datagram().await {
                if grams
                    .send(Event::Frame(Frame::Datagram(body.to_vec())))
                    .is_err()
                {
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
        NetWire {
            out,
            inn,
            relayed,
            link,
        }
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

    fn close(&mut self, why: xirius_remote::CloseCode) {
        self.link.close_with(why);
    }
}
