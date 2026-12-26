//! Local recordings and completed public replays. No source paths or URLs in the ledger.
use crate::*;
use anyhow::Context;
use fs2::FileExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read, Write},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const COMPRESSED: u64 = 512 * MIB;
const UNPACKED: u64 = 2 * GIB;
const IMPORT_STRIDE: u32 = 640;
const API: &str = "https://api.deadlock-api.com/v1/matches";
#[derive(clap::Args)]
pub struct Fetch {
    /// Stop after this many new, compatible recordings.
    #[arg(long, default_value_t = 1)]
    pub count: u32,
    /// Resolve and verify NPC roles in every new replay index.
    #[arg(long)]
    pub npcs: bool,
    /// Upper bound on public metadata requests for this pass.
    #[arg(long, default_value_t = 12)]
    pub max_lookups: u32,
    /// Storage ceiling for the managed library. Existing personal files stay untouched.
    #[arg(long, default_value_t = 12)]
    pub budget_gib: u32,
    /// Find a released hero in recent completed match metadata.
    #[arg(long,conflicts_with_all=["ids","fill_from"])]
    pub hero: Option<u32>,
    /// Verify this dataset and target the least covered training identity.
    #[arg(long, conflicts_with = "ids")]
    pub fill_from: Option<PathBuf>,
    #[arg(long, default_value_t = 1)]
    pub image_goal: u64,
    /// When targeting coverage, ignore synthetic examples.
    #[arg(long, requires = "fill_from")]
    pub reviewed_only: bool,
    /// Recheck that every source frame in --fill-from has an original replay receipt.
    #[arg(long, requires = "fill_from")]
    pub require_clock_proof: bool,
    #[arg(long, default_value_t = 1)]
    pub group_goal: u64,
    /// Optional explicit completed match IDs, still subject to all validation.
    #[arg(long, value_delimiter = ',')]
    pub ids: Vec<u32>,
    /// Distance between index snapshots, in ticks.
    #[arg(long, default_value_t = 640)]
    pub stride: u32,
}
#[derive(Deserialize)]
struct Recent {
    match_id: u32,
    start_time: u64,
    duration_s: u64,
    match_mode: u32,
    game_mode: u32,
}
fn eligible(a: &Recent, now: u64) -> bool {
    a.match_id > 0
        && a.match_mode == 1
        && a.game_mode == 1
        && a.duration_s >= 600
        && a.start_time >= now.saturating_sub(86400)
        && a.start_time.saturating_add(a.duration_s) <= now.saturating_sub(900)
}
#[derive(Deserialize)]
struct Filtered {
    match_id: u32,
    start_time: String,
    duration_s: u64,
    match_mode: String,
    game_mode: String,
}
impl Filtered {
    fn candidate(&self, t: u64) -> bool {
        if self.game_mode != "Normal" || !matches!(self.match_mode.as_str(), "Unranked" | "Ranked")
        {
            return false;
        }
        let Ok(start) =
            chrono::NaiveDateTime::parse_from_str(&self.start_time, "%Y-%m-%d %H:%M:%S")
        else {
            return false;
        };
        let Ok(start_time) = u64::try_from(start.and_utc().timestamp()) else {
            return false;
        };
        eligible(
            &Recent {
                match_id: self.match_id,
                start_time,
                duration_s: self.duration_s,
                match_mode: 1,
                game_mode: 1,
            },
            t,
        )
    }
}
/// Select by independent training groups and then images. No validation or
/// test counts influence which heroes the collector prioritizes.
pub fn priority(
    report: &serde_json::Value,
    roster: &roster::Roster,
    images: u64,
    groups: u64,
    reviewed_only: bool,
) -> Result<Vec<u32>> {
    ensure!(images > 0 && groups > 0, "Use positive collection targets");
    let classes = report["classes"]
        .as_array()
        .context("Expected coverage report")?;
    ensure!(
        classes
            .iter()
            .filter(|v| v["class"].as_str().is_some_and(|n| n.starts_with("hero_")))
            .count()
            == roster.names.len(),
        "Use a full unpooled roster"
    );
    let mut list = vec![];
    for c in classes {
        let name = c["class"].as_str().context("Invalid class")?;
        if !name.starts_with("hero_") {
            continue;
        }
        ensure!(roster.names.contains_key(name), "Roster mismatch");
        let hero = name
            .strip_prefix("hero_")
            .context("Expected a hero identity")?
            .parse::<u32>()?;
        let train = &c["split"]["train"];
        let n = train[if reviewed_only {
            "reviewed_images"
        } else {
            "images"
        }]
        .as_u64()
        .context("Missing image count")?;
        let g = train[if reviewed_only {
            "reviewed_groups"
        } else {
            "distinct_groups"
        }]
        .as_u64()
        .context("Missing group count")?;
        if n < images || g < groups {
            list.push((g.min(groups), n.min(images), hero));
        }
    }
    list.sort_unstable();
    Ok(list.into_iter().map(|(_, _, id)| id).collect())
}
fn recent_hero(agent: &ureq::Agent, root: &Path, hero: u32, t: u64) -> Result<Vec<u32>> {
    // Round down for reuse of cached responses on the public service.
    let since = (t / 3600 * 3600).saturating_sub(21600);
    let path = format!(
        "metadata?hero_ids={hero}&include_info=true&game_mode=normal&match_mode=ranked,unranked&min_unix_timestamp={since}&min_duration_s=600&limit=64&order_by=match_id&order_direction=desc"
    );
    let rows: Vec<Filtered> = api(agent, &path, root)?.context("No hero feed")?;
    Ok(rows
        .into_iter()
        .filter(|v| v.candidate(t))
        .map(|r| r.match_id)
        .collect())
}
#[derive(Deserialize)]
struct Info {
    match_id: u32,
    cluster_id: Option<u32>,
    replay_salt: Option<u32>,
    demo_url: Option<String>,
}
fn checked(mid: u32, f: Info) -> Result<Option<String>> {
    ensure!(mid != 0 && f.match_id == mid, "Wrong match metadata");
    let Some(url) = f.demo_url else {
        return Ok(None);
    };
    let cluster = f.cluster_id.context("Missing cluster")?;
    let salt = f.replay_salt.context("Missing recording number")?;
    let suffix = format!("replay{cluster}.valve.net/1422450/{mid}_{salt}.dem.bz2");
    ensure!(
        cluster > 0
            && salt > 0
            && (url == format!("https://{suffix}") || url == format!("http://{suffix}")),
        "Unexpected replay host or path"
    );
    Ok(Some(url))
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn get(agent: &ureq::Agent, url: &str, root: &Path) -> Result<Option<ureq::Body>> {
    let r = agent
        .get(url)
        .header("Accept-Encoding", "identity")
        .call()
        .map_err(|_| anyhow::anyhow!("Replay service connection failed"))?;
    let code = r.status().as_u16();
    match code {
        200 => Ok(Some(r.into_body())),
        404 | 410 => Ok(None),
        429 | 503 | 504 => {
            let retry = r
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(600)
                .max(1);
            write(&root.join("retry.json"), &now()?.saturating_add(retry))?;
            bail!("Service busy ({code}). Resume in {retry}s or later")
        }
        _ => bail!("Unexpected response {code}. Redirects disabled"),
    }
}
fn api<T: DeserializeOwned>(agent: &ureq::Agent, path: &str, root: &Path) -> Result<Option<T>> {
    let Some(body) = get(agent, &format!("{API}/{path}"), root)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    body.into_reader()
        .take(32 * MIB + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= 32 * MIB, "Metadata too large");
    Ok(Some(serde_json::from_slice(&bytes)?))
}
fn expand(mut reader: impl Read, mut file: impl Write, limit: u64) -> Result<u64> {
    let mut magic = [0; 8];
    reader.read_exact(&mut magic)?;
    ensure!(&magic == b"PBDEMS2\0", "Missing Source 2 replay header");
    file.write_all(&magic)?;
    let count = io::copy(&mut reader.take(limit - 7), &mut file)? + 8;
    ensure!(count <= limit, "Unpacked replay too large");
    file.flush()?;
    Ok(count)
}
fn unpack(body: impl Read, dest: &Path) -> Result<u64> {
    let mut input = BufReader::with_capacity(256 * 1024, body.take(COMPRESSED + 1));
    let out = io::BufWriter::new(fs::File::create_new(dest)?);
    let prefix = input.fill_buf()?;
    let n = if prefix.starts_with(b"BZh") {
        expand(bzip2::bufread::BzDecoder::new(&mut input), out, UNPACKED)?
    } else if prefix.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let decoder = ruzstd::decoding::StreamingDecoder::new(&mut input)
            .map_err(|_| anyhow::anyhow!("Zstandard header"))?;
        expand(decoder, out, UNPACKED)?
    } else {
        bail!("Unexpected recording format")
    };
    ensure!(
        input.fill_buf()?.is_empty() && input.get_ref().limit() > 0,
        "Extra data or compressed replay too large"
    );
    Ok(n)
}
fn used(dir: &Path) -> Result<u64> {
    let mut n = 0u64;
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        let k = e.file_type()?;
        ensure!(!k.is_symlink(), "Unexpected link in library");
        n = n
            .checked_add(if k.is_dir() {
                used(&e.path())?
            } else {
                e.metadata()?.len()
            })
            .context("Storage overflow")?;
    }
    Ok(n)
}
fn library_lock(root: &Path) -> Result<fs::File> {
    fs::create_dir_all(root)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("fetch.lock"))?;
    FileExt::try_lock_exclusive(&lock).context("Replay fetch or import already running")?;
    Ok(lock)
}

fn hero_ids(idx: &replay::Index) -> BTreeSet<u32> {
    idx.frames
        .iter()
        .flat_map(|f| &f.actors)
        .filter_map(|a| a.hero)
        .filter(|v| *v != 0)
        .collect()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Local,
    Http,
    Https,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    match_id: u32,
    client: u32,
    sha256: String,
    index_sha256: String,
    npc_sha256: Option<String>,
    parser_revision: u32,
    hero_ids: BTreeSet<u32>,
    bytes: u64,
    at: u64,
    stride: u32,
    state: String,
    transport: Transport,
}

fn write_receipt(
    units: Option<&npc::Catalog>,
    dir: &Path,
    idx: &replay::Index,
    heroes: BTreeSet<u32>,
    bytes: u64,
    stride: u32,
    transport: Transport,
) -> Result<()> {
    let index = dir.join("index");
    ensure!(
        units.is_some() == idx.pickup_scan,
        "NPC verification and recording selection differ"
    );
    let npc_sha256 = if let Some(catalog) = units {
        let path = index.join("npcs.json");
        catalog.verify(idx, &path)?;
        Some(install::sha(&path)?)
    } else {
        None
    };
    write(
        &dir.join("verified.json"),
        &Receipt {
            match_id: idx.match_id,
            client: idx.client,
            sha256: idx.demo.clone(),
            index_sha256: install::sha(&index.join("index.json"))?,
            npc_sha256,
            parser_revision: PARSER_REVISION,
            hero_ids: heroes,
            bytes,
            at: now()?,
            stride,
            state: "indexed_only".into(),
            transport,
        },
    )
}

fn verify_existing(
    study: &install::Study<'_>,
    dest: &Path,
    stage: &Path,
    incoming: &replay::Index,
    bytes: u64,
) -> Result<()> {
    let mid = incoming.match_id;
    let receipt: Receipt = read(&dest.join("verified.json"))?;
    let index = dest.join("index");
    let file = index.join("index.json");
    ensure!(
        receipt.match_id == mid
            && receipt.client == incoming.client
            && receipt.sha256 == incoming.demo
            && receipt.bytes == bytes
            && receipt.parser_revision == PARSER_REVISION
            && receipt.state == "indexed_only"
            && receipt.stride >= 64
            && install::sha(&dest.join(format!("{mid}.dem")))? == receipt.sha256
            && install::sha(&file)? == receipt.index_sha256
            && install::sha(&index.join("launches.json"))?
                == install::sha(&stage.join("index/launches.json"))?,
        "Different recording or damaged evidence"
    );
    let saved: replay::Index = read(&file)?;
    ensure!(
        saved.match_id == mid
            && saved.client == incoming.client
            && saved.demo == incoming.demo
            && saved.play == incoming.play
            && !saved.frames.is_empty()
            && saved
                .frames
                .iter()
                .all(|f| f.tick.is_multiple_of(receipt.stride))
            && hero_ids(&saved) == receipt.hero_ids,
        "Different replay index"
    );
    let npcs = index.join("npcs.json");
    match receipt.npc_sha256 {
        Some(hash) if saved.pickup_scan && install::sha(&npcs)? == hash => {
            match &study.origin {
                install::Origin::Installed(_) => npc::Catalog::current(study.home)?,
                install::Origin::Prepared(_) => study.catalog()?,
            }
            .verify(&saved, &npcs)?;
        }
        None if !saved.pickup_scan && !npcs.try_exists()? => {}
        _ => bail!("Missing or changed NPC evidence"),
    }
    Ok(())
}

fn publish_import(
    study: &install::Study<'_>,
    stage: &Path,
    original: &Path,
    bytes: u64,
    budget: u64,
) -> Result<()> {
    let home = study.home;
    let idx: replay::Index = read(&stage.join("index/index.json"))?;
    let mid = idx.match_id;
    let file = stage.join("recording.dem");
    ensure!(
        mid > 0
            && idx.client == study.source.client
            && !idx.pickup_scan
            && idx.demo == install::sha(&file)?
            && idx.demo == install::sha(original)?,
        "Invalid match, different client or recording changed during import"
    );
    let root = home.join("library");
    let dest = root.join(mid.to_string());
    fs::rename(file, stage.join(format!("{mid}.dem")))?;
    write_receipt(
        None,
        stage,
        &idx,
        hero_ids(&idx),
        bytes,
        IMPORT_STRIDE,
        Transport::Local,
    )?;
    // Include all staged files in the ceiling, but charge nothing for an identical retry.
    let occupied = used(&root)?;
    if dest.try_exists()? {
        verify_existing(study, &dest, stage, &idx, bytes)
            .with_context(|| format!("Cannot reuse match {mid}. Existing files left untouched"))?;
        println!("Match {mid} already indexed. Existing files left untouched.");
        return Ok(());
    }
    ensure!(occupied <= budget, "Storage ceiling exceeded");
    fs::rename(stage, dest)?;
    println!("Indexed {mid} ({bytes} bytes). No labels produced.");
    Ok(())
}

pub fn import_replay(
    home: &Path,
    file: &Path,
    budget_gib: u32,
    prepared: Option<install::Generation>,
) -> Result<()> {
    ensure!(
        file.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dem")),
        "Choose an uncompressed .dem file"
    );
    let meta = fs::metadata(file).context("Read local recording")?;
    ensure!(
        meta.is_file() && meta.len() <= UNPACKED,
        "Expected a replay file of at most 2 GiB"
    );
    let root = home.join("library");
    let _lock = library_lock(&root)?;
    let study = install::Study::open(home, prepared)?;
    let tmp = tempfile::tempdir_in(&root)?;
    let stage = tmp.path();
    let copy = stage.join("recording.dem");
    let bytes = expand(
        fs::File::open(file)?,
        fs::File::create_new(&copy)?,
        UNPACKED,
    )?;
    ensure!(bytes == meta.len(), "Recording changed during copy");
    replay::run_with_units(
        &copy,
        &stage.join("index"),
        vec![],
        IMPORT_STRIDE,
        study.source.client,
        None,
    )?;
    study
        .check()
        .context("Client or saved files changed during import")?;
    publish_import(&study, stage, file, bytes, u64::from(budget_gib) * GIB)
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(default)]
    parser_revision: u32,
    mid: u32,
    at: u64,
    client: u32,
    state: String,
}
const PARSER_REVISION: u32 = 2;
fn keep_skip(a: &Entry, client: u32, now: u64) -> bool {
    a.client == client
        && match a.state.as_str() {
            "incompatible" => a.parser_revision == PARSER_REVISION,
            _ => now < a.at.saturating_add(3600),
        }
}
#[test]
fn retry_parser_quarantine_only_after_upgrade() {
    let mut a = Entry {
        mid: 3,
        at: 0,
        client: 42,
        parser_revision: PARSER_REVISION,
        state: "incompatible".to_owned(),
    };
    assert!(keep_skip(&a, 42, 99999));
    assert!(!keep_skip(&a, 43, 3600));
    a.parser_revision = PARSER_REVISION - 1;
    assert!(!keep_skip(&a, 42, 100));
    a.state = "unavailable".into();
    assert!(keep_skip(&a, 42, 3599));
    assert!(!keep_skip(&a, 42, 3600));
}
fn previous(dir: &Path, client: u32, t: u64) -> Result<BTreeSet<u32>> {
    let mut skip = BTreeSet::new();
    for f in fs::read_dir(dir)? {
        let f = f?;
        if f.path().extension().is_none_or(|e| e != "json") {
            continue;
        }
        let a: Entry = read(&f.path())?;
        if keep_skip(&a, client, t) {
            skip.insert(a.mid);
        }
    }
    Ok(skip)
}
fn note(dir: &Path, mid: u32, client: u32, state: &str) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(
        f.as_file_mut(),
        &Entry {
            parser_revision: PARSER_REVISION,
            mid,
            at: now()?,
            client,
            state: state.into(),
        },
    )?;
    f.persist(dir.join(format!("{mid}.json")))?;
    Ok(())
}
/// Unreviewed recording counts are deliberately separate from dataset counts.
/// A match can reduce several shortages, and only its verified index is credited.
pub(crate) struct Demand {
    pub gaps: BTreeMap<u32, usize>,
    pub excluded: BTreeSet<u32>,
    pub slots: usize,
}
#[derive(Deserialize)]
struct Participant {
    hero_id: u32,
}
#[derive(Deserialize)]
struct Lineup {
    #[serde(flatten)]
    info: Filtered,
    #[serde(default)]
    players: Vec<Participant>,
    not_scored: Option<bool>,
}
type Pool = BTreeMap<u32, BTreeSet<u32>>;
impl Demand {
    pub(crate) fn done(&self) -> bool {
        self.slots == 0 || self.gaps.values().all(|n| *n == 0)
    }
    fn score(&self, cast: &BTreeSet<u32>) -> (usize, usize) {
        let mut n = 0;
        let mut weight = 0;
        for id in cast {
            let count = self.gaps.get(id).copied().unwrap_or_default();
            if count != 0 {
                n += 1;
                weight += count;
            }
        }
        (n, weight)
    }
    fn take(&self, pool: &mut Pool) -> Option<u32> {
        if self.done() {
            return None;
        }
        let mid = pool
            .iter()
            .filter(|(k, _)| !self.excluded.contains(*k))
            .map(|(k, v)| (self.score(v), *k))
            .filter(|((n, _), _)| *n > 0)
            .max()?
            .1;
        pool.remove(&mid);
        Some(mid)
    }
    // Only consult a narrower hero feed if the general feed has no useful
    // recordings. Query each outstanding hero at most once in this pass.
    fn missing_feed(&self, queried: &BTreeSet<u32>) -> Option<u32> {
        if self.done() {
            return None;
        }
        self.gaps
            .iter()
            .filter(|(id, n)| **n > 0 && !queried.contains(*id))
            .max_by_key(|(id, n)| (**n, std::cmp::Reverse(**id)))
            .map(|(id, _)| *id)
    }
    fn credit(&mut self, cast: &BTreeSet<u32>) {
        for id in cast {
            if let Some(q) = self.gaps.get_mut(id)
                && *q > 0
            {
                *q -= 1;
                self.slots = self.slots.saturating_sub(1);
            }
        }
    }
}
fn lineups(agent: &ureq::Agent, root: &Path, t: u64) -> Result<Pool> {
    let since = (t / 3600 * 3600).saturating_sub(21600);
    let path = format!(
        "metadata?include_info=true&include_player_info=true&game_mode=normal&match_mode=ranked,unranked&min_unix_timestamp={since}&min_duration_s=600&limit=256&order_by=match_id&order_direction=desc"
    );
    let rows: Vec<Lineup> = api(agent, &path, root)?.context("No public roster feed")?;
    let mut pool = Pool::new();
    for row in rows {
        if !row.info.candidate(t) || row.not_scored == Some(true) {
            continue;
        }
        let cast = row
            .players
            .into_iter()
            .map(|p| p.hero_id)
            .filter(|id| *id > 0)
            .collect::<BTreeSet<_>>();
        if !cast.is_empty() {
            pool.insert(row.info.match_id, cast);
        }
    }
    Ok(pool)
}
#[test]
fn balance_real_recordings_and_stop_at_need() {
    let mut req = Demand {
        gaps: BTreeMap::from([(1, 1), (3, 2), (4, 1)]),
        excluded: BTreeSet::from([400]),
        slots: 4,
    };
    let mut options = Pool::from([
        (400, BTreeSet::from([1, 3, 4])),
        (300, BTreeSet::from([4])),
        (200, BTreeSet::from([1, 3])),
        (100, BTreeSet::from([3, 4])),
    ]);
    assert_eq!(req.missing_feed(&BTreeSet::new()), Some(3));
    assert_eq!(req.missing_feed(&BTreeSet::from([3])), Some(1));
    assert_eq!(req.missing_feed(&BTreeSet::from([1, 3, 4])), None);
    assert_eq!(req.take(&mut options), Some(200));
    assert_eq!(req.slots, 4);
    req.credit(&BTreeSet::from([1, 3]));
    assert_eq!(req.take(&mut options), Some(100));
    req.credit(&BTreeSet::from([3, 4]));
    assert_eq!(req.take(&mut options), None);
    assert!(req.done());
    assert_eq!(req.missing_feed(&BTreeSet::new()), None);
    req.gaps.insert(4, 1);
    assert!(req.done());
    req.slots = 1;
    assert_eq!(req.take(&mut options), Some(300));
    assert_eq!(req.take(&mut options), None);
}

pub fn run(home: &Path, a: Fetch) -> Result<()> {
    acquire(home, a, None).map(|_| ())
}
pub(crate) fn acquire(home: &Path, a: Fetch, mut demand: Option<Demand>) -> Result<Vec<u32>> {
    if demand.as_ref().is_some_and(Demand::done) {
        println!("Recording needs met locally. No network request.");
        return Ok(vec![]);
    }
    ensure!(
        (1..=100).contains(&a.count)
            && (1..=500).contains(&a.max_lookups)
            && a.budget_gib > 0
            && a.stride >= 64,
        "Invalid fetch limits"
    );
    let (game, source) = install::identity()?;
    let root = home.join("library");
    let _lock = library_lock(&root)?;
    let log = root.join("skipped");
    fs::create_dir_all(&log)?;
    let t = now()?;
    let cooldown = root.join("retry.json");
    if cooldown.exists() {
        let resume: u64 = read(&cooldown)?;
        ensure!(resume <= t, "API retry window still active");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent("ReplayLab/0.1 (offline replay research)")
        .timeout_global(Some(Duration::from_secs(180)))
        .timeout_recv_body(Some(Duration::from_secs(90)))
        .build()
        .into();
    let hero = if let Some(path) = &a.fill_from {
        let report = quality::coverage_report(path, a.require_clock_proof)?;
        let roster = roster::Roster::current(home)?;
        let ids = priority(
            &report,
            &roster,
            a.image_goal,
            a.group_goal,
            a.reviewed_only,
        )?;
        let Some(&next) = ids.first() else {
            println!("Training count targets met. This does not certify accuracy.");
            return Ok(vec![]);
        };
        println!(
            "{} identities below the training count targets. Prioritizing hero {next}.",
            ids.len()
        );
        Some(next)
    } else {
        if let Some(id) = a.hero {
            ensure!(
                roster::Roster::current(home)?
                    .names
                    .contains_key(&format!("hero_{id}")),
                "Hero is absent from the released roster"
            );
        }
        a.hero
    };
    let mut pool = if demand.is_some() {
        lineups(&agent, &root, t)?
    } else {
        Pool::new()
    };
    let mut ids = if demand.is_some() {
        vec![]
    } else if let Some(id) = hero {
        recent_hero(&agent, &root, id, t)?
    } else if a.ids.is_empty() {
        let rows: Vec<Recent> =
            api(&agent, "recently-fetched", &root)?.context("No public feed")?;
        rows.into_iter()
            .filter(|v| eligible(v, t))
            .map(|r| r.match_id)
            .collect::<Vec<_>>()
    } else {
        a.ids
    };
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.dedup();
    let mut acquired = Vec::new();
    let mut tried = 0;
    let mut ignored = 0;
    let budget = u64::from(a.budget_gib) * GIB;
    let mut occupied = used(&root)?;
    let skip = previous(&log, source.client, t)?;
    let mut ids = ids.into_iter();
    let mut queried = BTreeSet::new();
    let mut considered = BTreeSet::new();
    while acquired.len() < a.count as usize && tried < a.max_lookups {
        let next = if let Some(d) = &demand {
            loop {
                if let Some(mid) = d.take(&mut pool) {
                    break Some(mid);
                }
                if queried.len() >= (a.max_lookups as usize).min(4) {
                    break None;
                }
                let Some(id) = d.missing_feed(&queried) else {
                    break None;
                };
                queried.insert(id);
                println!("Scanning recent public recordings for hero {id}.");
                for mid in recent_hero(&agent, &root, id, t)? {
                    if !considered.contains(&mid) && !d.excluded.contains(&mid) {
                        pool.entry(mid).or_default().insert(id);
                    }
                }
            }
        } else {
            ids.next()
        };
        let Some(mid) = next else {
            break;
        };
        let dest = root.join(mid.to_string());
        let fname = format!("{mid}.dem");
        if mid == 0
            || !considered.insert(mid)
            || dest.exists()
            || skip.contains(&mid)
            || home.join("downloads").join(&fname).exists()
            || game.join("replays").join(&fname).exists()
        {
            ignored += 1;
            continue;
        }
        ensure!(
            fs2::available_space(&root)? > 5 * GIB
                && occupied.saturating_add(UNPACKED + 256 * MIB) <= budget,
            "Storage limit reached. No files removed"
        );
        tried += 1;
        let info: Option<Info> = api(&agent, &format!("{mid}/salts?disable_steam=true"), &root)?;
        let Some(url) = info.map(|r| checked(mid, r)).transpose()?.flatten() else {
            note(&log, mid, source.client, "unavailable")?;
            continue;
        };
        let Some(body) = get(&agent, &url, &root)? else {
            note(&log, mid, source.client, "expired")?;
            continue;
        };
        let tmp = tempfile::tempdir_in(&root)?;
        let file = tmp.path().join(&fname);
        let length = match unpack(body.into_reader(), &file) {
            Ok(n) => n,
            Err(_) => {
                note(&log, mid, source.client, "incomplete")?;
                eprintln!("Held match {mid}, incomplete recording");
                continue;
            }
        };
        let index = tmp.path().join("index");
        if let Ok(build) = replay::initial_client(&file)
            && build != 0
            && build != source.client
        {
            note(&log, mid, source.client, "incompatible")?;
            eprintln!(
                "Held match {mid}, replay client {build} differs from installed {}",
                source.client
            );
            continue;
        }
        let units = a
            .npcs
            .then(|| npc::Catalog::prepare(home, &game, &source))
            .transpose()?;
        let definitions = units.as_ref().map(|cat| cat.digest.clone());
        if replay::run_with_units(&file, &index, vec![], a.stride, source.client, units).is_err() {
            note(&log, mid, source.client, "incompatible")?;
            eprintln!("Held match {mid}, replay validation failed");
            continue;
        }
        let idx: replay::Index = read(&index.join("index.json"))?;
        ensure!(
            idx.match_id == mid && idx.pickup_scan == a.npcs && idx.demo == install::sha(&file)?,
            "Recording identity mismatch"
        );
        ensure!(
            install::identity()?.1 == source,
            "Client changed during download"
        );
        let heroes = hero_ids(&idx);
        if hero.is_some_and(|id| !heroes.contains(&id)) {
            eprintln!("Held match {mid}, requested hero absent in indexed frames");
            continue;
        }
        let present = idx
            .frames
            .iter()
            .filter(|f| f.tick >= 1920)
            .flat_map(|f| &f.actors)
            .filter(|a| a.hp.is_some_and(|p| p > 0))
            .filter_map(|a| a.hero)
            .collect::<BTreeSet<_>>();
        if demand.as_ref().is_some_and(|d| d.score(&present).0 == 0) {
            eprintln!("No eligible hero in the requested recording {mid}. No coverage credited.");
            continue;
        }
        let transport = if url.starts_with("https://") {
            Transport::Https
        } else {
            Transport::Http
        };
        let catalog = definitions
            .map(|hash| {
                let cat = npc::Catalog::prepare(home, &game, &source)?;
                ensure!(
                    hash == cat.digest,
                    "NPC definitions changed during indexing"
                );
                Ok::<_, anyhow::Error>(cat)
            })
            .transpose()?;
        write_receipt(
            catalog.as_ref(),
            tmp.path(),
            &idx,
            heroes,
            length,
            a.stride,
            transport,
        )?;
        ensure!(
            install::identity()?.1 == source,
            "Game changed during receipt verification"
        );
        occupied += used(tmp.path())?;
        ensure!(occupied <= budget, "Storage ceiling exceeded");
        fs::rename(tmp.path(), dest)?;
        println!("Indexed {mid} ({length} bytes). No labels produced.");
        if let Some(d) = demand.as_mut() {
            d.credit(&present);
        }
        acquired.push(mid);
    }
    let got = acquired.len();
    println!(
        "New {got} of {}, looked up {tried}, skipped {ignored} known. Library {} MiB",
        a.count,
        occupied / MIB
    );
    Ok(acquired)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn npc_index_needs_verified_definitions_before_a_receipt_can_be_published() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let idx: replay::Index = serde_json::from_value(json!({
            "match_id":7,"client":3,"demo":"a".repeat(64),"pickup_scan":true,"frames":[],"pauses":{}
        }))?;
        let err = write_receipt(
            None,
            dir.path(),
            &idx,
            BTreeSet::new(),
            1,
            640,
            Transport::Https,
        )
        .unwrap_err();
        assert!(err.to_string().contains("NPC verification"));
        assert!(!dir.path().join("verified.json").exists());
        Ok(())
    }

    #[test]
    fn import_replay_rejects_invalid_input_without_publishing() -> Result<()> {
        let home = tempfile::tempdir()?;
        let original = home.path().join("unrelated.DEM");
        fs::write(&original, b"not a replay")?;
        assert!(import_replay(home.path(), &original, 12, None).is_err());
        fs::File::create_new(home.path().join("build.lock"))?;
        let absent = "build-301-321".parse().unwrap();
        let problem = import_replay(home.path(), &original, 12, Some(absent)).unwrap_err();
        assert!(problem.to_string().contains("Missing prepared generation"));
        assert_eq!(fs::read(&original)?, b"not a replay");
        let root = home.path().join("library");
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        let _lock = library_lock(&root)?;
        assert!(library_lock(&root).is_err());
        Ok(())
    }

    // Stand in for a successful parser run so publication can be exercised without Steam.
    fn import_fixture(home: &Path, original: &Path, mid: u32, budget: u64) -> Result<()> {
        let stage = tempfile::tempdir_in(home.join("library"))?;
        let dir = stage.path();
        let bytes = fs::copy(original, dir.join("recording.dem"))?;
        fs::create_dir(dir.join("index"))?;
        write(&dir.join("index/launches.json"), &json!([{"entity":11}]))?;
        write(
            &dir.join("index/index.json"),
            &json!({
                "match_id": mid, "client": 31, "demo": install::sha(original)?, "pauses": {},
                "play": {"start":1, "end_exclusive":1200, "winner":2},
                "frames": [{"tick":640, "net":640, "actors":[{
                    "entity":1, "serial":1, "kind":"CCitadelPlayerPawn", "hero":7,
                    "pos":[0,0,0], "angles":[1,2]
                }]}]
            }),
        )?;
        let study = install::Study {
            home,
            source: install::Source {
                client: 31,
                build: 100,
                hashes: BTreeMap::new(),
                revision: 1,
            },
            origin: install::Origin::Installed(home.to_owned()),
        };
        publish_import(&study, dir, original, bytes, budget)
    }

    #[test]
    fn import_replay_uses_content_id_and_preserves_a_verified_entry() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let original = home.join("999.dem");
        let root = home.join("library");
        fs::create_dir(&root)?;
        let bytes = b"PBDEMS2\0fixture";
        fs::write(&original, bytes)?;
        let import = || import_fixture(home, &original, 42, GIB);
        assert!(import_fixture(home, &original, 0, GIB).is_err());
        assert!(import_fixture(home, &original, 42, 1).is_err());
        assert_eq!(fs::read_dir(&root)?.count(), 0);
        import()?;
        let dir = root.join("42");
        let receipt = dir.join("verified.json");
        let demo = dir.join("42.dem");
        let mut r: serde_json::Value = read(&receipt)?;
        assert_eq!(r["transport"], "local");
        assert_eq!(r["state"], "indexed_only");
        assert_eq!(r["stride"], 640);
        assert_eq!(r["hero_ids"], json!([7]));
        assert_eq!(r["sha256"], install::sha(&original)?);
        assert_eq!(fs::read(&demo)?, bytes);
        assert_eq!(fs::read(&original)?, bytes);
        import_fixture(home, &original, 42, 1)?;
        r["transport"] = json!("https");
        r["at"] = json!(1);
        write(&receipt, &r)?;
        let saved = fs::read(&receipt)?;
        import()?;
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        fs::write(&original, b"PBDEMS2\0changed")?;
        assert!(import().is_err());
        assert_eq!(fs::read(&demo)?, bytes);
        assert_eq!(fs::read(&receipt)?, saved);
        fs::write(&original, bytes)?;
        for (field, value) in [
            ("parser_revision", json!(PARSER_REVISION - 1)),
            ("client", json!(30)),
            ("npc_sha256", json!("orphan")),
        ] {
            let mut damaged = r.clone();
            damaged[field] = value;
            write(&receipt, &damaged)?;
            assert!(import().is_err());
            assert_eq!(read::<serde_json::Value>(&receipt)?, damaged);
        }
        fs::write(&receipt, saved)?;
        for path in [
            demo,
            dir.join("index/index.json"),
            dir.join("index/launches.json"),
            receipt,
        ] {
            let before = fs::read(&path)?;
            fs::write(&path, b"damaged")?;
            assert!(import().is_err());
            assert_eq!(fs::read(&path)?, b"damaged");
            fs::remove_file(&path)?;
            assert!(import().is_err());
            assert!(!path.exists());
            fs::write(&path, before)?;
        }
        import()?;
        Ok(())
    }

    #[test]
    fn allow_only_match_demo() {
        let record = |url: &str| Info {
            match_id: 99,
            cluster_id: Some(12),
            replay_salt: Some(8),
            demo_url: Some(url.into()),
        };
        let url = "http://replay12.valve.net/1422450/99_8.dem.bz2";
        assert!(checked(99, record(url)).unwrap().is_some());
        for bad in [
            url.replace("net", "net.example.org"),
            url.replace("99", "123"),
            url.replace("_8", "_9"),
            format!("{url}?foo"),
        ] {
            assert!(checked(99, record(&bad)).is_err());
        }
        assert!(checked(1, record(url)).is_err());
    }
    #[test]
    fn bounds_and_format() {
        assert!(expand(&b"PBDEMS2\0x"[..], Vec::new(), 8).is_err());
        assert!(expand(&b"PBDEMS2\0x"[..], Vec::new(), 9).is_ok());
        assert!(expand(&b"other_content"[..], Vec::new(), 99).is_err());
        let r = Recent {
            match_id: 1,
            match_mode: 1,
            game_mode: 1,
            start_time: 1000,
            duration_s: 1200,
        };
        assert!(!eligible(&r, 2000));
        assert!(eligible(&r, 3101));
        assert!(!eligible(&r, 95000));
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_training_can_fill_a_gap() -> Result<()> {
        let roster = roster::Roster {
            build: 1,
            client: 1,
            names: std::collections::BTreeMap::from([
                ("hero_2".into(), "Example".into()),
                ("hero_86".into(), "Other".into()),
            ]),
            added: vec![],
            order: vec![],
        };
        let report = json!({"classes":[
            {"class":"hero_2","split":{"train":{"images":15,"distinct_groups":1},"val":{"images":0}}},
            {"class":"hero_86","split":{"train":{"images":0,"distinct_groups":0},"test":{"images":2000}}}
        ]});
        assert_eq!(priority(&report, &roster, 10, 2, false)?, vec![86, 2]);
        assert_eq!(priority(&report, &roster, 10, 1, false)?, vec![86]);
        assert!(priority(&report, &roster, 0, 1, false).is_err());
        let mut reviewed = report.clone();
        for row in reviewed["classes"].as_array_mut().unwrap() {
            row["split"]["train"]["reviewed_images"] = json!(0);
            row["split"]["train"]["reviewed_groups"] = json!(0);
        }
        assert_eq!(priority(&reviewed, &roster, 1, 1, true)?, vec![2, 86]);
        let mut bad = report.clone();
        bad["classes"][0]["class"] = json!("hero");
        assert!(priority(&bad, &roster, 10, 1, false).is_err());
        Ok(())
    }
    #[test]
    fn reject_live_and_nonstandard_recordings() {
        let mut f = Filtered {
            match_id: 44,
            start_time: "2026-01-01 00:00:00".into(),
            duration_s: 1200,
            match_mode: "Unranked".into(),
            game_mode: "Normal".into(),
        };
        let t = 1767225600;
        assert!(f.candidate(t + 2100));
        assert!(!f.candidate(t + 2099));
        f.match_mode = "PrivateLobby".into();
        assert!(!f.candidate(t + 2500));
    }
    #[test]
    fn decompress_rejects_trailing_or_truncated_data() -> Result<()> {
        use bzip2::{Compression, write::BzEncoder};
        let tmp = tempfile::tempdir()?;
        let mut stream = BzEncoder::new(Vec::new(), Compression::fast());
        let src = b"PBDEMS2\0fixture";
        stream.write_all(src)?;
        let mut bytes = stream.finish()?;
        assert_eq!(
            unpack(&bytes[..], &tmp.path().join("ok"))?,
            src.len() as u64
        );
        assert!(unpack(&bytes[..bytes.len() - 6], &tmp.path().join("cut")).is_err());
        bytes.push(17);
        assert!(unpack(&bytes[..], &tmp.path().join("trailing")).is_err());
        assert!(unpack(&b"not a demo"[..], &tmp.path().join("bad")).is_err());
        Ok(())
    }
}
