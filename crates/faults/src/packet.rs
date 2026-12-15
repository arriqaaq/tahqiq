use net::{Netem, Probability};
use random::Choices;
use serde::{Deserialize, Serialize};
use std::time::Duration;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    Slow,
    Flaky,
    Lossy,
    Reorder,
    Duplicate,
}
impl Profile {
    pub const ALL: [Profile; 5] =
        [Profile::Slow, Profile::Flaky, Profile::Lossy, Profile::Reorder, Profile::Duplicate];
    #[must_use]
    pub fn spec(self, seed: u64) -> Netem {
        let ms = Duration::from_millis;
        let p = |x: f64| Probability::from_f64(x).unwrap_or(Probability::NEVER);
        let base = Netem::delay(Duration::ZERO, seed);
        match self {
            Profile::Slow => Netem { delay: ms(50), jitter: ms(10), ..base },
            Profile::Flaky => Netem { delay: ms(5), jitter: ms(5), loss: p(0.05), ..base },
            Profile::Lossy => Netem { loss: p(0.2), ..base },
            Profile::Reorder => Netem { delay: ms(20), reorder: p(0.25), ..base },
            Profile::Duplicate => Netem { delay: ms(1), duplicate: p(0.1), ..base },
        }
    }
    #[must_use]
    pub fn draw(rng: &mut Choices) -> (Profile, Netem) {
        let profile = *rng.pick(&Profile::ALL);
        let seed = rng.range(0, u64::MAX);
        (profile, profile.spec(seed))
    }
}
