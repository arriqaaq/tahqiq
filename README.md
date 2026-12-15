# Tahqiq

A black-box tester for key-value stores, embedded or distributed. Tahqiq runs the store under test
in real processes, on a disk that fails and loses data on purpose, behind a network that partitions
and delays, with clocks that jump. It drives the store through a driver, records every call and
every answer, and checks the history against the contract the driver declares.

Tahqiq links none of the store's code. A target is a config file and a driver: for an embedded
store the driver *is* the store and its client in one process; for a distributed store it is a
client that reaches the store's servers through the store's own client library. Drivers run in
their own processes and speak Tahqiq's wire protocol over stdin and stdout, so they can be written
in any language. This repository ships a Rust SDK for writing them.

> **Status: 0.1, early.** The config format, the wire protocol and the command line will change.
> The disk, network and clock faults run on Linux only.

## What it does

- **Faults a store meets in production.** Process kills, at chosen moments or weighted towards
  the disk operations crash bugs hide behind. Power loss, which drops whatever the store had not
  synced, by the rules of a filesystem profile. I/O errors, a full disk, and damage to data at
  rest. Partitions, netem packet faults, paused processes, and clocks offset and skewed per node.
  Clean shutdowns, upgrades between builds, and membership changes.
- **A disk with rules.** The store's files sit on a FUSE filesystem that Tahqiq serves itself. It
  keeps what was written apart from what was synced. On a crash it builds an image a real
  filesystem could have left behind, by one of three profiles: `ext4-ordered` (ext4 with `data=ordered`), `strict` (only
  what POSIX promises), or `durable` (names and sizes durable at once, only page contents lost).
- **Contracts, clause by clause.** A driver declares what its store promises for each kind and
  scope of fault: the isolation level, what survives a kill or a power loss, which damage it
  detects. Each run is judged against what its driver declared.
- **Checkers you can check.** Every finding carries a certificate, and every pass a witness, that
  an independent validator re-derives from the raw history before the verdict is given.
- **Failures you can act on.** Every decision Tahqiq makes is drawn from seeded streams and
  recorded, so a saved run replays. `reproduce` measures how often a failure comes back, `shrink`
  reduces it to a smaller run and the smallest failing history, `causes` finds the faults it
  depends on, and `handoff` packs it for the store's developers.
- **Nothing else to install.** At run time Tahqiq calls no other program: no JVM, `iptables`,
  `tc` or `libfaketime`. The disk, the network namespaces, the clock preload, the checkers and
  the reports are crates in this repository.

## Quick start

Build everything, the reference targets included:

```sh
cargo build --release
```

Run a config against toykv, the reference embedded store: four workers, each incarnation of the
store killed at a random moment, the history checked when the run ends.

```sh
target/release/tahqiq run -c configs/toykv-acks.toml --iterations 1 --keep-passing
```

```text
run 45b329d329ab9721: Valid, expected valid: as expected; 92 ops, 9 incarnations, 9 kills, 997 ms; runs/45b329d329ab9721
1 of 1 runs as expected
```

A run that is not valid, or does not come to what its config expects, always keeps its directory
under `runs/`; `--keep-passing` keeps the others too. The directory holds the history, the
verdict and what the run needs to replay:

```sh
target/release/tahqiq report runs/<run>       # report.html and report.json in the run's directory
target/release/tahqiq check runs/<run>        # re-check the run from its history
target/release/tahqiq reproduce runs/<run>    # replay it from its recorded decisions
```

A config that plants a defect expects the run to fail, and the run is as expected only when it
does. Here toykv serves stale reads:

```sh
target/release/tahqiq run -c configs/toykv-model-stale-read.toml --iterations 1
```

```text
run 80a2d425cfa32623: Invalid model/strict-serializable/divergence, expected invalid: as expected; 492 ops, 8 incarnations, 8 kills, 2280 ms; runs/80a2d425cfa32623
1 of 1 runs as expected
```

## Configs

A config names the target and how to launch it, the workload, the disk, the faults and the
schedule, and what the run should come to:

```toml
expect = "valid"

[target]
name = "toykv"
topology = "embedded"
[target.client]
driver = "toykv"
sessions_per_driver = 5
ready_timeout = "10s"
[target.engine]
sync = "always"
isolation = { pick = ["snapshot", "serializable"] }
checkpoint_every = 0

[workload]
name = "acks"

[faults]
packages = ["kill"]
[faults.kill]
min = "300ms"
max = "1s"
recovery = 0.1
after_ack = 0.05

[schedule]
workers = 4
incarnations = 6
drive = "5s"
```

`[target.engine]` holds the store's own options, sent to the driver when it opens the store. An
option written as `{ pick = [...] }` or `{ range = [lo, hi] }` is drawn afresh for each run. A driver named by a bare file name is looked for beside
the `tahqiq` binary, then in `TAHQIQ_DRIVER_DIR`; any other path is relative to the config.

`configs/` holds the configs Tahqiq is run with:

| Configs | What they test |
|---|---|
| `toykv-*.toml` | toykv, the reference embedded store, under each fault package and workload |
| `toyrepl-*.toml` | toyrepl, the reference replicated store, as a cluster under kills, partitions, packet faults, pauses, clock faults and membership changes |
| `varaq-*.toml` | [Varaq](https://github.com/arriqaaq/varaq), an embedded transactional store, under kills, power loss and I/O errors. The driver they name is not in this repository. |
| `measure/` | a planted defect under a swarm, measuring how many runs a campaign takes to find it, with and without `--guide` |

A config with `buggify.<defect> = 1.0` plants that defect in toykv or toyrepl and expects
`invalid`: it is a control, showing that a checker or fault fires on the bug it is meant to find.
`tahqiq matrix` runs every one of them and writes a table of what each came to.

## Workloads

| Workload | What it does |
|---|---|
| `register` | Reads, writes, conditional writes and deletes of a few keys, each key holding one value. |
| `list-append` | Transactions of reads and appends over a few active keys, each key holding a list. |
| `bank` | Transfers between accounts spread over sub-accounts, withdrawals, and snapshots of every balance. |
| `ranges` | Point and range reads and changes, in transactions, over a closed universe of keys under one prefix. |
| `acks` | Two-step commits: a writer publishes, then awaits its acknowledgement now, later or never, while readers read what it published. |
| `probes` | Scripted interleavings of two transactions on fresh keys, each judged by a predicate that holds however the steps interleaved. |
| `internal` | Within one transaction: reads after its own writes, deletes and range deletes, savepoints rolled back and released. |
| `model` | One worker's transactions of every operation the driver declares, each answer checked at once against an ordered map. |
| `timestamps` | The register workload, each transaction also taking a timestamp from the store. |

## Writing a driver

The `driver` crate is the Rust SDK. A driver implements three traits, `Backend` (declare what the
store supports, open it), `Store` (make sessions; verify, maintain, shut down) and `Session` (one
method per operation), and calls `driver::serve` from `main`. The SDK does the rest:

- plain threads, no async; each session owns an OS thread, so its open transaction may borrow the
  store or be `!Send`;
- a panic anywhere aborts the driver, so a bug shows as the driver dying, never as a call left
  unanswered;
- operations the driver did not declare are refused before the store is called, and a reply is
  never stronger than what the driver declared;
- `buggify!` fires planted defects at the rates a config sets, from the run's seed.

`refs/toykv` is a complete driver, and `refs/toyrepl` a client driver for a cluster. A driver in another language speaks
the protocol in the `wire` crate. `tahqiq driver-check` checks a driver against it and names
every rule broken, with the frames that show it.

## Commands

| Command | What it does |
|---|---|
| `run` | Run a config: a campaign of runs, each checked. |
| `check` | Re-check a saved run from its history. |
| `reproduce` | Replay a saved run from its recorded decisions, until its failure has a rate or a fixed number of times. |
| `shrink` | Reduce a saved run's failure: crash images first, then the history to the smallest sub-history that fails the same way. |
| `causes` | Find what a failure depends on, by removing and moving each fault. |
| `enumerate` | Open every crash image worth opening at each sync of a short fault-free run. |
| `inspect` | Open a crash image with a target's driver and verify it. |
| `regress` | Run every saved regression case, or save a run's failure as one. |
| `handoff` | Write a failure as one directory for the store's developers: the shrunk run, its faults in order, crash images, the target's version and a minimal certificate. |
| `report` | Write a run's `report.html` (one file, inline SVG, no script) and `report.json`. |
| `export` | Write a run's history out for other tools. |
| `matrix` | Run every config that plants a defect and write the table of what each came to. |
| `selftest` | Check the checkers against reference databases, a brute-force judge and imported histories (the imported histories are not published). |
| `driver-check` | Check a driver against the wire protocol. |

## Platforms

- **Linux:** everything. The disk needs FUSE and unprivileged user namespaces; the network faults
  run in network namespaces.
- **macOS:** builds, and runs configs with no `[disk]`, network or clock faults.

The minimum supported Rust version is 1.98.

## How it is built

Tahqiq is developed against evidence that it is right. Every checker, property and fault has a
control: a defect planted in toykv or toyrepl that must make it fire. The checkers are checked
against reference databases whose histories have known verdicts, a brute-force judge on small
histories, and histories from Elle, Knossos and Porcupine. Every certificate and witness goes
through an independent validator. The disk model's `ext4-ordered` profile is compared with real
ext4, every crash state of a recorded block log. Unit and property tests run on fixed seeds, loom
models check the harness's own concurrency under every interleaving, and process tests drive the
reference targets on Linux.

Most of that work is not in this repository. The tests, the models, the imported histories and
the internal tools are redacted; what is published is the code, the reference targets with their
planted defects, and the configs that run them. Code can now be regenerated from a description
in days; the evidence that it is right cannot, so the code is open source and the evidence stays
closed. [unchanged.dev/about](https://unchanged.dev/about/#published) explains that choice.

## License

Apache-2.0. See [LICENSE](LICENSE).
