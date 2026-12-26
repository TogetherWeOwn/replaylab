//! Exact selection keys shared with the compatibility GUI.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
pub fn contract() -> Value {
    serde_json::from_str(include_str!("../../studio/targets.json"))
        .expect("packaged target contract")
}
pub fn preset(name: &str) -> Result<Vec<String>> {
    let spec = contract();
    let mut keys: Vec<String> = serde_json::from_value(spec["shootable"].clone())?;
    match name {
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
    static LARGE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LARGE
        .get_or_init(|| serde_json::from_value(contract()["large"].clone()).unwrap())
        .iter()
        .any(|k| k == key)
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
    Ok(spec)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_keys_and_presets() -> Result<()> {
        let c = contract();
        let mut keys: Vec<String> = serde_json::from_value(c["measured"].clone())?;
        keys.extend(preset("events")?.into_iter().take(2));
        keys.extend(serde_json::from_value::<Vec<String>>(
            c["manual_only"].clone(),
        )?);
        keys.push("soul_closed".into());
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
        Ok(())
    }
}
