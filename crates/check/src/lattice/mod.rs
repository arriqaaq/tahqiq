use crate::graph::class::class as make;
use crate::graph::{WitnessKind, WitnessSpec};
use history::certificate::{CycleBase, CycleClass, DirectKind, OrderKind, OrderRequirements};
use std::collections::BTreeSet;
use types::Model;
pub mod store_order;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Anomaly {
    Cycle(CycleClass),
    Direct(Direct),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direct {
    G1a,
    G1b,
    Internal,
    FutureRead,
    DuplicateElements,
    IncompatibleOrder,
    DirtyUpdate,
    LostUpdate,
}
impl Anomaly {
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Anomaly::Cycle(c) => c.name(),
            Anomaly::Direct(d) => match d {
                Direct::G1a => "G1a",
                Direct::G1b => "G1b",
                Direct::Internal => "internal",
                Direct::FutureRead => "future-read",
                Direct::DuplicateElements => "duplicate-elements",
                Direct::IncompatibleOrder => "incompatible-order",
                Direct::DirtyUpdate => "dirty-update",
                Direct::LostUpdate => "lost-update",
            }
            .to_string(),
        }
    }
}
#[must_use]
pub fn direct(kind: DirectKind) -> Option<Direct> {
    match kind {
        DirectKind::G1a => Some(Direct::G1a),
        DirectKind::G1b => Some(Direct::G1b),
        DirectKind::Internal => Some(Direct::Internal),
        DirectKind::LostUpdate => Some(Direct::LostUpdate),
        DirectKind::DirtyUpdate => Some(Direct::DirtyUpdate),
        DirectKind::Garbage => None,
    }
}
fn implied_cycle(d: Direct) -> Option<CycleClass> {
    match d {
        Direct::FutureRead => Some(make(CycleBase::G1c, false, OrderKind::None)),
        Direct::LostUpdate => Some(make(CycleBase::G2, true, OrderKind::None)),
        _ => None,
    }
}
#[must_use]
pub fn implies(a: Anomaly, b: Anomaly) -> bool {
    match (a, b) {
        (Anomaly::Cycle(x), Anomaly::Cycle(y)) => crate::graph::implies(x, y),
        (Anomaly::Direct(x), Anomaly::Direct(y)) => {
            x == y
                || matches!((x, y), (Direct::IncompatibleOrder | Direct::DirtyUpdate, Direct::G1a))
        }
        (Anomaly::Direct(x), Anomaly::Cycle(y)) => {
            implied_cycle(x).is_some_and(|c| crate::graph::implies(c, y))
        }
        (Anomaly::Cycle(_), Anomaly::Direct(_)) => false,
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detect {
    Complete,
    Partial(&'static str),
    Undetectable(&'static str),
    Elsewhere(&'static str),
}
#[derive(Debug, Clone, Copy)]
pub struct Forbid {
    pub anomaly: Anomaly,
    pub source: &'static str,
    pub elle: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub to: Model,
    pub source: &'static str,
    pub elle: bool,
    pub in_types: bool,
}
#[derive(Debug, Clone)]
pub struct Row {
    pub model: Model,
    pub also_known_as: &'static [&'static str],
    pub definition: &'static str,
    pub source: &'static str,
    pub detect: Detect,
    pub forbids: Vec<Forbid>,
    pub implies: Vec<Edge>,
    pub witness: Option<WitnessSpec>,
}
fn cyc(base: CycleBase, item: bool, order: OrderKind) -> Anomaly {
    Anomaly::Cycle(make(base, item, order))
}
fn forbid(anomaly: Anomaly, source: &'static str) -> Forbid {
    Forbid { anomaly, source, elle: false }
}
fn elle_forbid(anomaly: Anomaly, source: &'static str) -> Forbid {
    Forbid { anomaly, source, elle: true }
}
fn edge(to: Model, source: &'static str) -> Edge {
    Edge { to, source, elle: false, in_types: true }
}
fn witness(kind: WitnessKind, process: bool, realtime: bool, scans: bool) -> Option<WitnessSpec> {
    Some(WitnessSpec { kind, require: OrderRequirements { process, realtime }, scans })
}
#[allow(clippy::too_many_lines)]
fn build() -> Vec<Row> {
    use CycleBase::{G0, G1c, G2, GNonadjacent, GSingle};
    use Model::*;
    use OrderKind::{None as NoOrder, Process, Realtime};
    let row = |model, also, definition, source, detect, forbids, implies, witness| Row {
        model,
        also_known_as: also,
        definition,
        source,
        detect,
        forbids,
        implies,
        witness,
    };
    let session_note = "session guarantees are about one session's reads and writes in order; no analyzer reports them";
    vec![
        row(
            ReadUncommitted,
            &["PL-1"],
            "no G0: no cycle of write-write edges",
            "Adya thesis §3.2.2 (G0), Fig. 3-6 (PL-1 proscribes G0)",
            Detect::Complete,
            vec![
                forbid(cyc(G0, false, NoOrder), "Adya thesis §3.2.2"),
                elle_forbid(
                    Anomaly::Direct(Direct::DuplicateElements),
                    "Elle `consistency_model.clj:440` (a version order must be total; a list that repeats an element is not a prefix of one)",
                ),
            ],
            vec![],
            witness(WitnessKind::Dependency { reads_from_earlier: false }, false, false, false),
        ),
        row(
            ReadCommitted,
            &["PL-2"],
            "no G1: no aborted read (G1a), no intermediate read (G1b), no cycle of dependency edges (G1c)",
            "Adya thesis §3.2.2 (G1a, G1b, G1c), Fig. 3-6; Adya's PL-2, not Biswas and Enea's RC (OOPSLA 2019 §2.2 fn. 4)",
            Detect::Complete,
            vec![
                forbid(Anomaly::Direct(Direct::G1a), "Adya thesis §3.2.2"),
                forbid(Anomaly::Direct(Direct::G1b), "Adya thesis §3.2.2"),
                forbid(cyc(G1c, false, NoOrder), "Adya thesis §3.2.2"),
            ],
            vec![edge(ReadUncommitted, "Adya thesis Fig. 3-6 (PL-2 above PL-1)")],
            witness(WitnessKind::Dependency { reads_from_earlier: true }, false, false, false),
        ),
        row(
            MonotonicAtomicView,
            &["MAV"],
            "read committed, and no observed-transaction-vanishes: a transaction that read one write of another sees all its writes",
            "Bailis et al., HAT, Appendix A Defs. 26 and 27 (OTV, MAV = RC + no OTV)",
            Detect::Undetectable(
                "needs a per-writer analysis of reads across keys that no analyzer reports (OTV)",
            ),
            vec![],
            vec![edge(ReadCommitted, "Bailis et al., HAT, Def. 27")],
            None,
        ),
        row(
            CursorStability,
            &["PL-CS"],
            "read committed, and no G-cursor(x): no cycle through one object by a cursor's read and write",
            "Adya thesis §4.6; lost update is what a cursor prevents (Adya §4.6; Bailis et al., HAT, Def. 38)",
            Detect::Partial(
                "G-cursor needs the cursor operations, which the neutral form has none of; only lost update (its necessary consequence) is checked",
            ),
            vec![forbid(
                Anomaly::Direct(Direct::LostUpdate),
                "Adya thesis §4.6; Bailis et al., HAT, Def. 38",
            )],
            vec![edge(ReadCommitted, "Adya thesis Fig. 4-16 (PL-CS above PL-2)")],
            None,
        ),
        row(
            ConsistentView,
            &["PL-2+"],
            "no G1, and no G-single: no cycle with exactly one anti-dependency",
            "Adya thesis §4.1.1 (G-single, PL-2+, Theorem 2+). Not equated with PSI: see the module docs",
            Detect::Complete,
            vec![forbid(cyc(GSingle, false, NoOrder), "Adya thesis §4.1.1")],
            vec![edge(ReadCommitted, "Adya thesis Fig. 4-16 (PL-2+ above PL-2)")],
            None,
        ),
        row(
            RepeatableRead,
            &["PL-2.99"],
            "no G1, and no G2-item: no cycle with an item anti-dependency",
            "Adya thesis §3.2.4 (G2-item), Fig. 3-6",
            Detect::Complete,
            vec![forbid(cyc(G2, true, NoOrder), "Adya thesis §3.2.4")],
            vec![edge(CursorStability, "Adya thesis Fig. 4-16 (PL-2.99 above PL-CS)")],
            witness(WitnessKind::Serial, false, false, false),
        ),
        row(
            ReadAtomic,
            &["RA (Cerone et al.)"],
            "the internal axiom (reads agree with the transaction's own writes) and external visibility; checked as: no internal inconsistency, no aborted read",
            "Cerone, Bernardi and Gotsman, CONCUR 2015, Fig. 2 (Int, Ext), Def. 2",
            Detect::Partial(
                "fractured reads (Ext) need a per-writer read analysis that no analyzer reports; internal, aborted reads and future reads are checked",
            ),
            vec![
                forbid(Anomaly::Direct(Direct::Internal), "Cerone et al. 2015, Fig. 2 (Int)"),
                forbid(
                    Anomaly::Direct(Direct::G1a),
                    "Cerone et al. 2015, §2: only committed transactions are in a history",
                ),
                elle_forbid(
                    Anomaly::Direct(Direct::FutureRead),
                    "Elle `consistency_model.clj:470-478` (a future read violates EXT)",
                ),
            ],
            vec![Edge {
                to: MonotonicAtomicView,
                source: "Elle `consistency_model.clj:279-282`; the two RA and MAV definitions differ (module docs)",
                elle: true,
                in_types: true,
            }],
            None,
        ),
        row(
            PrefixConsistency,
            &["PC (Cerone et al.)"],
            "the Prefix axiom: a transaction's snapshot is a prefix of the commit order; checked as: internal and aborted reads only",
            "Cerone et al. 2015, Fig. 2 (Prefix), Prop. 3 (PC within CC within RA)",
            Detect::Partial(
                "Prefix needs a commit order (saturation, Biswas and Enea Alg. 1; AWDIT), deferred; internal and aborted reads are checked",
            ),
            vec![],
            vec![edge(
                ReadAtomic,
                "Cerone et al. 2015, Prop. 3 (through causal consistency, which the table omits)",
            )],
            None,
        ),
        row(
            SnapshotIsolation,
            &["GSI", "ANSI SI (Crooks et al. Thm 8, not re-read)", "PL-SI without start points"],
            "no cycle in ((ww | wr) ; rw?), i.e. no cycle without two adjacent anti-dependencies (a dependency cycle included); no internal inconsistency; no lost update (NoConflict)",
            "Cerone and Gotsman, J. ACM 2018, Thm 4.1 with D empty; Cerone et al. 2015, Fig. 1 and Fig. 2 (SI = Prefix + NoConflict); Zhang et al., Viper, EuroSys 2023, Thm 4",
            Detect::Complete,
            vec![
                forbid(cyc(GNonadjacent, false, NoOrder), "Cerone and Gotsman 2018, Thm 4.1"),
                forbid(Anomaly::Direct(Direct::Internal), "Cerone et al. 2015, Fig. 2 (Int)"),
                forbid(
                    Anomaly::Direct(Direct::LostUpdate),
                    "Cerone et al. 2015, Fig. 1 (SI forbids lost update), Fig. 2 (NoConflict)",
                ),
            ],
            vec![
                edge(
                    MonotonicAtomicView,
                    "Bailis et al., HAT, Fig. 2; Elle `consistency_model.clj:291-295`",
                ),
                edge(ConsistentView, "SI forbids G-single (this table)"),
                edge(PrefixConsistency, "Cerone et al. 2015, Fig. 2 (SI = PC + NoConflict)"),
            ],
            witness(WitnessKind::Snapshot, false, false, true),
        ),
        row(
            StrongSessionSnapshotIsolation,
            &["strong session SI", "PC-SI (Crooks et al. Thm 9, not re-read)"],
            "no cycle in ((ww | wr | process) ; rw?)",
            "Cerone and Gotsman 2018, Def. 2.4 (SO in the axioms), Thm 4.1; Zhang et al., Viper, §5",
            Detect::Complete,
            vec![
                forbid(
                    cyc(G1c, false, Process),
                    "Cerone and Gotsman 2018, Thm 4.1 with D = process",
                ),
                forbid(
                    cyc(GNonadjacent, false, Process),
                    "Cerone and Gotsman 2018, Thm 4.1 with D = process",
                ),
            ],
            vec![edge(SnapshotIsolation, "Cerone and Gotsman 2018, Def. 2.4")],
            witness(WitnessKind::Snapshot, true, false, true),
        ),
        row(
            StrongSnapshotIsolation,
            &["strong SI"],
            "no cycle in ((ww | wr | realtime) ; rw?)",
            "Zhang et al., Viper, EuroSys 2023, §5 (real-time edges between begin and commit nodes); Elle `consistency_model.clj:503-512`",
            Detect::Complete,
            vec![
                forbid(cyc(G1c, false, Realtime), "Viper §5"),
                forbid(cyc(GNonadjacent, false, Realtime), "Viper §5"),
            ],
            vec![edge(StrongSessionSnapshotIsolation, "real-time order contains session order")],
            witness(WitnessKind::Snapshot, true, true, true),
        ),
        row(
            Serializable,
            &["PL-3", "conflict serializable (Elle's reading)"],
            "no G1, and no G2: no cycle with an anti-dependency; no internal inconsistency",
            "Adya thesis §3.2.3 (G2), Fig. 3-6; Cerone and Gotsman 2018, Thm 3.4",
            Detect::Complete,
            vec![
                forbid(
                    cyc(G2, false, NoOrder),
                    "Adya thesis §3.2.3; Cerone and Gotsman 2018, Thm 3.4",
                ),
                forbid(
                    Anomaly::Direct(Direct::Internal),
                    "Cerone et al. 2015, Fig. 2 (TotalVis implies Int)",
                ),
            ],
            vec![
                edge(RepeatableRead, "Adya thesis Fig. 3-6"),
                edge(ConsistentView, "Adya thesis Fig. 4-16 (PL-3 above PL-2+)"),
                Edge {
                    to: SnapshotIsolation,
                    source: "Cerone et al. 2015, Prop. 3; Elle `consistency_model.clj:287-289`: true of generalised SI, false of Adya's start-point SI (module docs)",
                    elle: true,
                    in_types: false,
                },
            ],
            witness(WitnessKind::Serial, false, false, true),
        ),
        row(
            StrongSessionSerializable,
            &["session serializable (Daudjee and Salem)"],
            "no G1c-process and no G2-process: serializable with session order respected",
            "Elle `consistency_model.clj:513-516` (Daudjee, Salem, ICDE 2004); Adya thesis §4.9 for the order-edge form",
            Detect::Complete,
            vec![
                forbid(cyc(G1c, false, Process), "Elle `consistency_model.clj:513-516`; Adya §4.9"),
                forbid(cyc(G2, false, Process), "Elle `consistency_model.clj:513-516`; Adya §4.9"),
            ],
            vec![
                edge(Serializable, "Adya §4.9"),
                Edge {
                    to: StrongSessionSnapshotIsolation,
                    source: "the forbidden classes include strong session SI's (this table); Elle `:strong-session-serializable`",
                    elle: true,
                    in_types: false,
                },
            ],
            witness(WitnessKind::Serial, true, false, true),
        ),
        row(
            StrictSerializable,
            &["PL-SS", "strong serializable (Elle treats them as one)"],
            "no G1c-realtime and no G2-realtime: serializable with real-time order respected, on the real-time serialization graph",
            "Adya thesis §4.9 (RSG: G1 and G2 on the real-time serialisation graph); Herlihy and Wing, TOPLAS 1990 for the single-object case",
            Detect::Complete,
            vec![
                forbid(cyc(G1c, false, Realtime), "Adya thesis §4.9"),
                forbid(cyc(G2, false, Realtime), "Adya thesis §4.9"),
            ],
            vec![
                edge(StrongSessionSerializable, "real-time order contains session order"),
                Edge {
                    to: Linearizable,
                    source: "Elle `consistency_model.clj:296-304` (no citation there; nothing makes linearizable impossible from cycles)",
                    elle: true,
                    in_types: true,
                },
                Edge {
                    to: StrongSnapshotIsolation,
                    source: "the forbidden classes include strong SI's (this table); Elle `:strict-serializable`",
                    elle: true,
                    in_types: false,
                },
            ],
            witness(WitnessKind::Serial, true, true, true),
        ),
        row(
            Linearizable,
            &[],
            "single-object histories are linearizable (Herlihy and Wing)",
            "Herlihy and Wing, TOPLAS 1990, §2.2 and Thm 1",
            Detect::Elsewhere("the linearizability checker (C8), per key"),
            vec![],
            vec![edge(Sequential, "Bailis et al., HAT, Fig. 2")],
            None,
        ),
        row(
            Sequential,
            &[],
            "one total order consistent with each process's order",
            "Lamport 1979; Bailis et al., HAT, Fig. 2",
            Detect::Undetectable("no analyzer checks sequential consistency"),
            vec![],
            vec![edge(Causal, "Bailis et al., HAT, Fig. 2")],
            None,
        ),
        row(
            Causal,
            &["session causal consistency"],
            "session guarantees plus writes-follow-reads, as Bailis et al. define them (not Cerone et al.'s transactional CC)",
            "Bailis et al., HAT, Appendix A Defs. 28 to 37",
            Detect::Undetectable(session_note),
            vec![],
            vec![
                edge(Pram, "Bailis et al., HAT, Fig. 2"),
                edge(WritesFollowReads, "Bailis et al., HAT, Fig. 2"),
            ],
            None,
        ),
        row(
            Pram,
            &["PRAM"],
            "monotonic reads, monotonic writes and read-your-writes",
            "Bailis et al., HAT, Appendix A",
            Detect::Undetectable(session_note),
            vec![],
            vec![
                edge(ReadYourWrites, "Bailis et al., HAT, Fig. 2"),
                edge(MonotonicReads, "Bailis et al., HAT, Fig. 2"),
                edge(MonotonicWrites, "Bailis et al., HAT, Fig. 2"),
            ],
            None,
        ),
        row(
            ReadYourWrites,
            &[],
            "a session's reads see its earlier writes",
            "Bailis et al., HAT, Appendix A (the session guarantees; some definitions are terse, e.g. Def. 32)",
            Detect::Undetectable(session_note),
            vec![],
            vec![],
            None,
        ),
        row(
            MonotonicReads,
            &[],
            "a session's reads never go back to an older version",
            "Bailis et al., HAT, Appendix A",
            Detect::Undetectable(session_note),
            vec![],
            vec![],
            None,
        ),
        row(
            MonotonicWrites,
            &[],
            "a session's writes are installed in the order it made them",
            "Bailis et al., HAT, Appendix A",
            Detect::Undetectable(session_note),
            vec![],
            vec![],
            None,
        ),
        row(
            WritesFollowReads,
            &[],
            "a write is ordered after the versions its session read",
            "Bailis et al., HAT, Appendix A",
            Detect::Undetectable(session_note),
            vec![],
            vec![],
            None,
        ),
    ]
}
#[must_use]
pub fn rows() -> &'static [Row] {
    static ROWS: std::sync::OnceLock<Vec<Row>> = std::sync::OnceLock::new();
    ROWS.get_or_init(|| {
        let mut r = build();
        r.sort_by_key(|r| Model::ALL.iter().position(|m| *m == r.model));
        r
    })
}
#[must_use]
pub fn row(model: Model) -> &'static Row {
    rows().iter().find(|r| r.model == model).expect("every model has a row")
}
fn index(m: Model) -> usize {
    Model::ALL.iter().position(|x| *x == m).expect("a model of ALL")
}
#[must_use]
pub fn model_implies(a: Model, b: Model) -> bool {
    static CLOSURE: std::sync::OnceLock<Vec<Vec<bool>>> = std::sync::OnceLock::new();
    let m = CLOSURE.get_or_init(|| {
        let n = Model::ALL.len();
        let mut r = vec![vec![false; n]; n];
        for (i, row) in rows().iter().enumerate() {
            r[i][i] = true;
            for e in &row.implies {
                r[i][index(e.to)] = true;
            }
        }
        for k in 0..n {
            let via = r[k].clone();
            for row in &mut r {
                if row[k] {
                    for (cell, &v) in row.iter_mut().zip(&via) {
                        *cell |= v;
                    }
                }
            }
        }
        r
    });
    m[index(a)][index(b)]
}
#[must_use]
pub fn forbidden(model: Model) -> BTreeSet<Anomaly> {
    Model::ALL
        .iter()
        .filter(|m| model_implies(model, **m))
        .flat_map(|m| row(*m).forbids.iter().map(|f| f.anomaly))
        .collect()
}
#[must_use]
pub fn forbidden_cycles(model: Model) -> BTreeSet<CycleClass> {
    forbidden(model)
        .into_iter()
        .filter_map(|a| match a {
            Anomaly::Cycle(c) => Some(c),
            Anomaly::Direct(_) => None,
        })
        .collect()
}
#[must_use]
pub fn violates(a: Anomaly, model: Model) -> bool {
    forbidden(model).iter().any(|f| implies(a, *f))
}
#[must_use]
pub fn violated(reported: &[Anomaly]) -> BTreeSet<Model> {
    Model::ALL.iter().copied().filter(|m| reported.iter().any(|a| violates(*a, *m))).collect()
}
#[must_use]
pub fn weakest(models: &BTreeSet<Model>) -> BTreeSet<Model> {
    models
        .iter()
        .copied()
        .filter(|m| !models.iter().any(|n| n != m && model_implies(*m, *n)))
        .collect()
}
#[must_use]
pub fn boundary(reported: &[Anomaly]) -> (BTreeSet<Model>, BTreeSet<Model>) {
    let all = violated(reported);
    let not = weakest(&all);
    let also: BTreeSet<Model> = all.difference(&not).copied().collect();
    (not, also)
}
pub const CLAUSE_ORDER: [Model; 22] = [
    Model::ReadUncommitted,
    Model::ReadCommitted,
    Model::ReadAtomic,
    Model::MonotonicAtomicView,
    Model::CursorStability,
    Model::ConsistentView,
    Model::PrefixConsistency,
    Model::RepeatableRead,
    Model::SnapshotIsolation,
    Model::StrongSessionSnapshotIsolation,
    Model::StrongSnapshotIsolation,
    Model::Serializable,
    Model::StrongSessionSerializable,
    Model::StrictSerializable,
    Model::Linearizable,
    Model::Sequential,
    Model::Causal,
    Model::Pram,
    Model::ReadYourWrites,
    Model::MonotonicReads,
    Model::MonotonicWrites,
    Model::WritesFollowReads,
];
#[must_use]
pub fn clause(weakest: &BTreeSet<Model>) -> Option<Model> {
    CLAUSE_ORDER.iter().copied().find(|m| weakest.contains(m))
}
#[must_use]
pub fn realtime(model: Model) -> bool {
    model.implies(Model::Linearizable) || row(model).witness.is_some_and(|w| w.require.realtime)
}
#[must_use]
pub fn name(model: Model) -> &'static str {
    match model {
        Model::ReadUncommitted => "read-uncommitted",
        Model::ReadCommitted => "read-committed",
        Model::MonotonicAtomicView => "monotonic-atomic-view",
        Model::CursorStability => "cursor-stability",
        Model::RepeatableRead => "repeatable-read",
        Model::SnapshotIsolation => "snapshot-isolation",
        Model::StrongSnapshotIsolation => "strong-snapshot-isolation",
        Model::Serializable => "serializable",
        Model::StrongSessionSerializable => "strong-session-serializable",
        Model::StrictSerializable => "strict-serializable",
        Model::Linearizable => "linearizable",
        Model::Sequential => "sequential",
        Model::Causal => "causal",
        Model::Pram => "pram",
        Model::ReadYourWrites => "read-your-writes",
        Model::MonotonicReads => "monotonic-reads",
        Model::MonotonicWrites => "monotonic-writes",
        Model::WritesFollowReads => "writes-follow-reads",
        Model::ConsistentView => "consistent-view",
        Model::ReadAtomic => "read-atomic",
        Model::PrefixConsistency => "prefix-consistency",
        Model::StrongSessionSnapshotIsolation => "strong-session-snapshot-isolation",
    }
}
