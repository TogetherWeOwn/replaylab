//! Build the selectable replay schema from a recording. Nothing here proves a rendered box.
use super::{Recording, play::Rules};
use anyhow::{Result, ensure};
use serde::Serialize;
use source2_demo::{
    metadata::EntityFieldUpdate, prelude::*, proto::CCitadelUserMessageDamage as Damage,
};
use std::collections::{BTreeMap as Map, BTreeSet as Set};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::Path,
};

#[derive(Serialize, serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Group {
    #[serde(skip_serializing_if = "Option::is_none")]
    first_tick: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bullet_tick: Option<u32>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    declared: Map<String, String>,
    states: Map<String, Map<i32, u32>>,
}
#[derive(Default)]
struct Inventory {
    types: Map<String, Group>,
}
const ENUMS_6965: &[&str] = &[
    "CCitadel_Ability_Baba_BubblingBrew::EState",
    "DoorState_t",
    "EAttachState_t",
    "EBabaBenchMeleeState",
    "ECatStatueState_t",
    "EClimbRopeState_t",
    "EFencerUltState_t",
    "EFireMode_t",
    "EFlightState",
    "ELashGrappleState",
    "ELeapState_t",
    "EMeleeHold_AttackState",
    "EPlantLeapPhase_t",
    "EPlayerPlayState",
    "ERocketeerState",
    "ESwingState_t",
    "ETelepunchState_t",
    "ETier3Phase_t",
    "ETier3State_t",
    "EUltimateState_t",
    "EViscousBowlingBallState_t",
    "NPC_STATE",
    "PG_RisingRamState",
    "PointWorldTextReorientMode_t",
    "RenderMode_t",
];

fn state_name(name: &str) -> bool {
    let tag = name.to_ascii_lowercase();
    tag.contains("state")
        || tag.ends_with("phase")
        || tag.ends_with("stage")
        || tag.ends_with("mode")
        || tag.ends_with("status")
}
fn identifier(name: &str) -> bool {
    name.len() <= 96
        && name.starts_with("m_")
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
pub(crate) fn state_value(name: &str, value: &FieldValue) -> Option<i32> {
    if !identifier(name) {
        return None;
    }
    if let FieldValue::Boolean(v) = value {
        return Some(i32::from(*v));
    }
    if !state_name(name) {
        return None;
    }
    let v = match *value {
        FieldValue::Signed32(v) => v,
        FieldValue::Signed16(v) => v.into(),
        FieldValue::Signed8(v) => v.into(),
        FieldValue::Unsigned32(v) => i32::try_from(v).ok()?,
        FieldValue::Unsigned16(v) => v.into(),
        FieldValue::Unsigned8(v) => v.into(),
        _ => return None,
    };
    Some(v)
}
impl Inventory {
    fn observe(&mut self, ty: &str, tick: u32, name: &str, v: &FieldValue) {
        if let Some(value) = state_value(name, v) {
            self.types
                .entry(ty.into())
                .or_default()
                .states
                .entry(name.into())
                .or_default()
                .entry(value)
                .or_insert(tick);
        }
    }
}
fn team(e: &Entity) -> Option<u8> {
    if let Ok(FieldValue::Unsigned8(n)) = e.get_property("m_iTeamNum") {
        Some(*n)
    } else {
        None
    }
}
fn bullet(
    kind: Option<i32>,
    loss: Option<i32>,
    from: Option<u8>,
    to: Option<u8>,
    sent: Option<i32>,
    received: u32,
) -> bool {
    kind == Some(1)
        && loss.is_some_and(|lost| lost > 0)
        && matches!(from, Some(2 | 3))
        && to.is_some_and(|t| (2..=4).contains(&t))
        && from != to
        && sent
            .and_then(|v| u32::try_from(v).ok())
            .is_some_and(|s| received.abs_diff(s) <= 1)
}
impl Observer for Inventory {
    fn interests(&self) -> Interests {
        Interests::ENTITY_STATE
            | Interests::ENTITY_EVENTS
            | Interests::ENTITY_FIELD_UPDATES
            | Interests::CITADEL_USER_MESSAGE
    }
    fn on_entity(&mut self, c: &Context, event: EntityEvents, x: &Entity) -> ObserverResult {
        if !matches!(event, EntityEvents::Created) || c.tick() == u32::MAX {
            return Ok(());
        }
        let class = x.class().name();
        self.types
            .entry(class.into())
            .or_default()
            .first_tick
            .get_or_insert(c.tick());
        for f in x.fields() {
            if let Some(v) = f.value {
                self.observe(class, c.tick(), &f.name, v)
            }
        }
        Ok(())
    }
    fn on_entity_field_updates(
        &mut self,
        c: &Context,
        x: &Entity,
        updates: &[EntityFieldUpdate],
    ) -> ObserverResult {
        if c.tick() != u32::MAX {
            for u in updates {
                self.observe(x.class().name(), c.tick(), &u.name, &u.after)
            }
        }
        Ok(())
    }
    fn on_citadel_user_message(
        &mut self,
        c: &Context,
        kind: CitadelUserMessageIds,
        bytes: &[u8],
    ) -> ObserverResult {
        if !matches!(kind, CitadelUserMessageIds::KEUserMsgDamage) || c.tick() == u32::MAX {
            return Ok(());
        }
        let msg = Damage::decode(bytes)?;
        let find = |id: Option<i32>| c.entities().get_by_index(usize::try_from(id?).ok()?).ok();
        if let (Some(a), Some(b)) = (find(msg.entindex_attacker), find(msg.entindex_victim))
            && !a.left_stream()
            && !b.left_stream()
            && a.class().name() == "CCitadelPlayerPawn"
            && bullet(
                msg.citadel_type,
                msg.health_lost,
                team(a),
                team(b),
                msg.server_tick,
                c.net_tick(),
            )
        {
            self.types
                .entry(b.class().name().into())
                .or_default()
                .bullet_tick
                .get_or_insert(c.tick());
        }
        Ok(())
    }
}
pub(crate) fn scan(home: &Path, mid: u32, path: &Path) -> Result<()> {
    ensure!(
        !path.try_exists()? && !path.is_symlink(),
        "Choose a new inventory filename"
    );
    let recording = Recording::for_analysis(home, mid)?;
    let mut parser = Parser::from_reader(BufReader::new(File::open(&recording.path)?))?;
    let rules = parser.register_observer::<Rules>();
    let inventory = parser.register_observer::<Inventory>();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parser.run_to_end()))
        .map_err(|_| anyhow::anyhow!("Unrecognized replay encoding"))??;
    let client = recording.client();
    ensure!(
        parser.context().game_build() == client,
        "Unexpected recording client"
    );
    let play = rules.borrow().finish(mid)?;
    let mut data = inventory.borrow_mut();
    let mut classes = Set::new();
    for class in parser.context().classes().iter() {
        let name = class.name();
        if name.is_empty() {
            continue;
        }
        ensure!(
            name.len() <= 256 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "Unrecognized replay class name"
        );
        classes.insert(name.to_owned());
        let group = data.types.entry(name.into()).or_default();
        for (field, ty) in class.scalar_fields() {
            if identifier(field)
                && (ty == "bool" || state_value(field, &FieldValue::Signed32(0)).is_some())
            {
                group.declared.insert(field.to_owned(), ty.to_owned());
            }
        }
    }
    ensure!(
        !classes.is_empty() && data.types.keys().all(|k| classes.contains(k)),
        "Class table changed"
    );
    let mut states = 0usize;
    let mut bullets = 0usize;
    for group in data.types.values() {
        states += group.states.values().map(Map::len).sum::<usize>();
        bullets += usize::from(group.bullet_tick.is_some())
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let mut writer = BufWriter::new(&mut file);
    let doc = serde_json::json!({"schema":1,"match":mid,"client":client,"recording":recording.digest(),"play":play,"types":data.types});
    serde_json::to_writer(&mut writer, &doc)?;
    writer.flush()?;
    drop(writer);
    recording.check()?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    println!(
        "{}",
        serde_json::json!({"catalog":path,"classes":classes.len(),"states":states,"types_with_bullet_loss":bullets})
    );
    Ok(())
}
pub(crate) fn compile(paths: &[std::path::PathBuf], out: &Path) -> Result<()> {
    use crate::replay_types::Types;
    let mut expected = Set::<String>::new();
    let mut inventories = Map::<String, Group>::new();
    for path in paths {
        let file: serde_json::Value = crate::read(path)?;
        ensure!(
            file["schema"] == 1 && file["client"] == 6965,
            "Use a client 6965 inventory"
        );
        let classes: Map<String, Group> = serde_json::from_value(file["types"].clone())?;
        let names = classes.keys().cloned().collect::<Set<_>>();
        ensure!(
            !names.is_empty() && (expected.is_empty() || expected == names),
            "Class tables differ"
        );
        expected = names;
        for (class, group) in classes {
            ensure!(
                class.len() <= 256
                    && !class.is_empty()
                    && class
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "Invalid class name"
            );
            let combined = inventories.entry(class).or_default();
            for (field, ty) in group.declared {
                ensure!(
                    identifier(&field) && !ty.is_empty() && (ty == "bool" || state_name(&field)),
                    "Unrecognized declared state"
                );
                ensure!(
                    combined.declared.entry(field).or_insert_with(|| ty.clone()) == &ty,
                    "Conflicting state declarations"
                );
            }
            for (field, values) in group.states {
                ensure!(
                    identifier(&field) && !values.is_empty(),
                    "Unrecognized state"
                );
                combined.states.entry(field).or_default().extend(values);
            }
        }
    }
    let mut all = Types::new();
    let mut has_flags = false;
    for (class, group) in inventories {
        let mut states = Map::new();
        for (field, values) in group.states {
            let ty = group.declared.get(&field).map(String::as_str);
            let valid = values.keys().copied().all(|v| match (ty, field.as_str()) {
                (Some("bool"), _) | (None, "m_pChoreoComponent" | "m_pModifierProp") => {
                    matches!(v, 0 | 1)
                }
                (Some("uint8"), _) => u8::try_from(v).is_ok(),
                (Some("uint16"), _) => u16::try_from(v).is_ok(),
                (Some("uint32"), _) => v >= 0,
                (Some("int8"), _) => i8::try_from(v).is_ok(),
                (Some("int16"), _) => i16::try_from(v).is_ok(),
                (Some("int32"), _) => true,
                (Some(name), _) => v >= 0 && ENUMS_6965.contains(&name),
                (None, _) => false,
            });
            ensure!(valid, "Invalid state values for {class}.{field}");
            states.insert(field, values.into_keys().collect());
        }
        for (field, ty) in group.declared {
            if ty == "bool" {
                states.insert(field, Set::from([0, 1]));
                has_flags = true;
            }
        }
        all.insert(class, states);
    }
    ensure!(has_flags, "The type declaration table is missing");
    let mut keys = Set::new();
    let mut buf = Vec::new();
    writeln!(buf, "{{")?;
    for (i, (class, states)) in all.iter().enumerate() {
        use crate::replay_types::{state_key, type_key};
        ensure!(keys.insert(type_key(class)), "Repeated type key");
        for (field, values) in states {
            for value in values {
                ensure!(
                    keys.insert(state_key(class, field, *value)),
                    "Repeated state key"
                );
            }
        }
        let comma = if i + 1 == all.len() { "" } else { "," };
        writeln!(
            buf,
            "  \"{}\":{}{}",
            class,
            serde_json::to_string(states)?,
            comma
        )?;
    }
    ensure!(keys.iter().all(|k| k.len() <= 96), "Type keys are too long");
    writeln!(buf, "}}")?;
    let dir = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    f.write_all(&buf)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(out)?;
    println!(
        "{}",
        serde_json::json!({"catalog":out,"types":all.len(),"states":keys.len()-all.len()})
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn compile_tables(first: Value, second: Value) -> Result<Value> {
        let dir = tempfile::tempdir()?;
        let paths = ["first.json", "second.json"].map(|p| dir.path().join(p));
        let out = dir.path().join("catalog.json");
        for (path, types) in paths.iter().zip([first, second]) {
            std::fs::write(
                path,
                json!({"schema":1,"client":6965,"types":types}).to_string(),
            )?;
        }
        let result = compile(&paths, &out);
        assert_eq!(out.exists(), result.is_ok());
        result?;
        crate::read(&out)
    }

    fn compile_inventory(declared: Value, states: Value) -> Result<Value> {
        compile_tables(
            json!({"Actor":{"states":states}}),
            json!({"Actor":{"declared":declared}}),
        )
    }

    #[test]
    fn numeric_states_require_a_declaration_for_the_same_class() -> Result<()> {
        let schema = json!({
            "Actor":{"declared":{"m_bArmed":"bool"}},
            "Other":{"declared":{"m_lifeState":"uint8"}}
        });
        for field in ["m_lifeState", "m_eMissingState"] {
            let data = json!({"Actor":{"states":{(field):{"2":7}}},"Other":{}});
            assert!(compile_tables(data.clone(), schema.clone()).is_err());
            assert!(compile_tables(schema.clone(), data).is_err());
        }
        let data = json!({
            "Actor":{"states":{"m_pChoreoComponent":{"1":9}}},
            "Other":{"states":{"m_lifeState":{"2":7}}}
        });
        let expected = json!({
            "Actor":{"m_bArmed":[0,1],"m_pChoreoComponent":[1]},
            "Other":{"m_lifeState":[2]}
        });
        assert_eq!(compile_tables(data.clone(), schema.clone())?, expected);
        assert_eq!(compile_tables(schema, data)?, expected);
        Ok(())
    }

    #[test]
    fn only_integer_and_enum_observations_can_form_numeric_states() {
        let states = json!({"m_nState":{"2":7}});
        let table = |ty: &str| json!({"m_bActive":"bool","m_nState":ty});
        for ty in [
            "int32",
            "NPC_STATE",
            "RenderMode_t",
            "CCitadel_Ability_Baba_BubblingBrew::EState",
        ] {
            assert!(compile_inventory(table(ty), states.clone()).is_ok(), "{ty}");
        }
        for ty in [
            "float32",
            "Vector",
            "CUtlString",
            "unknown",
            "uint64",
            "FakeState",
        ] {
            assert!(
                compile_inventory(table(ty), states.clone()).is_err(),
                "{ty}"
            );
        }
        assert!(compile_inventory(table("NPC_STATE"), json!({"m_nState":{"-1":7}})).is_err());
    }

    #[test]
    fn a_boolean_state_cannot_acquire_a_third_value() {
        let declared = json!({"m_bState":"bool"});
        assert!(compile_inventory(declared.clone(), json!({"m_bState":{"0":6,"1":9}})).is_ok());
        for number in ["2", "-1"] {
            assert!(compile_inventory(declared.clone(), json!({"m_bState":{(number):8}})).is_err());
        }
    }
    #[test]
    fn observed_health_is_not_a_selectable_state() {
        let declared = json!({"m_bActive":"bool","m_eSkullState":"int32"});
        assert!(compile_inventory(declared.clone(), json!({"m_eSkullState":{"2":7}})).is_ok());
        assert!(compile_inventory(declared, json!({"m_iHealth":{"52":7}})).is_err());
    }
    #[test]
    fn observed_flags_and_unsigned_states_must_fit_their_types() {
        let declared = json!({"m_bActive":"bool","m_lifeState":"uint8"});
        assert!(
            compile_inventory(
                declared.clone(),
                json!({"m_pModifierProp":{"1":9},"m_lifeState":{"2":7}})
            )
            .is_ok()
        );
        for invalid in [
            json!({"m_pModifierProp":{"2":9}}),
            json!({"m_lifeState":{"-1":7}}),
            json!({"m_lifeState":{"256":7}}),
        ] {
            assert!(compile_inventory(declared.clone(), invalid).is_err());
        }
    }
    #[test]
    fn no_positions_names_or_health_values_become_classes() {
        assert_eq!(
            state_value("m_eSkullState", &FieldValue::Signed32(2)),
            Some(2)
        );
        assert_eq!(
            state_value("m_lifeState", &FieldValue::Unsigned8(0)),
            Some(0)
        );
        assert_eq!(
            state_value("m_bActive", &FieldValue::Boolean(false)),
            Some(0)
        );
        assert!(state_value("m_iHealth", &FieldValue::Signed32(52)).is_none());
        assert!(state_value("m_flAttackableTime", &FieldValue::Float(12.)).is_none());
        assert!(state_value("m_sName", &FieldValue::String("test".into())).is_none());
    }
    #[test]
    fn evidence_is_one_actual_loss_with_player_team_and_matching_clock() {
        assert!(bullet(Some(1), Some(8), Some(3), Some(2), Some(100), 101));
        assert!(bullet(Some(1), Some(8), Some(2), Some(4), Some(100), 100));
        assert!(!bullet(Some(1), Some(0), Some(3), Some(2), Some(100), 100));
        assert!(!bullet(Some(1), Some(8), Some(3), Some(3), Some(100), 100));
        assert!(!bullet(Some(2), Some(8), Some(3), Some(2), Some(100), 100));
        assert!(!bullet(Some(1), Some(8), Some(3), Some(2), Some(100), 102));
        assert!(!bullet(Some(1), Some(8), Some(3), None, Some(100), 100));
    }
}
