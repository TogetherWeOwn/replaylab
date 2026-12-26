use crate::install;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Graph {
    pub variation: String,
    pub skeleton: String,
    pub root: usize,
    pub controls: Vec<String>,
    pub resources: Vec<String>,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Node {
    pub path: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<i32>,
}

fn field<'a>(lines: &mut impl Iterator<Item = &'a str>, key: &str) -> Result<&'a str> {
    let prefix = format!("\t{key} =");
    lines
        .by_ref()
        .take_while(|line| !line.starts_with('['))
        .find_map(|s| s.strip_prefix(&prefix))
        .map(str::trim_start)
        .with_context(|| format!("Missing {key}"))
}

fn list<'a>(lines: &mut impl Iterator<Item = &'a str>, key: &str) -> Result<Vec<&'a str>> {
    let value = field(lines, key)?;
    if value == "[  ]" {
        return Ok(vec![]);
    }
    ensure!(
        value.is_empty() && lines.next() == Some("\t["),
        "Unknown {key} list"
    );
    let mut values = Vec::new();
    for line in lines.by_ref() {
        if line == "\t]" {
            return Ok(values);
        }
        ensure!(line.starts_with("\t\t"), "Malformed {key} item");
        values.push(line.trim().trim_end_matches(','));
    }
    anyhow::bail!("Incomplete {key}")
}
fn strings<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    key: &str,
    prefix: &str,
) -> Result<Vec<String>> {
    list(lines, key)?
        .iter()
        .map(|line| {
            serde_json::from_str(line.strip_prefix(prefix).context("Bad graph value")?)
                .with_context(|| format!("Invalid {key} item"))
        })
        .collect()
}

fn nodes<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    paths: Vec<String>,
    resources: &[String],
    refs: &[(usize, i32)],
) -> Result<Vec<Node>> {
    ensure!(
        field(lines, "m_nodes")?.is_empty() && lines.next() == Some("\t["),
        "Missing graph nodes"
    );
    let mut used = Set::new();
    let mut result = Vec::new();
    for (index, path) in paths.into_iter().enumerate() {
        ensure!(lines.next() == Some("\t\t{"), "Missing node {index}");
        let mut kind = None;
        let mut id = None;
        let mut slot = None;
        let mut reference = None;
        for line in lines.by_ref() {
            if line == "\t\t}," {
                break;
            }
            ensure!(line.starts_with("\t\t\t"), "Truncated node {index}");
            match line[3..].split_once(" = ") {
                Some(("_class", s)) => kind = Some(serde_json::from_str::<String>(s)?),
                Some(("m_nNodeIdx", s)) => id = Some(s.parse::<usize>()?),
                Some(("m_nDataSlotIdx", s)) => slot = Some(s.parse::<i32>()?),
                Some(("m_nReferencedGraphIdx", s)) => reference = Some(s.parse::<usize>()?),
                _ => {}
            }
        }
        let kind = kind.context("Missing node class")?;
        ensure!(id == Some(index), "Node order changed");
        if let Some(r) = reference {
            let &(target, offset) = refs.get(r).context("Unknown graph slot")?;
            ensure!(
                target == index && used.insert(r) && slot.is_none(),
                "Conflicting graph slot"
            );
            slot = Some(offset);
        }
        if let Some(i) = slot
            && i != -1
        {
            let file = resources
                .get(usize::try_from(i)?)
                .context("Unknown data slot")?;
            let ext = if reference.is_some() {
                ".vnmgraph"
            } else {
                ".vnmclip"
            };
            ensure!(
                file.ends_with(ext),
                "Unexpected resource {file} at node {index}"
            );
        }
        result.push(Node { path, kind, slot });
    }
    ensure!(
        lines.next() == Some("\t]") && used.len() == refs.len(),
        "Incomplete graph nodes"
    );
    Ok(result)
}
fn graph<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Result<Graph> {
    let variation = serde_json::from_str(field(lines, "m_variationID")?)?;
    let skeleton = serde_json::from_str(
        field(lines, "m_skeleton")?
            .strip_prefix("resource:")
            .context("No skeleton in graph")?,
    )?;
    let root = field(lines, "m_nRootNodeIdx")?.parse::<usize>()?;
    let controls = strings(lines, "m_controlParameterIDs", "")?;
    let mut refs = vec![];
    for pair in list(lines, "m_referencedGraphSlots")?.chunks(4) {
        let ["{", target, slot, "}"] = pair else {
            anyhow::bail!("Invalid referenced graph slot")
        };
        refs.push((
            target
                .strip_prefix("m_nNodeIdx = ")
                .context("Bad graph node")?
                .parse()?,
            slot.strip_prefix("m_dataSlotIdx = ")
                .context("Missing graph slot")?
                .parse()?,
        ));
    }
    let paths = strings(lines, "m_nodePaths", "")?;
    let resources = strings(lines, "m_resources", "resource:")?;
    let nodes = nodes(lines, paths, &resources, &refs)?;
    ensure!(root < nodes.len(), "Bad graph root");
    Ok(Graph {
        variation,
        skeleton,
        root,
        controls,
        resources,
        nodes,
    })
}
fn parse(input: &str, expected: &Map<String, Set<String>>) -> Result<Map<String, Graph>> {
    let mut graphs = Map::new();
    let mut records = input.trim_start_matches('\u{feff}').lines();
    while let Some(header) = records.next() {
        if !header.starts_with('[') {
            continue;
        }
        let (position, name) = header.split_once("] ").context("Unknown graph record")?;
        ensure!(
            position == format!("[{}/{}", graphs.len() + 1, expected.len()),
            "Graph count or order changed"
        );
        let name = name
            .strip_suffix("_c")
            .filter(|n| n.ends_with(".vnmgraph"))
            .context("Expected animation graph")?;
        let links = expected.get(name).context("Unexpected graph name")?;
        let graph = graph(&mut records).with_context(|| format!("Read graph {name}"))?;
        ensure!(
            links.contains(&graph.skeleton) && graph.resources.iter().all(|n| links.contains(n)),
            "Graph slots differ from compiled references in {name}"
        );
        ensure!(
            graphs.insert(name.into(), graph).is_none(),
            "Duplicate graph {name}"
        );
    }
    ensure!(
        !graphs.is_empty() && graphs.len() == expected.len(),
        "Incomplete graph set"
    );
    Ok(graphs)
}
pub(crate) fn load(game: &Path, expected: &Map<String, Set<String>>) -> Result<Map<String, Graph>> {
    let result = Command::new(install::vrf()?)
        .arg("-i")
        .arg(game.join("pak01_dir.vpk"))
        .arg("--game")
        .arg(game)
        .args(["-e", "vnmgraph_c", "-b", "DATA"])
        .output()?;
    ensure!(
        result.status.success(),
        "Could not read graphs: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    parse(std::str::from_utf8(&result.stdout)?, expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = r#"[1/1] main.vnmgraph_c
	m_variationID = "Small"
	m_skeleton = resource:"unit.vnmskel"
	m_nRootNodeIdx = 1
	m_controlParameterIDs = [  ]
	m_referencedGraphSlots =
	[
		{
			m_nNodeIdx = 1
			m_dataSlotIdx = 0
		},
	]
	m_nodePaths =
	[
		"clip",
		"subgraph",
	]
	m_resources =
	[
		resource:"nested.vnmgraph",
		resource:"attack.vnmclip",
	]
	m_nodes =
	[
		{
			_class = "CNmClipNode::CDefinition"
			m_nNodeIdx = 0
			m_nDataSlotIdx = 1
		},
		{
			_class = "CNmReferencedGraphNode::CDefinition"
			m_nNodeIdx = 1
			m_nReferencedGraphIdx = 0
		},
	]
"#;
    fn run(text: &str) -> Result<Graph> {
        let links = Set::from([
            "nested.vnmgraph".into(),
            "attack.vnmclip".into(),
            "unit.vnmskel".into(),
        ]);
        Ok(parse(text, &Map::from([("main.vnmgraph".into(), links)]))?
            .remove("main.vnmgraph")
            .unwrap())
    }
    #[test]
    fn distinguishes_direct_nested_and_unused_slots() -> Result<()> {
        let g = run(SOURCE)?;
        assert_eq!(g.nodes[0].slot, Some(1));
        assert_eq!(g.resources[1], "attack.vnmclip");
        assert_eq!(g.nodes[g.root].slot, Some(0));
        let unused = run(&SOURCE.replace("m_nDataSlotIdx = 1", "m_nDataSlotIdx = -1"))?;
        assert_eq!(unused.nodes[0].slot, Some(-1));
        Ok(())
    }
    #[test]
    fn rejects_stale_and_truncated_graphs() {
        for (from, to) in [
            ("attack.vnmclip", "wrong.vnmclip"),
            ("m_nNodeIdx = 0", "m_nNodeIdx = 2"),
            ("m_nDataSlotIdx = 1", "m_nDataSlotIdx = 0"),
            ("m_dataSlotIdx = 0", "m_dataSlotIdx = 2"),
            ("1/1", "1/2"),
            ("m_nRootNodeIdx = 1", "m_nRootNodeIdx = 2"),
        ] {
            assert!(run(&SOURCE.replace(from, to)).is_err(), "{from}");
        }
        assert!(run(&SOURCE[..SOURCE.len() - 3]).is_err());
    }
}
