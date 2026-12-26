//! Look for visually repeated scenes and objects even when PNG hashes differ.
//! Only emits review candidates. The test split is never used for selection.
use super::{Label, Row};
use crate::*;
use image::{RgbImage, imageops};
use serde_json::json;
use std::{
    collections::BinaryHeap,
    io::{BufRead, BufReader},
};

#[derive(clap::Args)]
pub struct Similar {
    /// Rescan this export before comparing train and validation pixels.
    pub dataset: PathBuf,
    /// New directory for the report and optional side by side images.
    pub out: PathBuf,
    /// Upper bound for average per-channel change, in 8-bit RGB levels.
    #[arg(long, default_value_t = 9)]
    max_mae: u32,
    /// Maximum Hamming distance of two 64-bit horizontal difference hashes.
    #[arg(long, default_value_t = 18)]
    max_bits: u32,
    /// Limit examples per section. Totals always cover all qualifying pairs.
    #[arg(long, default_value_t = 48)]
    limit: usize,
    /// Also save unannotated comparison pairs outside the dataset.
    #[arg(long)]
    preview: bool,
    #[arg(long)]
    require_clock_proof: bool,
}
const N: usize = 16 * 16 * 3;
const D: usize = 8;
#[derive(Clone)]
struct Sketch {
    rgb: [u8; N],
    edges: u64,
    bounds: [i32; D],
}
fn sketch(im: &RgbImage) -> Sketch {
    let rgb: [u8; N] = imageops::thumbnail(im, 16, 16)
        .into_raw()
        .try_into()
        .unwrap();
    let mut bounds = [0i32; D];
    for (i, p) in rgb.chunks_exact(3).enumerate() {
        let [r, g, b] = [p[0], p[1], p[2]].map(i32::from);
        let y = r + g + b;
        let xsign = if i % 16 < 8 { 1 } else { -1 };
        let ysign = if i / 16 < 8 { 1 } else { -1 };
        let mid = if (4..12).contains(&(i % 16)) && (4..12).contains(&(i / 16)) {
            1
        } else {
            -1
        };
        let proj = [
            y,
            r - g - b,
            g - b - r,
            b - r - g,
            xsign * y,
            ysign * y,
            xsign * ysign * y,
            mid * y,
        ];
        for (total, z) in bounds.iter_mut().zip(proj) {
            *total += z;
        }
    }
    let small = imageops::thumbnail(im, 9, 8);
    let gray = |x, y| {
        let [r, g, b] = small.get_pixel(x, y).0.map(u32::from);
        (299 * r + 587 * g + 114 * b + 500) / 1000
    };
    let mut edges = 0;
    for y in 0..8 {
        for x in 0..8 {
            edges = (edges << 1) | u64::from(gray(x + 1, y) > gray(x, y));
        }
    }
    Sketch { rgb, edges, bounds }
}
#[derive(Clone, Serialize)]
struct Record {
    id: String,
    split: String,
    group: String,
    classes: Vec<String>,
    rect: [u32; 4],
    object: Option<u16>,
    sha256: String,
}
struct Subject {
    record: Record,
    pixels: Sketch,
}
fn collect(root: &Path, num_classes: usize) -> Result<[Vec<Subject>; 2]> {
    let mut frames = Vec::new();
    let mut objects = Vec::new();
    let audit = BufReader::new(fs::File::open(root.join("audit.jsonl"))?);
    for line in audit.lines() {
        let row: Row = serde_json::from_str(&line?)?;
        if row.split == "test" {
            continue;
        }
        ensure!(
            matches!(row.split.as_str(), "train" | "val"),
            "Unexpected split"
        );
        let p = root
            .join("images")
            .join(&row.split)
            .join(format!("{}.png", row.id));
        let txt = root
            .join("labels")
            .join(&row.split)
            .join(format!("{}.txt", row.id));
        ensure!(
            install::sha(&p)? == row.output && install::sha(&txt)? == row.label_sha256,
            "Export changed"
        );
        let im = image::open(&p)?.into_rgb8();
        let [w, h] = row.source_dimensions;
        let (nw, nh, x, y) = dataset::letter(w, h, row.size);
        let mut classes = row
            .objects
            .iter()
            .map(|ob| ob.class.clone())
            .collect::<Vec<_>>();
        classes.sort();
        let frame = Record {
            id: row.id.clone(),
            split: row.split,
            group: row.group,
            classes,
            rect: [x, y, x + nw, y + nh],
            object: None,
            sha256: row.output,
        };
        let lines = fs::read_to_string(txt)?;
        ensure!(
            lines.lines().count() == row.objects.len(),
            "Incomplete frame"
        );
        for (ob, line) in row.objects.iter().zip(lines.lines()) {
            let rect = Label::parse(line, num_classes)?.rect(row.size, row.size);
            let [l, t, r, b] = rect;
            let pixels = sketch(&imageops::crop_imm(&im, l, t, r - l, b - t).to_image());
            objects.push(Subject {
                record: Record {
                    rect,
                    object: Some(ob.id),
                    classes: vec![ob.class.clone()],
                    ..frame.clone()
                },
                pixels,
            });
        }
        let pixels = sketch(&imageops::crop_imm(&im, x, y, nw, nh).to_image());
        frames.push(Subject {
            record: frame,
            pixels,
        });
    }
    Ok([frames, objects])
}

// Every projection coefficient is +1 or -1. By the triangle inequality,
// a projection difference greater than the RGB budget rules out a pair.
// The index rejects only such pairs. The exact pass still compares pixels.
fn index(nodes: &mut [usize], data: &[Subject], level: usize) {
    if nodes.len() <= 16 {
        return;
    }
    let axis = level % D;
    let (a, _, b) =
        nodes.select_nth_unstable_by_key(nodes.len() / 2, |&i| (data[i].pixels.bounds[axis], i));
    index(a, data, level + 1);
    index(b, data, level + 1);
}
fn possible(
    nodes: &[usize],
    data: &[Subject],
    query: &Sketch,
    budget: u32,
    level: usize,
    f: &mut impl FnMut(usize),
) {
    if nodes.len() <= 16 {
        for &i in nodes {
            f(i);
        }
        return;
    }
    let axis = level % D;
    let mid = nodes.len() / 2;
    let i = nodes[mid];
    let d = query.bounds[axis] - data[i].pixels.bounds[axis];
    if d <= budget as i32 {
        possible(&nodes[..mid], data, query, budget, level + 1, f);
    }
    if d.unsigned_abs() <= budget {
        f(i);
    }
    if d >= -(budget as i32) {
        possible(&nodes[mid + 1..], data, query, budget, level + 1, f);
    }
}
#[derive(Default)]
struct Matches {
    count: u64,
    cross_split: u64,
    different_classes: u64,
    same_group: u64,
    examples: BinaryHeap<(bool, bool, u32, u32, usize, usize)>,
}
fn compare(data: &[Subject], mae: u32, bits: u32, limit: usize) -> Matches {
    let max_sum = mae * N as u32;
    let mut ids: Vec<_> = (0..data.len()).collect();
    index(&mut ids, data, 0);
    let mut saved = Matches::default();
    for (i, p) in data.iter().enumerate() {
        possible(&ids, data, &p.pixels, max_sum, 0, &mut |j| {
            if j >= i {
                return;
            }
            let q = &data[j];
            if p.record.id == q.record.id {
                return;
            }
            let h = (p.pixels.edges ^ q.pixels.edges).count_ones();
            if h > bits
                || p.pixels
                    .bounds
                    .iter()
                    .zip(q.pixels.bounds)
                    .any(|(x, y)| x.abs_diff(y) > max_sum)
            {
                return;
            }
            let mut sum = 0;
            for (a, b) in p.pixels.rgb.iter().zip(&q.pixels.rgb) {
                sum += u32::from(a.abs_diff(*b));
                if sum > max_sum {
                    return;
                }
            }
            let same = p.record.split == q.record.split;
            let labels = p.record.classes == q.record.classes;
            saved.count += 1;
            saved.cross_split += u64::from(!same);
            saved.different_classes += u64::from(!labels);
            saved.same_group += u64::from(p.record.group == q.record.group);
            saved.examples.push((same, labels, sum, h, j, i));
            if saved.examples.len() > limit {
                saved.examples.pop();
            }
        });
    }
    saved
}

fn card(root: &Path, subjects: [&Record; 2], out: &Path) -> Result<()> {
    let mut panel = RgbImage::from_pixel(804, 264, image::Rgb([25, 35, 48]));
    for (i, r) in subjects.into_iter().enumerate() {
        let path = root
            .join("images")
            .join(&r.split)
            .join(format!("{}.png", r.id));
        ensure!(install::sha(&path)? == r.sha256, "Image changed");
        let [l, t, b, d] = r.rect;
        let part = image::open(path)?
            .crop_imm(l, t, b - l, d - t)
            .resize(400, 264, imageops::FilterType::Lanczos3)
            .into_rgb8();
        let x = 404 * i as u32 + (400 - part.width()) / 2;
        let y = (264 - part.height()) / 2;
        imageops::replace(&mut panel, &part, x.into(), y.into());
    }
    panel.save(out)?;
    Ok(())
}
pub fn run(args: Similar) -> Result<()> {
    ensure!(
        args.max_mae <= 32 && args.max_bits <= 64 && (1..=1000).contains(&args.limit),
        "Use 0..32 RGB levels, 0..64 bits, 1..1000 examples"
    );
    let root = args.dataset.canonicalize()?;
    let out = &args.out;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    ensure!(
        !out.exists() && !parent.starts_with(&root),
        "Select a new folder outside the dataset"
    );
    let audit = root.join("audit.jsonl");
    let digest = install::sha(&audit)?;
    let classes = install::sha(&root.join("classes.json"))?;
    super::coverage_report(&root, args.require_clock_proof)?;
    let names: Vec<String> = read(&root.join("classes.json"))?;
    let subjects = collect(&root, names.len())?;
    let staging = tempfile::Builder::new()
        .prefix("similar-")
        .tempdir_in(parent)?;
    let mut report = json!({"audit_sha256":digest,"classes_sha256":classes,
      "max_mae":args.max_mae,"max_bits":args.max_bits,"example_limit_per_section":args.limit,
      "clock_only":args.require_clock_proof,"splits":["train","val"],"review_only":true,
      "method":"Mean absolute difference at 16 by 16 RGB and horizontal difference hash on luminance. Compare different images. Exclude padding. Full frame labels are sorted multisets. A match can be intentional."
    });
    for (kind, data) in ["frames", "boxes"].into_iter().zip(subjects) {
        let found = compare(&data, args.max_mae, args.max_bits, args.limit);
        let mut examples = Vec::new();
        for (i, (same_split, same_classes, sum, h, left, right)) in
            found.examples.into_sorted_vec().into_iter().enumerate()
        {
            let pair = [&data[left].record, &data[right].record];
            let preview = args.preview.then(|| format!("{kind}-{:05}.png", i + 1));
            if let Some(name) = &preview {
                card(&root, pair, &staging.path().join(name))?;
            }
            examples.push(json!({"cross_split":!same_split,"different_classes":!same_classes,"mae":f64::from(sum)/N as f64,"bits":h,"pair":pair,"preview":preview}));
        }
        report[kind] = json!({"compared_items":data.len(),"flagged_pairs":found.count,"cross_split":found.cross_split,
            "different_classes":found.different_classes,"same_group":found.same_group,"examples":examples});
        println!(
            "{kind}  {} items, {} candidates, {} across splits, {} with different class lists",
            data.len(),
            found.count,
            found.cross_split,
            found.different_classes
        );
    }
    ensure!(
        digest == install::sha(&audit)? && classes == install::sha(&root.join("classes.json"))?,
        "Source changed"
    );
    write(&staging.path().join("similar.json"), &report)?;
    ensure!(!out.exists(), "Destination already in use");
    fs::rename(staging.path(), out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ex(id: usize, img: &RgbImage) -> Subject {
        Subject {
            record: Record {
                id: id.to_string(),
                split: if id % 3 == 1 { "val" } else { "train" }.into(),
                group: format!("group{}", id % 3),
                classes: vec![format!("hero_{}", id % 2)],
                object: Some(1),
                rect: [0, 0, img.width(), img.height()],
                sha256: String::new(),
            },
            pixels: sketch(img),
        }
    }
    #[test]
    fn exact_boundary_and_cross_split_prioritized() {
        let v: Vec<_> = [0, 5, 9, 10, 153]
            .into_iter()
            .enumerate()
            .map(|(i, x)| ex(i, &RgbImage::from_pixel(8, 5, image::Rgb([x; 3]))))
            .collect();
        let m = compare(&v, 9, 0, 1);
        assert_eq!(
            (
                m.count,
                m.cross_split,
                m.different_classes,
                m.examples.len()
            ),
            (5, 3, 3, 1)
        );
        assert_eq!(m.examples.peek().map(|t| (t.0, t.1)), Some((false, false)));
        assert_eq!(compare(&v, 0, 64, 100).count, 0);
    }
    #[test]
    fn skip_comparisons_inside_one_photo_and_detect_a_relabel() {
        let a = RgbImage::from_fn(81, 42, |x, y| image::Rgb([x as u8, y as u8, 4]));
        let mut v = vec![ex(0, &a), ex(0, &a)];
        assert_eq!(compare(&v, 0, 0, 8).count, 0);
        v.push(ex(1, &a));
        let m = compare(&v, 0, 0, 8);
        assert_eq!((m.count, m.different_classes, m.cross_split), (2, 2, 2));
    }
    #[test]
    fn search_agrees_with_exhaustive_scan_on_repeated_and_noisy_textures() {
        let v: Vec<_> = (0..180)
            .map(|i| {
                let img = RgbImage::from_fn(43, 38, |x, y| {
                    let k = i as u32 % 15;
                    image::Rgb([
                        ((x * k + y + 3 * k) % 200 + i as u32 / 15) as u8,
                        ((y * k + (x / 5)) % 251) as u8,
                        (x % 16 * k) as u8,
                    ])
                });
                ex(i, &img)
            })
            .collect();
        for (mae, bits) in [(0, 0), (2, 12), (9, 18), (20, 64)] {
            let mut n = 0;
            for (i, p) in v.iter().enumerate() {
                for q in &v[..i] {
                    let bits_real = (p.pixels.edges ^ q.pixels.edges).count_ones();
                    let sum: u32 = p
                        .pixels
                        .rgb
                        .iter()
                        .zip(&q.pixels.rgb)
                        .map(|(a, b)| u32::from(a.abs_diff(*b)))
                        .sum();
                    n += u64::from(sum <= mae * N as u32 && bits_real <= bits);
                }
            }
            assert_eq!(compare(&v, mae, bits, 2).count, n);
        }
    }
}
