use anyhow::{Context, Result, ensure};
use image::RgbImage;
use serde_json::Value;
use std::path::Path;

pub(crate) fn bounds(image: &RgbImage, center: [f64; 2]) -> Option<[u32; 4]> {
    let scale = match image.dimensions() {
        (2560, 1440) => 1,
        (1280, 720) => 2,
        _ => return None,
    };
    if !center.iter().all(|v| (0.0..1.0).contains(v)) {
        return None;
    }
    let (w, h) = (2560u32, 1440u32);
    let cx = (center[0] * w as f64).round() as u32;
    let cy = (center[1] * h as f64).round() as u32;
    const R: u32 = 100;
    if cx < R + 6 || cy < R + 6 || cx + R + 6 >= w || cy + R + 6 >= h {
        return None;
    }
    let teal = |x, y| {
        let [r, g, b] = image.get_pixel(x / scale, y / scale).0;
        g > 130 && b > 110 && g.min(b).saturating_sub(r) > 75 && g.saturating_add(30) > b
    };
    let mut bounds = [w, h, 0, 0];
    let mut ink = 0;
    for y in cy - R..cy + R {
        for x in cx - R..cx + R {
            let [r, g, b] = image.get_pixel(x / scale, y / scale).0;
            if r < 45
                && g < 70
                && b < 70
                && (teal(x - 6, y) || teal(x + 6, y) || teal(x, y - 6) || teal(x, y + 6))
            {
                bounds[0] = bounds[0].min(x);
                bounds[1] = bounds[1].min(y);
                bounds[2] = bounds[2].max(x + 1);
                bounds[3] = bounds[3].max(y + 1);
                ink += 1;
            }
        }
    }
    let [l, t, r, b] = bounds;
    if ink < 40
        || l >= cx
        || t >= cy
        || r <= cx
        || b <= cy
        || l == cx - R
        || r == cx + R
        || t == cy - R
        || b == cy + R
    {
        return None;
    }
    let (dx, dy) = (r - l, b - t);
    let area = dx * dy;
    if dx.min(dy) < 20 || dx.max(dy) * 4 > dx.min(dy) * 5 || ink * 10 < area || ink * 2 > area {
        return None;
    }
    let mut bright = 0;
    let mut dark = 0;
    let mut core = 0;
    for y in t..b {
        for x in l..r {
            let [u, v, z] = image.get_pixel(x / scale, y / scale).0;
            dark += u32::from(u < 45 && v < 70 && z < 70);
            if teal(x, y) {
                bright += 1;
                if (l + dx / 4..r - dx / 4).contains(&x) && (t + dy / 4..b - dy / 4).contains(&y) {
                    core += 1;
                }
            }
        }
    }
    (bright * 3 > area && core * 12 > area && dark * 2 < area).then_some([
        l / scale,
        t / scale,
        r.div_ceil(scale),
        b.div_ceil(scale),
    ])
}

fn selected(selection: &Value, request: &Value, key: &str) -> bool {
    let identity = match key {
        "soul_closed" => "orb_closed",
        "soul_ready" => "orb_window",
        _ => return false,
    };
    let launch = &request["event"]["launch"];
    let Some(id) = request["target"].as_u64().filter(|n| *n < 16384) else {
        return false;
    };
    let Some(serial) = request["serial"].as_u64().filter(|n| *n < 131072) else {
        return false;
    };
    let state = &selection["states"][id.to_string()];
    let Some(items) = selection["items"].as_array() else {
        return false;
    };
    let mut matching = items.iter().filter(|m| m["entity"] == id);
    let Some(item) = matching.next() else {
        return false;
    };
    request["identity"] == identity
        && launch["entity"] == id
        && launch["serial"] == serial
        && selection["classes"]
            .as_array()
            .is_some_and(|classes| classes.iter().any(|k| k == key))
        && selection["excluded"]
            .as_array()
            .is_some_and(|rows| !rows.iter().any(|x| x == id))
        && state["class"] == "CItemXP"
        && state["serial"] == serial
        && state["key"] == key
        && matching.next().is_none()
        && item["kind"] == "CItemXP"
        && item["serial"] == serial
        && item["excluded"] == false
        && item["drawable"].is_boolean()
}

pub(crate) fn hold_reason(
    selection: &Value,
    request: &Value,
    key: &str,
    frame: &Path,
) -> Result<Option<&'static str>> {
    if !selected(selection, request, key) {
        return Ok(Some(
            "Orb slot, lifetime or shell state differs from the selected target",
        ));
    }
    let center = serde_json::from_value(request["center"].clone()).context("Missing orb center")?;
    let image = image::open(frame)?.into_rgb8();
    ensure!(
        image.dimensions() == (1280, 720),
        "Orb frame dimensions changed"
    );
    Ok(phase_hold(key, bounds(&image, center).is_some()))
}

pub(crate) fn phase_hold(key: &str, open: bool) -> Option<&'static str> {
    match (key, open) {
        ("soul_ready", false) => Some("No visible open shell at the recorded position"),
        ("soul_closed", true) => Some("An open shell is visible in the closed interval"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn both_phases_selected_does_not_make_a_closed_orb_shootable() {
        let request = json!({"target":3256, "serial":82,"identity":"orb_window",
            "event":{"launch":{"entity":3256, "serial":82}}});
        let selection = json!({
            "classes":["soul_ready","soul_closed"],"excluded":[],
            "states":{"3256":{"class":"CItemXP","serial":82,"key":"soul_ready"}},
            "items":[{"kind":"CItemXP","entity":3256,"serial":82,"drawable":false,"excluded":false}]
        });
        assert!(selected(&selection, &request, "soul_ready"));
        assert!(!selected(&selection, &request, "soul_closed"));
        for (field, wrong) in [
            ("/states/3256/key", json!("soul_closed")),
            ("/states/3256/class", json!("CDynamicProp")),
            ("/states/3256/serial", json!(83)),
            ("/states", json!({})),
            ("/items/0/kind", json!("CCitadelPickup")),
            ("/items/0/entity", json!(3255)),
            ("/items/0/serial", json!(81)),
            ("/items/0/excluded", json!(true)),
            ("/items", json!([])),
            ("/classes", json!(["soul_closed"])),
            ("/excluded", json!([3256])),
        ] {
            let mut changed = selection.clone();
            *changed.pointer_mut(field).unwrap() = wrong;
            assert!(!selected(&changed, &request, "soul_ready"), "{field}");
        }
        let mut closed = request;
        closed["identity"] = json!("orb_closed");
        let mut states = selection;
        states["states"]["3256"]["key"] = json!("soul_closed");
        assert!(selected(&states, &closed, "soul_closed"));
        closed["event"]["launch"]["serial"] = json!(81);
        assert!(!selected(&states, &closed, "soul_closed"));
    }

    #[test]
    fn empty_frame_or_bad_position_never_confirms_an_open_shell() -> Result<()> {
        let frame = RgbImage::new(1280, 720);
        for center in [[0.5, 0.5], [f64::NAN, 0.5], [f64::MAX, 1.], [0.01, 0.5]] {
            assert_eq!(bounds(&frame, center), None);
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("frame.png");
        frame.save(&path)?;
        let request = json!({"target":12,"serial":5,"identity":"orb_window","center":[0.5,0.5],
            "event":{"launch":{"entity":12,"serial":5}}});
        let selection = json!({"classes":["soul_ready"],"excluded":[],
            "states":{"12":{"class":"CItemXP","serial":5,"key":"soul_ready"}},
            "items":[{"kind":"CItemXP","entity":12,"serial":5,"drawable":false,"excluded":false}]});
        assert!(hold_reason(&selection, &request, "soul_ready", &path)?.is_some());
        Ok(())
    }
}
