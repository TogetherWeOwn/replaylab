//! Show the exact pixels inside a YOLO box without its name, source or colored outline.
//! The reviewer can mark confusing views without changing any label.
use super::{Label, Row};
use crate::*;
use image::RgbImage;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::io::{BufRead, BufReader};

#[derive(clap::Args)]
pub struct Lineup {
    /// A ReplayLab export. Rescan the labels, sources and split assignments first.
    pub dataset: PathBuf,
    /// New review directory, outside the dataset.
    pub out: PathBuf,
    /// Show just visually differentiated team classes, all units, heroes or all labels.
    #[arg(long,default_value="teams",value_parser=["teams","units","heroes","all"])]
    scope: String,
    /// Never draw samples from the independent test split.
    #[arg(long,default_value="train",value_parser=["train","val","both"])]
    split: String,
    /// Prioritize distinct source groups before taking a second example from a group.
    #[arg(long, default_value_t = 8)]
    per_class: usize,
    /// Include clock-verified reviewed replays only.
    #[arg(long)]
    require_clock_proof: bool,
    /// Grade a completed CSV in an existing review directory. Use unclear to abstain.
    #[arg(long)]
    responses: Option<PathBuf>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Config {
    scope: String,
    split: String,
    per_class: usize,
    clock_only: bool,
    audit_sha256: String,
    classes_sha256: String,
}
impl Config {
    fn accepts(&self, class: &str, split: &str) -> bool {
        if !matches!(split, "train" | "val") || (self.split != "both" && self.split != split) {
            return false;
        }
        match self.scope.as_str() {
            "teams" => class.ends_with("_amber") || class.ends_with("_sapphire"),
            "units" => !class.starts_with("hero_"),
            "heroes" => class.starts_with("hero_"),
            "all" => true,
            _ => false,
        }
    }
}
#[derive(Clone, Debug)]
struct Case {
    rank: String,
    key: String,
    id: String,
    group: String,
    split: String,
    class: String,
    entity: u16,
    rect: [u32; 4],
    output: String,
}
fn sample_cases(cases: Vec<Case>, per_class: usize) -> Vec<Case> {
    let mut groups = Map::<(String, String), Vec<Case>>::new();
    for x in cases {
        groups
            .entry((x.class.clone(), x.group.clone()))
            .or_default()
            .push(x);
    }
    let mut pool = Map::<String, Vec<(usize, Case)>>::new();
    for ((class, _), mut samples) in groups {
        samples.sort_by(|x, y| x.rank.cmp(&y.rank));
        pool.entry(class)
            .or_default()
            .extend(samples.into_iter().enumerate().take(per_class));
    }
    let mut picked = Vec::new();
    for mut entries in pool.into_values() {
        entries.sort_by(|(i, x), (j, y)| i.cmp(j).then_with(|| x.rank.cmp(&y.rank)));
        picked.extend(entries.into_iter().take(per_class).map(|(_, x)| x));
    }
    picked.sort_by(|x, y| x.rank.cmp(&y.rank));
    picked
}
fn select(src: &Path, cfg: &Config, names: &[String]) -> Result<Vec<Case>> {
    let mut cases = Vec::new();
    for (i, line) in BufReader::new(fs::File::open(src.join("audit.jsonl"))?)
        .lines()
        .enumerate()
    {
        let r: Row = serde_json::from_str(&line?)?;
        ensure!(
            r.id == format!("f{i:06}") && !r.pooled,
            "Use an identity export"
        );
        if !r.objects.iter().any(|o| cfg.accepts(&o.class, &r.split)) {
            continue;
        }
        let path = src
            .join("labels")
            .join(&r.split)
            .join(format!("{}.txt", r.id));
        let txt = fs::read_to_string(path)?;
        ensure!(
            format!("{:x}", Sha256::digest(txt.as_bytes())) == r.label_sha256
                && txt.lines().count() == r.objects.len(),
            "Label file changed"
        );
        for (actor, s) in r.objects.into_iter().zip(txt.lines()) {
            if !cfg.accepts(&actor.class, &r.split) {
                continue;
            }
            let label = Label::parse(s, names.len())?;
            ensure!(names[label.cls] == actor.class, "Label identity changed");
            let rank = format!(
                "{:x}",
                Sha256::digest(format!("{}-{}", r.output, actor.id).as_bytes())
            );
            cases.push(Case {
                key: format!("c{}", &rank[..12]),
                rank,
                id: r.id.clone(),
                group: r.group.clone(),
                split: r.split.clone(),
                class: actor.class,
                entity: actor.id,
                rect: label.rect(r.size, r.size),
                output: r.output.clone(),
            });
        }
    }
    let subset = sample_cases(cases, cfg.per_class);
    ensure!(!subset.is_empty(), "No images in this scope and split");
    ensure!(
        subset.iter().map(|x| &x.key).collect::<Set<_>>().len() == subset.len(),
        "Repeated sample ID"
    );
    Ok(subset)
}
fn crop(src: &Path, c: &Case) -> Result<RgbImage> {
    let p = src
        .join("images")
        .join(&c.split)
        .join(format!("{}.png", c.id));
    let bytes = fs::read(p)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == c.output,
        "Changed photo"
    );
    let [l, t, r, b] = c.rect;
    let im = image::load_from_memory(&bytes)?.to_rgb8();
    ensure!(
        l < r && t < b && r <= im.width() && b <= im.height(),
        "Invalid crop"
    );
    Ok(image::imageops::crop_imm(&im, l, t, r - l, b - t).to_image())
}
fn grade(cases: &[Case], answers: &str, names: &[String]) -> Result<Value> {
    let mut it = answers.trim_start_matches('\u{feff}').lines();
    ensure!(
        it.next() == Some("sample,guess"),
        "Use the generated sample,guess CSV"
    );
    let mut guesses = Map::new();
    for line in it {
        let (key, guess) = line.split_once(',').context("Expected sample,guess")?;
        let guess = guess.trim();
        ensure!(
            guess == "unclear" || names.iter().any(|s| s == guess),
            "Use a class key or unclear for {key}"
        );
        ensure!(
            guesses.insert(key, guess).is_none(),
            "Duplicate answer {key}"
        );
    }
    let mut errors = Vec::new();
    let mut score = Map::<String, Summary>::new();
    let mut total = Summary::default();
    for c in cases {
        let g = guesses.remove(c.key.as_str()).context("Missing answer")?;
        let right = c.class == g;
        for tally in [&mut total, score.entry(c.class.clone()).or_default()] {
            tally.crops += 1;
            if right {
                tally.matched += 1;
            } else if g == "unclear" {
                tally.unclear += 1;
            } else {
                tally.different += 1;
            }
        }
        if !right {
            errors.push(
                json!({"sample":c.key,"frame":c.id,"split":c.split,"group":c.group,"actor":c.entity,
            "expected":c.class,"response":g,"action":"review_full_frame"}),
            );
        }
    }
    ensure!(guesses.is_empty(), "Unexpected responses");
    Ok(json!({"total":total,"by_class":score,"review_again":errors,"diagnostic_only":true}))
}
#[derive(Default, Serialize)]
struct Summary {
    crops: usize,
    matched: usize,
    different: usize,
    unclear: usize,
}

pub fn run(args: Lineup) -> Result<()> {
    let root = args.dataset.canonicalize()?;
    let out = &args.out;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    ensure!(
        !parent.starts_with(&root),
        "Keep review crops outside the dataset"
    );
    let digest = install::sha(&root.join("audit.jsonl"))?;
    let classes = install::sha(&root.join("classes.json"))?;
    let config_file = out.join("config.json");
    let cfg = if args.responses.is_some() {
        ensure!(
            !out.canonicalize()?.starts_with(&root),
            "Choose an external review folder"
        );
        let p: Config = read(&config_file)?;
        ensure!(
            digest == p.audit_sha256 && classes == p.classes_sha256,
            "Dataset changed"
        );
        ensure!(
            !args.require_clock_proof || p.clock_only,
            "This review did not require clocks"
        );
        p
    } else {
        ensure!(!out.exists(), "Choose a new review folder");
        Config {
            scope: args.scope,
            split: args.split,
            per_class: args.per_class,
            clock_only: args.require_clock_proof,
            audit_sha256: digest,
            classes_sha256: classes,
        }
    };
    ensure!(
        (1..=64).contains(&cfg.per_class),
        "Choose 1 to 64 per class"
    );
    super::coverage_report(&root, cfg.clock_only)?;
    let names: Vec<String> = read(&root.join("classes.json"))?;
    let cases = select(&root, &cfg, &names)?;
    ensure!(
        cfg.audit_sha256 == install::sha(&root.join("audit.jsonl"))?
            && cfg.classes_sha256 == install::sha(&root.join("classes.json"))?,
        "Source changed"
    );
    if let Some(p) = args.responses {
        let pics = out.join("crops");
        ensure!(
            fs::read_dir(&pics)?.count() == cases.len(),
            "Missing or additional crops"
        );
        let answers = fs::read_to_string(p)?;
        let report = grade(&cases, &answers, &names)?;
        for c in &cases {
            let png = pics.join(format!("{}.png", c.key));
            ensure!(
                image::open(&png)?.into_rgb8() == crop(&root, c)?,
                "Cropped pixels differ for {}",
                c.key
            );
        }
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let staging = tempfile::Builder::new()
            .prefix("lineup-")
            .tempdir_in(parent)?;
        let pics = staging.path().join("crops");
        fs::create_dir(&pics)?;
        write(&staging.path().join("config.json"), &cfg)?;
        let mut sheet = String::from("sample,guess\n");
        for c in &cases {
            crop(&root, c)?.save(pics.join(format!("{}.png", c.key)))?;
            sheet.push_str(&format!("{},\n", c.key));
        }
        fs::write(staging.path().join("responses.csv"), sheet)?;
        ensure!(!out.exists(), "Review destination already in use");
        fs::rename(staging.path(), out)?;
        println!(
            "{} unnamed crops. Fill responses.csv with a class key or unclear.",
            cases.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn case(i: u16, g: &str, class: &str) -> Case {
        Case {
            rank: i.to_string(),
            key: format!("c{i}"),
            id: format!("f{i:06}"),
            group: g.into(),
            split: "train".into(),
            class: class.into(),
            entity: i,
            rect: [1, 2, 4, 5],
            output: String::new(),
        }
    }
    #[test]
    fn sample_sources_before_repeating_a_single_group() {
        let x = sample_cases(
            vec![
                case(1, "a", "hero_1"),
                case(2, "a", "hero_1"),
                case(3, "b", "hero_1"),
                case(4, "b", "hero_2"),
            ],
            2,
        );
        assert_eq!(x.iter().map(|r| r.entity).collect::<Vec<_>>(), [1, 3, 4]);
    }
    #[test]
    fn keep_test_matches_hidden_and_walker_team_shared() {
        let cfg = Config {
            scope: "teams".into(),
            split: "both".into(),
            per_class: 3,
            clock_only: true,
            audit_sha256: String::new(),
            classes_sha256: String::new(),
        };
        assert!(
            cfg.accepts("guardian_amber", "train") && cfg.accepts("trooper_medic_sapphire", "val")
        );
        assert!(
            !cfg.accepts("guardian_amber", "test")
                && !cfg.accepts("walker", "val")
                && !cfg.accepts("hero_20", "train")
        );
    }
    #[test]
    fn reject_incomplete_or_duplicate_answers_and_flag_disagreement() -> Result<()> {
        let keys = vec!["hero_1".into(), "hero_2".into()];
        let a = [
            case(1, "a", "hero_1"),
            case(2, "b", "hero_1"),
            case(3, "c", "hero_2"),
        ];
        let good = "sample,guess\nc1,unclear\nc2,hero_2\nc3,hero_2\n";
        let report = grade(&a, good, &keys)?;
        for k in ["matched", "different", "unclear"] {
            assert_eq!(report["total"][k], 1);
        }
        assert_eq!(report["review_again"].as_array().unwrap().len(), 2);
        for bad in [
            "sample,guess\nc1,hero_1\n",
            &good.replace("c1", "c3"),
            &good.replace("c1", "c4"),
            &good.replace("unclear", "x"),
            &good.replace("unclear", ""),
        ] {
            assert!(grade(&a, bad, &keys).is_err());
        }
        Ok(())
    }
}
