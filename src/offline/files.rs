//! Match an entire installed build to one bundled layout before loading any library.
use crate::install::sha;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) const CORE: &[u8] = include_bytes!("../../native_replay/profile.json");
pub(super) const PROFILES: &[u8] = include_bytes!("../../native_replay/client_modules.json");
const VARIANTS: [&str; 4] = ["client", "server", "panorama", "panoramauiclient"];
type Hashes = BTreeMap<String, String>;

#[derive(Deserialize)]
struct Core {
    revision: u32,
    modules: Hashes,
}
#[derive(Deserialize)]
struct Catalog {
    common: Hashes,
    variants: Vec<Variant>,
}
#[derive(Deserialize)]
struct Variant {
    hashes: Hashes,
    measurement: Option<Component>,
    extended_build: Option<Version>,
    symbols: Symbols,
}
#[derive(Deserialize)]
struct Version {
    build: u64,
    version: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Symbols {
    pub client: Client,
    pub server: Server,
    pub panorama: Panorama,
    pub panoramauiclient: PanoramaClient,
}

fn address<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let s = String::deserialize(d)?;
    let hex = s
        .strip_prefix("0x")
        .filter(|h| {
            (4..=7).contains(&h.len())
                && !h.starts_with('0')
                && h.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| serde::de::Error::custom("Invalid module offset"))?;
    usize::from_str_radix(hex, 16).map_err(serde::de::Error::custom)
}
macro_rules! layout {
    ($name:ident, $($field:ident),+ $(,)?)=>{
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        pub(super) struct $name {
            $(#[serde(deserialize_with="address")] pub $field:usize),+
        }
        impl $name{
            pub fn bind(&self,base:usize,len:usize)->Result<Self>{
                ensure!(base!=0 && base.checked_add(len).is_some() && $(self.$field<len)&&+,"Symbol outside the verified library");
                Ok(Self{$($field:base+self.$field),+})
            }
        }
    };
}
layout!(Component, render_type, enable_rendering);
layout!(
    Client,
    bind_panorama,
    boundary_index,
    camera_tracker,
    client_type,
    client_ui_type,
    config_type,
    controller_pawn,
    current_camera,
    director,
    director_state,
    entity_factory,
    entity_factory_type,
    entity_system,
    entity_system_type,
    game_resources,
    input_service,
    local_pawn,
    loop_delegate,
    loop_delegate_type,
    loop_dependency,
    loop_factory,
    loop_factory_type,
    loop_service,
    loop_state,
    loop_type,
    manifest_task_type,
    observer_controller,
    observer_pawn_type,
    observer_services_type,
    observer_slot,
    panels,
    panorama_client,
    panorama_engine,
    physics,
    render_device,
    scene_system,
    scene_utils,
    select_director,
    server_engine,
    set_abs_angles,
    set_abs_origin,
    set_camera_angles,
    set_view_angles,
    startup,
    subclass_system,
    subclass_system_type,
    system_event_count,
    system_event_table,
    ui_layout,
    ui_root,
    view_owner
);
layout!(
    Server,
    base_options_type,
    boundary_event,
    config_owner,
    config_owner_type,
    config_type,
    configure_local,
    convars,
    decals,
    decals_type,
    entities,
    init_payload,
    init_session,
    jobs,
    jobs_type,
    level_data,
    level_service,
    local_ready,
    local_registry,
    lookup_local,
    loop_delegate,
    loop_factory,
    loop_factory_type,
    loop_type,
    manifest_task_type,
    pending_jobs,
    session_message_type,
    session_options_type,
    startup_count,
    startup_objects,
    subclass_factory,
    subclass_registry,
    subclass_system,
    subclass_system_type,
    update_jobs
);
layout!(Panorama, engine_type, window_type);
layout!(PanoramaClient, ui_engine);

pub fn module_path(game: &Path, name: &str) -> PathBuf {
    let mut root = game.to_owned();
    if matches!(name, "client" | "host" | "server") {
        root.push("citadel");
    }
    root.join("bin/win64").join(format!("{name}.dll"))
}

fn field<'a>(input: &'a str, name: &str) -> Result<&'a str> {
    let mut matches = input.lines().filter_map(|row| {
        let mut parts = row.trim().split('"');
        if parts.next()?.is_empty() && parts.next()?.eq_ignore_ascii_case(name) {
            let gap = parts.next()?;
            let value = parts.next()?;
            if !gap.is_empty()
                && gap.trim().is_empty()
                && parts.next()?.is_empty()
                && parts.next().is_none()
            {
                return Some(value);
            }
        }
        None
    });
    let value = matches
        .next()
        .with_context(|| format!("Missing Steam field {name}"))?;
    ensure!(matches.next().is_none(), "Ambiguous Steam field {name}");
    Ok(value)
}

pub fn steam_build(game: &Path) -> Result<u64> {
    let apps = game.ancestors().nth(3).context("Missing Steam library")?;
    let text = fs::read_to_string(apps.join("appmanifest_1422450.acf"))?;
    let text = text.trim_start_matches('\u{feff}');
    let folder = field(text, "installdir")?;
    let build = field(text, "buildid")?;
    ensure!(
        field(text, "appid")? == "1422450"
            && field(text, "StateFlags")? == "4"
            && !build.starts_with('0')
            && build.len() <= 19
            && build.bytes().all(|b| b.is_ascii_digit())
            && build == field(text, "TargetBuildID")?,
        "Finish the Steam update before using the client"
    );
    ensure!(
        game.parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            == Some(folder)
            && game == apps.join("common").join(folder).join("game"),
        "Wrong Steam installation"
    );
    Ok(build.parse()?)
}

pub(super) struct Installed {
    pub measurement: Option<Component>,
    pub game: PathBuf,
    pub build: u64,
    pub version: u32,
    pub hashes: Hashes,
    pub extended: bool,
    pub layout: Symbols,
}
impl Installed {
    pub fn verify(game: &Path, practice: bool) -> Result<Self> {
        ensure!(
            cfg!(target_os = "windows") && cfg!(target_arch = "x86_64"),
            "Windows x64 is required"
        );
        let build = steam_build(game)?;
        let inf = fs::read_to_string(game.join("citadel/steam.inf"))?;
        let mut versions = inf.lines().filter_map(|s| s.strip_prefix("ClientVersion="));
        let version = versions
            .next()
            .context("Client version missing")?
            .parse::<u32>()?;
        ensure!(versions.next().is_none(), "Ambiguous client version");
        let mut hashes = Hashes::new();
        for name in VARIANTS {
            hashes.insert(name.into(), sha(&module_path(game, name))?);
        }
        let catalog: Catalog = serde_json::from_slice(PROFILES)?;
        let core: Core = serde_json::from_slice(CORE)?;
        ensure!(core.revision == 1, "Unknown renderer profile");
        let mut matched = None;
        for info in catalog.variants {
            let same = info.hashes == hashes;
            if let Some(ext) = &info.extended_build {
                ensure!(
                    (ext.build == build) == same && (!same || ext.version == version),
                    "Steam build and installed client disagree"
                );
            }
            if same {
                ensure!(matched.replace(info).is_none(), "Ambiguous client layout");
            }
        }
        let profile = matched.context("No verified layout for these game libraries")?;
        for (name, expected) in core.modules.into_iter().chain(catalog.common) {
            ensure!(
                !VARIANTS.contains(&name.as_str()),
                "Conflicting renderer profile"
            );
            if name == "navsystem" && !practice {
                continue;
            }
            if let Some(known) = hashes.get(&name) {
                ensure!(*known == expected, "Inconsistent profile for {name}");
            } else {
                ensure!(
                    sha(&module_path(game, &name))? == expected,
                    "Verify the current game build for {name}"
                );
                hashes.insert(name, expected);
            }
        }
        ensure!(
            steam_build(game)? == build,
            "Steam build changed during file verification"
        );
        Ok(Self {
            game: game.to_owned(),
            build,
            version,
            hashes,
            extended: profile.extended_build.is_some(),
            layout: profile.symbols,
            measurement: profile.measurement,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_profile_required() -> Result<()> {
        let catalog: Catalog = serde_json::from_slice(PROFILES)?;
        for p in catalog.variants {
            ensure!(
                p.hashes.len() == VARIANTS.len()
                    && VARIANTS.iter().all(|n| p.hashes.contains_key(*n)),
                "Incomplete profile"
            );
            assert!(p.symbols.client.bind(1, 1).is_err());
            assert!(p.symbols.server.bind(0, usize::MAX).is_err());
            assert!(p.symbols.panorama.bind(1, 1).is_err());
            assert!(p.symbols.panoramauiclient.bind(1, 1).is_err());
        }
        assert!(field("\"buildid\" \"222\"\n\"BUILDID\" \"123\"", "buildid").is_err());
        Ok(())
    }
}
