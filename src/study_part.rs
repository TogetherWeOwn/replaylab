use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::BTreeSet, fmt, str::FromStr};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct StudyPart {
    number: u16,
    total: u16,
}

impl StudyPart {
    pub(crate) fn select(self, ticks: impl IntoIterator<Item = u32>) -> Result<BTreeSet<u32>> {
        let distinct: BTreeSet<_> = ticks.into_iter().collect();
        ensure!(
            distinct.len() >= usize::from(self.number),
            "Study part {self} selects no ticks among {} distinct candidate ticks",
            distinct.len()
        );
        Ok(distinct
            .into_iter()
            .skip(usize::from(self.number - 1))
            .step_by(usize::from(self.total))
            .collect())
    }
}

impl fmt::Display for StudyPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.number, self.total)
    }
}

impl FromStr for StudyPart {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        const EXPECTED: &str =
            "Expected N/M with 1 <= N <= M, 2 <= M <= 65535, no signs or leading zeros";
        let (number, total) = value.split_once('/').context(EXPECTED)?;
        let part = Self {
            number: number.parse().context(EXPECTED)?,
            total: total.parse().context(EXPECTED)?,
        };
        ensure!(
            part.total >= 2 && (1..=part.total).contains(&part.number) && value == part.to_string(),
            EXPECTED
        );
        Ok(part)
    }
}

impl Serialize for StudyPart {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for StudyPart {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_parts_round_trip_as_strings() {
        for value in ["1/2", "2/2", "12/100", "65535/65535"] {
            let part = value.parse::<StudyPart>().unwrap();
            assert_eq!(json!(part), json!(value));
            assert_eq!(
                serde_json::from_value::<StudyPart>(json!(value)).unwrap(),
                part
            );
        }
    }

    #[test]
    fn parsing_and_serde_reject_invalid_parts() {
        for value in [
            "",
            "1",
            "/2",
            "1/",
            "1/2/3",
            "0/2",
            "1/0",
            "1/1",
            "3/2",
            "65536/65535",
            "1/65536",
            "01/2",
            "1/02",
            "+1/2",
            "1/+2",
            "-1/2",
            "1/-2",
            " 1/2",
            "1/ 2",
            "1/2\n",
        ] {
            assert!(value.parse::<StudyPart>().is_err(), "{value:?}");
            assert!(
                serde_json::from_value::<StudyPart>(json!(value)).is_err(),
                "{value:?}"
            );
        }
        for value in [
            json!(1),
            json!([1, 2]),
            json!({"number": 1, "total": 2}),
            json!(null),
        ] {
            assert!(serde_json::from_value::<StudyPart>(value).is_err());
        }
    }

    #[test]
    fn all_views_at_the_second_and_fifth_distinct_ticks_stay_together() {
        let views = [
            (90, 'a'),
            (8, 'b'),
            (0, 'c'),
            (8, 'd'),
            (30, 'e'),
            (10, 'f'),
            (90, 'g'),
        ];
        let part = "2/3".parse::<StudyPart>().unwrap();
        let selected = part.select(views.iter().map(|v| v.0)).unwrap();
        let kept: Vec<_> = views
            .into_iter()
            .filter(|v| selected.contains(&v.0))
            .collect();
        assert_eq!(kept, [(90, 'a'), (8, 'b'), (8, 'd'), (90, 'g')]);
    }

    #[test]
    fn uneven_parts_cover_each_tick_exactly_once() {
        let ticks = [90, 2, 0, 3, 5, 90, 11, 42, u32::MAX, 0];
        let mut union = BTreeSet::new();
        for (value, expected) in [
            ("1/3", &[0, 5, 90][..]),
            ("2/3", &[2, 11, u32::MAX]),
            ("3/3", &[3, 42]),
        ] {
            let selected = value.parse::<StudyPart>().unwrap().select(ticks).unwrap();
            assert!(
                selected.iter().eq(expected),
                "{value} selected {selected:?}"
            );
            assert!(union.is_disjoint(&selected));
            union.extend(selected);
        }
        assert_eq!(union, BTreeSet::from(ticks));
    }

    #[test]
    fn only_a_part_with_no_matching_tick_fails() {
        let first = "1/65535".parse::<StudyPart>().unwrap();
        assert!(first.select([]).is_err());
        assert_eq!(first.select([5, 5]).unwrap(), BTreeSet::from([5]));
        let second = "2/65535".parse::<StudyPart>().unwrap();
        let error = second.select([5, 5]).unwrap_err();
        assert!(error.to_string().contains("2/65535"));
    }
}
