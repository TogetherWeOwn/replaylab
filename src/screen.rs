//! Conservative pilot screen. Withhold an entire training scene for any
//! low-support object, including its paired views. Never prune evaluation.
use crate::{
    dataset::{Batch, Sample},
    *,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(clap::Args)]
pub struct Screen {
    /// A single manifest or the folder containing clean, hud and mixed manifests.
    pub input: PathBuf,
    pub out: PathBuf,
    /// Use the smallest intended output size for shared comparisons.
    #[arg(long, default_value_t = 320)]
    pub size: u32,
    /// Minimum short side in exported pixels.
    #[arg(long, default_value_t = 8)]
    pub min_side: u32,
    /// Estimated visible mask area after letterboxing.
    #[arg(long, default_value_t = 64)]
    pub min_visible: u32,
    /// Minimum fraction of the box filled by visible instance pixels.
    #[arg(long, default_value_t = 0.08)]
    pub min_fill: f64,
}
fn issues(s: &Sample, wh: (u32, u32), a: &Screen) -> Vec<serde_json::Value> {
    let (w, h) = wh;
    let (nw, nh, _, _) = dataset::letter(w, h, a.size);
    let sx = nw as f64 / w as f64;
    let sy = nh as f64 / h as f64;
    s.objects.iter().filter_map(|obj| {
        let [l,t,r,b] = obj.bbox;
        let width=(r-l) as f64;
        let height=(b-t) as f64;
        let side=(width*sx).min(height*sy);
        let vis=(s.evidence=="synthetic_mask").then_some(obj.pixels as f64*sx*sy);
        let fill=vis.map(|v| v/(width*height*sx*sy));
        let mut flags=Vec::new();
        if side < a.min_side as f64 {flags.push("short_side")}
        if vis.is_some_and(|p| p<a.min_visible as f64) {flags.push("few_visible_pixels")}
        if fill.is_some_and(|p| p<a.min_fill) {flags.push("sparse_mask")}
        (!flags.is_empty()).then(|| json!({"class":obj.class,"id":obj.id,"view":s.view,"short_px":side,"estimated_visible_px":vis,"fill":fill,"flags":flags}))
    }).collect()
}
fn compare(first: &Batch, other: &Batch) -> Result<()> {
    ensure!(
        first.classes == other.classes && first.samples.len() == other.samples.len(),
        "Different source batches"
    );
    for (x, y) in first.samples.iter().zip(&other.samples) {
        let by_id = |s: &Sample| {
            s.objects
                .iter()
                .map(|o| (o.id, o.class.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let mx = by_id(x);
        let my = by_id(y);
        ensure!(
            x.group == y.group
                && x.split == y.split
                && (x.hash == y.hash
                    || (x.split == "train"
                        && x.evidence == "synthetic_mask"
                        && y.evidence == "synthetic_mask"
                        && x.view != y.view
                        && x.image.parent().and_then(Path::file_name).is_some()
                        && x.image.parent().and_then(Path::file_name)
                            == y.image.parent().and_then(Path::file_name)
                        && mx.iter().all(|(id, k)| my.get(id).is_none_or(|v| k == v)))),
            "Mismatched paired views or evaluation images"
        );
    }
    Ok(())
}
pub fn run(a: Screen) -> Result<()> {
    ensure!(
        matches!(a.size, 320 | 640) && a.min_side <= a.size && (0.0..=1.0).contains(&a.min_fill),
        "Invalid screening parameters"
    );
    ensure!(!a.out.exists(), "Use a fresh output directory");
    let mut inputs = Vec::<(&str, Batch)>::new();
    if a.input.is_dir() {
        for n in ["hud", "clean", "mixed"] {
            inputs.push((n, read(&a.input.join(format!("{n}.json")))?));
        }
    } else {
        inputs.push(("kept", read(&a.input)?));
    }
    let first = &inputs[0].1;
    let mut held = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut flags = Vec::new();
    let mut flagged_eval = BTreeSet::new();
    let mut valid = BTreeMap::new();
    for (name, b) in &inputs {
        dataset::groups(b)?;
        compare(first, b)?;
        for (i, s) in b.samples.iter().enumerate() {
            if let Some((j, prior)) = valid.get(&s.hash) {
                ensure!(
                    i == *j && serde_json::to_value(s)? == *prior,
                    "Inconsistent evidence for the same image"
                );
                continue;
            }
            valid.insert(s.hash.clone(), (i, serde_json::to_value(s)?));
            ensure!(install::sha(&s.image)? == s.hash, "Image changed at {i}");
            let dim = image::image_dimensions(&s.image)?;
            dataset::validate(s, dim, a.size).with_context(|| format!("Scene {i}"))?;
            let problems = issues(s, dim, &a);
            if problems.is_empty() {
                continue;
            }
            let training = s.split == "train";
            if training {
                held.insert(i);
            } else {
                flagged_eval.insert(i);
            }
            seen.insert(i);
            flags.push(json!({"index":i,"manifest":name,"image_sha256":s.hash,"group":s.group,"split":s.split,
                "action":if training{"withhold_all_views"}else{"keep_fixed_evaluation"},"objects":problems}));
        }
    }
    let parent = a
        .out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = tempfile::tempdir_in(parent)?;
    for (n, b) in &inputs {
        let keep = Batch {
            classes: b.classes.clone(),
            samples: b
                .samples
                .iter()
                .enumerate()
                .filter(|(i, _)| !held.contains(i))
                .map(|(_, x)| x.clone())
                .collect(),
        };
        if !keep.samples.is_empty() {
            write(&tmp.path().join(format!("{n}.json")), &keep)?;
        }
    }
    let kept = first.samples.len() - held.len();
    write(
        &tmp.path().join("screening.json"),
        &json!({"frames":first.samples.len(),"kept":kept,"flagged_scenes":seen.len(),"held_training_indices":held,"flagged_eval_indices":flagged_eval,"size":a.size,"min_side":a.min_side,"min_visible":a.min_visible,"min_fill":a.min_fill,"issues":flags,"quality_guarantee":false}),
    )?;
    fs::rename(tmp.path(), &a.out)?;
    println!(
        "Kept {kept} scenes. Held {} entire training scenes. {} evaluation scenes flagged and retained.",
        held.len(),
        flagged_eval.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dataset::Item;
    #[test]
    fn screen_holds_whole_scenes_keeps_fixed_eval() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = d.path().join("input.json");
        let out = d.path().join("result");
        let mut b = Batch {
            classes: vec!["hero_1".into(), "hero_5".into()],
            samples: Vec::new(),
        };
        for i in 0..4 {
            let path = d.path().join(format!("{i}.png"));
            image::RgbImage::from_pixel(640, 360, image::Rgb([i, 0, 123])).save(&path)?;
            b.samples.push(Sample {
                group: format!("group-{i}"),
                split: if i < 2 { "train" } else { "test" }.into(),
                view: "hud".into(),
                image: path.clone(),
                hash: install::sha(&path)?,
                evidence: "reviewed".into(),
                origin: None,
                mask: None,
                mask_hash: None,
                mask_excludes: BTreeMap::new(),
                reviewed_sizes: vec![320, 640],
                objects: vec![
                    Item {
                        id: 1,
                        class: "hero_1".into(),
                        bbox: [10, 10, 120, 180],
                        pixels: 0,
                        team: None,
                        relation: None,
                    },
                    Item {
                        id: 2,
                        class: "hero_5".into(),
                        bbox: [140, 10, if i % 2 == 0 { 146 } else { 190 }, 50],
                        pixels: 0,
                        team: None,
                        relation: None,
                    },
                ],
            });
        }
        let a = Screen {
            input: p.clone(),
            out: out.clone(),
            size: 320,
            min_side: 8,
            min_visible: 64,
            min_fill: 0.08,
        };
        let mut synthetic = b.samples[1].clone();
        synthetic.evidence = "synthetic_mask".into();
        synthetic.objects[0].pixels = 48;
        synthetic.objects[1].pixels = 300;
        let problem = issues(&synthetic, (640, 360), &a);
        assert_eq!(problem.len(), 1);
        assert_eq!(
            problem[0]["flags"],
            json!(["few_visible_pixels", "sparse_mask"])
        );
        write(&p, &b)?;
        run(a)?;
        let kept: Batch = read(&out.join("kept.json"))?;
        assert_eq!(kept.samples.len(), 3);
        assert!(kept.samples.iter().all(|s| s.objects.len() == 2));
        let result: serde_json::Value = read(&out.join("screening.json"))?;
        assert_eq!(result["held_training_indices"], json!([0]));
        assert_eq!(result["flagged_eval_indices"], json!([2]));
        Ok(())
    }
}
