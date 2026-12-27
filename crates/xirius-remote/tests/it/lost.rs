//! A host that goes quiet without closing anything (asleep, held up, off the network), and one
//! that lets devices in again (ARC-065): how soon the device operating it finds the link lost,
//! and that it does not before; how soon it is reached again; and that a device revoked
//! meanwhile is told so at the next attempt.
//!
//! The host runs on threads of its own, which the test can hold: nothing of it moves while they
//! are held, and what reaches it waits, as for a PC asleep. These use the times the window uses
//! ([`Options::default`]), and take seconds of real time each.

use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use xirius_remote::{Device, HostEvent, LinkHandle, LinkState, Options, Session, Settings};

use crate::link::{WAIT, device, pair, point};

/// The threads of each side.
const THREADS: usize = 2;

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(THREADS)
        .enable_all()
        .build()
        .unwrap()
}

/// Every thread of a runtime, held until this is dropped.
struct Held(Arc<Barrier>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.wait();
    }
}

/// Holds every thread of `rt`: once this returns, nothing on it moves until the [`Held`] goes.
fn hold(rt: &Runtime) -> Held {
    let ready = Arc::new(Barrier::new(THREADS + 1));
    let release = Arc::new(Barrier::new(THREADS + 1));
    for _ in 0..THREADS {
        let (ready, release) = (ready.clone(), release.clone());
        // Each holds a thread of its own: a thread held waits in the first barrier, so the
        // others are taken by the threads still free.
        rt.spawn(async move {
            ready.wait();
            release.wait();
        });
    }
    ready.wait();
    Held(release)
}

/// A host and a device registered with it, each on threads of its own, the device linked.
struct Two {
    host_rt: Runtime,
    guest_rt: Runtime,
    host: Device,
    guest: Device,
    link: LinkHandle,
    /// Each end's sessions, kept: a session let go ends its link.
    on_host: Vec<Session>,
    on_guest: Vec<Session>,
    _dirs: (TempDir, TempDir),
}

impl Two {
    /// Registered and linked; `accepting`, the host lets the device in.
    fn new(accepting: bool) -> Two {
        let (h, host_store) = device();
        let (g, guest_store) = device();
        let host_rt = runtime();
        let guest_rt = runtime();
        let start = |rt: &Runtime, store, name| {
            rt.block_on(Device::start(
                &Settings::loopback(),
                store,
                name,
                Options::default(),
            ))
            .unwrap()
        };
        let host = start(&host_rt, host_store, "studio");
        host.host().set_accepting(true);
        let guest = start(&guest_rt, guest_store, "laptop");
        point(&guest, &host);
        guest_rt.block_on(pair(&guest, &host));
        host.host().set_accepting(accepting);
        let link = {
            let _in = guest_rt.enter();
            guest.guest().connect(host.id())
        };
        let mut two = Two {
            host_rt,
            guest_rt,
            host,
            guest,
            link,
            on_host: Vec::new(),
            on_guest: Vec::new(),
            _dirs: (h, g),
        };
        if accepting {
            two.within(WAIT, |s| *s == LinkState::Ready);
            two.take_sessions();
        }
        two
    }

    /// Waits at most `limit` for the link's state to be `want`: how long it took.
    fn within(&self, limit: Duration, want: impl Fn(&LinkState) -> bool) -> Duration {
        let from = Instant::now();
        let mut rx = self.link.watch();
        self.guest_rt
            .block_on(async { timeout(limit, rx.wait_for(|s| want(s))).await })
            .unwrap_or_else(|_| panic!("still {:?} after {limit:?}", self.link.state()))
            .unwrap();
        from.elapsed()
    }

    /// The sessions of a link just made, on both ends.
    fn take_sessions(&mut self) {
        let host = self
            .host_rt
            .block_on(async { timeout(WAIT, self.host.host().next_event()).await });
        match host {
            Ok(Some(HostEvent::Session(s))) => self.on_host.push(s),
            other => panic!("expected a session on the host, got {other:?}"),
        }
        let guest = self
            .guest_rt
            .block_on(async { timeout(WAIT, self.link.next_session()).await });
        self.on_guest
            .push(guest.unwrap().expect("a session on the device"));
    }

    /// A frame goes each way on the newest sessions.
    fn passes(&mut self) {
        let g = self.on_guest.last_mut().unwrap();
        let h = self.on_host.last_mut().unwrap();
        one_way(&self.guest_rt, g, h);
        one_way(&self.host_rt, h, g);
    }
}

/// A frame from `from` arrives at `to`.
fn one_way(rt: &Runtime, from: &mut Session, to: &mut Session) {
    rt.block_on(from.tx.write(b"still here")).unwrap();
    let got = rt
        .block_on(async { timeout(WAIT, to.rx.read()).await })
        .expect("arrived")
        .unwrap()
        .unwrap();
    assert_eq!(got, b"still here");
}

impl Drop for Two {
    fn drop(&mut self) {
        self.link.stop();
        self.guest_rt.block_on(self.guest.close());
        self.host_rt.block_on(self.host.close());
    }
}

/// Held up for six seconds (a Wi-Fi coming back takes two to five, a host busy on every
/// thread): the link stays as it was, and what is said afterwards arrives.
#[test]
fn a_host_held_up_for_some_seconds_keeps_its_link() {
    let mut two = Two::new(true);
    let held = hold(&two.host_rt);
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(two.link.state(), LinkState::Ready);
    drop(held);
    // The same sessions: the link was never made again.
    two.passes();
    assert_eq!(two.link.state(), LinkState::Ready);
}

/// A relay slow to carry anything (seconds at a time), again and again: the link stays.
#[test]
fn a_host_slow_to_answer_again_and_again_keeps_its_link() {
    let mut two = Two::new(true);
    for _ in 0..6 {
        let held = hold(&two.host_rt);
        std::thread::sleep(Duration::from_secs(3));
        drop(held);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(two.link.state(), LinkState::Ready);
    }
    two.passes();
}

/// Gone quiet (asleep, its process stopped, off the network): found lost about ten seconds
/// later (the idle timeout, counted again from the keep-alive sent after the last word), not
/// before; tried again meanwhile; and reached within seconds once it is back.
#[test]
fn a_host_gone_quiet_is_found_lost_after_the_idle_timeout_and_reached_again_once_back() {
    let mut two = Two::new(true);
    let options = Options::default();
    let held = hold(&two.host_rt);
    let lost = two.within(Duration::from_secs(30), |s| *s != LinkState::Ready);
    assert!(
        lost >= options.idle_timeout,
        "not lost before the idle timeout: {lost:?}"
    );
    assert!(
        lost <= options.idle_timeout + options.keep_alive + Duration::from_secs(3),
        "lost about ten seconds after: {lost:?}"
    );
    // Lost, and no attempt has failed yet; then they do.
    assert_eq!(two.link.state(), LinkState::Reconnecting { attempt: 0 });
    // Tried for a while: the wait between attempts has grown as far as it goes.
    std::thread::sleep(Duration::from_secs(8));
    let failed = two.link.state();
    assert!(
        matches!(failed, LinkState::Reconnecting { attempt } if attempt > 0),
        "{failed:?}"
    );
    drop(held);
    let back = two.within(
        options.attempt_timeout + options.retry_max + Duration::from_secs(2),
        |s| *s == LinkState::Ready,
    );
    eprintln!("lost after {lost:?}, back {back:?} after the host was");
    two.take_sessions();
    two.passes();
}

/// Turned away while the host does not let devices in, the device keeps trying, at short
/// waits: once the host lets them in again, it is reached within seconds.
#[test]
fn a_host_that_lets_devices_in_again_is_reached_within_seconds() {
    let mut two = Two::new(false);
    let options = Options::default();
    two.within(WAIT, |s| matches!(s, LinkState::Reconnecting { .. }));
    // Long enough that waits doubling up to half a minute would have grown past 8 seconds.
    std::thread::sleep(Duration::from_secs(15));
    assert!(matches!(two.link.state(), LinkState::Reconnecting { .. }));
    two.host.host().set_accepting(true);
    let back = two.within(options.retry_max + Duration::from_secs(2), |s| {
        *s == LinkState::Ready
    });
    eprintln!("reached {back:?} after the host let devices in");
    two.take_sessions();
    two.passes();
}

/// Revoked while its link had gone quiet (the host's word that it closed never reached it):
/// the next attempt once the host is there again is refused, within seconds, and so is one
/// asked again (「もう一度」).
#[test]
fn a_device_revoked_while_its_link_was_quiet_is_told_at_the_next_attempt() {
    let two = Two::new(true);
    let options = Options::default();
    let held = hold(&two.host_rt);
    two.within(Duration::from_secs(30), |s| *s != LinkState::Ready);
    assert!(two.host.host().revoke(&two.guest.id()).unwrap());
    drop(held);
    let told = two.within(
        options.attempt_timeout + options.retry_max + Duration::from_secs(2),
        |s| *s == LinkState::Refused,
    );
    eprintln!("refused {told:?} after the host was back");
    let again = {
        let _in = two.guest_rt.enter();
        two.guest.guest().connect(two.host.id())
    };
    let from = Instant::now();
    let mut rx = again.watch();
    two.guest_rt
        .block_on(async {
            timeout(
                Duration::from_secs(3),
                rx.wait_for(|s| *s == LinkState::Refused),
            )
            .await
        })
        .unwrap_or_else(|_| panic!("still {:?}", again.state()))
        .unwrap();
    eprintln!("asked again, refused after {:?}", from.elapsed());
}
