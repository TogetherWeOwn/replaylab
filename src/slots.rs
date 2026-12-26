use crate::{graphs::Graph, resource};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
struct Entry<'a> {
    bucket: usize,
    path: &'a str,
}

impl<'a> Entry<'a> {
    fn new(path: &'a str) -> Self {
        let mut h = resource::id(path);
        h = (h ^ (h >> 33)).wrapping_mul(0xff51afd7ed558ccd);
        h = (h ^ (h >> 33)).wrapping_mul(0xc4ceb9fe1a85ec53);
        Self {
            bucket: (h ^ (h >> 33)) as usize,
            path,
        }
    }

    fn insert(self, table: &mut [Option<Self>]) {
        let home = self.bucket & (table.len() - 1);
        if let Some(previous) = table[home].replace(self) {
            let slot = (home + 1..table.len())
                .chain(0..home)
                .find(|&i| table[i].is_none())
                .unwrap();
            table[slot] = Some(previous);
        }
    }
}

// AG2 serializes the occupied buckets in order. Resizing replays the
// previous table backwards, and a collision moves its former occupant.
fn order<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut table = vec![None::<Entry<'a>>; 32];
    for (i, path) in names.into_iter().enumerate() {
        if i == table.len() * 3 / 4 {
            let mut larger = vec![None; table.len() * 2];
            for previous in table.into_iter().rev().flatten() {
                previous.insert(&mut larger);
            }
            table = larger;
        }
        Entry::new(path).insert(&mut table);
    }
    table.into_iter().flatten().map(|e| e.path).collect()
}

pub(crate) fn resources<'a>(
    graphs: &'a BTreeMap<String, Graph>,
    root: &'a str,
) -> Option<Vec<&'a str>> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::from([root]);
    let mut todo = graphs.get(root)?.resources.iter().rev().collect::<Vec<_>>();
    while let Some(path) = todo.pop() {
        if path == root {
            return None;
        }
        if !seen.insert(path.as_str()) {
            continue;
        }
        names.push(path.as_str());
        if path.ends_with(".vnmgraph") {
            todo.extend(graphs.get(path)?.resources.iter().rev());
        } else if !path.ends_with(".vnmclip") {
            return None;
        }
    }
    Some(order(names))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_across_collisions_and_growth() {
        let keys = (0..26)
            .map(|i| format!("synthetic/clip{i}.vnmclip"))
            .collect::<Vec<_>>();
        let select = |count| {
            order(keys[..count].iter().map(String::as_str))
                .into_iter()
                .map(|s| keys.iter().position(|k| k == s).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(select(7), [4, 1, 3, 2, 6, 5, 0]);
        assert_eq!(
            select(26),
            [
                0, 9, 4, 21, 17, 1, 13, 11, 3, 19, 14, 10, 18, 23, 8, 22, 12, 15, 25, 20, 2, 7, 6,
                16, 24, 5
            ]
        );
    }
    #[test]
    fn nested_graphs_take_slots_once_in_depth_first_order() {
        fn graph(paths: &[&str]) -> Graph {
            Graph {
                variation: String::new(),
                skeleton: String::new(),
                root: 0,
                controls: vec![],
                resources: paths.iter().map(|s| s.to_string()).collect(),
                nodes: vec![],
            }
        }
        let mut gs = BTreeMap::from([
            (
                "root.vnmgraph".into(),
                graph(&["a.vnmgraph", "c.vnmclip", "a.vnmgraph"]),
            ),
            ("a.vnmgraph".into(), graph(&["b.vnmclip", "b.vnmclip"])),
        ]);
        assert_eq!(
            resources(&gs, "root.vnmgraph").unwrap(),
            order(["a.vnmgraph", "b.vnmclip", "c.vnmclip"])
        );
        gs.remove("a.vnmgraph");
        assert!(resources(&gs, "root.vnmgraph").is_none());
    }
}
