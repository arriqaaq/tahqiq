use crate::Geometry;
use crate::op::{File, Ino, Op};
use crate::run::{Kind, Run};
use random::Choices;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenConfig {
    pub len: usize,
    pub names: Vec<String>,
    pub depth: usize,
    pub max_offset: u64,
    pub max_write: u64,
    pub writeback_failures: bool,
}
impl GenConfig {
    #[must_use]
    pub fn small(len: usize, geometry: Geometry) -> GenConfig {
        GenConfig {
            len,
            names: vec!["a".into(), "b".into()],
            depth: 2,
            max_offset: 2 * geometry.page(),
            max_write: geometry.page() + 1,
            writeback_failures: true,
        }
    }
}
pub fn ops(choices: &mut Choices, config: &GenConfig, geometry: Geometry) -> Vec<Op> {
    let paths = all_paths(&config.names, config.depth);
    let mut run = Run::new(geometry);
    let mut out = Vec::new();
    let mut marker: u8 = 0;
    let mut attempts = 0;
    while out.len() < config.len && attempts < 20 * config.len.max(1) {
        attempts += 1;
        let op = draw(choices, config, &paths, &run, &mut marker);
        if let Some(op) = op
            && run.step(&op).is_ok()
        {
            out.push(op);
        }
    }
    out
}
fn all_paths(names: &[String], depth: usize) -> Vec<String> {
    let mut level: Vec<String> = names.to_vec();
    let mut all = level.clone();
    for _ in 1..depth {
        level = level.iter().flat_map(|p| names.iter().map(move |n| format!("{p}/{n}"))).collect();
        all.extend(level.iter().cloned());
    }
    all
}
fn pick_file(choices: &mut Choices, run: &Run) -> Option<File> {
    let named: Vec<String> = run
        .tree
        .entries
        .iter()
        .filter(|(_, n)| n.kind == Kind::File)
        .map(|(p, _)| p.clone())
        .collect();
    let inodes: Vec<Ino> = (0..run.inodes.len())
        .filter(|i| run.inodes[*i].kind == Kind::File)
        .map(|i| Ino(i as u64))
        .collect();
    if !named.is_empty() && !choices.chance(0.15) {
        Some(File::Path(choices.pick(&named).clone()))
    } else if !inodes.is_empty() {
        Some(File::Ino(*choices.pick(&inodes)))
    } else {
        None
    }
}
fn pick_dir(choices: &mut Choices, run: &Run) -> File {
    let mut dirs: Vec<String> = run
        .tree
        .entries
        .iter()
        .filter(|(_, n)| n.kind == Kind::Dir)
        .map(|(p, _)| p.clone())
        .collect();
    dirs.push(String::new());
    File::Path(choices.pick(&dirs).clone())
}
fn draw(
    choices: &mut Choices,
    config: &GenConfig,
    paths: &[String],
    run: &Run,
    marker: &mut u8,
) -> Option<Op> {
    let fail_weight = if config.writeback_failures { 2 } else { 0 };
    let weights = [6, 3, 10, 3, 3, 2, 4, 3, 2, 4, 2, fail_weight, 2];
    let path = |c: &mut Choices| c.pick(paths).clone();
    Some(match choices.weighted(&weights) {
        0 => Op::Create { path: path(choices) },
        1 => Op::Mkdir { path: path(choices) },
        2 => {
            let file = pick_file(choices, run)?;
            let offset = choices.range(0, config.max_offset);
            let len = choices.range(1, config.max_write.max(1));
            *marker = if *marker == u8::MAX { 1 } else { *marker + 1 };
            let data = vec![*marker; usize::try_from(len).unwrap_or(1)];
            Op::Write { file, offset, data }
        }
        3 => {
            let file = pick_file(choices, run)?;
            Op::Truncate { file, size: choices.range(0, config.max_offset + config.max_write) }
        }
        4 => Op::Fsync { file: pick_file(choices, run)?, dentry: None },
        5 => Op::Fdatasync { file: pick_file(choices, run)?, dentry: None },
        6 => Op::Fsyncdir { dir: pick_dir(choices, run) },
        7 => Op::Unlink { path: path(choices) },
        8 => Op::Rmdir { path: path(choices) },
        9 => Op::Rename { from: path(choices), to: path(choices) },
        10 => Op::Link { from: path(choices), to: path(choices) },
        12 => Op::Close { file: pick_file(choices, run)? },
        _ => {
            let file = pick_file(choices, run)?;
            let pages = (config.max_offset + config.max_write).div_ceil(run.geometry.page());
            Op::WritebackFail { file, page: choices.range(0, pages.max(1) - 1) }
        }
    })
}
