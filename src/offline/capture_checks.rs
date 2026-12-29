use super::super::plan::Subject;
use flate2::{Compression, write::ZlibEncoder};
use serde_json::Value;
use std::io::Write;

#[test]
fn orb_history_checks_the_arrival_image_and_all_extra_draws() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("arrival.png");
    save_png(&path, 2, 1, &[10, 20, 30, 255, 40, 50, 60, 255])?;
    let passes: Vec<_> = (0..8)
        .map(|i| {
            json!({
                "step":72+8*i, "removed":[], "z_sha256":"a".repeat(64),"d24s8_sha256":"b".repeat(64)
            })
        })
        .collect();
    let proof: Proof = serde_json::from_value(json!({"schema":8, "actors":[], "passes":passes}))?;
    let row = json!({"frame":{"tick":3000,"engine_tick":5000,"orb_first_seen_engine_tick":4952},
        "endpoint_checks":796, "source":{"unit":{"seek_tick":2725}},
        "arrival_sha256":sha(&path)?,"width":2,"height":1});
    let check = |data: &Value| check_orb_history(dir.path(), data, &proof, 2725);
    check(&row)?;
    for (key, bad) in [
        ("/endpoint_checks", 262),
        ("/endpoint_checks", 795),
        ("/endpoint_checks", 797),
        ("/source/unit/seek_tick", 2726),
        ("/width", 3),
        ("/frame/orb_first_seen_engine_tick", 4724),
        ("/frame/orb_first_seen_engine_tick", 5001),
    ] {
        let mut changed = row.clone();
        *changed.pointer_mut(key).unwrap() = json!(bad);
        assert!(check(&changed).is_err(), "{key}");
    }
    fs::write(&path, b"wrong bytes")?;
    assert!(check(&row).is_err());
    Ok(())
}

fn example_shot() -> Shot {
    let subject = |entity| Subject {
        entity,
        serial: 7,
        origin: [1., 2., 3.],
        event: None,
    };
    Shot {
        match_id: Some(1),
        view: Some(36),
        tick: 100,
        engine_tick: 201,
        pose: [10., 20., 30., 0., 0., 0.],
        hero: subject(1),
        unit: subject(2),
        original: "e".repeat(64),
        recording: "e".repeat(64),
        version: 6965,
        build: 27678042,
    }
}

fn verify_fixture(change: impl FnOnce(&mut Value, &mut Value)) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut job = request();
    job.width = 640;
    let shot = example_shot();
    let profile: Value = serde_json::from_slice(files::PROFILES)?;
    let installed = files::Installed {
        game: job.request.game.clone(),
        build: shot.build,
        version: shot.version,
        measurement: None,
        extended: true,
        hashes: Default::default(),
        layout: serde_json::from_value(profile["variants"][0]["symbols"].clone())?,
    };
    let selection: Selection = serde_json::from_value(json!({
        "classes":["trooper_medic_sapphire","trooper_ranged_sapphire"], "units":{"12":[3],"13":[3]}
    }))?;
    let mut pixels = vec![255; 640 * 360 * 4];
    pixels[0..3].fill(0);
    save_png(&root.join("frame.png"), 640, 360, &pixels)?;
    let actors: Vec<_> = (1..=14)
        .map(|id| {
            let player = !matches!(id, 2 | 3);
            json!({"entity":id,"serial":7,"team":3,"origin":[1.,2.,3.],
            "kind":if player{"CCitadelPlayerPawn"}else{"CNPC_Trooper"},
            "hero":player.then_some(id),"token":(!player).then_some(id+10),
            "drawable":id<=3,"model":(id<=3).then_some("models/test.vmdl")})
        })
        .collect();
    let depth = root.join("depth");
    fs::create_dir(&depth)?;
    let mut passes = vec![];
    let mut original = vec![0u8; pixels.len()];
    for (i, removed) in [
        vec![],
        vec![1, 2, 3],
        vec![1, 3],
        vec![2],
        vec![2, 3],
        vec![1],
        vec![1, 2, 3],
        vec![],
    ]
    .into_iter()
    .enumerate()
    {
        let mut raw = vec![0u8; pixels.len()];
        for (actor, start, end) in [(2, 0, 400), (3, 400, 1200)] {
            if !removed.contains(&actor) {
                for p in raw[start * 4..end * 4].chunks_exact_mut(4) {
                    p[0] = 1;
                }
            }
        }
        let hash = digest(&raw);
        if i == 0 {
            original.clone_from(&raw)
        } else {
            for (p, base) in raw.iter_mut().zip(&original) {
                *p ^= *base
            }
        }
        let path = depth.join(format!("{i}.z"));
        let mut file = ZlibEncoder::new(File::create_new(&path)?, Compression::fast());
        file.write_all(&raw)?;
        file.finish()?;
        passes.push(
            json!({"step":72+8*i,"removed":removed,"z_sha256":sha(&path)?,"d24s8_sha256":hash}),
        );
    }
    let mut proof = json!({"schema":8, "actors":actors,"passes":passes,
        "color_patches":[],"selection":{"classes":selection.classes,"excluded":[1]},
        "display":{"citadel_player_glow_disabled":true,"citadel_trooper_glow_disabled":true}});
    let shown = |entity, kind: &str| {
        json!({"entity":entity,"serial":7,"type":kind,
        "packet_origin":[1.,2.,3.],"scene_origin":[1.,2.,3.]})
    };
    let camera = json!([10., 20., 30., 0., 0., 0., 90.]);
    let mut row = json!({
        "schema":1,"use":"review_only","source":shot,"pipeline":"Citadel","labels_produced":false,
        "client_profile":digest(files::PROFILES),"render_profile":digest(files::CORE),
        "index":{"groups":["start","dl_midtown"]},"endpoint_checks":262,
        "frame":{"tick":100,"engine_tick":201,"entities":14,"observer_mode":4,
             "identity_sha256":"a".repeat(64),"clocks":[201,201,201,201],"camera":camera,"session_camera":camera,
             "subjects":[shown(1,"player"),shown(2,"npc_trooper")]},
        "width":640,"height":360,"loaded_modules":{},"png_sha256":sha(&root.join("frame.png"))?,
        "rgba_sha256":digest(&pixels)
    });
    change(&mut row, &mut proof);
    let path = root.join("visibility.json");
    save(&path, &proof)?;
    row["visibility_sha256"] = json!(sha(&path)?);
    save(&root.join("frame.json"), &row)?;
    job.verify(root, &shot, &installed, Some(&selection))
}
#[test]
fn history_binds_every_step_to_this_image_and_launch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path().join("result");
    fs::create_dir(&folder)?;
    let shot = example_shot();
    let image = [0, 1, 2, 255];
    let steps: Vec<_> = (0..=8)
        .map(|i| {
            json!({"tick":92+i,"engine":193+i,"client_ticks":193+i,"effect_seconds":0.,
            "pre_output_seconds":(i>=3).then_some(0.015625),"advance":"tick","drawn":i>=6,"elapsed_us":i*100})
        })
        .collect();
    let mut trace: Playback = serde_json::from_value(json!({
        "interval":0.015625,"steps":steps,"image_step":0,"rgba_sha256":""
    }))?;
    trace.image(8, &image);
    let row = json!({"source":shot,"endpoint_checks":22,"rgba_sha256":digest(&image)});
    let file = folder.join("frame.json");
    save(&file, &row)?;
    trace.save(&folder)?;
    let path = folder.join("playback.json");
    let original = document(&path)?;
    let original_frame = fs::read(&file)?;
    let check = || Playback::check_file(&folder, &shot, &document(&file)?, false);
    check()?;
    let replace = |p: &Path, value: &Value| -> Result<()> {
        fs::write(p, serde_json::to_vec_pretty(value)?)?;
        Ok(())
    };
    for (field, bad) in [
        ("/launch", json!("another-launch")),
        ("/playback/steps/2/tick", json!(93)),
        ("/playback/steps/2/engine", json!(196)),
        ("/playback/steps/2/client_ticks", json!(195.5)),
        ("/playback/steps/6/drawn", json!(false)),
        ("/playback/steps/3/elapsed_us", json!(0)),
        ("/playback/steps/7/advance", json!("held")),
        ("/playback/image_step", json!(7)),
        ("/playback/rgba_sha256", json!(digest(&[2, 1, 0, 255]))),
    ] {
        let mut bad_record = original.clone();
        *bad_record.pointer_mut(field).unwrap() = bad;
        replace(&path, &bad_record)?;
        assert!(check().is_err(), "{field}");
    }
    let mut shorter = original.clone();
    shorter["playback"]["steps"]
        .as_array_mut()
        .unwrap()
        .remove(2);
    replace(&path, &shorter)?;
    assert!(check().is_err());
    replace(&path, &original)?;
    for (field, bad) in [
        ("/source/recording", json!("f".repeat(64))),
        ("/source/view", json!(37)),
        ("/rgba_sha256", json!(digest(&[2, 1, 0, 255]))),
    ] {
        let mut other = row.clone();
        *other.pointer_mut(field).unwrap() = bad;
        replace(&file, &other)?;
        assert!(check().is_err(), "{field}");
    }
    replace(&file, &row)?;
    assert_eq!(fs::read(&file)?, original_frame);
    check()
}

#[test]
fn history_is_only_for_a_single_original_view() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut job = request();
    job.record_playback = true;
    job.request.demo = dir.path().join("local.dem");
    File::create_new(&job.request.demo)?;
    job.validate()?;
    job.request.also.push(10);
    assert!(job.validate().is_err());
    job.request.also.clear();
    job.request.rewrite = Some("rewrite.json".into());
    assert!(job.validate().is_err());
    Ok(())
}
#[test]
fn clock_trials_change_only_the_declared_inputs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut job = request();
    job.request.demo = dir.path().join("local.dem");
    File::create_new(&job.request.demo)?;
    let shot = example_shot();
    for (trial, pulse, rate, lead) in [
        (Trial::Control, false, false, 8),
        (Trial::Pulse, true, false, 8),
        (Trial::Rate, false, true, 8),
        (Trial::Both, true, true, 8),
        (Trial::Early, true, true, 275),
        (Trial::Pre, false, false, 275),
        (Trial::PreRate, false, true, 275),
        (Trial::PrePulse, true, false, 275),
        (Trial::ShortInterval, true, true, 275),
        (Trial::Twice, true, true, 275),
        (Trial::Half, true, true, 275),
        (Trial::Grouped, true, true, 275),
        (Trial::Aligned, true, true, 275),
        (Trial::Scheduled, true, true, 275),
        (Trial::Opening, true, true, 275),
        (Trial::Continuous, false, true, 8),
        (Trial::PauseSim, true, true, 275),
        (Trial::PausePre, true, true, 275),
        (Trial::PauseBoth, true, true, 275),
    ] {
        assert_eq!(
            (trial.pulse(), trial.rate(), trial.lead(&shot)),
            (pulse, rate, lead)
        );
        job.effect_trial = trial;
        job.record_playback = false;
        assert_eq!(job.validate().is_ok(), trial == Trial::Control);
        job.record_playback = true;
        job.validate()?;
        job.measure = false;
        assert!(job.validate().is_err());
        job.measure = true;
    }
    Ok(())
}
#[test]
fn two_troopers_and_a_hidden_player_are_valid() -> Result<()> {
    verify_fixture(|_, _| {})
}
#[test]
fn recorded_entities_must_fit_the_scene() {
    for count in [0, 13, 16385] {
        assert!(verify_fixture(|row, _| row["frame"]["entities"] = json!(count)).is_err());
    }
}
#[test]
fn a_public_camera_cannot_use_the_practice_map() {
    assert!(verify_fixture(|row, _| row["index"]["groups"] = json!(["dl_midtown"])).is_err());
}
#[test]
fn a_reused_subject_slot_cannot_supply_a_mask() {
    assert!(verify_fixture(|_, proof| proof["actors"][1]["serial"] = json!(8)).is_err());
}
#[test]
fn an_excluded_actor_cannot_supply_a_color_patch() {
    assert!(
        verify_fixture(
            |_, proof| proof["color_patches"] = json!([{"entity":1,"pixels":16,"bbox":[1,1,5,5]}])
        )
        .is_err()
    );
}
