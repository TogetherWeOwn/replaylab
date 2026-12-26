//! Inventory of visible but unsupported families. These masks intentionally
//! contribute zero training labels. Preserve their counts for future review.
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize)]
struct Coverage {
    pub instances: u64,
    pub images: u64,
    pub split_instances: BTreeMap<String, u64>,
    pub groups: usize,
    #[serde(skip)]
    seen: BTreeSet<String>,
}
#[derive(Default)]
pub struct Inventory(BTreeMap<String, Coverage>);
impl Inventory {
    pub fn add(&mut self, group: &str, split: &str, items: &BTreeMap<u16, String>) -> Result<()> {
        let mut frame = BTreeSet::new();
        for kind in items.values() {
            ensure!(
                matches!(
                    kind.as_str(),
                    "orb" | "lane" | "neutral" | "boss" | "summon"
                ),
                "Unknown mask family"
            );
            let a = self.0.entry(kind.clone()).or_default();
            a.instances += 1;
            *a.split_instances.entry(split.to_owned()).or_default() += 1;
            if frame.insert(kind) {
                a.images += 1;
                a.seen.insert(group.to_owned());
                a.groups = a.seen.len();
            }
        }
        Ok(())
    }
    pub fn report(&self) -> serde_json::Value {
        let mut out = serde_json::Map::new();
        for k in ["orb", "lane", "neutral", "boss", "summon", "deadhead"] {
            let stats = self.0.get(k);
            out.insert(k.to_owned(),serde_json::json!({"mask_evidence":stats,"labeled_instances":0,"status":"outside_hero_scope"}));
        }
        serde_json::Value::Object(out)
    }
}
