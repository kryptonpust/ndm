//! The scheduler in a simulated swarm: discrete time, messages with a delay, lines of
//! limited speed, and devices that vanish, stall or are refused.

use std::collections::VecDeque;

use proptest::prelude::*;

use super::*;

const PIECE: u64 = 1 << 20;
const STEP: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    None,
    /// The device is gone.
    Leave,
    /// The source refuses it.
    Refused,
    /// Its fetches get no more bytes, but it stays connected.
    WebStalls,
    /// It sends no more pieces, but stays connected.
    Mute,
}

#[derive(Debug, Clone)]
struct Spec {
    lane: u8,
    web: u64,
    up: u64,
    target: bool,
    event: Event,
    at: Duration,
}

fn spec(lane: u8, web: u64, target: bool) -> Spec {
    Spec {
        lane,
        web,
        up: 100 * PIECE,
        target,
        event: Event::None,
        at: Duration::ZERO,
    }
}

#[derive(Debug, Clone)]
enum Msg {
    Status(Status),
    Have(u32, bool),
    Claim(Claim),
    CancelClaim(u32),
    Request(u32, u32),
    CancelRequest(u32),
    Data(u32, u64),
    Done(u32),
    Left,
}

struct Dev {
    spec: Spec,
    s: Scheduler,
    alive: bool,
    /// Requests of others: from, id, piece, bytes sent.
    serving: Vec<(usize, u32, u32, u64)>,
    fetched: BTreeSet<u32>,
    /// Bytes taken from the source.
    web_bytes: u64,
}

struct Sim {
    now: Duration,
    grid: PieceGrid,
    delay: Duration,
    devs: Vec<Dev>,
    links: BTreeSet<(usize, usize)>,
    net: VecDeque<(Duration, usize, usize, Msg)>,
    /// Two ordinary claims on the same piece, since when.
    double: BTreeMap<(u32, usize, usize), Duration>,
}

fn id(i: usize) -> DeviceId {
    let mut b = [0; 16];
    b[0] = u8::try_from(i * 37 % 251).expect("small");
    b[15] = u8::try_from(i).expect("small");
    DeviceId(b)
}

impl Sim {
    fn new(pieces: u32, delay: Duration, specs: &[Spec]) -> Self {
        let n = specs.len();
        let all = (0..n).flat_map(|a| (0..n).map(move |b| (a, b)));
        Self::with_links(pieces, delay, specs, all.filter(|(a, b)| a != b).collect())
    }

    fn with_links(
        pieces: u32,
        delay: Duration,
        specs: &[Spec],
        links: BTreeSet<(usize, usize)>,
    ) -> Self {
        let grid = PieceGrid::new(u64::from(pieces) * PIECE - 77, PIECE).expect("grid");
        let targets: Vec<_> = (0..specs.len())
            .filter(|&i| specs[i].target)
            .map(id)
            .collect();
        let part = Participation {
            web: WebState::Ready,
            serve: true,
            receive: true,
        };
        let devs = specs
            .iter()
            .enumerate()
            .map(|(i, spec)| Dev {
                spec: spec.clone(),
                s: Scheduler::new(
                    Config::default(),
                    grid,
                    id(i),
                    &targets,
                    Some(LaneId([spec.lane; 16])),
                    0,
                    Bitfield::new(pieces),
                    part,
                    Duration::ZERO,
                ),
                alive: true,
                serving: Vec::new(),
                fetched: BTreeSet::new(),
                web_bytes: 0,
            })
            .collect();
        let mut sim = Self {
            now: Duration::ZERO,
            grid,
            delay,
            devs,
            links,
            net: VecDeque::new(),
            double: BTreeMap::new(),
        };
        for (a, b) in sim.links.clone() {
            let mut st = sim.devs[a].s.status(SwarmId([0; 32]), sim.now);
            // As the driver does: links count from the start.
            st.linked = sim
                .links
                .iter()
                .filter(|l| l.0 == a)
                .map(|l| id(l.1))
                .collect();
            sim.devs[b].s.on_status(id(a), st, sim.now);
        }
        sim
    }

    fn send(&mut self, from: usize, to: usize, m: Msg) {
        if self.links.contains(&(from, to)) {
            self.net.push_back((self.now + self.delay, from, to, m));
        }
    }

    fn broadcast(&mut self, from: usize, m: &Msg) {
        for to in 0..self.devs.len() {
            self.send(from, to, m.clone());
        }
    }

    fn deliver(&mut self) {
        while self.net.front().is_some_and(|m| m.0 <= self.now) {
            let Some((_, from, to, m)) = self.net.pop_front() else {
                return;
            };
            if !self.devs[to].alive || !self.devs[from].alive && !matches!(m, Msg::Left) {
                continue;
            }
            let now = self.now;
            let d = &mut self.devs[to];
            match m {
                Msg::Status(s) => {
                    d.s.on_status(id(from), s, now);
                }
                Msg::Have(p, fetched) => d.s.on_have(id(from), p, fetched, now),
                Msg::Claim(c) => d.s.on_claim(id(from), c, now),
                Msg::CancelClaim(p) => d.s.on_cancel_claim(id(from), p, now),
                Msg::Request(rid, p) => {
                    assert!(d.s.have().get(p), "asked for a piece it does not hold");
                    d.serving.push((from, rid, p, 0));
                }
                Msg::CancelRequest(rid) => d.serving.retain(|s| (s.0, s.1) != (from, rid)),
                Msg::Data(rid, n) => {
                    d.s.request_progress(rid, n, now);
                }
                Msg::Done(rid) => {
                    if let Some(p) = d.s.request_finished(rid, now) {
                        d.s.stored(p, Some(id(from)), now);
                        self.broadcast(to, &Msg::Have(p, false));
                    }
                }
                Msg::Left => {
                    d.s.on_left(id(from));
                    d.serving.retain(|s| s.0 != from);
                }
            }
        }
    }

    fn step(&mut self) {
        self.now += STEP;
        for i in 0..self.devs.len() {
            let d = &mut self.devs[i];
            if d.alive && d.spec.event != Event::None && self.now >= d.spec.at {
                match d.spec.event {
                    Event::Leave => {
                        d.alive = false;
                        self.broadcast(i, &Msg::Left);
                    }
                    Event::Refused => d.s.web_refused(),
                    _ => {}
                }
            }
        }
        self.deliver();
        self.fetch();
        self.serve();
        for i in 0..self.devs.len() {
            self.deliver();
            self.poll(i);
        }
        if self.now.as_millis().is_multiple_of(1000) {
            for i in 0..self.devs.len() {
                if self.devs[i].alive {
                    let st = self.devs[i].s.status(SwarmId([0; 32]), self.now);
                    self.broadcast(i, &Msg::Status(st));
                    for c in self.devs[i].s.own_claims().collect::<Vec<_>>() {
                        self.broadcast(i, &Msg::Claim(c));
                    }
                }
            }
        }
        self.deliver();
        self.check();
    }

    fn poll(&mut self, i: usize) {
        if !self.devs[i].alive {
            return;
        }
        for a in self.devs[i].s.poll(self.now) {
            match a {
                Action::StartWeb(c) => {
                    let s = &self.devs[i].s;
                    assert!(!s.have().get(c.piece), "fetches what it holds");
                    if !c.endgame {
                        assert!(
                            s.live(c.piece, self.now).next().is_none(),
                            "claims a claimed piece"
                        );
                    }
                    self.broadcast(i, &Msg::Claim(c));
                }
                Action::CancelWeb(p) => self.broadcast(i, &Msg::CancelClaim(p)),
                Action::Request {
                    id: rid,
                    peer,
                    piece,
                } => {
                    let to = (0..self.devs.len()).find(|&j| id(j) == peer).expect("peer");
                    self.send(i, to, Msg::Request(rid, piece));
                }
                Action::CancelRequest { id: rid, peer } => {
                    let to = (0..self.devs.len()).find(|&j| id(j) == peer).expect("peer");
                    self.send(i, to, Msg::CancelRequest(rid));
                }
            }
        }
    }

    /// Lines share their speed among all fetches on them.
    fn fetch(&mut self) {
        let mut busy: BTreeMap<u8, u64> = BTreeMap::new();
        for d in self.devs.iter().filter(|d| d.alive) {
            *busy.entry(d.spec.lane).or_default() += d.s.own_claims().count() as u64;
        }
        for i in 0..self.devs.len() {
            let d = &mut self.devs[i];
            let stalled = d.spec.event == Event::WebStalls && self.now >= d.spec.at;
            if !d.alive || stalled {
                continue;
            }
            let n = busy[&d.spec.lane].max(1);
            let bytes = d.spec.web / 10 / n;
            for c in d.s.own_claims().collect::<Vec<_>>() {
                let len = self.grid.piece_len(c.piece);
                let got = bytes.min(len - u64::from(c.done));
                let d = &mut self.devs[i];
                d.web_bytes += got;
                d.s.web_progress(c.piece, got, self.now);
                if u64::from(c.done) + got == len && d.s.web_finished(c.piece, self.now) {
                    d.s.stored(c.piece, None, self.now);
                    d.fetched.insert(c.piece);
                    self.broadcast(i, &Msg::Have(c.piece, true));
                }
            }
        }
    }

    fn serve(&mut self) {
        for i in 0..self.devs.len() {
            let d = &mut self.devs[i];
            if !d.alive || d.spec.event == Event::Mute && self.now >= d.spec.at {
                continue;
            }
            let mut left = d.spec.up / 10;
            while left > 0 && !self.devs[i].serving.is_empty() {
                let d = &mut self.devs[i];
                let (to, rid, p, sent) = d.serving[0];
                let len = self.grid.piece_len(p);
                let n = left.min(len - sent);
                left -= n;
                d.serving[0].3 += n;
                d.s.served(n, self.now);
                let done = sent + n == len;
                if done {
                    d.serving.remove(0);
                }
                self.send(i, to, Msg::Data(rid, n));
                if done {
                    self.send(i, to, Msg::Done(rid));
                }
            }
            if self.devs[i].serving.is_empty() {
                self.devs[i].s.serving_idle(self.now);
            }
        }
    }

    /// Two live claims on one piece last no longer than the news takes to travel, and
    /// never exist when news travels at once. A device that claims and gets nothing does
    /// not count: the others know that and go on without it.
    fn check(&mut self) {
        let mut seen = BTreeMap::new();
        for a in 0..self.devs.len() {
            for b in a + 1..self.devs.len() {
                let (x, y) = (&self.devs[a], &self.devs[b]);
                let failing =
                    |s: &Scheduler, d: usize| s.peers.get(&id(d)).is_some_and(|p| p.failing);
                if !x.alive
                    || !y.alive
                    || !self.links.contains(&(a, b))
                    || failing(&x.s, b)
                    || failing(&y.s, a)
                {
                    continue;
                }
                let own = |d: &Dev| -> BTreeSet<u32> {
                    d.s.own_claims()
                        .filter(|c| !c.endgame)
                        .map(|c| c.piece)
                        .collect()
                };
                for &p in own(x).intersection(&own(y)) {
                    let since = *self.double.get(&(p, a, b)).unwrap_or(&self.now);
                    assert!(
                        self.now - since < self.delay + STEP && !self.delay.is_zero(),
                        "piece {p} is claimed by {a} and {b} for {:?}",
                        self.now - since
                    );
                    seen.insert((p, a, b), since);
                }
            }
        }
        self.double = seen;
    }

    fn finished(&self) -> bool {
        self.devs
            .iter()
            .all(|d| !d.spec.target || !d.alive || d.s.is_complete())
    }

    /// Run until all targets are complete; the time it took.
    fn run(&mut self, limit: u64) -> Duration {
        while !self.finished() {
            self.step();
            assert!(
                self.now < Duration::from_secs(limit),
                "not finished: {:?}",
                self.devs
                    .iter()
                    .map(|d| (d.s.have().count(), d.s.own.len(), d.s.requests.len()))
                    .collect::<Vec<_>>()
            );
        }
        self.now
    }

    fn web_bytes(&self) -> u64 {
        self.devs.iter().map(|d| d.web_bytes).sum()
    }
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        3 => Just(Event::None),
        2 => Just(Event::Leave),
        1 => Just(Event::Refused),
        1 => Just(Event::WebStalls),
        1 => Just(Event::Mute),
    ]
}

fn any_spec() -> impl Strategy<Value = Spec> {
    (
        0..3u8,
        1..100u64,
        1..200u64,
        any::<bool>(),
        event(),
        0..400u64,
    )
        .prop_map(|(lane, web, up, target, event, at)| Spec {
            lane,
            web: web * PIECE / 10,
            up: up * PIECE / 10,
            target,
            event,
            at: STEP * u32::try_from(at).expect("small"),
        })
}

/// `PROPTEST_CASES` for a longer run.
fn config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok());
    ProptestConfig {
        cases: cases.unwrap_or(200),
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// Whatever happens to the others: while one device can fetch, every target gets
    /// every piece, and claims never stay double (checked in every step).
    #[test]
    fn always_finishes_while_one_device_can(
        mut specs in proptest::collection::vec(any_spec(), 2..6),
        able in any::<prop::sample::Index>(),
        pieces in 1..60u32,
        delay in prop_oneof![Just(0u32), 1..8u32],
    ) {
        specs[0].target = true;
        specs[0].event = match specs[0].event {
            Event::Leave => Event::None,
            e => e,
        };
        let able = able.index(specs.len());
        specs[able].event = Event::None;
        let mut sim = Sim::new(pieces, STEP * delay, &specs);
        sim.run(3600);
        for d in sim.devs.iter().filter(|d| d.alive && d.spec.target) {
            prop_assert!(d.s.have().is_full());
        }
    }

    /// Nothing goes wrong: every piece is fetched, and hardly any of them twice.
    #[test]
    fn little_is_fetched_twice(
        mut specs in proptest::collection::vec(any_spec(), 2..6),
        pieces in 20..60u32,
    ) {
        for s in &mut specs {
            s.event = Event::None;
            s.up = 100 * PIECE;
        }
        specs[0].target = true;
        let mut sim = Sim::new(pieces, STEP, &specs);
        sim.run(3600);
        let fetched: BTreeSet<u32> = sim.devs.iter().flat_map(|d| d.fetched.iter().copied()).collect();
        prop_assert_eq!(fetched.len(), pieces as usize);
        let extra = sim.web_bytes() as f64 / sim.grid.size() as f64;
        // At the end up to four pieces per lane may be copies.
        prop_assert!(extra <= 1.0 + 12.0 / f64::from(pieces), "{extra}");
    }
}

#[test]
fn different_lanes_add_up_and_the_faster_one_does_more() {
    let alone = Sim::new(100, STEP, &[spec(0, 10 * PIECE, true)]).run(100);
    let mut sim = Sim::new(
        100,
        STEP,
        &[spec(0, 10 * PIECE, true), spec(1, 5 * PIECE, false)],
    );
    let both = sim.run(100);
    let gain = alone.as_secs_f64() / both.as_secs_f64();
    assert!(gain > 1.35, "gain {gain}");
    let (a, b) = (sim.devs[0].fetched.len(), sim.devs[1].fetched.len());
    assert!(a > b && b > 20, "{a} and {b}");
}

#[test]
fn one_lane_has_one_fetcher() {
    let mut sim = Sim::new(
        60,
        STEP,
        &[
            spec(0, 10 * PIECE, false),
            spec(0, 10 * PIECE, true),
            spec(0, 10 * PIECE, false),
        ],
    );
    sim.run(100);
    let bytes: Vec<u64> = sim.devs.iter().map(|d| d.web_bytes).collect();
    assert_eq!(bytes, [0, sim.grid.size(), 0]);
}

#[test]
fn the_lane_is_taken_over_when_its_fetcher_stalls() {
    let mut specs = [spec(0, 10 * PIECE, true), spec(0, 10 * PIECE, false)];
    specs[0].event = Event::WebStalls;
    specs[0].at = Duration::from_secs(2);
    let mut sim = Sim::new(60, STEP, &specs);
    let took = sim.run(120);
    assert!(sim.devs[1].fetched.len() > 30);
    assert!(took < Duration::from_secs(40), "{took:?}");
}

#[test]
fn a_share_is_handed_over_at_once() {
    let mut specs = [spec(0, 5 * PIECE, true), spec(1, 5 * PIECE, false)];
    specs[1].event = Event::Leave;
    specs[1].at = Duration::from_secs(5);
    let mut sim = Sim::new(100, STEP, &specs);
    let took = sim.run(100);
    // About 25 pieces came from the other one; the rest alone, without a pause.
    assert!(took < Duration::from_secs(17), "{took:?}");
}

#[test]
fn a_device_in_the_middle_passes_pieces_on() {
    // 0 can fetch but does not reach the target 2; 1 reaches both but is refused.
    let mut specs = [
        spec(0, 10 * PIECE, false),
        spec(1, 10 * PIECE, false),
        spec(2, 10 * PIECE, true),
    ];
    specs[1].event = Event::Refused;
    specs[2].event = Event::Refused;
    let links = [(0, 1), (1, 0), (1, 2), (2, 1)].into();
    let mut sim = Sim::with_links(40, STEP, &specs, links);
    let took = sim.run(100);
    assert!(took < Duration::from_secs(12), "{took:?}");
    assert_eq!(sim.devs[0].fetched.len(), 40);
}

#[test]
fn a_slow_upload_does_not_hold_up_the_end() {
    // The helper fetches ten times as fast as it can deliver.
    let mut specs = [spec(0, 5 * PIECE, true), spec(1, 10 * PIECE, false)];
    specs[1].up = PIECE;
    let alone = Sim::new(100, STEP, &specs[..1]).run(100);
    let mut sim = Sim::new(100, STEP, &specs);
    let both = sim.run(100);
    assert!(both <= alone, "{both:?}, alone {alone:?}");
    let extra = sim.web_bytes() - sim.grid.size();
    assert!(extra <= 4 * PIECE, "{} extra", extra / PIECE);
}

#[test]
fn a_much_slower_device_does_not_slow_down_the_fast_one() {
    let specs = [spec(0, 50 * PIECE, true), spec(1, PIECE / 4, false)];
    let alone = Sim::new(100, STEP, &specs[..1]).run(100);
    let both = Sim::new(100, STEP, &specs).run(100);
    assert!(both <= alone + STEP * 3, "{both:?}, alone {alone:?}");
}

fn alone(target: bool, part: Participation, n: u32) -> Scheduler {
    let grid = PieceGrid::new(u64::from(n) * PIECE, PIECE).expect("grid");
    let targets = [id(if target { 0 } else { 1 })];
    Scheduler::new(
        Config::default(),
        grid,
        id(0),
        &targets,
        None,
        0,
        Bitfield::new(n),
        part,
        Duration::ZERO,
    )
}

const ALL: Participation = Participation {
    web: WebState::Ready,
    serve: true,
    receive: true,
};

fn peer_status(linked: Vec<DeviceId>) -> Status {
    Status {
        swarm: SwarmId([0; 32]),
        web: WebState::Ready,
        serve: true,
        lane: None,
        speed: 0,
        capacity: 0,
        linked,
    }
}

fn started(actions: &[Action]) -> Vec<u32> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::StartWeb(c) => Some(c.piece),
            _ => None,
        })
        .collect()
}

#[test]
fn policy_is_obeyed() {
    let off = Participation {
        web: WebState::Off,
        ..ALL
    };
    let mut s = alone(true, off, 10);
    assert!(s.poll(STEP).is_empty());
    assert!(!s.is_hopeless(), "the user may allow it later");
    s.set_participation(ALL);
    assert_eq!(started(&s.poll(STEP)), [0, 1, 2, 3]);
    s.set_participation(off);
    assert_eq!(s.poll(STEP).len(), 4);
    assert_eq!(s.own_claims().count(), 0);

    // A cap leaves fewer pieces open at a time.
    let mut s = alone(true, ALL, 10);
    s.set_cap(Some(PIECE / 5));
    assert_eq!(started(&s.poll(STEP)), [0, 1]);

    // A refusal is final, also when the policy changes.
    s.web_refused();
    s.set_participation(ALL);
    assert!(started(&s.poll(STEP)).is_empty());
    assert!(s.is_hopeless());
}

#[test]
fn helpers_fetch_only_for_someone() {
    let mut s = alone(false, ALL, 10);
    assert!(s.poll(STEP).is_empty());
    s.on_status(id(1), peer_status(vec![id(0)]), STEP);
    // Not at full speed before it knows how fast it delivers.
    assert_eq!(started(&s.poll(STEP)).len(), 2);
}

#[test]
fn the_rarest_piece_is_asked_for_first() {
    let part = Participation {
        web: WebState::Off,
        ..ALL
    };
    let mut s = alone(true, part, 8);
    for i in 1..4 {
        s.on_status(id(i), peer_status(vec![id(0)]), STEP);
        for p in 0..8 {
            if p != 5 || i == 2 {
                s.on_have(id(i), p, false, STEP);
            }
        }
    }
    let first = s.poll(STEP)[0];
    assert!(
        matches!(first, Action::Request { peer, piece: 5, .. } if peer == id(2)),
        "{first:?}"
    );
}

#[test]
fn of_two_claims_the_same_one_gives_way_on_both_sides() {
    let claim = |piece, round| Claim {
        piece,
        round,
        endgame: false,
        done: 0,
    };
    let (lower, higher) = (id(0), id(1));
    assert!(lower < higher);
    let mut s = alone(true, ALL, 4);
    s.on_status(higher, peer_status(vec![id(0)]), STEP);
    s.poll(STEP);
    s.on_claim(higher, claim(2, 1), STEP);
    assert!(
        s.own_claims().any(|c| c.piece == 2),
        "the smaller id keeps it"
    );
    s.on_claim(higher, claim(2, 2), STEP);
    assert!(s.own_claims().all(|c| c.piece != 2), "a later round wins");
}

#[test]
fn a_claim_without_progress_expires() {
    let mut s = alone(true, ALL, 4);
    s.on_status(id(1), peer_status(vec![id(0)]), Duration::ZERO);
    for piece in 0..4 {
        let c = Claim {
            piece,
            round: 1,
            endgame: false,
            done: 0,
        };
        s.on_claim(id(1), c, Duration::ZERO);
    }
    let ttl = Config::default().claim_ttl;
    assert!(started(&s.poll(ttl - STEP)).is_empty());
    let mut now = started(&s.poll(ttl));
    now.sort_unstable();
    assert_eq!(now, [0, 1, 2, 3]);
    assert!(s.own_claims().all(|c| c.round == 2));
}
