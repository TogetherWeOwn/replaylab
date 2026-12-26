//! Blind, full-frame remeasurement of an existing export. No label changes.
use super::{Label, Row};
use crate::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::io::{BufRead, BufReader};

#[derive(clap::Args)]
pub struct Remeasure {
    /// Audited YOLO dataset. The independent test split is never used.
    dataset: PathBuf,
    /// External review directory for unchanged copies and a blank CSV.
    out: PathBuf,
    #[arg(long,default_value="train",value_parser=["train","val","both"])]
    split: String,
    #[arg(long, default_value_t = 24)]
    limit: usize,
    /// Change the repeatable sample without looking at names or boxes.
    #[arg(long, default_value_t = 0)]
    seed: u64,
    #[arg(long)]
    require_clock_proof: bool,
    /// Redraw all objects without guessing an identity. Report geometry agreement only.
    #[arg(long)]
    boxes_only: bool,
    /// Minimum overlap, computed on the actual exported image in whole pixels.
    #[arg(long, default_value_t = 0.90)]
    min_iou: f64,
    /// Rescan and compare a filled review sheet against the same export.
    #[arg(long)]
    responses: Option<PathBuf>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    split: String,
    limit: usize,
    seed: u64,
    clock_only: bool,
    boxes_only: bool,
    min_iou: f64,
    audit: String,
    classes: String,
}
impl Config {
    fn accepts(&self, split: &str) -> bool {
        matches!(split, "train" | "val") && (self.split == "both" || self.split == split)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Object {
    class: String,
    rect: [u32; 4],
}
struct Sample {
    key: String,
    frame: String,
    group: String,
    split: String,
    sha: String,
    size: u32,
    expected: Vec<Object>,
}
impl Sample {
    fn original(&self, root: &Path) -> Result<PathBuf> {
        let p = root
            .join("images")
            .join(&self.split)
            .join(format!("{}.png", self.frame));
        ensure!(install::sha(&p)? == self.sha, "Image changed");
        Ok(p)
    }
}
fn select(src: &Path, c: &Config, names: &[String]) -> Result<Vec<Sample>> {
    // Round-robin across source groups. The sample order has no label dependency.
    let mut groups = Map::<String, Vec<(String, Row)>>::new();
    for (i, line) in BufReader::new(fs::File::open(src.join("audit.jsonl"))?)
        .lines()
        .enumerate()
    {
        let row: Row = serde_json::from_str(&line?)?;
        ensure!(
            row.id == format!("f{i:06}") && !row.pooled,
            "Use an identity export"
        );
        if !c.accepts(&row.split) {
            continue;
        }
        let hash = format!("{:x}", Sha256::digest(format!("{}-{}", c.seed, row.output)));
        groups
            .entry(row.group.clone())
            .or_default()
            .push((hash, row));
    }
    let mut order = Vec::new();
    for mut rows in groups.into_values() {
        rows.sort_by(|x, y| x.0.cmp(&y.0));
        order.extend(rows.into_iter().take(c.limit).enumerate());
    }
    order.sort_by(|(i, (x, _)), (j, (y, _))| i.cmp(j).then_with(|| x.cmp(y)));
    order.truncate(c.limit);
    let mut seen = Set::new();
    let mut cases = Vec::new();
    for (_, (hash, r)) in order {
        let labels = fs::read_to_string(
            src.join("labels")
                .join(&r.split)
                .join(format!("{}.txt", r.id)),
        )?;
        ensure!(
            format!("{:x}", Sha256::digest(labels.as_bytes())) == r.label_sha256
                && labels.lines().count() == r.objects.len(),
            "Labels changed"
        );
        let key = format!("v{}", &hash[..16]);
        ensure!(seen.insert(key.clone()), "Repeated sample");
        let mut expected = Vec::new();
        for (actor, s) in r.objects.into_iter().zip(labels.lines()) {
            let label = Label::parse(s, names.len())?;
            ensure!(names[label.cls] == actor.class, "Label identity changed");
            expected.push(Object {
                class: actor.class,
                rect: label.rect(r.size, r.size),
            });
        }
        cases.push(Sample {
            key,
            frame: r.id,
            group: r.group,
            split: r.split,
            sha: r.output,
            size: r.size,
            expected,
        });
    }
    ensure!(!cases.is_empty(), "No frames in this split");
    Ok(cases)
}

const HEADER: &str = "sample,class,left,top,right,bottom";
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Unclear,
    Empty,
    Boxes(Vec<Object>),
}
fn answers(
    cases: &[Sample],
    sheet: &str,
    names: &[String],
    boxes_only: bool,
) -> Result<Map<String, Answer>> {
    let samples = cases
        .iter()
        .map(|x| (x.key.as_str(), x.size))
        .collect::<Map<_, _>>();
    let mut answers = Map::new();
    let mut lines = sheet.trim_start_matches('\u{feff}').lines();
    ensure!(
        lines.next() == Some(HEADER),
        "Use the provided review header"
    );
    for s in lines {
        let f = s.split(',').map(str::trim).collect::<Vec<_>>();
        ensure!(f.len() == 6, "Expected six CSV fields");
        let id = f[0];
        let size = *samples.get(id).context("Unknown sample")?;
        match f[1] {
            "empty" | "unclear" => {
                let a = if f[1] == "empty" {
                    Answer::Empty
                } else {
                    Answer::Unclear
                };
                ensure!(
                    f[2..].iter().all(|v| v.is_empty())
                        && answers.insert(id.to_owned(), a).is_none(),
                    "Conflicting response for {id}"
                );
            }
            class => {
                ensure!(
                    if boxes_only {
                        class == "object"
                    } else {
                        class == "?" || names.iter().any(|name| name == class)
                    },
                    "Unrecognized class for {id}"
                );
                let r = [
                    f[2].parse::<u32>()?,
                    f[3].parse()?,
                    f[4].parse()?,
                    f[5].parse()?,
                ];
                ensure!(
                    r[0] < r[2] && r[1] < r[3] && r[2] <= size && r[3] <= size,
                    "Invalid box for {id}"
                );
                let Answer::Boxes(v) = answers
                    .entry(id.to_owned())
                    .or_insert_with(|| Answer::Boxes(Vec::new()))
                else {
                    bail!("Conflicting response for {id}")
                };
                let item = Object {
                    class: class.to_owned(),
                    rect: r,
                };
                ensure!(
                    v.len() < 4096 && !v.contains(&item),
                    "Too many or repeated boxes for {id}"
                );
                v.push(item);
            }
        }
    }
    ensure!(answers.len() == cases.len(), "Missing responses");
    Ok(answers)
}

// Maximum-cardinality matching. A greedy assignment can count a close
// pair twice or leave the only valid partner of a second object unmatched.
fn link(
    i: usize,
    edges: &[Vec<(usize, f64)>],
    used: &mut [bool],
    to: &mut [Option<usize>],
) -> bool {
    for &(j, _) in &edges[i] {
        if used[j] {
            continue;
        }
        used[j] = true;
        if to[j].is_none_or(|k| link(k, edges, used, to)) {
            to[j] = Some(i);
            return true;
        }
    }
    false
}
fn pairs(
    expected: &[Object],
    observed: &[Object],
    boxes_only: bool,
    min_iou: f64,
) -> Vec<(usize, usize, f64)> {
    let edges: Vec<_> = expected
        .iter()
        .map(|x| {
            let mut good = observed
                .iter()
                .enumerate()
                .filter(|(_, y)| boxes_only || x.class == y.class)
                .map(|(i, y)| (i, propose::overlap(x.rect, y.rect)))
                .filter(|(_, v)| *v >= min_iou)
                .collect::<Vec<_>>();
            good.sort_by(|x, y| y.1.total_cmp(&x.1));
            good
        })
        .collect();
    let mut to = vec![None; observed.len()];
    for i in 0..edges.len() {
        link(i, &edges, &mut vec![false; to.len()], &mut to);
    }
    to.into_iter()
        .enumerate()
        .filter_map(|(j, i)| {
            let k = i?;
            Some((k, j, propose::overlap(expected[k].rect, observed[j].rect)))
        })
        .collect()
}
#[derive(Default, Serialize)]
struct Summary {
    frames: usize,
    agreed_frames: usize,
    unclear_frames: usize,
    disputed_frames: usize,
    agreed_empty: usize,
    export_only: usize,
    reviewer_only: usize,
    paired_boxes: usize,
}
// This second pass never supplies a match to the primary score. A reviewer
// can see a shape without knowing its class. Preserve those coordinates.
#[derive(Default, Serialize)]
struct Comparison {
    geometry: Summary,
    count_disagreements: usize,
    unknown_class_boxes: usize,
    class_lists_compared: usize,
    same_class_lists: usize,
    same_geometry_different_labels: usize,
}
// Count identities only for isolated geometry links. A complete strict
// assignment can hide a second valid partner at the same overlap threshold.
#[derive(Default, Serialize)]
struct ClassSignals {
    boxes: usize,
    skipped: usize,
    unmatched: usize,
    ambiguous: usize,
    geometry_only: usize,
    same: usize,
    unknown: usize,
    different: Map<String, usize>,
}

#[derive(Default, Serialize)]
struct SplitSignals {
    by_export_class: Map<String, ClassSignals>,
    unmatched_answers: Map<String, usize>,
}

impl SplitSignals {
    fn record(&mut self, o: &Object) -> &mut ClassSignals {
        let v = self.by_export_class.entry(o.class.clone()).or_default();
        v.boxes += 1;
        v
    }

    fn measure(
        &mut self,
        expected: &[Object],
        blind: &[Object],
        links: &[(usize, usize, f64)],
        boxes_only: bool,
        min_iou: f64,
    ) {
        let mut matched = vec![None; expected.len()];
        let mut paired = vec![false; blind.len()];
        for &(i, j, _) in links {
            matched[i] = Some(j);
            paired[j] = true;
        }
        let other = |set: &[Object], idx: usize, target: &Object| {
            set.iter()
                .enumerate()
                .any(|(i, o)| i != idx && propose::overlap(o.rect, target.rect) >= min_iou)
        };
        for (i, item) in expected.iter().enumerate() {
            let counts = self.record(item);
            let Some(j) = matched[i] else {
                counts.unmatched += 1;
                continue;
            };
            let answer = &blind[j];
            if other(expected, i, answer) || other(blind, j, item) {
                counts.ambiguous += 1;
            } else if boxes_only {
                counts.geometry_only += 1;
            } else if answer.class == "?" {
                counts.unknown += 1;
            } else if item.class == answer.class {
                counts.same += 1;
            } else {
                *counts.different.entry(answer.class.clone()).or_default() += 1;
            }
        }
        for (j, answer) in blind.iter().enumerate() {
            if !paired[j] {
                *self
                    .unmatched_answers
                    .entry(answer.class.clone())
                    .or_default() += 1;
            }
        }
    }
}

fn class_list(v: &[Object]) -> Vec<&str> {
    let mut keys: Vec<_> = v.iter().map(|o| o.class.as_str()).collect();
    keys.sort_unstable();
    keys
}
fn edge_detail(a: &Object, b: &Object, i: usize, j: usize, boxes_only: bool) -> Value {
    let delta: [i64; 4] = std::array::from_fn(|k| i64::from(b.rect[k]) - i64::from(a.rect[k]));
    let names = (!boxes_only && b.class != "?").then_some(a.class == b.class);
    json!({"export_index":i,"review_index":j,"iou":propose::overlap(a.rect,b.rect),
           "edge_delta_px":delta,"same_class":names})
}
impl Summary {
    fn record(&mut self, exported: usize, reviewed: usize, paired: usize) -> bool {
        self.frames += 1;
        self.export_only += exported - paired;
        self.reviewer_only += reviewed - paired;
        self.paired_boxes += paired;
        let agree = exported == paired && reviewed == paired;
        if agree {
            self.agreed_frames += 1;
            self.agreed_empty += usize::from(exported == 0);
        } else {
            self.disputed_frames += 1;
        }
        agree
    }
    fn skip(&mut self) {
        self.frames += 1;
        self.unclear_frames += 1;
    }
}
impl Comparison {
    fn measure(
        &mut self,
        expected: &[Object],
        blind: &[Object],
        boxes_only: bool,
        min_iou: f64,
        strict: &[(usize, usize, f64)],
        split: &mut SplitSignals,
    ) -> Value {
        let missing = blind.iter().filter(|o| o.class == "?").count();
        self.unknown_class_boxes += missing;
        let known = !boxes_only && missing == 0;
        let same_classes = known.then(|| class_list(expected) == class_list(blind));
        self.class_lists_compared += usize::from(known);
        self.same_class_lists += usize::from(same_classes == Some(true));
        self.count_disagreements += usize::from(expected.len() != blind.len());
        // A complete class-aware assignment is also a complete assignment
        // without classes. Reuse it to avoid artificial swaps in crowds.
        let complete = strict.len() == expected.len() && strict.len() == blind.len();
        let geometry;
        let links = if boxes_only || complete {
            strict
        } else {
            geometry = pairs(expected, blind, true, min_iou);
            &geometry
        };
        split.measure(expected, blind, links, boxes_only, min_iou);
        let agree = self
            .geometry
            .record(expected.len(), blind.len(), links.len());
        self.same_geometry_different_labels += usize::from(known && agree && !complete);
        let mut left = vec![true; expected.len()];
        let mut right = vec![true; blind.len()];
        let mut matched = Vec::new();
        for &(i, j, _) in links {
            left[i] = false;
            right[j] = false;
            matched.push(edge_detail(&expected[i], &blind[j], i, j, boxes_only));
        }
        let indices = |v: Vec<bool>| {
            v.into_iter()
                .enumerate()
                .filter_map(|(i, free)| free.then_some(i))
                .collect::<Vec<_>>()
        };
        let (left, right) = (indices(left), indices(right));
        // With only one unpaired box on each side, show edge shifts
        // if they overlap. Never force a correspondence in a crowd.
        let inspect = match (&left[..], &right[..]) {
            (&[i], &[j]) if propose::overlap(expected[i].rect, blind[j].rect) > 0. => {
                Some(edge_detail(&expected[i], &blind[j], i, j, boxes_only))
            }
            _ => None,
        };
        json!({"same_count":expected.len()==blind.len(),"same_class_list":same_classes,
               "geometry_agrees":agree,"geometry_pairs":matched,
               "unpaired_export":left,"unpaired_review":right,"inspect_overlap":inspect})
    }
}
fn grade(
    cases: &[Sample],
    responses: &Map<String, Answer>,
    boxes_only: bool,
    min_iou: f64,
) -> Value {
    let mut totals = Summary::default();
    let mut comparison = Comparison::default();
    let mut classes_by_split = Map::<String, SplitSignals>::new();
    let mut details = vec![];
    for s in cases {
        let split = classes_by_split.entry(s.split.clone()).or_default();
        let blind: &[Object] = match &responses[&s.key] {
            Answer::Unclear => {
                for o in &s.expected {
                    split.record(o).skipped += 1;
                }
                totals.skip();
                comparison.geometry.skip();
                details.push(json!({"sample":s.key,"frame":s.frame,"split":s.split,"group":s.group,"outcome":"unclear"}));
                continue;
            }
            Answer::Empty => &[],
            Answer::Boxes(v) => v,
        };
        let unknown = blind.iter().any(|v| v.class == "?");
        let matched = if unknown {
            Vec::new()
        } else {
            pairs(&s.expected, blind, boxes_only, min_iou)
        };
        let outcome = if unknown {
            totals.skip();
            "unclear"
        } else if totals.record(s.expected.len(), blind.len(), matched.len()) {
            "agree"
        } else {
            "inspect"
        };
        let diagnostic =
            comparison.measure(&s.expected, blind, boxes_only, min_iou, &matched, split);
        details.push(json!({"sample":s.key,"frame":s.frame,"split":s.split,"group":s.group,
             "outcome":outcome,"export":s.expected,"review":blind,"comparison":diagnostic,
             "pairs":matched.iter().map(|(a,b,iou)|json!({"export_index":a,"review_index":b,"iou":iou})).collect::<Vec<_>>() }));
    }
    json!({"summary":totals,"comparison":comparison,"classes_by_split":classes_by_split,"boxes_only":boxes_only,"min_iou":min_iou,"details":details,
        "message":"Annotation agreement only. An unknown class excludes the frame from the main score but preserves its geometry. A fully unclear frame has no box or count scores. Edge shifts are review minus export in left, top, right, bottom order. inspect_overlap is a diagnostic only. Both boxes remain unmatched."})
}

pub fn run(args: Remeasure) -> Result<()> {
    let src = args.dataset.canonicalize()?;
    let out = &args.out;
    let parent = out
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    ensure!(
        !parent.starts_with(&src),
        "Use an external folder for remeasurement"
    );
    let file = out.join("config.json");
    let audit = install::sha(&src.join("audit.jsonl"))?;
    let classes = install::sha(&src.join("classes.json"))?;
    let cfg = if args.responses.is_some() {
        ensure!(
            !out.canonicalize()?.starts_with(&src),
            "Keep reviews outside the dataset"
        );
        let p: Config = read(&file)?;
        ensure!(p.audit == audit && p.classes == classes, "Source changed");
        ensure!(
            !args.require_clock_proof || p.clock_only,
            "This review did not require clocks"
        );
        ensure!(
            !args.boxes_only || p.boxes_only,
            "This review requires class names"
        );
        p
    } else {
        ensure!(!out.exists(), "Choose a new directory");
        Config {
            split: args.split,
            limit: args.limit,
            seed: args.seed,
            clock_only: args.require_clock_proof,
            boxes_only: args.boxes_only,
            min_iou: args.min_iou,
            audit,
            classes,
        }
    };
    ensure!(
        (1..=512).contains(&cfg.limit) && (0.5..=1.0).contains(&cfg.min_iou),
        "Use 1 to 512 frames and overlap from 0.5 to 1"
    );
    super::coverage_report(&src, cfg.clock_only)?;
    let names: Vec<String> = read(&src.join("classes.json"))?;
    let samples = select(&src, &cfg, &names)?;
    ensure!(
        cfg.audit == install::sha(&src.join("audit.jsonl"))?
            && cfg.classes == install::sha(&src.join("classes.json"))?,
        "Source changed"
    );
    if let Some(csv) = args.responses {
        let dir = out.join("frames");
        ensure!(
            fs::read_dir(&dir)?.count() == samples.len(),
            "Missing or additional frames"
        );
        for s in &samples {
            s.original(&src)?;
            ensure!(
                install::sha(&dir.join(format!("{}.png", s.key)))? == s.sha,
                "Review image changed"
            );
        }
        let sheet = fs::read_to_string(csv)?;
        let responses = answers(&samples, &sheet, &names, cfg.boxes_only)?;
        let mut report = grade(&samples, &responses, cfg.boxes_only, cfg.min_iou);
        report["config"] = json!(cfg);
        report["responses_sha256"] = json!(format!("{:x}", Sha256::digest(sheet.as_bytes())));
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let stage = tempfile::tempdir_in(parent)?;
        let pics = stage.path().join("frames");
        fs::create_dir(&pics)?;
        write(&stage.path().join("config.json"), &cfg)?;
        let mut csv = format!("{HEADER}\n");
        for s in &samples {
            let p = pics.join(format!("{}.png", s.key));
            fs::copy(s.original(&src)?, &p)?;
            ensure!(install::sha(&p)? == s.sha, "Copy mismatch");
            csv.push_str(&format!("{},,,,,\n", s.key));
        }
        fs::write(stage.path().join("responses.csv"), csv)?;
        ensure!(!out.exists(), "Destination already in use");
        fs::rename(stage.path(), out)?;
        println!(
            "{} original images. Enter {} and integer coordinates per object or one empty or unclear row.",
            samples.len(),
            if cfg.boxes_only {
                "object"
            } else {
                "a class key or ? for a visible object of unknown identity"
            }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rect(x: u32) -> Object {
        Object {
            class: "hero_1".into(),
            rect: [x, 0, x + 100, 100],
        }
    }
    fn frame() -> Sample {
        Sample {
            key: "one".into(),
            frame: "f000000".into(),
            group: "match-1".into(),
            split: "train".into(),
            sha: "x".into(),
            size: 320,
            expected: vec![rect(1)],
        }
    }
    fn score_mixed(rows: &str, boxes: Vec<Object>) -> Result<Value> {
        let cases = [Sample {
            expected: boxes,
            ..frame()
        }];
        let keys = ["hero_1".into(), "hero_2".into()];
        let response = answers(&cases, &format!("{HEADER}\n{rows}"), &keys, false)?;
        Ok(grade(&cases, &response, false, 0.9))
    }
    #[test]
    fn report_partial_identity_without_scoring_skipped_frames() -> Result<()> {
        let v = score_mixed(
            "one,hero_2,1,0,101,100\none,?,120,0,220,100\none,hero_1,232,0,290,100",
            vec![rect(1), rect(120), rect(210)],
        )?;
        let split = &v["classes_by_split"]["train"];
        let x = &split["by_export_class"]["hero_1"];
        assert_eq!(x["boxes"], 3);
        assert_eq!(x["different"]["hero_2"], 1);
        assert_eq!(x["unknown"], 1);
        assert_eq!(x["unmatched"], 1);
        assert_eq!(x["same"], 0);
        assert_eq!(split["unmatched_answers"]["hero_1"], 1);
        assert_eq!(v["summary"]["unclear_frames"], 1);
        assert_eq!(v["summary"]["paired_boxes"], 0);
        assert_eq!(v["comparison"]["geometry"]["paired_boxes"], 2);
        Ok(())
    }

    #[test]
    fn competing_geometry_does_not_assign_per_class_credit() -> Result<()> {
        for (answers, expected, count) in [
            (
                "one,hero_1,1,0,101,100\none,hero_2,2,0,102,100",
                vec![rect(1)],
                1,
            ),
            ("one,hero_2,1,0,101,100", vec![rect(1), rect(2)], 1),
            (
                "one,hero_1,1,0,101,100\none,hero_1,2,0,102,100",
                vec![rect(1), rect(2)],
                2,
            ),
        ] {
            let v = score_mixed(answers, expected)?;
            let x = &v["classes_by_split"]["train"]["by_export_class"]["hero_1"];
            assert_eq!(x["ambiguous"], count);
            assert_eq!(x["same"], 0);
            assert_eq!(x["different"], json!({}));
            assert_eq!(v["comparison"]["geometry"]["paired_boxes"], count);
        }
        Ok(())
    }

    #[test]
    fn class_signals_separate_splits_and_no_judgement_from_empty() {
        let cases = [
            frame(),
            Sample {
                key: "two".into(),
                split: "val".into(),
                ..frame()
            },
            Sample {
                key: "three".into(),
                ..frame()
            },
        ];
        let responses = Map::from([
            ("one".into(), Answer::Unclear),
            (
                "two".into(),
                Answer::Boxes(vec![Object {
                    class: "object".into(),
                    ..rect(1)
                }]),
            ),
            ("three".into(), Answer::Empty),
        ]);
        let v = grade(&cases, &responses, true, 0.9);
        let x = &v["classes_by_split"]["train"]["by_export_class"]["hero_1"];
        assert_eq!(x["boxes"], 2);
        assert_eq!(x["skipped"], 1);
        assert_eq!(x["unmatched"], 1);
        let y = &v["classes_by_split"]["val"]["by_export_class"]["hero_1"];
        assert_eq!(y["boxes"], 1);
        assert_eq!(y["geometry_only"], 1);
        assert_eq!(y["same"], 0);
        assert_eq!(y["different"], json!({}));
        assert_eq!(v["comparison"]["geometry"]["unclear_frames"], 1);
    }

    #[test]
    fn unsure_name_preserves_all_geometry_but_never_earns_class_credit() -> Result<()> {
        let v = score_mixed(
            "one,?,1,0,101,100\none,hero_1,151,0,251,100",
            vec![rect(1), rect(151)],
        )?;
        assert_eq!(v["summary"]["unclear_frames"], 1);
        assert_eq!(v["summary"]["paired_boxes"], 0);
        let c = &v["comparison"];
        assert_eq!(c["geometry"]["paired_boxes"], 2);
        assert_eq!(c["geometry"]["agreed_frames"], 1);
        assert_eq!(c["unknown_class_boxes"], 1);
        assert_eq!(c["class_lists_compared"], 0);
        let q = &v["details"][0]["comparison"];
        assert!(q["geometry_pairs"][0]["same_class"].is_null());
        assert_eq!(q["geometry_pairs"][1]["same_class"], true);
        assert!(q["same_class_list"].is_null());
        assert!(score_mixed("one,?,,,,", vec![rect(1)]).is_err());
        assert!(
            answers(
                &[frame()],
                &format!("{HEADER}\none,?,1,0,101,100"),
                &[],
                true
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn no_boxes_reported_is_distinct_from_no_judgement() -> Result<()> {
        let v = score_mixed("one,unclear,,,,", vec![rect(1)])?;
        let q = &v["comparison"];
        assert_eq!(q["geometry"]["unclear_frames"], 1);
        assert_eq!(q["count_disagreements"], 0);
        assert_eq!(q["class_lists_compared"], 0);
        let v = score_mixed("one,empty,,,,", vec![rect(1)])?;
        assert_eq!(v["comparison"]["count_disagreements"], 1);
        assert_eq!(v["comparison"]["geometry"]["export_only"], 1);
        assert_eq!(v["details"][0]["comparison"]["unpaired_export"], json!([0]));
        let empty = score_mixed("one,empty,,,,", Vec::new())?;
        assert_eq!(empty["comparison"]["geometry"]["agreed_empty"], 1);
        Ok(())
    }
    #[test]
    fn preserve_multiplicity_and_detect_swapped_classes() -> Result<()> {
        let mut second = rect(150);
        second.class = "hero_2".into();
        let rows = "one,hero_2,0,0,100,100\none,hero_1,150,0,250,100";
        let v = score_mixed(rows, vec![rect(0), second])?;
        assert_eq!(v["summary"]["disputed_frames"], 1);
        assert_eq!(v["comparison"]["same_class_lists"], 1);
        assert_eq!(v["comparison"]["same_geometry_different_labels"], 1);
        assert_eq!(
            v["details"][0]["comparison"]["geometry_pairs"][0]["same_class"],
            false
        );
        let v = score_mixed(rows, vec![rect(0), rect(150)])?;
        assert_eq!(v["comparison"]["same_class_lists"], 0);
        assert_eq!(v["summary"]["paired_boxes"], 1);
        Ok(())
    }
    #[test]
    fn do_not_promote_or_force_a_below_threshold_overlap() -> Result<()> {
        let rows = "one,hero_1,2,1,112,96";
        let v = score_mixed(rows, vec![rect(10)])?;
        let c = &v["details"][0]["comparison"];
        assert_eq!(c["geometry_agrees"], false);
        assert_eq!(c["unpaired_export"], json!([0]));
        assert_eq!(c["unpaired_review"], json!([0]));
        let link = &c["inspect_overlap"];
        assert_eq!(link["edge_delta_px"], json!([-8, 1, 2, -4]));
        assert!(link["iou"].as_f64().unwrap() < 0.9);
        assert_eq!(v["comparison"]["geometry"]["paired_boxes"], 0);
        for cases in [vec![rect(150)], vec![rect(10), rect(50)]] {
            let v = score_mixed(rows, cases)?;
            assert!(v["details"][0]["comparison"]["inspect_overlap"].is_null());
        }
        Ok(())
    }
    #[test]
    fn one_to_one_even_in_crowds() {
        let a = [rect(5), rect(11)];
        let b = [rect(6), rect(1)];
        assert_eq!(pairs(&a, &b, false, 0.9).len(), 2);
        assert_eq!(pairs(&a, &b[..1], false, 0.9).len(), 1);
        let mut x = rect(5);
        x.class = "hero_2".into();
        assert!(pairs(&a, std::slice::from_ref(&x), false, 0.9).is_empty());
        assert_eq!(pairs(&a, &[x], true, 0.9).len(), 1);
        assert!(pairs(&a, &[rect(100)], false, 0.9).is_empty());
    }
    #[test]
    fn only_explicit_empty_is_a_negative() -> Result<()> {
        let mut s = frame();
        s.expected.clear();
        let cases = [s];
        let input = |r: &str| answers(&cases, &format!("{HEADER}\n{r}"), &[], true);
        for bad in [
            "",
            "one,,,,,",
            "one,empty,1,,,",
            "two,empty,,,,",
            "one,object,5,0,350,2",
            "one,object,5,0,2,9",
            "one,object,0,1,6,9\none,object,0,1,6,9",
            "one,empty,,,,\none,object,0,1,6,9",
            "one,unclear,,,,\none,empty,,,,",
            "one,hero_2,0,1,6,9",
        ] {
            assert!(input(bad).is_err(), "{bad}");
        }
        let check = |v: &str| -> Result<Value> {
            Ok(grade(&cases, &input(v)?, true, 0.9)["summary"].clone())
        };
        assert_eq!(check("one,empty,,,,")?["agreed_empty"], 1);
        assert_eq!(check("one,unclear,,,,")?["unclear_frames"], 1);
        assert_eq!(check("one,object,0,0,320,20")?["reviewer_only"], 1);
        Ok(())
    }
    #[test]
    fn class_mismatch_and_omission_are_disputes() -> Result<()> {
        let cases = [frame()];
        let response = |s: &str| -> Result<Value> {
            let v = answers(
                &cases,
                &format!("{HEADER}\none,{s}"),
                &["hero_1".into(), "hero_2".into()],
                false,
            )?;
            Ok(grade(&cases, &v, false, 0.9)["summary"].clone())
        };
        assert_eq!(response("hero_1,1,0,101,100")?["agreed_frames"], 1);
        assert_eq!(response("hero_2,1,0,101,100")?["disputed_frames"], 1);
        assert_eq!(response("empty,,,,")?["export_only"], 1);
        assert_eq!(response("hero_1,100,0,200,100")?["paired_boxes"], 0);
        let cfg = Config {
            split: "both".into(),
            limit: 2,
            seed: 0,
            clock_only: false,
            boxes_only: false,
            min_iou: 0.9,
            audit: String::new(),
            classes: String::new(),
        };
        assert!(!cfg.accepts("test") && cfg.accepts("train") && cfg.accepts("val"));
        Ok(())
    }
}
