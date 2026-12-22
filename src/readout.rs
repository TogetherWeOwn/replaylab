//! Pixel-only console readback for Zephyr's 2560x1440 default layout.
//! The operator supplies a local calibration image containing the echo row.
//! No font, player data, model or game files are embedded.
use crate::*;
use anyhow::Context;
use image::RgbImage;
use serde_json::{Value, json};
const NUM: &[u8] = b"0123456789.-";
const WIDTH: usize = 11;
const HEIGHT: usize = 18;
const LEN: usize = WIDTH * HEIGHT;
const COLS: usize = 100;
const PAUSE: &str = "[Demo] Demo paused at engine time ";
const BETWEEN: &str = ", demo tick ";

#[derive(clap::Args)]
pub struct Readout {
    /// Local window capture containing the echoed digits.
    pub reference: PathBuf,
    /// Capture of a console paused on a replay, optionally followed by getpos.
    pub console: PathBuf,
    /// If supplied, regenerate the next step from this numeric queue row.
    #[arg(long, requires = "row")]
    pub queue: Option<PathBuf>,
    #[arg(long, requires = "queue")]
    pub row: Option<usize>,
    /// Verify the actual pose and clock rather than preparing to step.
    #[arg(long, requires = "queue")]
    pub arrived: bool,
    #[arg(long, requires = "arrived")]
    pub from: Option<u32>,
}
#[derive(Clone, Copy)]
enum Ink {
    Red,
    Yellow,
    Gray,
}
struct Plane(Vec<u8>);
const STRIDE: usize = 1180;
fn column(i: usize) -> usize {
    (184 + 56 * i + 2) / 5
}
impl Plane {
    fn new(img: &RgbImage, col: Ink) -> Self {
        let mut v = vec![0u8; STRIDE * 1060];
        for y in 40..1060 {
            // The narrow strip outside the console is never interpreted.
            for x in 35..STRIDE {
                let [r, g, b] = img.get_pixel(x as u32, y as u32).0;
                v[y * STRIDE + x] = match col {
                    // Pause text is rose. Amber audio warnings can follow it on the next line.
                    Ink::Red if r > b && b > g => r.saturating_sub(g),
                    Ink::Yellow if r.abs_diff(g) < 20 => r.saturating_sub(b),
                    Ink::Gray if r.abs_diff(b) < 15 && r.abs_diff(g) < 15 => r.saturating_sub(35),
                    _ => 0,
                };
            }
        }
        Self(v)
    }
    fn bands(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut start = 0;
        let mut last = 0;
        for y in 45..1060 {
            if self.0[y * STRIDE + 36..y * STRIDE + 719]
                .iter()
                .filter(|v| **v > 31)
                .count()
                <= 11
            {
                continue;
            }
            if y - last > 2 {
                if (5..=17).contains(&(last - start)) {
                    rows.push((start + last) / 2)
                }
                start = y;
            }
            last = y;
        }
        if (5..=17).contains(&(last - start)) {
            rows.push((start + last) / 2)
        }
        rows
    }
    fn cell(&self, line: usize, i: usize) -> Option<Glyph> {
        let mut v = [0.; LEN];
        let mut norm = 0.;
        let left = column(i);
        for y in 0..HEIGHT {
            let offset = (line + y - 8) * STRIDE + left;
            for x in 0..WIDTH {
                let value = self.0[offset + x] as f32;
                v[y * WIDTH + x] = value;
                norm += value * value;
            }
        }
        if norm < 155. * 155. {
            return None;
        }
        let s = 1. / norm.sqrt();
        for n in &mut v {
            *n *= s;
        }
        Some(Glyph(v))
    }
}
struct Glyph([f32; LEN]);
impl Glyph {
    fn best(&self, r: &Self) -> f32 {
        let mut best = 0_f32;
        for dy in -2_i32..=2 {
            for dx in -1_i32..=1 {
                let mut score = 0.;
                for y in (-dy).max(0)..(HEIGHT as i32 - dy.max(0)) {
                    let a = y as usize * WIDTH;
                    let b = (y + dy) as usize * WIDTH;
                    for x in (-dx).max(0)..(WIDTH as i32 - dx.max(0)) {
                        score += self.0[a + x as usize] * r.0[b + (x + dx) as usize];
                    }
                }
                best = best.max(score);
            }
        }
        best
    }
}
pub struct Digits(Vec<Glyph>);
impl Digits {
    pub fn from_image(img: &RgbImage) -> Result<Self> {
        ensure!(
            img.dimensions() == (2560, 1440),
            "Only calibrated 2560 x 1440 windows are supported"
        );
        let p = Plane::new(img, Ink::Gray);
        for line in p.bands().into_iter().rev() {
            if p.cell(line, 9).is_some() || p.cell(line, 82).is_some() || p.cell(line, 0).is_none()
            {
                continue;
            }
            let Some(v) = (10..82)
                .map(|i| p.cell(line, i))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            if (12..72).all(|j| v[j].best(&v[j % 12]) > 0.88)
                && (0..12).all(|i| (0..i).all(|j| v[i].best(&v[j]) < 0.985))
            {
                return Ok(Self(v));
            }
        }
        bail!(
            "Echo 0123456789.- repeated six times without spaces on one line in the open console and take a fresh reference"
        )
    }
    fn classify(&self, g: &Glyph) -> Option<u8> {
        let mut score = [0_f32; 12];
        for (i, s) in self.0.iter().enumerate() {
            score[i % 12] = score[i % 12].max(g.best(s));
        }
        let best = (0..12).max_by(|&a, &b| score[a].total_cmp(&score[b]))?;
        let runner = (0..12)
            .filter(|i| *i != best)
            .map(|i| score[i])
            .fold(0., f32::max);
        (score[best] >= 0.86 && score[best] - runner >= 0.012).then_some(NUM[best])
    }
    fn read_digits(&self, line: &[Option<Glyph>], from: usize, to: usize) -> Option<String> {
        if from >= to || to > line.len() {
            return None;
        }
        line[from..to]
            .iter()
            .map(|g| self.classify(g.as_ref()?).map(char::from))
            .collect()
    }
    fn pause(&self, l: &[Option<Glyph>]) -> Option<(u32, u32)> {
        if !fits(l, 0, PAUSE) {
            return None;
        }
        let i = PAUSE.len();
        let j = i + l[i..].iter().position(Option::is_none)?.checked_sub(1)?;
        if !fits(l, j, BETWEEN) {
            return None;
        }
        let k = j + BETWEEN.len();
        let end = k + l[k..].iter().position(Option::is_none)?;
        if k >= COLS || !l[end..].iter().all(Option::is_none) {
            return None;
        }
        let engine = self.read_digits(l, i, j)?.parse().ok()?;
        let tick = self.read_digits(l, k, end)?.parse().ok()?;
        (engine > 0 && tick > 0).then_some((engine, tick))
    }
    fn pose(&self, l: &[Option<Glyph>]) -> Option<String> {
        if !fits(l, 0, "setpos ") {
            return None;
        }
        let mut values = vec![];
        let mut i = 7;
        for n in 0..6 {
            let end = i + l.get(i..)?.iter().position(Option::is_none)?;
            let j = if n == 2 { end.checked_sub(7)? } else { end };
            if n == 2 && !fits(l, j, ";setang ") {
                return None;
            }
            let raw = self.read_digits(l, i, j)?;
            let (whole, tenths) = raw.split_once('.')?;
            let digits = whole.strip_prefix('-').unwrap_or(whole);
            if !(1..=6).contains(&digits.len())
                || tenths.len() != 6
                || !digits
                    .bytes()
                    .chain(tenths.bytes())
                    .all(|b| b.is_ascii_digit())
            {
                return None;
            }
            values.push(raw);
            i = end + 1;
        }
        if !l.get(i..)?.iter().all(Option::is_none) {
            return None;
        }
        Some(format!(
            "setpos {};setang {}",
            values[..3].join(" "),
            values[3..].join(" ")
        ))
    }
    pub fn observe(&self, img: &RgbImage) -> Result<Reading> {
        ensure!(
            img.dimensions() == (2560, 1440),
            "Unsupported capture dimensions"
        );
        let p = Plane::new(img, Ink::Red);
        let y = p.bands().last().copied().context("No replay pause line")?;
        let cells = |p: &Plane, y| (0..COLS).map(|i| p.cell(y, i)).collect::<Vec<_>>();
        let (engine, tick) = self
            .pause(&cells(&p, y))
            .context("Unreadable last pause line")?;
        // A seek can print an old red pause line and then resume. Require the
        // engine's independent game-rules confirmation immediately above it.
        let gray = Plane::new(img, Ink::Gray);
        let bands = gray.bands();
        let loc = bands
            .iter()
            .rev()
            .copied()
            .find(|line| y.saturating_sub(*line) >= 17 && y.saturating_sub(*line) <= 24)
            .context("Pause has no game-rules confirmation")?;
        let preceding = cells(&gray, loc);
        let prefix = "CGameRules - paused on tick ";
        ensure!(fits(&preceding, 0, prefix), "Seek has not settled");
        let stop = prefix.len() + engine.to_string().len();
        let corroboration = self
            .read_digits(&preceding, prefix.len(), stop)
            .context("Missing confirmation tick")?;
        ensure!(
            corroboration == engine.to_string() && preceding[stop..].iter().all(Option::is_none),
            "Different engine clocks"
        );
        let p = Plane::new(img, Ink::Yellow);
        let pose = p
            .bands()
            .last()
            .copied()
            .filter(|v| *v > y && *v <= y + 125)
            .and_then(|v| self.pose(&cells(&p, v)));
        let after = bands.iter().filter(|v| **v > y + 8).count();
        ensure!(
            (pose.is_some() && after == 1) || (pose.is_none() && after == 0),
            "Console activity after pause. Read again"
        );
        Ok(Reading { engine, tick, pose })
    }
}
fn fits(l: &[Option<Glyph>], from: usize, text: &str) -> bool {
    l.get(from..from + text.len()).is_some_and(|s| {
        s.iter()
            .zip(text.bytes())
            .all(|(g, c)| g.is_none() == (c == b' '))
    })
}
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Reading {
    pub engine: u32,
    pub tick: u32,
    pub pose: Option<String>,
}
impl Reading {
    pub fn step(&self, row: &Value) -> Result<String> {
        let target: u32 = serde_json::from_value(row["tick"].clone())?;
        let net: u32 = serde_json::from_value(row["engine"].clone())?;
        capture::confirmed(row, target, net, self.tick)?;
        ensure!(
            row["mode"] == "fly" && self.engine.checked_add(target - self.tick) == Some(net),
            "Wrong replay or clock offset"
        );
        let p: [f64; 3] = serde_json::from_value(row["position"].clone())?;
        let a: [f64; 2] = serde_json::from_value(row["angles"].clone())?;
        ensure!(
            p.iter().all(|v| v.abs() < 32768.) && a.iter().all(|v| v.abs() <= 360.),
            "Unsupported camera coordinates"
        );
        // Emit only typed numeric arguments. The queue's command field is untrusted.
        Ok(format!(
            "spec_goto {:.3} {:.3} {:.3} {:.3} {:.3}; demo_step_tick {}",
            p[0],
            p[1],
            p[2],
            a[0],
            a[1],
            target - self.tick
        ))
    }
    pub fn verify(&self, row: &Value, from: u32) -> Result<()> {
        capture::confirmed(row, self.tick, self.engine, from)?;
        capture::verify_pose(row, self.pose.as_deref())?.context("Missing fly pose")?;
        Ok(())
    }
}
pub fn run(a: Readout) -> Result<()> {
    let glyphs = Digits::from_image(&image::open(&a.reference)?.into_rgb8())?;
    let reading = glyphs.observe(&image::open(&a.console)?.into_rgb8())?;
    let mut output = json!({"observed":&reading,"console_sha256":install::sha(&a.console)?});
    if let Some(q) = a.queue {
        let v: Value = read(&q)?;
        let row = v["rows"]
            .get(a.row.context("Missing queue row")?)
            .context("Unknown row")?;
        if a.arrived {
            reading.verify(row, a.from.context("Provide observed start tick")?)?;
            output["verified"] = json!(true);
        } else {
            output["next"] = json!(reading.step(row)?);
        }
    }
    println!("{output}");
    Ok(())
}
#[test]
fn commands_are_numeric_and_require_an_observed_clock() -> Result<()> {
    let s = Reading {
        engine: 7444,
        tick: 3942,
        pose: None,
    };
    let mut row = json!({"clear":15,"mode":"fly","position":[1.25,2.,3.],"angles":[8.,90.],"tick":4480,"engine":7982,"pre_roll":4352,"command":"bad input"});
    assert_eq!(
        s.step(&row)?,
        "spec_goto 1.250 2.000 3.000 8.000 90.000; demo_step_tick 538"
    );
    row["engine"] = json!(7983);
    assert!(s.step(&row).is_err());
    row["engine"] = json!(7982);
    row["position"][0] = json!("0; quit");
    assert!(s.step(&row).is_err());
    assert!(Digits::from_image(&RgbImage::new(1, 1)).is_err());
    Ok(())
}
