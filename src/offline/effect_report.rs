//! Numeric evidence from the engine's particle inventory, limited to a fixed scene.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EffectReport {
    listed: u32,
    tracked: Vec<Effect>,
    malformed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Effect {
    name: String,
    age: f32,
    asleep: bool,
    next_sleep: f32,
    active: u32,
    flags: u32,
    center: [f32; 3],
}

fn number(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

fn effect(name: &str, values: &str) -> Option<Effect> {
    let (age, values) = values.split_once(", asleep: ")?;
    let (asleep, values) = values.split_once(" next sleep ")?;
    let (next_sleep, values) = values.split_once(" numactive:")?;
    let (active, values) = values.split_once(", flags ")?;
    let (flags, values) = values.split_once(", bounds center: (")?;
    let (position, _) = values.split_once(')')?;
    let (x, yz) = position.split_once(',')?;
    let (y, z) = yz.split_once(',')?;
    Some(Effect {
        name: name.to_owned(),
        age: number(age)?,
        asleep: asleep.trim().parse().ok()?,
        next_sleep: number(next_sleep)?,
        active: active.trim().parse().ok()?,
        flags: flags.trim().parse().ok()?,
        center: [number(x)?, number(y)?, number(z)?],
    })
}

impl EffectReport {
    pub fn record(&mut self, text: &str) {
        for line in text.lines() {
            let Some((path, values)) = line.trim().split_once(".vpcf: age:") else {
                continue;
            };
            self.listed = self.listed.saturating_add(1);
            let name = path.rsplit('/').next().unwrap_or_default();
            if !matches!(
                name,
                "neutral_small_projectile"
                    | "neutral_small_projectile_tracer_head_shape"
                    | "neutral_small_projectile_trail_erode"
                    | "neutral_small_tracer_impact"
                    | "neutral_small_tracer_impact_ring"
                    | "shop_open_ambient_aoe"
            ) {
                continue;
            }
            if self.tracked.len() < 128
                && let Some(row) = effect(name, values)
            {
                self.tracked.push(row);
            } else {
                self.malformed = true;
            }
        }
    }

    pub fn valid(&self) -> bool {
        (1..=20000).contains(&self.listed) && !self.malformed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROW: &str = "particles/world/neutral_small_projectile.vpcf: age:  0.12, asleep: false next sleep  2.5 numactive: 1, flags 2, bounds center: (-5.25, 1,2.50) (0x1234)";

    #[test]
    fn report_retains_numeric_observations_only() {
        let mut r = EffectReport::default();
        assert!(!r.valid());
        r.record(&format!("{ROW}\nother.vpcf: age: 0.7\n"));
        assert!(r.valid());
        assert_eq!((r.listed, r.tracked.len()), (2, 1));
        assert_eq!(r.tracked[0].center, [-5.25, 1., 2.5]);
        let raw = serde_json::to_string(&r).unwrap();
        assert!(!raw.contains("0x1234") && !raw.contains("world/"));
        assert!(serde_json::from_str::<EffectReport>(&raw).unwrap().valid());
    }

    #[test]
    fn unparseable_or_excessive_samples_do_not_mean_absence() {
        for bad in ["nan", "1, 2", "inf", "unknown"] {
            let mut r = EffectReport::default();
            r.record(ROW);
            r.record(&ROW.replace("-5.25", bad));
            assert!(!r.valid());
        }
        let mut r = EffectReport::default();
        for _ in 0..129 {
            r.record(ROW);
        }
        assert!(!r.valid());
    }
}
