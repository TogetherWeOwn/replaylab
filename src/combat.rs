//! Offline damage evidence. A missing message is never a negative label.
use super::{play::Rules, uint};
use crate::{install, npc, read};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use source2_demo::{prelude::*, proto::CCitadelUserMessageDamage as Damage};
use std::collections::BTreeMap;
use std::{fs::File, io::BufReader, path::Path};

#[derive(Deserialize)]
struct Receipt {
    match_id: u32,
    client: u32,
    sha256: String,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq)]
struct Handle {
    id: u32,
    serial: u32,
}
impl From<&Entity> for Handle {
    fn from(x: &Entity) -> Self {
        Self {
            id: x.index(),
            serial: x.serial(),
        }
    }
}

#[derive(Serialize)]
struct Hit {
    tick: u32,
    net: u32,
    hero: Handle,
    unit: Handle,
    class: String,
    team: u8,
    hero_attacks: bool,
    kind: Option<i32>,
    lost: i32,
    bullet: bool,
}
#[derive(Default)]
struct Combat {
    catalog: Option<npc::Catalog>,
    hits: Vec<Hit>,
    unresolved: u64,
    unclassified: u64,
    unknown: BTreeMap<String, u64>,
    samples: BTreeMap<String, u32>,
    fields: BTreeMap<String, BTreeMap<String, u32>>,
}
fn bullet(kind: Option<i32>, lost: i32) -> bool {
    kind == Some(1) && lost > 0
}

impl Observer for Combat {
    fn interests(&self) -> Interests {
        Interests::CITADEL_USER_MESSAGE | Interests::ENTITY_STATE
    }
    fn on_citadel_user_message(
        &mut self,
        c: &Context,
        k: CitadelUserMessageIds,
        bytes: &[u8],
    ) -> ObserverResult {
        if !matches!(k, CitadelUserMessageIds::KEUserMsgDamage) {
            return Ok(());
        }
        let m = Damage::decode(bytes)?;
        let lost = m.health_lost.unwrap_or_default();
        if lost <= 0 || m.is_secondary_stat == Some(true) {
            return Ok(());
        }
        let find = |n: Option<i32>| c.entities().get_by_index(usize::try_from(n?).ok()?).ok();
        let (Some(a), Some(v)) = (find(m.entindex_attacker), find(m.entindex_victim)) else {
            self.unresolved += 1;
            return Ok(());
        };
        if a.left_stream()
            || v.left_stream()
            || !m
                .server_tick
                .and_then(|t| u32::try_from(t).ok())
                .is_some_and(|t| t.abs_diff(c.net_tick()) <= 1)
        {
            self.unresolved += 1;
            return Ok(());
        }
        let pawn = |x: &Entity| x.class().name() == "CCitadelPlayerPawn";
        let (hero, x, hero_attacks) = match (pawn(a), pawn(v)) {
            (true, false) => (a, v, true),
            (false, true) => (v, a, false),
            _ => return Ok(()),
        };
        let name = x.class().name();
        if !name.starts_with("CNPC_") && name != "CCitadel_Destroyable_Building" {
            return Ok(());
        }
        let team = |e: &Entity| match e.get_property("m_iTeamNum") {
            Ok(FieldValue::Unsigned8(t)) => Some(*t),
            _ => None,
        };
        let Some(side @ (2 | 3)) = team(hero) else {
            return Ok(());
        };
        if team(x) == Some(side) {
            return Ok(());
        }
        let model = match x.get_property("CBodyComponent.m_skeletonInstance.m_modelState.m_hModel")
        {
            Ok(FieldValue::Unsigned64(m)) => Some(*m),
            _ => None,
        };
        let u = self.catalog.as_ref().context("missing catalog")?.observed(
            uint(x, "m_nSubclassID"),
            model,
            team(x),
            name,
            true,
        );
        let Some(key) = u.class else {
            self.unclassified += 1;
            *self
                .unknown
                .entry(format!("{} {:?} {:?}", name, u.definition, u.reason))
                .or_default() += 1;
            return Ok(());
        };
        for ent in [hero, x] {
            let key = ent.class().name();
            let count = self.samples.entry(key.to_owned()).or_default();
            if *count >= 64 {
                continue;
            }
            *count += 1;
            let fields = self.fields.entry(key.to_owned()).or_default();
            for f in ent.fields() {
                if f.value.is_some()
                    && [
                        "anim",
                        "sequence",
                        "pose",
                        "bone",
                        "cycle",
                        "rotation",
                        "angeye",
                        "ragdoll",
                        "skeletoninstance.m_modelstate.m_hmodel",
                    ]
                    .iter()
                    .any(|q| f.name.to_ascii_lowercase().contains(q))
                {
                    *fields.entry(f.name).or_default() += 1;
                }
            }
        }
        self.hits.push(Hit {
            tick: c.tick(),
            net: c.net_tick(),
            hero: hero.into(),
            unit: x.into(),
            class: npc::visual(&key).into(),
            team: team(x).unwrap_or_default(),
            hero_attacks,
            kind: m.citadel_type,
            lost,
            bullet: hero_attacks && bullet(m.citadel_type, lost),
        });
        Ok(())
    }
}

pub(crate) fn run(home: &Path, mid: u32, out: &Path) -> Result<()> {
    ensure!(!out.exists(), "Choose a new report");
    let dir = home.join("library").join(mid.to_string());
    let receipt: Receipt = read(&dir.join("verified.json"))?;
    let file = dir.join(format!("{mid}.dem"));
    let catalog = npc::Catalog::current(home)?;
    ensure!(
        mid == receipt.match_id
            && receipt.client == catalog.source.client
            && install::sha(&file)? == receipt.sha256,
        "Recording or build changed"
    );
    let mut p = Parser::from_reader(BufReader::new(File::open(&file)?))?;
    let rules = p.register_observer::<Rules>();
    let data = p.register_observer::<Combat>();
    data.borrow_mut().catalog = Some(catalog);
    p.run_to_end()?;
    let window = rules.borrow().finish(mid)?;
    ensure!(
        p.context().game_build() == receipt.client && install::sha(&file)? == receipt.sha256,
        "Client mismatch or changed input"
    );
    let mut data = data.borrow_mut();
    data.hits.retain(|h| window.contains(h.tick));
    let cat = data.catalog.as_ref().context("Missing unit catalog")?;
    let report = serde_json::json!({"match_id":mid,"client":receipt.client,"demo":receipt.sha256,"units":cat.digest,"play":window,"unresolved":data.unresolved,"unclassified":data.unclassified,"fields":data.fields,"samples":data.samples,"unknown":data.unknown,"hits":data.hits,"note":"Research only. Positive hero and NPC health loss events. A missing event cannot establish immunity."});
    let mut tmp = tempfile::NamedTempFile::new_in(out.parent().context("Missing parent")?)?;
    serde_json::to_writer(&mut tmp, &report)?;
    tmp.persist_noclobber(out)?;
    println!(
        "{mid}: {} interactions, {} bullet hits",
        data.hits.len(),
        data.hits.iter().filter(|h| h.bullet).count()
    );
    Ok(())
}
#[test]
fn health_loss_and_bullet_category_are_both_required() {
    assert!(bullet(Some(1), 1));
    for (kind, hp) in [
        (None, 2),
        (Some(1), 0),
        (Some(1), -2),
        (Some(2), 30),
        (Some(3), 4),
    ] {
        assert!(!bullet(kind, hp))
    }
}
