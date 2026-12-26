//! Aggregate positions with equal weight per match. A paired camera counts once.
use super::{
    capture::save,
    document,
    hero::{Config, Job, inspect},
    plan::vector,
    tracks::{Event, Track},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
const CELL: i32 = 512;

#[derive(clap::Args)]
pub(crate) struct HeroHeatmap {
    /// Track files or folders of tracks. With --captures, pass hero-batch folders.
    #[arg(required=true,num_args=1..)]
    paths: Vec<PathBuf>,
    /// New folder for the map and distributions.
    #[arg(long)]
    out: PathBuf,
    /// Use measured spectator cameras. Otherwise use recorded eye angles.
    #[arg(long)]
    captures: bool,
    #[arg(long)]
    client: Option<u32>,
    #[arg(long)]
    hero: Option<u32>,
    #[arg(long,value_parser=clap::value_parser!(u8).range(2..=3))]
    team: Option<u8>,
    #[arg(long, default_value_t = 256)]
    samples: usize,
    #[arg(long, default_value_t = 42)]
    seed: i64,
}
#[derive(Clone, Copy, PartialEq, Serialize)]
struct Observation {
    #[serde(rename = "match")]
    mid: u32,
    client: u32,
    #[serde(flatten)]
    event: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    camera: Option<[f64; 7]>,
}
#[derive(Default)]
struct Cell {
    n: usize,
    w: f64,
    cos: f64,
    sin: f64,
    pitch: f64,
    matches: BTreeSet<u32>,
}
struct Sampler(u64);
impl Sampler {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut v = self.0;
        v = (v ^ (v >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        v = (v ^ (v >> 27)).wrapping_mul(0x94D049BB133111EB);
        ((u128::from(v ^ (v >> 31)) * n as u128) >> 64) as usize
    }
}
type Bin = (i32, i32, i32, i32, i32);
#[derive(Default)]
struct Distribution {
    cells: BTreeMap<(i32, i32), Cell>,
    angles: BTreeMap<(i32, i32), f64>,
    joint: BTreeMap<Bin, f64>,
    clients: BTreeMap<u32, usize>,
    matches: BTreeMap<u32, usize>,
    reservoirs: Vec<Vec<Observation>>,
}
impl Distribution {
    fn add(&mut self, mut group: Vec<Observation>, rng: &mut Sampler, count: usize) -> Result<()> {
        let Some(first) = group.first() else {
            return Ok(());
        };
        ensure!(
            self.matches.insert(first.mid, group.len()).is_none(),
            "Duplicate match {}",
            first.mid
        );
        *self.clients.entry(first.client).or_default() += 1;
        let w = 1. / group.len() as f64;
        for e in &group {
            let [x, y, z] = e
                .event
                .subject
                .origin
                .map(|v| (v / f64::from(CELL)).floor() as i32);
            let [p, a] = e.camera.map_or(e.event.subject.eye, |v| [v[3], v[4]]);
            let pitch = (p + 180.).rem_euclid(360.) - 180.;
            let yaw = a.rem_euclid(360.);
            let (sin, cos) = yaw.to_radians().sin_cos();
            let cell = self.cells.entry((x, y)).or_default();
            cell.n += 1;
            cell.w += w;
            cell.cos += w * cos;
            cell.sin += w * sin;
            cell.pitch += w * pitch;
            cell.matches.insert(e.mid);
            let az = (yaw / 30.).floor() as i32;
            let el = (pitch / 10.).floor() as i32;
            *self.angles.entry((az, el)).or_default() += w;
            *self.joint.entry((x, y, z, az, el)).or_default() += w;
        }
        let size = group.len().min(count);
        for i in 0..size {
            let j = i + rng.below(group.len() - i);
            group.swap(i, j);
        }
        group.truncate(size);
        group.shrink_to_fit();
        self.reservoirs.push(group);
        Ok(())
    }
    fn finish(mut self, rng: &mut Sampler, args: &HeroHeatmap) -> Result<Value> {
        ensure!(!self.matches.is_empty(), "No matching observations");
        let n = self.matches.len() as f64;
        let mut examples = Vec::new();
        while !self.reservoirs.is_empty() && examples.len() < args.samples {
            let i = rng.below(self.reservoirs.len());
            examples.push(self.reservoirs[i].pop().context("Empty sample group")?);
            if self.reservoirs[i].is_empty() {
                self.reservoirs.swap_remove(i);
            }
        }
        let cells=self.cells.into_iter().map(|((x,y),c)|json!({
            "x":x,"y":y,"n":c.n,"matches":c.matches.len(),"weight":c.w/n,
            "yaw":c.sin.atan2(c.cos).to_degrees().rem_euclid(360.),"agreement":c.cos.hypot(c.sin)/c.w,"pitch":c.pitch/c.w
        })).collect::<Vec<_>>();
        let angles = self
            .angles
            .into_iter()
            .map(|((i, j), w)| (i * 30, j * 10, w / n))
            .collect::<Vec<_>>();
        let joint = self
            .joint
            .into_iter()
            .map(|((i, j, k, a, b), w)| (i, j, k, a * 30, b * 10, w / n))
            .collect::<Vec<_>>();
        Ok(
            json!({"schema":1,"source":if args.captures{"camera"}else{"eye"},"cell_size":CELL,"clients":self.clients,"matches":self.matches,
           "samples":self.matches.values().sum::<usize>(),"seed":args.seed,"examples":examples,"cells":cells,"angle_weights":angles,"joint_weights":joint}),
        )
    }
}
impl HeroHeatmap {
    fn accepts(&self, e: &Event) -> bool {
        self.hero.is_none_or(|id| e.subject.hero == id)
            && self.team.is_none_or(|team| e.subject.team == team)
    }
    fn read_captures(&self, stats: &mut Distribution, rng: &mut Sampler) -> Result<()> {
        let mut batches = BTreeMap::<u32, Vec<(&Path, Config)>>::new();
        for path in &self.paths {
            let config: Config = serde_json::from_value(document(&path.join("batch.json"))?)?;
            let h = &config.header;
            h.check()?;
            if self.client.is_none_or(|c| c == h.client) {
                batches.entry(h.mid).or_default().push((path, config));
            }
        }
        for (mid, paths) in batches {
            let mut rows = BTreeMap::new();
            let original = paths[0].1.header.clone();
            for (path, config) in paths {
                let client = config.header.client;
                ensure!(
                    config.header.recording == original.recording && client == original.client,
                    "Different recordings share match {mid}"
                );
                for entry in path.read_dir()? {
                    let entry = entry?;
                    let dir = entry.path();
                    if !dir.is_dir() || entry.file_name().to_string_lossy().starts_with(".follow-")
                    {
                        continue;
                    }
                    ensure!(!dir.is_symlink(), "Unexpected batch link");
                    let mut data = document(&dir.join("review.json"))?;
                    let job: Job = serde_json::from_value(data["job"].take())?;
                    ensure!(job.config == config, "Mixed capture batch");
                    let review = inspect(&dir, &job)?;
                    if review["status"] == "held" {
                        continue;
                    }
                    for (i, event) in job.events.into_iter().enumerate() {
                        if !self.accepts(&event) {
                            continue;
                        }
                        let camera = vector::<7>(&review["frames"][i]["frame"]["camera"])?;
                        ensure!(
                            camera.iter().all(|v| v.abs() <= 65536.),
                            "Invalid camera observation"
                        );
                        let sample = Observation {
                            mid,
                            client,
                            event,
                            camera: Some(camera),
                        };
                        let key = (event.tick, event.subject.entity);
                        ensure!(
                            rows.insert(key, sample).is_none_or(|old| old == sample),
                            "Conflicting camera samples"
                        );
                    }
                }
            }
            stats.add(rows.into_values().collect(), rng, self.samples)?;
        }
        Ok(())
    }
    fn read_tracks(&self, stats: &mut Distribution, rng: &mut Sampler) -> Result<()> {
        let mut paths = Vec::new();
        for p in &self.paths {
            if p.is_dir() {
                for entry in p.read_dir()? {
                    let path = entry?.path();
                    if path
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("jsonl"))
                    {
                        paths.push(path);
                    }
                }
            } else {
                paths.push(p.clone());
            }
        }
        paths.sort();
        for path in paths {
            let track = Track::open(&path)?;
            let mid = track.header.mid;
            let client = track.header.client;
            if self.client.is_some_and(|c| c != client) {
                continue;
            }
            let mut group = vec![];
            track.visit(|event| {
                if self.accepts(&event) {
                    group.push(Observation {
                        mid,
                        client,
                        event,
                        camera: None,
                    });
                }
                Ok(())
            })?;
            stats.add(group, rng, self.samples)?;
        }
        Ok(())
    }
    fn analyze(&self) -> Result<Value> {
        ensure!(
            (1..=10000).contains(&self.samples),
            "Choose 1 to 10000 examples"
        );
        let mut rng = Sampler(self.seed as u64);
        let mut stats = Distribution::default();
        if self.captures {
            self.read_captures(&mut stats, &mut rng)?;
        } else {
            self.read_tracks(&mut stats, &mut rng)?;
        }
        stats.finish(&mut rng, self)
    }
    pub fn run(self) -> Result<()> {
        let out = std::path::absolute(&self.out)?;
        ensure!(
            !out.try_exists()? && !self.out.is_symlink(),
            "Choose a new heatmap directory"
        );
        let data = self.analyze()?;
        let temp = tempfile::tempdir_in(out.parent().context("Missing heatmap parent")?)?;
        let stage = temp.path().join("map");
        fs::create_dir(&stage)?;
        save(&stage.join("distribution.json"), &data)?;
        save(&stage.join("examples.json"), &data["examples"])?;
        fs::write(stage.join("heatmap.svg"), svg(&data))?;
        fs::rename(stage, out)?;
        println!(
            "{} matches, {} samples, {} cells",
            data["matches"].as_object().unwrap().len(),
            data["samples"],
            data["cells"].as_array().unwrap().len()
        );
        Ok(())
    }
}

fn color(value: f64) -> String {
    let stops = [
        [28., 52., 84.],
        [34., 117., 166.],
        [51., 195., 186.],
        [205., 239., 177.],
        [255., 185., 87.],
    ];
    let u = value.clamp(0., 1.) * 4.;
    let i = (u as usize).min(3);
    let [r, g, b] = [0, 1, 2]
        .map(|c| (stops[i][c] + (stops[i + 1][c] - stops[i][c]) * (u - i as f64)).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}
fn svg(data: &Value) -> String {
    use std::fmt::Write;
    let title = if data["source"] == "eye" {
        "Recorded aim"
    } else {
        "Spectator camera"
    };
    let cells = data["cells"].as_array().unwrap();
    let matches = data["matches"].as_object().unwrap().len();
    let clients = data["clients"].as_object().unwrap().len();
    let total = &data["samples"];
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1240" height="970" viewBox="0 0 1240 970" font-family="Segoe UI,DejaVu Sans,sans-serif" fill="#ecf1f5">
<rect width="1240" height="970" rx="18" fill="#101722"/>
<rect x="38" y="146" width="734" height="734" fill="#0b1019" rx="12"/>
<text x="50" y="48" font-size="16" fill="#77dcca" letter-spacing="3">REPLAYLAB  /  MIDTOWN</text>
<text x="48" y="100" font-size="39">Hero positions</text>
<text x="794" y="100" font-size="34">{title}</text>
<text x="50" y="130" fill="#b5c5d5">{matches} matches   /   {total} samples   /   {clients} client versions</text>"##
    );
    let mut extent = 24;
    let mut peak = 0f64;
    for c in cells {
        for k in ["x", "y"] {
            extent = extent.max(c[k].as_i64().unwrap().abs() + 1);
        }
        peak = peak.max(c["weight"].as_f64().unwrap());
    }
    let scale = 352. / extent as f64;
    for i in (-extent..=extent).step_by(4) {
        let t = i as f64 * scale;
        writeln!(
            svg,
            r##"<path d="M53 {:.2}h704 M{:.2} 161v704" stroke="#1b3043" fill="none"/>"##,
            513. - t,
            405. + t
        )
        .unwrap();
    }
    for c in cells {
        let col = c["x"].as_i64().unwrap();
        let row = c["y"].as_i64().unwrap();
        let x = 405. + col as f64 * scale;
        let y = 513. - (row + 1) as f64 * scale;
        let strength = (c["weight"].as_f64().unwrap() * 100000.).ln_1p() / (peak * 100000.).ln_1p();
        let width = scale - 0.6;
        writeln!(svg,r#"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{width:.2}" fill="{}"><title>X {}, Y {}. {} samples in {} matches. Pitch {:.1}°</title></rect>"#,color(strength),col*512,row*512,c["n"],c["matches"],c["pitch"].as_f64().unwrap()).unwrap();
        if c["n"].as_u64().unwrap() >= 12 && c["agreement"].as_f64().unwrap() >= 0.35 {
            let ink = if strength > 0.35 {
                "#092036"
            } else {
                "#dbf4fc"
            };
            writeln!(svg,r#"<path transform="translate({:.2} {:.2}) rotate({:.2}) scale({:.3})" d="M-3 0H3 M0 -2L3 0L0 2" stroke="{}" stroke-width="1" fill="none"/>"#,x+width/2.,y+width/2.,-c["yaw"].as_f64().unwrap(),width/10.,ink).unwrap();
        }
    }
    svg.push_str(r##"<text x="795" y="161" font-size="21">Facing direction and pitch</text><text x="795" y="192" fill="#b5c5d5">Yaw runs from 0° to 360° left to right.</text>"##);
    let mut angles = BTreeMap::new();
    let mut top = 0f64;
    for a in data["angle_weights"].as_array().unwrap() {
        let w = a[2].as_f64().unwrap();
        top = top.max(w);
        angles.insert((a[0].as_i64().unwrap(), a[1].as_i64().unwrap()), w);
    }
    for i in 0..12 {
        for j in -9..9 {
            let w = *angles.get(&(i * 30, j * 10)).unwrap_or(&0.);
            let fill = if w == 0. {
                "#1a2738".to_owned()
            } else {
                color((w / top).sqrt())
            };
            writeln!(svg,r#"<rect x="{}" y="{}" width="30" height="19" fill="{fill}"><title>Yaw {}° to {}°. Pitch {}° to {}°. {:.2}%</title></rect>"#,795+i*32,392-j*21,i*30,(i+1)*30,j*10,(j+1)*10,w*100.).unwrap();
        }
    }
    for i in [0, 90, 180, 270] {
        writeln!(
            svg,
            r#"<text x="{}" y="625" font-size="14">{i}°</text>"#,
            795 + i / 30 * 32
        )
        .unwrap();
    }
    for j in [-60, -30, 0, 30, 60] {
        writeln!(
            svg,
            r#"<text x="1184" y="{}" font-size="13">{j}°</text>"#,
            416 - j * 21 / 10
        )
        .unwrap();
    }
    svg.push_str(r#"<text x="795" y="666" font-size="22">How to read this</text>"#);
    for (i, line) in [
        "Warm cells have more observations.",
        "Arrows show a shared facing direction.",
        "Mixed or sparse cells have no arrow.",
        "Positive pitch points down.",
        "Positions come from the hero's body.",
        "Each match has equal weight.",
        if data["source"] == "eye" {
            "Eye angles can differ from spectator angles."
        } else {
            "Pairs count once at each tick."
        },
    ]
    .iter()
    .enumerate()
    {
        writeln!(
            svg,
            r##"<text x="795" y="{}" font-size="16" fill="#b5c5d5">{line}</text>"##,
            700 + i * 30
        )
        .unwrap();
    }
    svg.push_str("</svg>");
    svg
}
#[cfg(test)]
mod tests {
    use super::super::tracks::tests::write_sample;
    use super::*;
    #[test]
    fn one_vote_per_match_and_one_copy_per_recording() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("a.jsonl");
        let b = dir.path().join("b.jsonl");
        write_sample(&a, 1, &[(64, 156, 3)])?;
        write_sample(&b, 2, &[(64, 156, 3), (128, 220, 3), (192, 284, 3)])?;
        std::fs::write(&b, std::fs::read_to_string(&b)?.replace("511.0", "512.0"))?;
        let mut map = HeroHeatmap {
            paths: vec![a.clone(), b],
            out: dir.path().join("map"),
            captures: false,
            client: Some(6965),
            hero: Some(52),
            team: Some(2),
            samples: 12,
            seed: 42,
        };
        let data = map.analyze()?;
        assert_eq!(map.analyze()?, data);
        assert_eq!(data["samples"], 4);
        assert_eq!(data["examples"].as_array().unwrap().len(), 4);
        assert_eq!(data["cells"].as_array().unwrap().len(), 2);
        for c in data["cells"].as_array().unwrap() {
            assert_eq!(c["y"], -1);
            assert_eq!(c["pitch"], -4.);
            assert_eq!(c["weight"], 0.5);
        }
        let picture = svg(&data);
        assert!(picture.contains("Recorded aim") && picture.contains("4 samples"));
        map.paths.push(a);
        assert!(map.analyze().is_err());
        Ok(())
    }
}
