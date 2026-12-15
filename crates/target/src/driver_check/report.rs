use proc::Exit;
use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    Down,
    Up,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub index: usize,
    pub launch: usize,
    pub direction: Direction,
    pub text: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub rule: &'static str,
    pub detail: String,
    pub frames: Vec<usize>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub name: &'static str,
    pub pid: u32,
    pub stderr: PathBuf,
    pub exit: Option<Exit>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    Ran(String),
    Cut(String),
    Skipped(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    pub outcome: StepOutcome,
    pub violations: Vec<usize>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub driver: PathBuf,
    pub engine: String,
    pub seed: u64,
    pub launches: Vec<Launch>,
    pub steps: Vec<Step>,
    pub violations: Vec<Violation>,
    pub warnings: Vec<String>,
    pub frames: Vec<Frame>,
}
impl Report {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.violations.is_empty() && !self.incomplete()
    }
    #[must_use]
    pub fn incomplete(&self) -> bool {
        self.steps.iter().any(|s| matches!(s.outcome, StepOutcome::Cut(_)))
    }
    #[must_use]
    pub fn rules(&self) -> Vec<&'static str> {
        let rules: BTreeSet<&'static str> = self.violations.iter().map(|v| v.rule).collect();
        rules.into_iter().collect()
    }
    #[must_use]
    pub fn step(&self, name: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.name == name)
    }
}
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "driver-check {} (engine {}, seed {})",
            self.driver.display(),
            self.engine,
            self.seed
        )?;
        writeln!(f)?;
        let width = self.steps.iter().map(|s| s.name.len()).max().unwrap_or(0);
        for s in &self.steps {
            let (mark, text) = match &s.outcome {
                StepOutcome::Ran(t) if s.violations.is_empty() => ("ok", t),
                StepOutcome::Ran(t) => ("FAIL", t),
                StepOutcome::Cut(t) => ("CUT", t),
                StepOutcome::Skipped(t) => ("skip", t),
            };
            write!(f, "  {:width$}  {mark:4}  {text}", s.name)?;
            if !s.violations.is_empty() {
                let rules: BTreeSet<&str> = s
                    .violations
                    .iter()
                    .filter_map(|&i| self.violations.get(i))
                    .map(|v| v.rule)
                    .collect();
                write!(f, " [{}]", rules.into_iter().collect::<Vec<_>>().join(", "))?;
            }
            writeln!(f)?;
        }
        if !self.violations.is_empty() {
            writeln!(f)?;
            writeln!(f, "violations ({}):", self.violations.len())?;
            for v in &self.violations {
                writeln!(f, "  {}: {}", v.rule, v.detail)?;
                for &i in &v.frames {
                    if let Some(frame) = self.frames.get(i) {
                        let launch = self.launches.get(frame.launch).map_or("?", |l| l.name);
                        let arrow = match frame.direction {
                            Direction::Down => "->",
                            Direction::Up => "<-",
                        };
                        writeln!(f, "      #{i} {launch} {arrow} {}", frame.text)?;
                    }
                }
            }
        }
        if !self.warnings.is_empty() {
            writeln!(f)?;
            writeln!(f, "warnings ({}):", self.warnings.len())?;
            for w in &self.warnings {
                writeln!(f, "  - {w}")?;
            }
        }
        writeln!(f)?;
        writeln!(f, "launches:")?;
        for (i, l) in self.launches.iter().enumerate() {
            let exit = l.exit.as_ref().map_or_else(|| "running".to_string(), ToString::to_string);
            writeln!(f, "  {i} {} pid {}: {exit}", l.name, l.pid)?;
        }
        writeln!(f)?;
        if self.passed() {
            write!(f, "PASS")
        } else if self.violations.is_empty() {
            write!(f, "FAIL: incomplete, a step was cut short")
        } else {
            write!(
                f,
                "FAIL: {} violation{} of {}",
                self.violations.len(),
                if self.violations.len() == 1 { "" } else { "s" },
                self.rules().join(", ")
            )
        }
    }
}
