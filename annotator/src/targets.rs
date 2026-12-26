//! Exact selection keys shared with the compatibility GUI.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::LazyLock};

static BULLETS: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_value(contract()["shootable"].clone()).expect("packaged gun targets")
});

pub fn bullet(key: &str) -> bool {
    static KEYS: LazyLock<BTreeSet<&str>> =
        LazyLock::new(|| BULLETS.iter().map(String::as_str).collect());
    KEYS.contains(key)
}
pub fn manual(key: &str) -> bool {
    static ROLES: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
        serde_json::from_value(contract()["manual_only"].clone()).expect("packaged review targets")
    });
    key.starts_with("net_") || key == "soul_expired" || ROLES.contains(key)
}

pub fn label(key: &str, name: &str) -> String {
    if bullet(key) {
        format!("{name} (shootable · gun damage)")
    } else if key == "soul_ready" {
        format!("{name} (shootable for souls)")
    } else {
        name.to_owned()
    }
}

pub fn toggle_bullets(keys: &mut Vec<String>) {
    if BULLETS.iter().all(|k| keys.contains(k)) {
        keys.retain(|k| !bullet(k));
    } else {
        crate::ledger::append(keys, BULLETS.iter().cloned());
    }
}
pub fn contract() -> Value {
    serde_json::from_str(include_str!("../../studio/targets.json"))
        .expect("packaged target contract")
}
pub fn preset(name: &str) -> Result<Vec<String>> {
    let spec = contract();
    let mut keys: Vec<String> = serde_json::from_value(spec["shootable"].clone())?;
    match name {
        "everything" => keys = crate::batch::selection(&[name.into()])?.requested,
        "shootable" => (),
        "shootable-small" | "shootable-small-with-souls" => {
            keys.retain(|key| !large(key));
            if name == "shootable-small-with-souls" {
                keys.push("soul_ready".into());
            }
        }
        "souls" => keys = serde_json::from_value(spec["shootable_for_souls"].clone())?,
        "events" => keys = vec!["soul_ready".into(), "deadhead".into(), "soul_closed".into()],
        _ => anyhow::bail!("Unknown preset"),
    }
    Ok(keys)
}
pub fn large(key: &str) -> bool {
    static LARGE: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
        serde_json::from_value(contract()["large"].clone()).expect("packaged large targets")
    });
    let parent = key.split_once("__").map_or(key, |(kind, _)| kind);
    LARGE.contains(parent)
}
pub fn describe(name: Option<&str>, client: u64, build: u64) -> Result<Value> {
    let mut spec = contract();
    ensure!(
        spec["client"] == client && spec["build"] == build,
        "Unsupported build. No verified state mapping."
    );
    if let Some(name) = name {
        spec["classes"] = json!(preset(name)?);
    }
    let choices = crate::replay_types::catalog();
    spec["large"]
        .as_array_mut()
        .context("Missing large targets")?
        .extend(
            choices
                .iter()
                .filter(|row| row.state.is_some() && large(&row.key))
                .map(|row| json!(row.key)),
        );
    spec["replay_choices"] = json!(choices.len());
    spec["events"]["soul_expired"] = json!("After the shooting window. Requires visual review.");
    Ok(spec)
}

pub fn search(query: &str) -> Result<Vec<Value>> {
    let query = query.trim().to_ascii_lowercase();
    ensure!(!query.is_empty(), "Enter a key or part of a name");
    Ok(crate::studio::entities()
        .iter()
        .filter(|(key, title, _)| {
            key.contains(&query) || title.to_ascii_lowercase().contains(&query)
        })
        .map(|(key, name, auto)| {
            json!({"key":key, "name":name, "shootable":bullet(key),
            "shootable_for_souls":key == "soul_ready", "large":large(key), "automatic":auto, "manual_only":manual(key)})
        })
        .collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclude_large_reports_the_same_keys_for_cli_search_and_preset() -> Result<()> {
        let all = describe(Some("everything"), 6965, 27678042)?;
        let blocked: Vec<String> = serde_json::from_value(all["large"].clone())?;
        let choices: BTreeSet<String> = serde_json::from_value(all["classes"].clone())?;
        assert!(blocked.iter().all(|key| choices.contains(key)));
        assert_eq!(blocked.iter().collect::<BTreeSet<_>>().len(), blocked.len());
        for (prefix, expected) in [
            ("net_cnpc_boss_tier2", true),
            ("net_cnpc_boss_tier3", true),
            ("net_cnpc_midboss", true),
            ("net_cnpc_barrackboss", true),
            ("net_cnpc_shieldedsentry", false),
            ("net_ccitadel_priest_slidetrap", false),
        ] {
            let rows = search(prefix)?;
            assert!(rows.len() > 1);
            for row in rows {
                let key = row["key"].as_str().unwrap();
                assert_eq!(row["large"], expected, "{key}");
                assert_eq!(blocked.iter().any(|k| k == key), expected, "{key}");
            }
        }
        Ok(())
    }

    #[test]
    fn select_recorded_states_and_keep_old_ids() -> Result<()> {
        let all = crate::batch::selection(&["everything".into()])?.requested;
        let skull = "net_cnecro_hauntingskullentity__m_eskullstate_2";
        let trap = "net_ccitadel_priest_slidetrap";
        for key in ["soul_closed", "soul_ready", "soul_expired", skull, trap] {
            assert!(all.iter().any(|k| k == key), "{key} is missing");
            let choice = crate::batch::selection(&[key.into()])?;
            assert!(choice.review && choice.measured.is_empty());
        }
        let mut keys = preset("shootable-small-with-souls")?;
        assert!(keys.iter().any(|k| k == trap));
        assert!(!keys.iter().any(|k| k.starts_with("shrine_")));
        let original = keys.clone();
        crate::ledger::append(&mut keys, all.clone());
        assert!(keys.starts_with(&original));
        assert_eq!(keys.len(), all.len());
        let grown = keys.clone();
        crate::ledger::append(&mut keys, all.into_iter().rev());
        assert_eq!(keys, grown);
        Ok(())
    }
    #[test]
    fn exact_keys_and_presets() -> Result<()> {
        let c = contract();
        let mut keys: Vec<String> = serde_json::from_value(c["measured"].clone())?;
        keys.extend(preset("events")?.into_iter().take(2));
        keys.extend(serde_json::from_value::<Vec<String>>(
            c["manual_only"].clone(),
        )?);
        keys.push("soul_closed".into());
        keys.extend(
            crate::replay_types::catalog()
                .iter()
                .map(|row| row.key.clone()),
        );
        assert_eq!(
            keys,
            crate::batch::selection(&["everything".into()])?.requested
        );
        assert_eq!(
            c["measured"],
            json!(crate::batch::selection(&["all".into()])?.requested)
        );
        let small = preset("shootable-small")?;
        assert!(!small.iter().any(|k| large(k) || k == "soul_ready"));
        assert!(small.iter().any(|k| k == "deadhead"));
        let mut with_souls = small.clone();
        with_souls.push("soul_ready".into());
        assert_eq!(preset("shootable-small-with-souls")?, with_souls);
        assert_eq!(preset("souls")?, ["soul_ready"]);
        assert!(describe(None, 6965, 1).is_err());
        let mut keys = vec![
            "soul_ready".to_owned(),
            "soul_closed".to_owned(),
            "hero_6".to_owned(),
        ];
        toggle_bullets(&mut keys);
        assert_eq!(keys.len(), BULLETS.len() + 2);
        assert!(keys.iter().any(|k| k == "deadhead"));
        toggle_bullets(&mut keys);
        assert_eq!(keys, ["soul_ready", "soul_closed"]);
        assert!(
            search("abrams")?
                .iter()
                .any(|row| row["key"] == "hero_6" && row["shootable"] == true)
        );
        assert!(
            search("skull state")?
                .iter()
                .any(|row| row["key"] == "net_cnecro_hauntingskullentity__m_eskullstate_2")
        );
        Ok(())
    }
}
