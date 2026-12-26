//! The remote host's audio through a simulated network (ENG-082). Time is counted, never
//! waited for: the host and the local device each run on a clock of their own, drifting
//! apart, and packets arrive late, out of order or not at all. Nothing reaches a speaker.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use xirius_engine::tap::HeardSegment;
use xirius_session::remote_audio::packet::{FRAME, MAX_PACKET, Mark, Packet, Stamp};
use xirius_session::remote_audio::receive::{MAX_MS, MIN_MS, RELAY_MAX_MS};
use xirius_session::remote_audio::send::CODEC_DELAY;
use xirius_session::remote_audio::{Bitrate, Player, Receiver, Sender, play};

/// xorshift64*: the same run every time, no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Song frames between clicks: 100 ms at 48 kHz.
const PERIOD_MS: u64 = 100;

/// The host engine: a click at every [`PERIOD_MS`] of song time while playing, a little
/// noise under it, and true silence while stopped.
struct Host {
    rate: u32,
    position: u64,
    song: u64,
    playing: bool,
    serial: u64,
    looped: Option<(u64, u64)>,
    burst: usize,
    rng: Rng,
    /// Music rather than clicks, for the long run.
    music: bool,
    /// While stopped: what still rings, as a reverb does, from 1 at the stop down.
    tail: f32,
}

const BURST: usize = 96;

impl Host {
    fn new(rate: u32, music: bool) -> Host {
        Host {
            rate,
            position: 0,
            song: 0,
            playing: true,
            serial: 1,
            looped: None,
            burst: BURST,
            rng: Rng(0x9e37_79b9_7f4a_7c15),
            music,
            tail: 0.0,
        }
    }

    fn period(&self) -> u64 {
        u64::from(self.rate) * PERIOD_MS / 1000
    }

    /// One block, split where the loop wraps, as the engine's heard tap gives it.
    fn block(&mut self, frames: usize, out: &mut Vec<(HeardSegment, Vec<f32>)>) {
        let mut segment = self.segment();
        let mut samples = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            let (l, r) = self.sample();
            samples.push(l);
            samples.push(r);
            segment.frames += 1;
            self.position += 1;
            if self.playing {
                self.song += 1;
                if let Some((start, end)) = self.looped
                    && self.song >= end
                {
                    self.song = start;
                    out.push((segment, std::mem::take(&mut samples)));
                    segment = self.segment();
                }
            }
        }
        if segment.frames > 0 {
            out.push((segment, samples));
        }
    }

    fn segment(&self) -> HeardSegment {
        HeardSegment {
            position: self.position,
            song_position: self.song,
            frames: 0,
            playing: self.playing,
            advancing: self.playing,
            serial: self.serial,
        }
    }

    fn sample(&mut self) -> (f32, f32) {
        if !self.playing {
            if self.tail < 1e-3 {
                return (0.0, 0.0);
            }
            // Down by e every 300 ms.
            self.tail *= (-1.0 / (0.3 * self.rate as f32)).exp();
            let t = self.position as f32 / self.rate as f32;
            let x = 0.3 * self.tail * (t * 440.0 * std::f32::consts::TAU).sin();
            return (x, x);
        }
        let t = self.song as f32 / self.rate as f32;
        if self.music {
            let noise = (self.rng.unit() as f32 - 0.5) * 0.05;
            let tone = 0.2 * (t * 220.0 * std::f32::consts::TAU).sin()
                + 0.1 * (t * 331.0 * std::f32::consts::TAU).sin()
                + 0.05 * (t * 1_760.0 * std::f32::consts::TAU).sin();
            return (tone + noise, tone - noise);
        }
        if self.song.is_multiple_of(self.period()) {
            self.burst = 0;
        }
        let noise = (self.rng.unit() as f32 - 0.5) * 0.01;
        let click = if self.burst < BURST {
            let w = (std::f32::consts::PI * self.burst as f32 / BURST as f32).sin();
            let n = self.burst as f32 / self.rate as f32;
            self.burst += 1;
            0.9 * w * (n * 3_000.0 * std::f32::consts::TAU).sin()
        } else {
            0.0
        };
        (click + noise, click + noise)
    }
}

/// Packets in flight, by arrival time in nanoseconds.
struct Net {
    rng: Rng,
    loss: f64,
    jitter_ns: u64,
    flight: BinaryHeap<Reverse<(u64, u64, Vec<u8>)>>,
    sent: u64,
    bytes: u64,
    largest: usize,
}

impl Net {
    fn new(loss: f64, jitter_ms: u64, seed: u64) -> Net {
        Net {
            rng: Rng(seed),
            loss,
            jitter_ns: jitter_ms * 1_000_000,
            flight: BinaryHeap::new(),
            sent: 0,
            bytes: 0,
            largest: 0,
        }
    }

    fn send(&mut self, now_ns: u64, packet: &[u8]) {
        self.largest = self.largest.max(packet.len());
        self.sent += 1;
        self.bytes += packet.len() as u64;
        if self.rng.unit() < self.loss {
            return;
        }
        let at = now_ns + (self.rng.unit() * self.jitter_ns as f64) as u64;
        self.flight.push(Reverse((at, self.sent, packet.to_vec())));
    }

    fn arrived(&mut self, now_ns: u64, mut take: impl FnMut(&[u8])) {
        while let Some(Reverse((at, _, _))) = self.flight.peek()
            && *at <= now_ns
        {
            let Reverse((_, _, packet)) = self.flight.pop().unwrap();
            take(&packet);
        }
    }
}

/// Where the sender's packets go.
trait Link {
    fn send(&mut self, now_ns: u64, packet: &[u8]);
}

impl Link for Net {
    fn send(&mut self, now_ns: u64, packet: &[u8]) {
        Net::send(self, now_ns, packet);
    }
}

/// A relay, as measured with both ends on one PC and no direct path: nothing lost, in
/// order, 165 ms there and back, at most 30 KB/s (more is queued, not dropped), and now
/// and then nothing for 400 ms, then all of it at once.
struct Relay {
    rng: Rng,
    /// The first stall starts at this wall time; each next one 20 to 100 s later.
    next_stall: u64,
    stall_end: u64,
    stalls: Vec<u64>,
    /// When the relay is through with what it was given.
    free_at: u64,
    last_arrival: u64,
    flight: VecDeque<(u64, Vec<u8>)>,
    sent: u64,
    bytes: u64,
    largest: usize,
}

const RELAY_ONE_WAY_NS: u64 = 82_500_000;
const RELAY_JITTER_NS: u64 = 10_000_000;
const RELAY_BYTES_PER_S: u64 = 30_000;
const STALL_NS: u64 = 400_000_000;

impl Relay {
    fn new(seed: u64, first_stall_s: u64) -> Relay {
        Relay {
            rng: Rng(seed),
            next_stall: first_stall_s * 1_000_000_000,
            stall_end: 0,
            stalls: Vec::new(),
            free_at: 0,
            last_arrival: 0,
            flight: VecDeque::new(),
            sent: 0,
            bytes: 0,
            largest: 0,
        }
    }

    fn arrived(&mut self, now_ns: u64, mut take: impl FnMut(&[u8])) {
        while let Some((at, _)) = self.flight.front()
            && *at <= now_ns
        {
            let (_, packet) = self.flight.pop_front().unwrap();
            take(&packet);
        }
    }
}

impl Link for Relay {
    fn send(&mut self, now_ns: u64, packet: &[u8]) {
        self.largest = self.largest.max(packet.len());
        self.sent += 1;
        self.bytes += packet.len() as u64;
        if now_ns >= self.next_stall {
            self.stalls.push(self.next_stall);
            self.stall_end = self.next_stall + STALL_NS;
            let gap_s = 20.0 + self.rng.unit() * 80.0;
            self.next_stall += (gap_s * 1e9) as u64;
        }
        let ready = now_ns.max(self.stall_end).max(self.free_at);
        self.free_at = ready + packet.len() as u64 * 1_000_000_000 / RELAY_BYTES_PER_S;
        let jitter = (self.rng.unit() * RELAY_JITTER_NS as f64) as u64;
        let at = (self.free_at + RELAY_ONE_WAY_NS + jitter).max(self.last_arrival);
        self.last_arrival = at;
        self.flight.push_back((at, packet.to_vec()));
    }
}

/// A clock running `ppm` fast: the wall time of its frame `n` at `rate`.
fn clock_ns(n: u64, rate: u32, ppm: f64) -> u64 {
    (n as f64 * 1e9 / (f64::from(rate) * (1.0 + ppm * 1e-6))) as u64
}

type Event = Box<dyn FnMut(&mut Host)>;

/// The host side, run up to a wall time.
struct Side {
    host: Host,
    sender: Sender,
    ppm: f64,
    block: usize,
    blocks: u64,
    /// Host frames before each event runs, in order.
    events: Vec<(u64, Event)>,
}

impl Side {
    fn new(host: Host, ppm: f64) -> Side {
        let sender = Sender::new(host.rate).unwrap();
        Side {
            host,
            sender,
            ppm,
            block: 256,
            blocks: 0,
            events: Vec::new(),
        }
    }

    fn run_until(&mut self, now_ns: u64, net: &mut impl Link) {
        let mut segments = Vec::new();
        loop {
            let end = (self.blocks + 1) * self.block as u64;
            let at = clock_ns(end, self.host.rate, self.ppm);
            if at > now_ns {
                break;
            }
            while let Some((frame, _)) = self.events.first()
                && *frame <= self.blocks * self.block as u64
            {
                let (_, mut event) = self.events.remove(0);
                event(&mut self.host);
            }
            segments.clear();
            self.host.block(self.block, &mut segments);
            for (segment, samples) in &segments {
                self.sender.push(segment, samples, &mut |p| net.send(at, p));
            }
            self.blocks += 1;
        }
    }
}

/// Clicks in the output: a sample over 0.3, the first for at least 30 ms.
struct Onsets {
    quiet: u64,
    need: u64,
}

impl Onsets {
    fn new(rate: u32) -> Onsets {
        let need = u64::from(rate) * 30 / 1000;
        Onsets { quiet: need, need }
    }
    fn at(&mut self, x: f32) -> bool {
        let x = x.abs();
        if x > 0.3 {
            let onset = self.quiet >= self.need;
            self.quiet = 0;
            onset
        } else {
            self.quiet += 1;
            false
        }
    }
}

/// How far `song` is from the nearest click, in milliseconds.
fn off_click_ms(song: u64, rate: u32) -> f64 {
    let period = u64::from(rate) * PERIOD_MS / 1000;
    let d = song % period;
    d.min(period - d) as f64 * 1000.0 / f64::from(rate)
}

#[test]
fn ten_minutes_of_loss_jitter_and_drift_keep_the_buffer_at_its_target() {
    // 5 % loss, up to 50 ms late, and the two clocks 400 ppm apart at the worst.
    for (seed, host_ppm, device_ppm) in [(1, 200.0, -200.0), (2, -200.0, 200.0)] {
        let rate = 48_000;
        let mut side = Side::new(Host::new(rate, true), host_ppm);
        let mut net = Net::new(0.05, 50, seed);
        let mut receiver = Receiver::new(rate).unwrap();
        let chunk = receiver.chunk() as u64;
        let total = u64::from(rate) * 600 / chunk;
        let mut worst_off = 0.0f64;
        let mut targets = (f64::MAX, 0.0f64);
        let mut sum_off = 0.0;
        let mut samples = 0u32;
        for n in 0..total {
            let now = clock_ns(n * chunk, rate, device_ppm);
            side.run_until(now, &mut net);
            net.arrived(now, |p| receiver.push(p));
            let out = receiver.render();
            assert!(out.left.iter().chain(out.right).all(|x| x.is_finite()));
            // After the first minute, once a second: the buffer's average against its target.
            // Until the worst of the jitter has come, the target may still rise by 10 ms or
            // more at once, and the speed fills the buffer up to it at 1 ms a second.
            let second = u64::from(rate) / chunk;
            if n > 60 * second && n % second == 0 {
                let off = receiver.buffered_ms() - receiver.target_ms();
                worst_off = worst_off.max(off.abs());
                sum_off += off.abs();
                samples += 1;
                targets.0 = targets.0.min(receiver.target_ms());
                targets.1 = targets.1.max(receiver.target_ms());
            }
        }
        let stats = receiver.stats();
        eprintln!(
            "seed {seed}: {stats:?}, target {:.1}..{:.1} ms, |buffer - target| mean {:.2} max {:.2} ms, speed {:.5}, largest packet {} B",
            targets.0,
            targets.1,
            sum_off / f64::from(samples),
            worst_off,
            receiver.speed(),
            net.largest
        );
        assert!(net.largest <= MAX_PACKET);
        assert!(stats.dropouts <= DROPOUTS, "{stats:?}");
        // Every lost packet is concealed or, during a dropout, waited for; none is mistaken.
        assert_eq!(
            stats.malformed + stats.duplicate + stats.restarts,
            0,
            "{stats:?}"
        );
        // Seeds 1 to 10: at most 8.4 ms off, about 2 ms on average.
        assert!(worst_off <= 10.0, "buffer {worst_off:.1} ms off its target");
        assert!(targets.0 >= MIN_MS as f64 && targets.1 <= MAX_MS as f64);
        // 50 ms of jitter needs about 50 + 20 ms; it must not have run away to the limit.
        assert!(targets.1 <= 120.0, "target rose to {:.1} ms", targets.1);
    }
}

/// Dropouts allowed in the 10 minutes. A gap comes only when nothing arrives for 4 slots in
/// a row while the buffer is short of them: with 5 % independent loss, 4 lost in a row near
/// the read head is about 0.2 in 10 minutes, and late packets the target keeps from coming.
/// Seeds 1 to 10 all gave none.
const DROPOUTS: u64 = 1;

#[test]
fn the_heard_position_follows_the_device_through_seek_stop_and_loop() {
    let rate = xirius_engine::audition::RATE;
    let (mut engine, control) = play::engine().unwrap();
    let mut player = Player::new(control.audition()).unwrap();
    let mut side = Side::new(Host::new(rate, false), 200.0);
    let period = side.host.period();
    let stop = std::rc::Rc::new(std::cell::Cell::new(0u64));
    // Seek 10 ms before a click; stop, silent for 1.5 s so that only positions are sent;
    // play on; then loop from 2 to 7.5 periods, the end between clicks.
    let s = |ms: u64| u64::from(rate) * ms / 1000;
    side.events.push((
        s(3_000),
        Box::new(move |h: &mut Host| {
            h.song = 100 * period - period / 10;
            h.serial += 1;
        }),
    ));
    let at_stop = stop.clone();
    side.events.push((
        s(6_000),
        Box::new(move |h: &mut Host| {
            at_stop.set(h.song);
            h.playing = false;
        }),
    ));
    side.events
        .push((s(7_500), Box::new(|h: &mut Host| h.playing = true)));
    side.events.push((
        s(9_000),
        Box::new(move |h: &mut Host| {
            h.looped = Some((2 * period, 7 * period + period / 2));
            h.song = 2 * period;
        }),
    ));
    let mut net = Net::new(0.0, 50, 7);
    let block = 64usize;
    let mut out = vec![0.0f32; block * 2];
    let mut onsets = Onsets::new(rate);
    let mut worst = 0.0f64;
    let mut clicks = Vec::new();
    let mut seek_arrived = None;
    let mut stopped_at = None;
    let mut played_again = false;
    let total = s(13_000) / block as u64;
    for n in 0..total {
        let now = clock_ns(n * block as u64, rate, -200.0);
        side.run_until(now, &mut net);
        net.arrived(now, |p| player.push(p));
        // The first serial counts once, the seek once more.
        if player.receiver().epoch() >= 2 && seek_arrived.is_none() {
            seek_arrived = Some(n);
        }
        player.pump();
        engine.render(&mut out, 2);
        let Some(heard) = player.heard() else {
            continue;
        };
        let last = (n + 1) * block as u64 - 1;
        if !heard.playing {
            stopped_at.get_or_insert(last);
            assert_eq!(heard.song_position, stop.get(), "held where it stopped");
        } else if stopped_at.is_some() {
            played_again = true;
        }
        for i in 0..block {
            if onsets.at(out[i * 2]) {
                // The heard position is of the block's last frame; the click was `back` before.
                let back = (block - 1 - i) as u64;
                let song = heard.song_position.saturating_sub(back);
                let off = off_click_ms(song, rate);
                worst = worst.max(off);
                assert!(
                    off <= 20.0,
                    "click at block {n} heard {off:.1} ms from a click: {heard:?}"
                );
                assert!(heard.playing);
                // Once the seek arrived, the old serial's clicks stop within a block or two.
                if let Some(at) = seek_arrived
                    && heard.serial < 2
                {
                    assert!(
                        n <= at + 1,
                        "old audio still playing after the seek arrived"
                    );
                }
                clicks.push((last - back, song, heard.serial));
            }
        }
    }
    let stats = player.stats();
    eprintln!(
        "{} clicks, worst {worst:.2} ms off, stats {stats:?}",
        clicks.len()
    );
    // The stop: heard as stopped within 20 ms of where the audio after the last click ends.
    let stopped_at = stopped_at.expect("the stop was heard");
    let (click_at, click_song, _) = *clicks.iter().rfind(|c| c.0 < stopped_at).unwrap();
    let expected = click_at + (stop.get() - click_song);
    let off = (stopped_at as f64 - expected as f64).abs() * 1000.0 / f64::from(rate);
    eprintln!("stop heard {off:.2} ms from the audio");
    assert!(
        off <= 20.0 + 1000.0 * block as f64 / f64::from(rate),
        "stop {off:.1} ms off"
    );
    assert!(played_again, "play after the stop was heard");
    let serials: Vec<u64> = clicks.iter().map(|c| c.2).collect();
    assert!(serials.contains(&1) && serials.contains(&2));
    assert!(serials.windows(2).all(|w| w[0] <= w[1]));
    // 13 s of 10 clicks a second, less 1.5 s stopped and what the seek cut.
    assert!(clicks.len() >= 100, "only {} clicks heard", clicks.len());
}

#[test]
fn positions_hold_across_rates_other_than_48_khz() {
    for rate in [44_100, 96_000] {
        let mut side = Side::new(Host::new(rate, false), 0.0);
        let period = side.host.period();
        side.events.push((
            u64::from(rate) * 3,
            Box::new(move |h: &mut Host| {
                h.looped = Some((5 * period, 9 * period + period / 3));
                h.song = 5 * period;
            }),
        ));
        let mut net = Net::new(0.0, 20, 3);
        let device = 44_100;
        let mut receiver = Receiver::new(device).unwrap();
        let chunk = receiver.chunk() as u64;
        let mut onsets = Onsets::new(device);
        let mut worst = 0.0f64;
        let mut clicks = 0;
        for n in 0..u64::from(device) * 6 / chunk {
            let now = clock_ns(n * chunk, device, 0.0);
            side.run_until(now, &mut net);
            net.arrived(now, |p| receiver.push(p));
            let out = receiver.render();
            let start = out.start;
            let left = out.left.to_vec();
            for (i, x) in left.iter().enumerate() {
                if onsets.at(*x)
                    && let Some(heard) = receiver.heard_at(start + i as u64)
                {
                    assert_eq!(heard.rate, rate);
                    let off = off_click_ms(heard.song_position, rate);
                    worst = worst.max(off);
                    assert!(off <= 20.0, "host {rate}: {off:.1} ms at {heard:?}");
                    clicks += 1;
                }
            }
        }
        eprintln!("host {rate} Hz: {clicks} clicks, worst {worst:.2} ms");
        assert!(clicks >= 50);
    }
}

#[test]
fn broken_old_duplicate_and_oversized_packets_neither_panic_nor_pile_up() {
    let mut rng = Rng(42);
    let mut receiver = Receiver::new(48_000).unwrap();
    let mut side = Side::new(Host::new(48_000, true), 0.0);
    let mut good = Vec::new();
    let mut net = Net::new(0.0, 0, 1);
    side.run_until(2_000_000_000, &mut net);
    net.arrived(u64::MAX, |p| good.push(p.to_vec()));
    let mut most = 0;
    for round in 0..20_000u64 {
        let pick = &good[(rng.next() % good.len() as u64) as usize];
        let mut bytes = pick.clone();
        match round % 8 {
            0 => {
                let n = (rng.next() % 1_400) as usize;
                bytes = (0..n).map(|_| rng.next() as u8).collect();
            }
            1 => bytes.truncate((rng.next() % bytes.len() as u64) as usize),
            2 => {
                for _ in 0..1 + rng.next() % 8 {
                    let i = (rng.next() % bytes.len() as u64) as usize;
                    bytes[i] = rng.next() as u8;
                }
            }
            3 => bytes.resize(MAX_PACKET + 1 + (rng.next() % 2_000) as usize, 7),
            4 => {
                // Valid in shape, garbage within: any slot, any stamps, any audio.
                let marks = (0..1 + rng.next() % 8)
                    .map(|i| Mark {
                        offset: (i * 100) as u16,
                        stamp: Stamp {
                            position: rng.next(),
                            song_position: rng.next(),
                            playing: rng.next() & 1 == 0,
                            advancing: rng.next() & 1 == 0,
                            serial: rng.next(),
                        },
                    })
                    .collect::<Vec<_>>();
                let audio: Vec<u8> = (0..rng.next() % 800).map(|_| rng.next() as u8).collect();
                let seq = match rng.next() % 4 {
                    0 => rng.next(),
                    1 => rng.next() % 200,
                    2 => u64::MAX - rng.next() % 3,
                    _ => rng.next() % (1 << 47),
                };
                bytes.clear();
                Packet {
                    seq,
                    rate: 8_000 + (rng.next() % 376_001) as u32,
                    fresh: rng.next() & 1 == 0,
                    marks,
                    audio: &audio,
                }
                .write(&mut bytes);
            }
            // Good packets, again and again: duplicates and, as the head moves on, old ones.
            _ => {}
        }
        receiver.push(&bytes);
        if round % 4 == 0 {
            let out = receiver.render();
            assert!(out.left.iter().chain(out.right).all(|x| x.is_finite()));
            let start = out.start;
            let _ = receiver.heard_at(start);
        }
        most = most.max(receiver.held());
    }
    let stats = receiver.stats();
    eprintln!("{stats:?}, at most {most} items held");
    assert!(
        stats.malformed > 5_000 && stats.duplicate + stats.late > 1_000,
        "{stats:?}"
    );
    // Bounded by the receiver's limits, not by what was sent: 20,000 packets went in.
    assert!(most <= 6_000, "{most} items held");
}

#[test]
fn a_silent_host_sends_positions_only_and_its_audio_comes_back_after() {
    let rate = 48_000;
    let mut side = Side::new(Host::new(rate, true), 0.0);
    side.events
        .push((u64::from(rate), Box::new(|h: &mut Host| h.playing = false)));
    side.events.push((
        u64::from(rate) * 4,
        Box::new(|h: &mut Host| h.playing = true),
    ));
    let mut net = Net::new(0.0, 0, 1);
    let mut sizes = Vec::new();
    side.run_until(clock_ns(u64::from(rate) * 6, rate, 0.0), &mut net);
    while let Some(Reverse((_, _, p))) = net.flight.pop() {
        let packet = Packet::parse(&p).unwrap();
        sizes.push((packet.seq, packet.audio.len(), packet.fresh));
    }
    sizes.sort();
    let slots = |from_s: f64, to_s: f64| {
        sizes
            .iter()
            .filter(move |(seq, ..)| {
                let t = *seq as f64 * FRAME as f64 / f64::from(rate);
                t >= from_s && t < to_s
            })
            .copied()
    };
    assert!(slots(0.1, 0.9).all(|(_, n, _)| n > 0));
    // Silent from 1 s: audio for the first second of silence, then positions only.
    assert!(slots(1.2, 1.9).all(|(_, n, _)| n > 0));
    assert!(slots(2.1, 3.9).all(|(_, n, _)| n == 0));
    let resumed = slots(4.0, 4.1).find(|(_, n, _)| *n > 0).unwrap();
    assert!(
        resumed.2,
        "the first audio after silence restarts the decoder"
    );
    assert!(slots(4.1, 5.9).all(|(_, n, fresh)| n > 0 && !fresh));
}

#[test]
fn a_stop_lets_what_still_rings_play_out_rather_than_cutting_it() {
    let rate = 48_000;
    let s = |ms: u64| u64::from(rate) * ms / 1000;
    let mut side = Side::new(Host::new(rate, true), 0.0);
    // The host's stop seeks back to where play began, and a reverb rings on.
    side.events.push((
        s(2_000),
        Box::new(|h: &mut Host| {
            h.playing = false;
            h.song = 0;
            h.serial += 1;
            h.tail = 1.0;
        }),
    ));
    let mut net = Net::new(0.0, 20, 5);
    let mut receiver = Receiver::new(rate).unwrap();
    let chunk = receiver.chunk() as u64;
    let mut left = Vec::new();
    for n in 0..s(4_000) / chunk {
        let now = clock_ns(n * chunk, rate, 0.0);
        side.run_until(now, &mut net);
        net.arrived(now, |p| receiver.push(p));
        left.extend_from_slice(receiver.render().left);
    }
    // The loudest of each 10 ms, from the first sound to the end of the tail.
    let peaks: Vec<f32> = left
        .chunks(s(10) as usize)
        .map(|w| w.iter().fold(0.0f32, |m, x| m.max(x.abs())))
        .collect();
    let first = peaks.iter().position(|p| *p > 0.05).unwrap();
    let last = peaks.iter().rposition(|p| *p > 0.05).unwrap();
    assert!(last * 10 >= 2_300, "the tail ended at {} ms", last * 10);
    let gaps: Vec<usize> = (first..last)
        .filter(|&i| peaks[i] < 0.005)
        .map(|i| i * 10)
        .collect();
    assert!(
        gaps.is_empty(),
        "silent before the tail ended, at {gaps:?} ms"
    );
}

#[test]
fn a_real_engine_s_heard_tap_goes_out_and_comes_back() {
    let (mut host, control) = play::engine().unwrap();
    let mut tap = host.set_heard_tap(48_000, 1_024);
    let port = control.audition();
    port.start(1);
    let mut sender = Sender::new(port.rate).unwrap();
    let mut receiver = Receiver::new(48_000).unwrap();
    let tone: Vec<f32> = (0..48_000)
        .map(|n| 0.5 * (n as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin())
        .collect();
    let mut fed = 0;
    let mut out = vec![0.0f32; 512 * 2];
    let mut packets = 0;
    let mut peak = 0.0f32;
    let mut last = 0;
    for _ in 0..200 {
        fed += port.feed(1, &tone[fed..], &tone[fed..]);
        host.render(&mut out, 2);
        sender.pump(&mut tap, &mut |p| {
            packets += 1;
            receiver.push(p);
        });
        for _ in 0..512 / receiver.chunk() + 1 {
            let chunk = receiver.render();
            peak = chunk.left.iter().fold(peak, |a, x| a.max(x.abs()));
            last = chunk.start + chunk.left.len() as u64 - 1;
        }
    }
    // 200 blocks of 512 frames are 106 slots of 20 ms.
    assert!(packets >= 100, "{packets} packets");
    assert!(peak > 0.4 && peak < 0.6, "the tone came back at {peak}");
    let heard = receiver.heard_at(last).expect("a position for the output");
    assert!(!heard.playing, "the host has no song playing");
    assert!(heard.position > 0 && heard.position < 200 * 512);
}

#[test]
fn through_a_relay_that_stalls_for_400_ms_only_the_first_stall_is_heard() {
    // 96 kbps and a 600 ms limit, as the caller sets them for a relay. The first stall
    // comes with 60 ms buffered and is heard; the buffer grows to cover the next ones.
    for (seed, host_ppm, device_ppm) in [(21, 200.0, -200.0), (22, -200.0, 200.0)] {
        let rate = 48_000;
        let mut side = Side::new(Host::new(rate, true), host_ppm);
        side.sender.set_bitrate(Bitrate::Kbps96);
        let mut relay = Relay::new(seed, 15);
        let mut receiver = Receiver::new(rate).unwrap();
        receiver.set_max_ms(RELAY_MAX_MS);
        let chunk = receiver.chunk() as u64;
        let total = u64::from(rate) * 600 / chunk;
        let mut dropped_at = Vec::new();
        // Concealed slots from 3 s after the first stall on.
        let mut concealed_after = 0;
        let mut most_target = 0.0f64;
        let mut last = receiver.stats();
        for n in 0..total {
            let now = clock_ns(n * chunk, rate, device_ppm);
            side.run_until(now, &mut relay);
            relay.arrived(now, |p| receiver.push(p));
            let out = receiver.render();
            assert!(out.left.iter().chain(out.right).all(|x| x.is_finite()));
            let stats = receiver.stats();
            if stats.dropouts > last.dropouts {
                dropped_at.push(now);
            }
            if relay
                .stalls
                .first()
                .is_some_and(|s| now > s + 3_000_000_000)
            {
                concealed_after += stats.concealed - last.concealed;
            }
            last = stats;
            most_target = most_target.max(receiver.target_ms());
        }
        let stats = receiver.stats();
        let kbs = relay.bytes as f64 / 600.0 / 1000.0;
        eprintln!(
            "seed {seed}: {} stalls, dropouts at {:?} s, {concealed_after} concealed after the first, target {:.1} (most {most_target:.1}) ms, buffer {:.1} ms, {kbs:.1} KB/s, largest packet {} B, {stats:?}",
            relay.stalls.len(),
            dropped_at
                .iter()
                .map(|t| *t / 1_000_000_000)
                .collect::<Vec<_>>(),
            receiver.target_ms(),
            receiver.buffered_ms(),
            relay.largest,
        );
        assert!(
            relay.stalls.len() >= 6,
            "only {} stalls",
            relay.stalls.len()
        );
        // The first stall, and nothing after.
        assert!(stats.dropouts <= 1, "{stats:?}");
        for at in &dropped_at {
            assert!(
                *at < relay.stalls[1],
                "a dropout at {at} ns, after the first stall"
            );
        }
        assert_eq!(concealed_after, 0, "slots concealed after the first stall");
        assert_eq!(
            stats.skipped + stats.malformed + stats.restarts,
            0,
            "{stats:?}"
        );
        // About the stall and a margin, not the limit.
        assert!(most_target <= 500.0, "target rose to {most_target:.1} ms");
        // Well within what the relay carries.
        assert!(
            kbs * 1000.0 < RELAY_BYTES_PER_S as f64 / 2.0,
            "{kbs:.1} KB/s"
        );
    }
}

#[test]
fn switching_from_relay_to_direct_while_playing_cuts_nothing() {
    let rate = 48_000;
    let mut side = Side::new(Host::new(rate, true), 0.0);
    side.sender.set_bitrate(Bitrate::Kbps96);
    let mut relay = Relay::new(31, 5);
    let mut direct = Net::new(0.0, 20, 31);
    let mut receiver = Receiver::new(rate).unwrap();
    receiver.set_max_ms(RELAY_MAX_MS);
    let chunk = receiver.chunk() as u64;
    let second = u64::from(rate) / chunk;
    let switch_at = 30 * second;
    let total = 300 * second;
    let mut at_switch = None;
    let mut buffered = Vec::new();
    for n in 0..total {
        let now = clock_ns(n * chunk, rate, 0.0);
        if n == switch_at {
            // A direct path is found: both ends move to it, the relay's packets still coming.
            side.sender.set_bitrate(Bitrate::Kbps160);
            receiver.set_max_ms(MAX_MS);
            at_switch = Some((receiver.stats(), receiver.buffered_ms()));
        }
        if n < switch_at {
            side.run_until(now, &mut relay);
        } else {
            side.run_until(now, &mut direct);
        }
        relay.arrived(now, |p| receiver.push(p));
        direct.arrived(now, |p| receiver.push(p));
        let out = receiver.render();
        assert!(out.left.iter().chain(out.right).all(|x| x.is_finite()));
        if n >= switch_at && n % second == 0 {
            buffered.push((receiver.buffered_ms(), receiver.target_ms()));
        }
    }
    let (before, buffered_then) = at_switch.unwrap();
    let after = receiver.stats();
    let (end, target) = *buffered.last().unwrap();
    eprintln!(
        "buffer {buffered_then:.1} ms at the switch, {end:.1} ms (target {target:.1}) {} s after; before {before:?}, after {after:?}",
        buffered.len(),
    );
    // Nothing cut, skipped or concealed after the switch.
    assert_eq!(after.dropouts, before.dropouts, "{after:?}");
    assert_eq!(after.concealed, before.concealed, "{after:?}");
    assert_eq!(after.skipped, 0, "{after:?}");
    assert!(
        buffered_then > MAX_MS as f64,
        "the relay's buffer was over the new limit"
    );
    // Toward the new target slowly: once the direct path's earlier packets are in, by the
    // speed's 1 ms a second at most (the average a little noisy over 10 s).
    let high = buffered[5].0;
    for w in buffered[5..].windows(11) {
        let fell = w[0].0 - w[10].0;
        assert!(fell <= 12.0, "the buffer fell {fell:.1} ms in 10 s");
    }
    let rate_ms = (high - end) / (buffered.len() - 6) as f64;
    eprintln!("drained {rate_ms:.2} ms a second, from {high:.1} ms");
    assert!(rate_ms > 0.8 && rate_ms <= 1.02, "{rate_ms:.2} ms a second");
    assert!(target <= MAX_MS as f64);
    // 96 kbps through the relay, 160 direct: header and audio about 290 and 450 bytes.
    let relay_mean = relay.bytes as f64 / relay.sent as f64;
    let direct_mean = direct.bytes as f64 / direct.sent as f64;
    eprintln!("{relay_mean:.0} B a packet by relay, {direct_mean:.0} B direct");
    assert!(relay_mean < 320.0 && direct_mean > 400.0);
}

#[test]
fn the_bit_rate_changes_between_slots_without_a_click() {
    let rate = 48_000;
    let mut host = Host::new(rate, true);
    let mut sender = Sender::new(rate).unwrap();
    let mut input = Vec::new();
    let mut packets = Vec::new();
    let mut segments = Vec::new();
    let mut switches = Vec::new();
    let block = 240;
    for b in 0..rate as usize * 8 / block {
        // Every 1.25 s, at whatever point of a slot.
        if b > 0 && b % 250 == 0 {
            let to = match sender.bitrate() {
                Bitrate::Kbps160 => Bitrate::Kbps96,
                Bitrate::Kbps96 => Bitrate::Kbps160,
            };
            sender.set_bitrate(to);
            switches.push(input.len() / FRAME);
        }
        segments.clear();
        host.block(block, &mut segments);
        for (segment, samples) in &segments {
            input.extend(samples.chunks(2).map(|p| p[0]));
            sender.push(segment, samples, &mut |p| packets.push(p.to_vec()));
        }
    }
    let mut decoder = opus_pure::OpusDecoder::new(48_000, 2).unwrap();
    let mut pcm = vec![0.0f32; FRAME * 2];
    let mut out = Vec::new();
    let mut sizes = Vec::new();
    for (i, p) in packets.iter().enumerate() {
        let packet = Packet::parse(p).unwrap();
        assert!(!packet.fresh || i == 0, "the encoder restarted at slot {i}");
        assert_eq!(
            decoder.decode(packet.audio, FRAME, &mut pcm).unwrap(),
            FRAME
        );
        out.extend(pcm.chunks(2).map(|p| p[0]));
        sizes.push(packet.audio.len());
    }
    let delay = CODEC_DELAY as usize;
    let snr = |s: usize| {
        let (mut signal, mut error) = (0.0f64, 0.0f64);
        for i in s * FRAME..(s + 1) * FRAME {
            let x = f64::from(input[i - delay]);
            signal += x * x;
            error += (x - f64::from(out[i])).powi(2);
        }
        10.0 * (signal / error).log10()
    };
    let slots = out.len() / FRAME;
    let near = |s: usize| switches.iter().any(|&w| s >= w && s < w + 3);
    let worst = |at_switch: bool| {
        (5..slots)
            .filter(|&s| near(s) == at_switch)
            .map(snr)
            .fold(f64::MAX, f64::min)
    };
    let mean_size = |from: usize, to: usize| {
        sizes[from + 3..to].iter().sum::<usize>() as f64 / (to - from - 3) as f64
    };
    // The largest error in a slot: a click or a gap stands out here, however short.
    let peak = |s: usize| {
        (s * FRAME..(s + 1) * FRAME)
            .map(|i| (input[i - delay] - out[i]).abs())
            .fold(0.0f32, f32::max)
    };
    let most = |at_switch: bool| {
        (5..slots)
            .filter(|&s| near(s) == at_switch)
            .map(peak)
            .fold(0.0f32, f32::max)
    };
    let (at_switch, elsewhere) = (worst(true), worst(false));
    let (peak_at_switch, peak_elsewhere) = (most(true), most(false));
    eprintln!(
        "{} switches; worst slot {at_switch:.1} dB and peak error {peak_at_switch:.3} at a switch, {elsewhere:.1} dB and {peak_elsewhere:.3} elsewhere; {:.0} B a slot at 160 kbps, {:.0} B at 96",
        switches.len(),
        mean_size(0, switches[0]),
        mean_size(switches[0], switches[1])
    );
    assert!(switches.len() >= 5);
    // The slot where the rate falls may take a few dB while the encoder settles (seen:
    // 2.3 dB in one of 6), but no more error at any instant than elsewhere.
    assert!(
        at_switch >= elsewhere - 3.0,
        "{at_switch:.1} dB at a switch, {elsewhere:.1} elsewhere"
    );
    assert!(
        peak_at_switch <= 1.25 * peak_elsewhere,
        "peak error {peak_at_switch:.3} at a switch, {peak_elsewhere:.3} elsewhere"
    );
    assert!(mean_size(0, switches[0]) > 1.4 * mean_size(switches[0], switches[1]));
}
