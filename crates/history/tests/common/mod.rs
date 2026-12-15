#![allow(dead_code)]
#![allow(clippy::unwrap_used)]
use history::{
    BinaryId, Bytes, CommitInfo, Completion, DecisionValue, Entry, Event, FaultKind, FaultOp,
    FaultStep, Key, KeyBound, KeyRange, KillCause, Mop, Observed, Outcome, Payload, StreamName,
    VersionRef,
};
use random::{Choices, Decision, Stream};
use std::collections::BTreeMap;
use types::{
    FaultKey, FsOpKind, FsProfile, Incarnation, NodeId, Phase, ProcessId, Scope, TxnId, WorkerId,
};
pub(crate) fn history(seed: u64, n: u64, workers: u32, nodes: u32) -> Vec<Entry> {
    let mut c = Choices::live(Stream::root(seed).fork("test-history"));
    let mut process: Vec<ProcessId> = (0..workers).map(|w| ProcessId(u64::from(w))).collect();
    let mut running: BTreeMap<u32, u64> = BTreeMap::new();
    let mut abandoned: Vec<u64> = Vec::new();
    let mut fault_open: Option<u64> = None;
    let mut incarnation: Vec<u32> = vec![0; nodes as usize];
    let mut txn = 0u64;
    let mut out = Vec::with_capacity(usize::try_from(n).unwrap());
    let mut time = 0u64;
    for index in 0..n {
        time += c.range(0, 2000);
        let roll = c.choose(100);
        let event = if index == 0 {
            Event::Phase { phase: Phase::Setup }
        } else if roll < 45 {
            let idle: Vec<u32> = (0..workers).filter(|w| !running.contains_key(w)).collect();
            if idle.is_empty() {
                complete(&mut c, &mut running, &mut process, &mut abandoned, &mut txn, workers)
            } else {
                let w = *c.pick(&idle);
                running.insert(w, index);
                Event::Invoke {
                    worker: WorkerId(w),
                    process: process[w as usize],
                    node: Some(NodeId(u32::try_from(c.choose(u64::from(nodes))).unwrap())),
                    intent: Bytes(vec![0xa1, 0x61, b'k', u8::try_from(c.choose(24)).unwrap()]),
                    phase: Phase::Drive,
                    scheduled_ns: c.chance(0.5).then_some(time.saturating_sub(10)),
                }
            }
        } else if roll < 88 && !running.is_empty() {
            complete(&mut c, &mut running, &mut process, &mut abandoned, &mut txn, workers)
        } else if roll < 90 && !abandoned.is_empty() {
            let i = c.choose(abandoned.len() as u64) as usize;
            Event::Late {
                invoke: abandoned.swap_remove(i),
                completion: Completion::new(Outcome::Ok),
                observed: Observed::default(),
            }
        } else if roll < 92 {
            match fault_open.take() {
                None => {
                    fault_open = Some(index);
                    fault(FaultStep::Invoke)
                }
                Some(invoke) => fault(FaultStep::Complete { invoke }),
            }
        } else {
            let node = NodeId(u32::try_from(c.choose(u64::from(nodes))).unwrap());
            let inc = Incarnation(incarnation[node.0 as usize]);
            match c.choose(16) {
                0 => {
                    incarnation[node.0 as usize] += 1;
                    Event::Launch {
                        node,
                        incarnation: Incarnation(incarnation[node.0 as usize]),
                        binary: BinaryId("toykv".into()),
                    }
                }
                1 => Event::Ready { node, incarnation: inc },
                2 => Event::Refused { node, incarnation: inc, refusal: "Corrupt".into() },
                3 => Event::Fault {
                    node,
                    incarnation: inc,
                    key: FaultKey {
                        op: FsOpKind::Fsync,
                        path: "wal/000001.log".into(),
                        class: None,
                        nth: c.choose(10),
                    },
                    action: Payload::encode(&("errno", 5)).unwrap(),
                    failed: c.chance(0.5),
                    class: [
                        None,
                        Some(types::FaultClass::IoError),
                        Some(types::FaultClass::DiskFull),
                    ][c.choose(3) as usize],
                },
                4 => Event::Kill {
                    node,
                    incarnation: inc,
                    cause: if c.chance(0.5) {
                        KillCause::Timer
                    } else {
                        KillCause::Other("test".into())
                    },
                    anchor: None,
                },
                5 => Event::Pause { node, resumed: c.chance(0.5) },
                6 => Event::Partition { grudge: Payload::null(), healed: c.chance(0.5) },
                7 => Event::Netem {
                    node,
                    spec: c.chance(0.5).then(|| Payload::encode(&("delay-ms", 20)).unwrap()),
                },
                8 => Event::Clock {
                    node,
                    offset_ns: -1_000_000,
                    rate_ppb: Some(2_000_000_000),
                    drifted: c.chance(0.5),
                },
                9 => Event::Exit {
                    node,
                    incarnation: inc,
                    by_disk: c.chance(0.2),
                    code: None,
                    signal: Some(9),
                },
                10 => Event::Restart { node, incarnation: inc, reason: "poisoned".into() },
                11 => Event::PowerLoss {
                    node,
                    incarnation: inc,
                    seed: c.bits(),
                    sector: 512,
                    fs: FsProfile::Ext4Ordered,
                    image: Payload::encode(&vec![1u32, 2, 3]).unwrap(),
                },
                12 => Event::Verify { node, incarnation: inc, outcome: Payload::null() },
                13 => Event::Note {
                    node: Some(node),
                    kind: "leader".into(),
                    detail: Payload::encode(&("term", 3)).unwrap(),
                },
                14 => Event::Decision {
                    stream: StreamName("ballast".into()),
                    value: if c.chance(0.5) {
                        DecisionValue::Draw(Decision::Choose { n: 4, value: 1 })
                    } else {
                        DecisionValue::Data(Payload::null())
                    },
                },
                _ => Event::Phase { phase: Phase::Final },
            }
        };
        out.push(Entry { index, time_ns: time, event });
    }
    out
}
fn fault(step: FaultStep) -> Event {
    Event::FaultOp {
        op: FaultOp {
            kind: FaultKind("kill".into()),
            step,
            nodes: vec![NodeId(0)],
            detail: Payload::null(),
        },
        scope: Scope::One,
    }
}
fn complete(
    c: &mut Choices,
    running: &mut BTreeMap<u32, u64>,
    process: &mut [ProcessId],
    abandoned: &mut Vec<u64>,
    txn: &mut u64,
    workers: u32,
) -> Event {
    let ws: Vec<u32> = running.keys().copied().collect();
    let w = *c.pick(&ws);
    let invoke = running.remove(&w).unwrap_or(0);
    let outcome = *c.pick(&[Outcome::Ok, Outcome::Ok, Outcome::Ok, Outcome::Fail, Outcome::Info]);
    if c.chance(0.03) {
        process[w as usize] = process[w as usize].renumbered(workers);
        abandoned.push(invoke);
        return Event::Abandon { invoke, deadline_ns: 1_000_000_000, recorded: vec![] };
    }
    if outcome == Outcome::Info {
        process[w as usize] = process[w as usize].renumbered(workers);
    }
    *txn += 1;
    let me = TxnId(*txn);
    let key = |c: &mut Choices| Key(vec![b'k', u8::try_from(c.choose(32)).unwrap()]);
    let version = |seq| VersionRef { writer: me, seq, prev: Some((TxnId(*txn - 1), 0)) };
    let mut mops = Vec::new();
    for seq in 0..u32::try_from(c.range(1, 4)).unwrap() {
        mops.push(match c.choose(8) {
            0 | 1 => Mop::Read {
                key: key(c),
                version: c.chance(0.8).then(|| version(seq)),
                elements: vec![],
            },
            2 | 3 => Mop::Write { key: key(c), version: version(seq) },
            4 => Mop::Delete { key: key(c) },
            5 => Mop::Scan {
                range: KeyRange { start: KeyBound::Included(key(c)), end: KeyBound::Unbounded },
                limit: Some(10),
                reverse: c.chance(0.5),
                rows: vec![(key(c), version(seq))],
            },
            6 => Mop::Cas {
                key: key(c),
                expected: None,
                version: version(seq),
                applied: c.chance(0.5),
            },
            _ => Mop::Stamp { value: c.bits() },
        });
    }
    let mut commit = CommitInfo::new(outcome);
    if c.chance(0.1) {
        commit.published_ns = Some(5);
        commit.acked_ns = c.chance(0.5).then_some(9);
    }
    Event::Complete {
        invoke,
        completion: Completion {
            outcome,
            value: Bytes(vec![0xf6]),
            error: (outcome != Outcome::Ok).then(|| "Conflict".into()),
        },
        observed: Observed { mops, commit },
    }
}
