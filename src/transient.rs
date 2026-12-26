use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A state match is a review candidate. Only a visible actor can supply a rectangle.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewTarget {
    pub entity: u16,
    pub serial: u32,
    pub key: String,
    pub bbox: Option<[u32; 4]>,
    pub pixels: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    OrbWindow,
    OrbClosed,
    Deadhead,
}

impl Target {
    pub fn key(self) -> &'static str {
        match self {
            Self::OrbWindow => "soul_ready",
            Self::OrbClosed => "soul_closed",
            Self::Deadhead => "deadhead",
        }
    }
}

#[derive(Deserialize, Serialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Evidence {
    Measured { mask: String },
    Proposal { queue: String, capture: String },
    Manual { proposal: String },
}

pub fn bullet(life: &Value, entity: u32, serial: u32, state: u64) -> bool {
    life["entity"] == entity
        && life["serial"] == serial
        && life.get("launch").is_some_and(Value::is_null)
        && life["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|m| {
                m["channel"] == "damage"
                    && m["in_stream"] == true
                    && m["attacker_kind"] == "CCitadelPlayerPawn"
                    && m["damage_type"] == 1
                    && matches!(m["attacker_team"].as_u64(), Some(2 | 3))
                    && matches!(m["team"].as_u64(), Some(2 | 3))
                    && m["team"] != m["attacker_team"]
                    && m["skull_state"] == state
                    && m["health_lost"].as_i64().is_some_and(|n| n > 0)
                    && m["server_net"]
                        .as_u64()
                        .zip(m["callback_net"].as_u64())
                        .is_some_and(|(a, b)| a.abs_diff(b) <= 1)
            })
        })
}
