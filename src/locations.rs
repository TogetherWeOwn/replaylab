//! Cross-check stationary map objectives in independently recorded matches.
//! No position or camera side is used to split detector classes.
use crate::*;
use anyhow::Context;
use std::collections::{BTreeMap as Map, BTreeSet as Set};

#[derive(clap::Args)]
pub struct Locations {
    /// Fresh local JSON file for the current map and client.
    pub out: PathBuf,
    /// Three or more independent --npcs index directories.
    #[arg(required=true,num_args=3..)]
    pub indices: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Site {
    role: String,
    // Float bits compare exactly, avoiding an arbitrary tolerance or a side heuristic.
    xyz: [u32; 3],
}
impl Site {
    fn new(role: &str, position: [f32; 3]) -> Result<Self> {
        ensure!(
            position.iter().all(|v| v.is_finite()),
            "Invalid map coordinate"
        );
        Ok(Self {
            role: role.to_owned(),
            xyz: position.map(|v| if v == 0. { 0 } else { v.to_bits() }),
        })
    }
}
#[derive(Serialize, Deserialize)]
struct Entry {
    role: String,
    position: [f32; 3],
    team: u8,
    observations: usize,
    matches: usize,
}
#[derive(Serialize, Deserialize)]
struct Lookup {
    game: install::Source,
    definition_sha256: String,
    recordings: Map<u32, String>,
    held_out_observations: usize,
    locations: Vec<Entry>,
}
type Observations = Map<Site, (u8, usize)>;

fn evidence(idx: &replay::Index) -> Result<Observations> {
    let mut groups = Observations::new();
    let mut entities = Map::new();
    for frame in &idx.frames {
        for actor in &frame.actors {
            let Some(unit) = actor.unit.as_ref() else {
                continue;
            };
            if !unit.in_stream || actor.hp.unwrap_or(0) <= 0 {
                continue;
            }
            let Some(source) = unit.class.as_deref() else {
                continue;
            };
            let Some((kind, _)) = source.rsplit_once('_') else {
                continue;
            };
            if !matches!(
                kind,
                "guardian" | "walker" | "base_guardian" | "base_sentry" | "shrine" | "patron"
            ) {
                continue;
            }
            let team = actor.team.context("Missing objective side")?;
            ensure!(
                npc::source_matches(source, Some(u32::from(team))),
                "Objective definition and team disagree"
            );
            let site = Site::new(kind, actor.pos)?;
            let previous = entities.insert((actor.entity, actor.serial), site.clone());
            ensure!(
                previous.is_none_or(|v| v == site),
                "Moving objective detected. Recheck this map."
            );
            let point = groups.entry(site).or_insert((team, 0));
            ensure!(point.0 == team, "Two teams at the same objective");
            point.1 += 1;
        }
    }
    Ok(groups)
}

fn verify(known: &Observations, observed: &Observations) -> Result<usize> {
    let mut verified = 0;
    for (site, (team, n)) in observed {
        let expected = known
            .get(site)
            .context("Unknown objective position. Review map version")?;
        ensure!(
            expected.0 == *team,
            "Objective side contradicts map position"
        );
        verified += n;
    }
    Ok(verified)
}
fn calibrate(samples: &[Observations]) -> Result<(Vec<Entry>, usize)> {
    ensure!(
        samples.len() >= 3 && samples.iter().all(|v| !v.is_empty()),
        "Need at least three independent objective samples"
    );
    let mut total = 0;
    for (i, sample) in samples.iter().enumerate() {
        let mut other = Observations::new();
        for (j, m) in samples.iter().enumerate().filter(|(j, _)| *j != i) {
            for (s, (t, _)) in m {
                let stored = other.entry(s.clone()).or_insert((*t, 0));
                ensure!(stored.0 == *t, "Conflicting teams in recording {j}");
                stored.1 += 1;
            }
        }
        ensure!(
            other.len() == sample.len() && other.values().all(|(_, n)| *n == samples.len() - 1),
            "Incomplete or changed objective map"
        );
        total += verify(&other, sample)?;
    }
    let entries = samples[0]
        .iter()
        .map(|(s, (team, _))| Entry {
            role: s.role.clone(),
            position: s.xyz.map(f32::from_bits),
            team: *team,
            observations: samples.iter().map(|m| m[s].1).sum(),
            matches: samples.len(),
        })
        .collect();
    Ok((entries, total))
}
pub fn run(home: &Path, a: Locations) -> Result<()> {
    ensure!(!a.out.exists(), "Use a fresh output file");
    let catalog = npc::Catalog::current(home)?;
    let mut recordings = Map::new();
    let mut hashes = Set::new();
    let mut samples = vec![];
    for path in &a.indices {
        let idx: replay::Index = read(&path.join("index.json"))?;
        catalog.verify(&idx, &path.join("npcs.json"))?;
        ensure!(
            hashes.insert(idx.demo.clone())
                && recordings.insert(idx.match_id, idx.demo.clone()).is_none(),
            "Repeated recording"
        );
        samples.push(evidence(&idx)?);
    }
    let (locations, held_out_observations) = calibrate(&samples)?;
    ensure!(
        install::identity()?.1 == catalog.source,
        "Client changed during check"
    );
    let count = locations.len();
    let lookup = Lookup {
        game: catalog.source,
        definition_sha256: catalog.digest,
        recordings,
        locations,
        held_out_observations,
    };
    let parent = a
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(tmp.as_file(), &lookup)?;
    tmp.persist_noclobber(&a.out)?;
    println!(
        "Verified {count} stationary sites in {} matches. {held_out_observations} held-out observations. No detector classes inferred from position.",
        samples.len()
    );
    Ok(())
}
pub fn check(path: &Path, registry: &npc::Catalog, idx: &replay::Index) -> Result<String> {
    let hash = install::sha(path)?;
    let v: Lookup = read(path)?;
    ensure!(
        hash == install::sha(path)?
            && v.game == registry.source
            && v.definition_sha256 == registry.digest
            && v.recordings.len() >= 3,
        "Changed or incompatible objective map"
    );
    if let Some(recorded) = v.recordings.get(&idx.match_id) {
        ensure!(recorded == &idx.demo, "Recording changed")
    }
    let mut sites = Observations::new();
    let mut count = 0usize;
    for e in v.locations {
        ensure!(
            e.matches == v.recordings.len()
                && e.observations >= e.matches
                && matches!(e.team, 2 | 3),
            "Insufficient location evidence"
        );
        ensure!(
            sites
                .insert(Site::new(&e.role, e.position)?, (e.team, e.observations))
                .is_none(),
            "Duplicate location"
        );
        count = count
            .checked_add(e.observations)
            .context("Invalid location count")?;
    }
    ensure!(
        !sites.is_empty() && count == v.held_out_observations,
        "Incomplete locations"
    );
    let verified = verify(&sites, &evidence(idx)?)?;
    println!(
        "Checked {verified} fixed objective observations against {} reference sites",
        sites.len()
    );
    Ok(hash)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_both_missing_and_mislabeled_sites() -> Result<()> {
        let s = Site::new("walker", [1.5, 2., 3.])?;
        let t = Site::new("walker", [1.5, -2., 3.])?;
        let v = Map::from([(s.clone(), (2, 3)), (t, (3, 6))]);
        let a = [v.clone(), v.clone(), v.clone()];
        let (locations, verified) = calibrate(&a)?;
        assert_eq!((locations.len(), verified), (2, 27));
        let mut bad = a.clone();
        bad[0].remove(&s);
        assert!(calibrate(&bad).is_err());
        let mut bad = a;
        bad[1].insert(s, (3, 1));
        assert!(calibrate(&bad).is_err());
        assert!(Site::new("guardian", [0., -0., f32::NAN]).is_err());
        Ok(())
    }
}
