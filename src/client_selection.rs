use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

fn overlaps(a: [u32; 4], b: [u32; 4]) -> bool {
    let area = |[l, t, r, bottom]: [u32; 4]| u64::from(r - l + 4) * u64::from(bottom - t + 4);
    let common = |i: usize| u64::from((a[i + 2].min(b[i + 2]) + 4).saturating_sub(a[i].max(b[i])));
    100 * common(0) * common(1) >= area(a).min(area(b))
}

pub(super) struct Candidate<'a> {
    pub(super) index: usize,
    pub(super) tick: u32,
    pub(super) class: &'a str,
    pub(super) hero: [u32; 2],
    pub(super) zone: usize,
    pub(super) rear_risk: bool,
    pub(super) missing: bool,
    pub(super) overlap: bool,
    pub(super) clipped: bool,
    pub(super) weak_rays: bool,
    pub(super) smallest: u32,
}

impl<'a> Candidate<'a> {
    pub(super) fn new(c: &super::Candidate<'a>, positions: &super::Positions) -> Self {
        let v = c.view;
        let missing = v.bystanders.as_deref().unwrap_or_default().iter().any(|b| {
            b.class_in_scope && b.clear > 0 && !c.others.iter().any(|(id, _)| *id == b.actor)
        });
        let mut actors = [&c.hero, &c.unit]
            .into_iter()
            .chain(c.others.iter().map(|(_, s)| s));
        let mut smallest = u32::MAX;
        let mut clipped = false;
        let mut overlap = false;
        while let Some(actor) = actors.next() {
            smallest = smallest.min(actor.samples);
            clipped |= actor.edges.contains(&true);
            overlap |= actors
                .clone()
                .any(|other| overlaps(actor.front, other.front));
        }
        Self {
            index: c.index,
            tick: v.camera.tick,
            class: &v.class,
            hero: v.hero,
            zone: v.zone,
            rear_risk: positions.risk(v.camera.tick, v.camera.pose),
            missing,
            overlap,
            clipped,
            weak_rays: v.rays[0].min(v.rays[1]) < 35,
            smallest,
        }
    }
}

pub(super) fn choose(
    candidates: &[Candidate<'_>],
    per_zone: u8,
    min_gap: u32,
    limit: u8,
) -> Vec<usize> {
    let mut ticks = BTreeSet::new();
    let mut classes = BTreeMap::<&str, u8>::new();
    let mut heroes = BTreeMap::<[u32; 2], u8>::new();
    let mut zones = [0u8; 13];
    let mut selected = Vec::with_capacity(usize::from(limit));
    for _ in 0..limit {
        let Some(next) = candidates
            .iter()
            .filter(|c| zones[c.zone] < per_zone && super::separated(c.tick, &ticks, min_gap))
            .min_by_key(|c| {
                (
                    c.rear_risk,
                    classes.get(c.class).copied().unwrap_or_default(),
                    c.missing,
                    c.overlap,
                    c.clipped,
                    c.weak_rays,
                    heroes.get(&c.hero).copied().unwrap_or_default(),
                    zones[c.zone],
                    Reverse(c.smallest),
                    c.index,
                )
            })
        else {
            break;
        };
        ticks.insert(next.tick);
        *classes.entry(next.class).or_default() += 1;
        *heroes.entry(next.hero).or_default() += 1;
        zones[next.zone] += 1;
        selected.push(next.index);
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(index: usize) -> Candidate<'static> {
        Candidate {
            index,
            tick: 1920 + index as u32 * 128,
            class: "a",
            hero: [7, 1],
            zone: 0,
            rear_risk: false,
            missing: false,
            overlap: false,
            clipped: false,
            weak_rays: false,
            smallest: 1,
        }
    }

    #[test]
    fn balances_classes_before_missing_samples_and_keeps_rear_risks_for_last() {
        let mut views = [1, 2, 3, 4].map(pose);
        views[1].class = "b";
        views[1].rear_risk = true;
        views[2].class = "c";
        views[2].missing = true;
        views[3].smallest = 20;
        assert_eq!(choose(&views, 4, 128, 2), [4, 3]);
        assert_eq!(choose(&views, 4, 128, 4), [4, 3, 1, 2]);
    }

    #[test]
    fn uses_visibility_estimates_only_for_ordering() {
        let mut views = [1, 2, 3, 4, 5].map(pose);
        views[0].missing = true;
        views[1].overlap = true;
        views[2].clipped = true;
        views[3].weak_rays = true;
        views[3].smallest = u32::MAX;
        assert_eq!(choose(&views, 5, 128, 5), [5, 4, 3, 2, 1]);
    }

    #[test]
    fn prefers_a_new_hero_serial_then_a_new_zone_and_breaks_ties_by_study_index() {
        let mut views = [9, 2, 1, 4, 3].map(pose);
        views[0].smallest = 10;
        views[1].hero[1] = 2;
        views[2].zone = 12;
        views[3].smallest = 5;
        views[4].smallest = 5;
        assert_eq!(choose(&views, 4, 128, 5), [9, 2, 1, 3, 4]);
        views.reverse();
        assert_eq!(choose(&views, 4, 128, 5), [9, 2, 1, 3, 4]);
    }

    #[test]
    fn enforces_zone_capacity_and_global_spacing_in_both_directions() {
        let mut views = [1, 2, 3, 4, 5].map(pose);
        views[1].zone = 1;
        views[1].tick = views[0].tick - 127;
        views[2].zone = 2;
        views[2].tick = views[0].tick + 127;
        views[3].zone = 12;
        views[3].tick = views[0].tick - 128;
        assert_eq!(choose(&views, 1, 128, 5), [1, 4]);
    }
}
