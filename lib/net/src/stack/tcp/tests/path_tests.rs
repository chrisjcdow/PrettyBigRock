// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Round 3 of the review: paths that pause, lose in bursts, lose acknowledgements, are shared, or
//! end at a slow reader; and other ends without timestamps or SACK.

use super::*;
use crate::stack::tcp::cc::Congestion;
use std::collections::BTreeMap as Map;

#[derive(Clone, Copy)]
struct Path {
    rate: u64,
    queue: u64,
    delay: Duration,
    /// Of ten thousand: data frames lost; acknowledgements lost; bursts begun (each loses 20
    /// frames one after another); frames held back by `late_by`.
    loss: u64,
    ack_loss: u64,
    bursts: u64,
    reorder: u64,
    late_by: Duration,
    /// The link stands still for this long, this often (Wi-Fi, a busy virtual machine).
    pause: Duration,
    every: Duration,
    first: Duration,
    /// Strip these from the SYNs.
    no_ts: bool,
    no_sack: bool,
    /// The reader takes this many bytes every 10 ms (0: all at once).
    reader: usize,
    ring: usize,
    bytes: usize,
}

const M: u64 = 1_000_000;
const CLEAN: Path = Path {
    rate: 100 * M,
    queue: 128 << 10,
    delay: Duration(5_000_000),
    loss: 0,
    ack_loss: 0,
    bursts: 0,
    reorder: 0,
    late_by: Duration(500_000),
    pause: Duration::ZERO,
    every: Duration(1_000_000_000_000),
    first: Duration::ZERO,
    no_ts: false,
    no_sack: false,
    reader: 0,
    ring: 1 << 20,
    bytes: 10_000_000,
};

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// Buffers that only count.
#[derive(Clone)]
struct Count(Rc<Counts>);
struct Counts {
    send: core::cell::Cell<usize>,
    unread: core::cell::Cell<usize>,
    size: usize,
}
impl Count {
    fn new(size: usize) -> Count {
        Count(Rc::new(Counts { send: Default::default(), unread: Default::default(), size }))
    }
    fn write(&self, n: usize) -> usize {
        let n = n.min(self.0.size - self.0.send.get());
        self.0.send.set(self.0.send.get() + n);
        n
    }
    fn read(&self, n: usize) -> usize {
        let n = n.min(self.0.unread.get());
        self.0.unread.set(self.0.unread.get() - n);
        n
    }
}
impl Buffers for Count {
    fn send_len(&self) -> usize {
        self.0.send.get()
    }
    fn send_read(&self, at: usize, out: &mut [u8]) -> usize {
        out.len().min(self.0.send.get() - at.min(self.0.send.get()))
    }
    fn send_release(&mut self, n: usize) {
        self.0.send.set(self.0.send.get() - n);
    }
    fn recv_room(&self) -> usize {
        self.0.size - self.0.unread.get()
    }
    fn recv_capacity(&self) -> usize {
        self.0.size
    }
    fn recv_write(&mut self, _: usize, _: &[u8]) {}
    fn recv_commit(&mut self, n: usize) {
        self.0.unread.set(self.0.unread.get() + n);
    }
}

/// Replaces an option in a SYN's TCP header by padding.
fn strip(f: &mut [u8], kind: u8) {
    let t = 14 + 20;
    if f.len() < t + 20 || f[12] != 8 || f[t + 13] & 2 == 0 {
        return;
    }
    let end = t + usize::from(f[t + 12] >> 4) * 4;
    let mut i = t + 20;
    while i < end {
        match f[i] {
            0 => break,
            1 => i += 1,
            k => {
                let len = usize::from(f[i + 1]);
                if k == kind {
                    f[i..i + len].fill(1);
                }
                i += len;
            }
        }
    }
    let total = usize::from(u16::from_be_bytes([f[16], f[17]])) - 20;
    f[t + 16..t + 18].fill(0);
    let (a, b): ([u8; 4], [u8; 4]) = (f[26..30].try_into().unwrap(), f[30..34].try_into().unwrap());
    let ps = pseudo(Ipv4Addr::from(a).into(), Ipv4Addr::from(b).into(), protocol::TCP, total);
    let c = ps.add_bytes(&f[t..t + total]).finish();
    f[t + 16..t + 18].copy_from_slice(&c.to_be_bytes());
}

/// A textbook sender beside ours: CUBIC, perfect SACK, one cut a window (RFC 6675, RFC 9438).
struct Textbook {
    cc: Congestion,
    /// Number, when lost if it was; in order of sending.
    out: std::collections::VecDeque<u64>,
    next: u64,
    recover: u64,
    got: u64,
    /// Its other end acknowledges every second segment too.
    wait: bool,
}

struct Result_ {
    ms: u64,
    /// Data frames sent for each hundred needed.
    frames: u64,
    /// Bytes each flow had delivered, the textbook one last.
    each: Vec<u64>,
}

/// `flows` of ours, each starting `apart` after the last, and a textbook one if asked, for at most
/// `limit`, or until the first has carried `p.bytes`.
fn run(
    p: &Path,
    seed: u64,
    flows: usize,
    apart: Duration,
    textbook: bool,
    limit: Duration,
) -> Result_ {
    let mut w = Wire::new();
    w.delay = p.delay;
    let mut r = Rng(seed * 7919 + 1);
    let mut now = w.now;
    let mut busy = [now; 2];
    // (`to_b`; the frame; or the textbook flow's segment or ACK.)
    enum Thing {
        Frame(Vec<u8>),
        Book(u64),
    }
    let mut flight: Map<(u64, u64), (bool, Thing)> = Map::new();
    let mut n = 0u64;
    let l = w.b.tcp_listen(80).unwrap();
    struct Flow {
        a: TcpId,
        ba: Count,
        b: Option<(TcpId, Count)>,
        written: usize,
        got: u64,
        open: bool,
    }
    let mut all: Vec<Flow> = Vec::new();
    let mut book = textbook.then(|| Textbook {
        cc: Congestion::new(1448),
        out: Default::default(),
        next: 0,
        recover: 0,
        got: 0,
        wait: false,
    });
    let start = now;
    let (mut frames, mut left_of_burst) = (0u64, 0u64);
    let mut read_at = now;
    loop {
        while all.len() < flows && now >= start + Duration(apart.0 * all.len() as u64) {
            let ba = Count::new(p.ring);
            let a = w.a.tcp_connect(IP_B.into(), 80, None, Box::new(ba.clone()), now).unwrap();
            all.push(Flow { a, ba, b: None, written: 0, got: 0, open: false });
        }
        while let Some(e) = w.a.event() {
            if let Event::TcpConnected(id) = e {
                w.a.tcp_ready(id, now);
                all.iter_mut().filter(|f| f.a == id).for_each(|f| f.open = true);
            }
        }
        while w.b.event().is_some() {}
        while let Some(b) = w.b.tcp_accept(l) {
            let bb = Count::new(p.ring);
            w.b.tcp_attach(0, b, Box::new(bb.clone()), now).unwrap();
            let port = w.b.tcp_endpoints(b).unwrap().1.1;
            let f = all.iter_mut().find(|f| w.a.tcp_endpoints(f.a).unwrap().0.1 == port);
            f.unwrap().b = Some((b, bb));
        }
        let reads = p.reader == 0 || now >= read_at;
        if reads {
            read_at = now + Duration::ms(10);
        }
        for f in &mut all {
            if f.open {
                let m = f.ba.write(p.bytes - f.written);
                f.written += m;
                if m > 0 {
                    w.a.tcp_ready(f.a, now);
                }
            }
            if let (Some((b, bb)), true) = (&f.b, reads) {
                let d = bb.read(if p.reader == 0 { usize::MAX } else { p.reader });
                f.got += d as u64;
                if d > 0 {
                    w.b.tcp_ready(*b, now);
                }
            }
        }
        if all[0].got >= p.bytes as u64 || now - start > limit {
            break;
        }
        // What goes on the wire, in turn.
        let mut going: Vec<(bool, usize, Thing)> = Vec::new();
        for to_b in [true, false] {
            let s = if to_b { &mut w.a } else { &mut w.b };
            while let Some((_, mut f)) = s.transmit() {
                if p.no_ts {
                    strip(&mut f, 8);
                }
                if p.no_sack {
                    strip(&mut f, 4);
                }
                going.push((to_b, f.len(), Thing::Frame(f)));
            }
        }
        if let Some(b) = &mut book {
            while !b.wait && (b.out.len() as u64 + 1) * 1448 <= b.cc.cwnd {
                b.out.push_back(b.next);
                going.push((true, 1514, Thing::Book(b.next)));
                b.next += 1;
            }
        }
        for (to_b, len, t) in going {
            let data = len > 100;
            frames += u64::from(to_b && data && matches!(t, Thing::Frame(_)));
            let line = &mut busy[usize::from(to_b)];
            // While the link pauses, everything waits.
            let since = ((now - start).0 + p.every.0 - p.first.0) % p.every.0;
            let stopped =
                if since < p.pause.0 { Duration(p.pause.0 - since) } else { Duration::ZERO };
            let from = (*line).max(now + stopped);
            let lost = if data {
                if left_of_burst > 0 {
                    left_of_burst -= 1;
                    true
                } else if r.below(10_000) < p.bursts {
                    left_of_burst = 19;
                    true
                } else {
                    r.below(10_000) < p.loss
                }
            } else {
                len > 60 && r.below(10_000) < p.ack_loss
            };
            let waiting = from - (now + stopped);
            if waiting.0 / 8 * p.rate / 1_000_000_000 > p.queue || lost && all[0].got > 0 {
                continue;
            }
            *line = from + Duration(len as u64 * 8 * 1_000_000_000 / p.rate);
            let mut at = *line + p.delay;
            if r.below(10_000) < p.reorder {
                at = at + p.late_by;
            }
            n += 1;
            flight.insert((at.0, n), (to_b, t));
        }
        let timers = [w.a.poll(now), w.b.poll(now)].into_iter().flatten().map(|t| t.0);
        let next = timers
            .chain(flight.keys().next().map(|k| k.0))
            .chain((p.reader > 0).then_some(read_at.0))
            .min();
        if w.a.has_frames() || w.b.has_frames() {
            continue;
        }
        let Some(next) = next else { panic!("nothing left to happen") };
        if std::env::var("PBR_CWND").is_ok() && next / 100_000_000 != now.0 / 100_000_000 {
            let c = &w.a.tcp.conns[&all[0].a];
            let theirs = book.as_ref().map_or(0, |b| b.cc.cwnd);
            std::eprintln!(
                "textbook's {theirs}, {:>7}: {} {}",
                (now - start).as_ms(),
                c.congestion(),
                c.describe()
            );
        }
        if std::env::var("PBR_TRACE").is_ok() && next > now.0 + 150_000_000 {
            std::eprintln!(
                "{:>7} quiet until {:>7}: {}",
                (now - start).as_ms(),
                (Time(next) - start).as_ms(),
                w.a.tcp.conns[&all[0].a].describe()
            );
            if let Some((b, _)) = &all[0].b {
                std::eprintln!("           reader: {}", w.b.tcp.conns[b].describe());
            }
        }
        now = Time(next.max(now.0));
        while let Some(e) = flight.first_entry() {
            if e.key().0 > now.0 {
                break;
            }
            let (to_b, t) = e.remove();
            match t {
                Thing::Frame(f) if to_b => w.b.receive(w.cb, &f, now),
                Thing::Frame(f) => w.a.receive(w.ca, &f, now),
                Thing::Book(k) if to_b => {
                    n += 1;
                    flight.insert(((now + p.delay).0, n), (false, Thing::Book(k)));
                }
                Thing::Book(k) => {
                    let b = book.as_mut().unwrap();
                    b.got += 1448;
                    b.wait = !b.wait;
                    b.out.retain(|x| *x != k);
                    // Three beyond it: lost, and sent again as a new number.
                    let gone = b.out.iter().take_while(|x| **x + 3 <= k).count();
                    if gone > 0 {
                        let first = b.out[0];
                        let flying = b.out.len() as u64 * 1448;
                        b.out.drain(..gone);
                        if first >= b.recover {
                            b.recover = b.next;
                            b.cc.on_loss(flying);
                        }
                    } else if k >= b.recover {
                        b.cc.on_ack(1448, now, Duration(p.delay.0 * 2));
                    }
                }
            }
        }
        if let Some(b) = &mut book
            && !b.out.is_empty()
            && flight.values().all(|t| matches!(t.1, Thing::Frame(_)))
        {
            // Its whole flight was lost.
            b.out.clear();
            b.wait = false;
            b.recover = b.next;
            b.cc.on_timeout(b.cc.cwnd);
        }
        w.a.poll(now);
        w.b.poll(now);
    }
    let mut each: Vec<u64> = all.iter().map(|f| f.got).collect();
    each.extend(book.map(|b| b.got));
    Result_ {
        ms: (now - start).as_ms(),
        frames: frames * 146_000 / each.iter().take(flows).sum::<u64>().max(1),
        each,
    }
}

fn median(p: &Path) -> (u64, u64, u64) {
    let mut v: Vec<_> = (1..=5)
        .map(|s| run(p, s, 1, Duration::ZERO, false, Duration::secs(600)))
        .map(|r| (r.ms, r.frames))
        .collect();
    v.sort();
    (v[2].0, v[4].0, v[2].1)
}

fn paths() -> Vec<(&'static str, Path)> {
    let wifi = Path {
        rate: 200 * M,
        queue: 1 << 20,
        delay: Duration(1_000_000),
        bytes: 40_000_000,
        ring: 2 << 20,
        ..CLEAN
    };
    let long = Path { delay: Duration::ms(25), queue: 512 << 10, ring: 2 << 20, ..CLEAN };
    std::vec![
        ("clean, 100M, 10 ms", CLEAN),
        ("without timestamps", Path { no_ts: true, ..CLEAN }),
        ("without SACK", Path { no_sack: true, ..CLEAN }),
        ("reorder 1%", Path { reorder: 100, ..CLEAN }),
        ("reorder 1%, no timestamps", Path { reorder: 100, no_ts: true, ..CLEAN }),
        ("reorder 0.1%, no timestamps", Path { reorder: 10, no_ts: true, ..CLEAN }),
        (
            "0.1% very late (10 ms), loss 0.1%",
            Path { reorder: 10, late_by: Duration::ms(10), loss: 10, ..CLEAN }
        ),
        ("0.1% very late (10 ms)", Path { reorder: 10, late_by: Duration::ms(10), ..CLEAN }),
        ("loss 0.1%", Path { loss: 10, ..CLEAN }),
        ("loss 0.1%, no timestamps", Path { loss: 10, no_ts: true, ..CLEAN }),
        ("bursts of 20, 0.02%", Path { bursts: 2, ..CLEAN }),
        ("bursts, 50 ms", Path { bursts: 2, ..long }),
        ("ACK loss 10%", Path { ack_loss: 1000, ..CLEAN }),
        ("ACK loss 50%", Path { ack_loss: 5000, ..CLEAN }),
        ("ACK loss 30%, loss 0.1%", Path { ack_loss: 3000, loss: 10, ..CLEAN }),
        ("Wi-Fi", wifi),
        (
            "Wi-Fi, pausing 25 ms of 300",
            Path { pause: Duration::ms(25), every: Duration::ms(300), ..wifi }
        ),
        ("50 ms, 512K queue", long),
        (
            "50 ms, pausing 150 ms a second",
            Path { pause: Duration::ms(150), every: Duration::ms(1000), ..long }
        ),
        (
            "50 ms, pausing 130 ms of 400",
            Path { pause: Duration::ms(130), every: Duration::ms(400), ..long }
        ),
        ("50 ms, 4M queue", Path { queue: 4 << 20, bytes: 20_000_000, ..long }),
        (
            "the same, one pause of 130 ms",
            Path {
                queue: 4 << 20,
                bytes: 20_000_000,
                pause: Duration::ms(130),
                first: Duration::ms(350),
                ..long
            }
        ),
        (
            "20 ms, 20M, pausing 50 ms of 500",
            Path {
                rate: 20 * M,
                delay: Duration::ms(10),
                queue: 1 << 20,
                pause: Duration::ms(50),
                every: Duration::ms(500),
                ..CLEAN
            }
        ),
        ("50 ms, reorder 0.1%, no timestamps", Path { reorder: 10, no_ts: true, ..long }),
        ("50 ms, reorder 0.1%", Path { reorder: 10, ..long }),
        ("slow reader, 8 MB/s", Path { reader: 80_000, ring: 256 << 10, ..CLEAN }),
        ("slow reader, loss 0.5%", Path { reader: 80_000, ring: 256 << 10, loss: 50, ..CLEAN }),
        (
            "very slow reader, 32K ring",
            Path { reader: 8_000, ring: 32 << 10, loss: 50, bytes: 1_000_000, ..CLEAN }
        ),
    ]
}

#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn round3_table() {
    for (name, p) in paths() {
        let (ms, worst, frames) = median(&p);
        std::eprintln!("{name:<34} | {ms:>7} {worst:>7} {frames:>5}");
    }
}

#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn round3_sharing() {
    for (rate, rtt, queue) in
        [(100, 10, 128 << 10), (20, 40, 128 << 10), (50, 80, 512 << 10), (100, 10, 32 << 10)]
    {
        let p = Path {
            rate: rate * M,
            delay: Duration::ms(rtt / 2),
            queue,
            ring: 2 << 20,
            bytes: 1 << 40,
            ..CLEAN
        };
        for (what, flows, book) in
            [("two of ours", 2, false), ("ours, textbook", 1, true), ("four", 4, false)]
        {
            let r = run(&p, 1, flows, Duration::secs(3), book, Duration::secs(60));
            let sum: u64 = r.each.iter().sum();
            let shares: Vec<u64> = r.each.iter().map(|e| e * 100 / sum).collect();
            std::eprintln!(
                "{rate}M {rtt} ms {}K, {what}: {shares:?}%, line {}% full, {}% frames",
                queue >> 10,
                sum * 8 * 100 / (rate * M * 60),
                r.frames
            );
        }
    }
}

/// (`PBR_TRACE=1` prints the sender and the receiver now and then.)
#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn round3_one() {
    let n: usize = std::env::var("PBR_PATH").unwrap().parse().unwrap();
    for s in 1..=5 {
        let r = run(&paths()[n].1, s, 1, Duration::ZERO, false, Duration::secs(600));
        std::eprintln!("seed {s}: {} ms", r.ms);
    }
}

/// One pause of 130 ms (Wi-Fi, a mobile network, a busy virtual machine) while the window is still
/// growing. Nothing is lost, late or out of order, so nothing says the path is full.
#[test]
fn one_pause_on_a_clean_path_costs_about_the_pause() {
    let p =
        Path { delay: Duration::ms(25), queue: 4 << 20, ring: 2 << 20, bytes: 20_000_000, ..CLEAN };
    let ms = |p: &Path| run(p, 1, 1, Duration::ZERO, false, Duration::secs(600)).ms;
    let without = ms(&p);
    let with = ms(&Path { pause: Duration::ms(130), first: Duration::ms(350), ..p });
    assert!(with < without + 500, "20 MB took {without} ms, and with one pause of 130 ms {with}");
}
