//! Order candidate launches before the camera search budget is spent.
use std::collections::{BTreeMap, VecDeque};

const TROOPER: u32 = 494_398_941;

pub(super) fn mix<T>(rows: Vec<T>, subclass: impl Fn(&T) -> u32) -> Vec<T> {
    let count = rows.len();
    let mut groups = BTreeMap::<_, VecDeque<_>>::new();
    for row in rows {
        let kind = subclass(&row);
        groups
            .entry((kind != TROOPER, kind))
            .or_default()
            .push_back(row);
    }
    let mut groups = groups.into_values().collect::<VecDeque<_>>();
    let mut ordered = Vec::with_capacity(count);
    while let Some(mut group) = groups.pop_front() {
        if let Some(row) = group.pop_front() {
            ordered.push(row);
        }
        if !group.is_empty() {
            groups.push_back(group);
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_batches_reach_every_family_before_repeating_the_busy_one() {
        let mut rows = (0..2048).map(|id| (7_345_281, id)).collect::<Vec<_>>();
        rows.extend([(TROOPER, 42), (23, 11), (TROOPER, 99)]);
        let result = mix(rows, |row| row.0);
        assert_eq!(
            &result[..5],
            &[
                (TROOPER, 42),
                (23, 11),
                (7_345_281, 0),
                (TROOPER, 99),
                (7_345_281, 1)
            ]
        );
        assert_eq!(result.len(), 2051);
        assert_eq!(result.last(), Some(&(7_345_281, 2047)));
    }
    #[test]
    fn an_explicit_family_keeps_the_same_time_order() {
        let rows = vec![(TROOPER, 99), (TROOPER, 11), (TROOPER, 23)];
        assert_eq!(mix(rows.clone(), |row| row.0), rows);
        assert!(mix(Vec::<u32>::new(), |n| *n).is_empty());
    }
}
