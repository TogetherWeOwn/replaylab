//! Run the installed local practice profiles in one isolated process with the built-in recorder.
use super::{
    boundary::Offline,
    display::{Setting, Value, Variables},
    ffi::*,
    host::{FS, RS},
    practice_plan::{BEGIN, CAPTURE, RATE, UNAVAILABLE},
    stage,
    start::Runtime,
};
use crate::client_receipt::{Player, Row};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    ffi::CString,
    path::{Path, PathBuf},
    time::Instant,
};

struct Options(BTreeMap<String, (Setting, I)>);
fn equals(value: Value, expected: I) -> bool {
    match value {
        Value::Bool(v) => i32::from(v) == expected,
        Value::Int(v) => v == expected,
        Value::Float(v) => v == expected as f32,
    }
}
impl Options {
    fn apply(&mut self, rt: &Runtime, config: &BTreeMap<String, I>) -> Result<()> {
        let vars = Variables::new(rt)?;
        ensure!(
            ptr(rt.server.convars) == vars.service,
            "Unexpected local practice variable service"
        );
        for (key, &expected) in config {
            let item = vars.lookup(key)?;
            ensure!(
                item.is_none() == UNAVAILABLE.contains(&key.as_str()),
                "Unexpected availability of {key}"
            );
            if let Some(mut item) = item {
                if !equals(item.read()?, expected) {
                    item.apply(&expected.to_string())?
                }
                self.0.insert(key.clone(), (item, expected));
            }
        }
        self.verify()
    }
    fn verify(&self) -> Result<()> {
        for (k, (item, v)) in &self.0 {
            ensure!(equals(item.read()?, *v), "Practice setting changed for {k}");
        }
        Ok(())
    }
}
fn local(settings: P) -> Result<()> {
    ensure!(
        settings != 0 && copy::<2>(settings + 0x84) == [1, 1] && !flag(settings + 0x72),
        "Local server mode not confirmed"
    );
    Ok(())
}
fn session(rt: &Runtime) -> Result<P> {
    let sv = &rt.server;
    let cfg = rt.host.get("GameConfigServerV001")?;
    ensure!(
        ptr(cfg) == sv.config_owner_type && slot(cfg, 21) == sv.configure_local,
        "Server configuration changed"
    );
    let tier = rt.host.module("tier0")?;
    let make = tier.symbol(c"?FromString@KeyValues@@SAPEAV1@PEBD0PEAPEBD@Z")?;
    let set = tier.symbol(c"?SetString@KeyValues@@QEAAXPEBD0@Z")?;
    let kv = call!(make,P,S=>c"Game".as_ptr(),S=>c"".as_ptr(),P=>0);
    ensure!(kv != 0, "Missing practice session");
    for (k, v) in [
        (c"mode", c"listenserver"),
        (c"levelname", c"dl_midtown"),
        (c"loadmap", c"1"),
        (c"localonly", c"1"),
        (c"no_steam_server", c"1"),
        (c"System/network", c"offline"),
    ] {
        call!(set,(),P=>kv,S=>k.as_ptr(),S=>v.as_ptr());
    }
    let mut store = [0usize; 20];
    let opts = out(&mut store);
    ensure!(
        call!(sv.init_session,P,P=>opts,P=>0,B=>false) == opts
            && ptr(opts) == sv.session_message_type,
        "Unexpected session configuration"
    );
    store[0] = sv.base_options_type;
    store[2] |= 0x20;
    let data = call!(sv.init_payload,P,P=>opts+0x58,P=>0);
    ensure!(
        data != 0 && int(data + 16) == 0,
        "Expected an empty practice session"
    );
    store[0] = sv.session_options_type;
    ensure!(
        method!(cfg,21,B,P=>kv,P=>out(&mut store)),
        "Local practice refused"
    );
    local(opts)?;
    Ok(kv)
}
#[repr(C)]
struct Tasks {
    table: P,
    append: P,
    count: usize,
    items: [P; 4],
}
unsafe extern "system" fn enqueue(sink: *mut Tasks, task: P) {
    let target = unsafe { &mut *sink };
    if let Some(item) = target.items.get_mut(target.count) {
        *item = task
    }
    target.count = target.count.saturating_add(1)
}
fn prerequisites(root: P) -> Result<[P; 3]> {
    let count = read::<u16>(root + 0x2e);
    let mut index = read::<u16>(root + 0x28);
    let rows = ptr(root + 0x20);
    ensure!(
        count == 3 && rows != 0,
        "Unexpected number of local prerequisites"
    );
    let mut jobs = [0; 3];
    for i in 0..3 {
        ensure!(index < count, "Unexpected prerequisite index");
        let row = rows + 40 * usize::from(index);
        let job = ptr(row);
        ensure!(
            job != 0 && !jobs[..i].contains(&job),
            "Missing or duplicate prerequisite"
        );
        jobs[i] = job;
        index = read::<u16>(row + 0x22);
    }
    Ok(jobs)
}
struct LocalMatch<'a> {
    rt: &'a Runtime,
    offline: &'a mut Offline,
    nss: P,
    srv: P,
    factory: P,
    loop_obj: P,
    dispatcher: P,
    context: Box<[u8; 96]>,
    settings: Options,
    _tasks: Box<Tasks>,
}
impl<'a> LocalMatch<'a> {
    fn check(&mut self) -> Result<()> {
        self.running()?;
        local(method!(self.srv, 46, P))?;
        self.settings.verify()?;
        self.offline.check()
    }
    fn running(&self) -> Result<()> {
        ensure!(
            ptr(self.nss + 0x150) == self.srv && int(self.srv + 0x38) == 3,
            "Local session stopped"
        );
        Ok(())
    }
    fn pump(&self) -> Result<()> {
        let host = self.rt.host;
        let resource = host.get("GameResourceServiceServerV001")?;
        core_call!(host, RS, 14, ());
        call!(self.rt.base+0x1b01d0,(),P=>resource);
        call!(self.rt.base+0xb3ab0,(),P=>self.srv,P=>self.srv+0x2f8);
        Ok(())
    }
    fn shutdown(&mut self) -> Result<()> {
        let sv = &self.rt.server;
        method!(self.loop_obj,3,(),P=>out(&mut *self.context),P=>self.dispatcher);
        method!(self.nss,19,(),P=>self.dispatcher,I=>1);
        self.offline.check()?;
        ensure!(ptr(self.nss + 0x150) == 0, "Practice world did not close");
        method!(self.loop_obj, 1, ());
        method!(self.factory,3,(),P=>self.loop_obj);
        let decals = sv.decals;
        ensure!(ptr(decals) == sv.decals_type, "Unexpected decal emitter");
        let count = int(decals + 32);
        if count != 0 {
            ensure!(
                (1..100).contains(&count) && ptr(sv.level_data) != 0,
                "Invalid level data"
            );
            method!(decals, 4, ());
        }
        ensure!(int(decals + 32) == 0, "Practice assets still active");
        core_call!(self.rt.host, RS, 5, ());
        self.offline.check()
    }

    fn prepare(&mut self, tasks: [P; 4]) -> Result<()> {
        let rt = self.rt;
        let base = rt.base;
        let host = rt.host;
        core_call!(host, RS, 14, ());
        for &j in &tasks[..3] {
            ensure!(
                ptr(j) == rt.server.manifest_task_type,
                "Unexpected practice task"
            );
            let n = int(j + 16);
            ensure!((0..=40).contains(&n), "Invalid local manifest count");
            for i in 0..n as usize {
                let handle = ptr(ptr(j + 24) + 8 * i);
                if !core_call!(host,RS,24,B,P=>handle) {
                    core_call!(host,RS,27,(),P=>handle)
                }
            }
            core_call!(host, RS, 14, ());
            ensure!(method!(j,3,I,f64=>0.) == 1, "Practice resource not ready");
        }
        let root = tasks[3];
        ensure!(
            ptr(root) == base + 0x523a28,
            "Local world startup list changed"
        );
        let [j, spawn, groups] = prerequisites(root)?;
        ensure!(
            ptr(spawn) == base + 0x523a70
                && ptr(groups) == base + 0x523980
                && ptr(j) == base + 0x5239d0,
            "Local world startup stage changed"
        );
        let resource = host.get("GameResourceServiceServerV001")?;
        let n = int(j + 24);
        ensure!(
            ptr(j + 16) == resource && (0..=100).contains(&n),
            "Unexpected practice resources"
        );
        for i in 0..n as usize {
            let handle = ptr(ptr(j + 32) + 8 * i);
            if handle != 0 {
                method!(resource,30,(),P=>handle)
            }
        }
        core_call!(host, RS, 14, ());
        ensure!(
            (1..=128).contains(&int(groups + 16)) && resource == base + 0x5be0b0,
            "Expected local spawn groups"
        );
        let start = Instant::now();
        loop {
            ensure!(
                start.elapsed().as_secs() < 20,
                "Local map load exceeded 20 seconds"
            );
            match method!(root,3,I,f64=>f64::MAX) {
                0 => self.pump()?,
                1 => break,
                _ => anyhow::bail!("Local practice map not ready"),
            }
        }
        self.check()
    }
    fn start(
        rt: &'a Runtime,
        config: &BTreeMap<String, I>,
        offline: &'a mut Offline,
    ) -> Result<Self> {
        let host = rt.host;
        let sv = &rt.server;
        let base = rt.base;
        let nss = host.get("NetworkServerService_001")?;
        let ns = host.get("NetworkSystemVersion001")?;
        ensure!(
            ptr(sv.level_service) != 0 && ptr(nss + 0x150) == 0 && int(ns + 0x98) == 0,
            "Expected an unused local practice system"
        );
        let kv = session(rt)?;
        offline.check()?;
        let mut settings = Options(BTreeMap::new());
        settings.apply(rt, config)?;
        let manager = host.get("EngineServiceMgr001")?;
        let dispatcher = method!(manager, 28, P);
        let token = ptr(base + 0x5b8760);
        ensure!(
            dispatcher == manager + 0x178
                && int(dispatcher) == 0
                && token != 0
                && cstring(ptr(base + 0x5b8768))? == "EventModInitialized_t",
            "Missing local practice startup event"
        );
        ensure!(
            call!(base+0x46b20,B,P=>dispatcher,P=>out(&mut [0u8;96]),P=>0,P=>token),
            "Practice startup cancelled"
        );
        offline.check()?;
        ensure!(
            flag(sv.local_ready) && call!(sv.lookup_local,P,P=>sv.local_registry,I=>1) != 0,
            "Required practice profiles unavailable"
        );
        let factory = sv.loop_factory;
        ensure!(
            ptr(factory) == sv.loop_factory_type && ptr(sv.loop_delegate) == 0,
            "Practice loop unavailable"
        );
        let loop_obj = method!(factory, 2, P);
        ensure!(
            loop_obj != 0
                && ptr(loop_obj) == sv.loop_type
                && ptr(sv.loop_delegate) == loop_obj + 16,
            "Unexpected practice loop"
        );
        let mut sink = Box::new(Tasks {
            table: 0,
            append: enqueue as *const () as P,
            count: 0,
            items: [0; 4],
        });
        sink.table = at(&sink.append);
        let ok = method!(loop_obj,0,B,P=>kv,P=>out(&mut *sink));
        let srv = ptr(nss + 0x150);
        ensure!(
            ok && srv != 0
                && ptr(srv) == base + 0x4ea650
                && sink.count == 4
                && !sink.items.contains(&0),
            "Unexpected local world"
        );
        local(method!(srv, 46, P))?;
        offline.check()?;
        let mut context = Box::new([0u8; 96]);
        context[..40].copy_from_slice(&copy::<40>(base + 0x8b8350));
        let tasks = sink.items;
        let mut m = Self {
            rt,
            offline,
            nss,
            srv,
            factory,
            loop_obj,
            dispatcher,
            context,
            settings,
            _tasks: sink,
        };
        stage("loading", "practice map");
        m.prepare(tasks)?;
        ensure!(
            method!(manager, 28, P) == dispatcher && int(dispatcher) == 0,
            "Practice dispatcher changed"
        );
        method!(loop_obj,4,(),P=>dispatcher,I=>0);
        method!(nss,19,(),P=>dispatcher,I=>0);
        method!(loop_obj,2,(),P=>out(&mut *m.context),P=>dispatcher);
        m.offline.check()?;
        ensure!(
            ptr(loop_obj + 0x460) == srv && flag(loop_obj + 0x6e),
            "Practice activation failed"
        );
        m.check()?;
        m.settings.apply(
            rt,
            &CAPTURE
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )?;
        Ok(m)
    }

    fn tell(&self, rva: P, event: P) -> Result<()> {
        let base = self.rt.base;
        let token = ptr(base + rva);
        ensure!(
            token != 0 && cstring(ptr(base + rva + 8))?.starts_with("EventServer"),
            "Unexpected local practice event"
        );
        ensure!(
            call!(base+0x46b20,B,P=>self.dispatcher,P=>event,P=>0,P=>token)
                && ptr(self.nss + 0x150) == self.srv,
            "Practice session stopped"
        );
        Ok(())
    }
    fn advance(&mut self) -> Result<()> {
        let sv = &self.rt.server;
        let base = self.rt.base;
        let mut step = [0u8; 96];
        step[..40].copy_from_slice(&self.context[..40]);
        step[40..42].fill(1);
        let mut tick = step;
        step[48..64].copy_from_slice(&copy::<16>(base + 0x533730));
        let mut post = [0u8; 97];
        post[..96].copy_from_slice(&step);
        post[48] = 1;
        let mut last = [0u8; 16];
        last[0] = 1;
        for rva in [0x5b8a70, 0x5b9330, 0x5b93a0] {
            self.tell(rva, out(&mut step))?
        }
        self.tell(0x5b9250, out(&mut tick))?;
        self.tell(0x5b92c0, out(&mut last))?;
        self.tell(0x5b9170, out(&mut post))?;
        self.tell(0x5b8ae0, out(&mut step))?;
        let jobs = sv.jobs;
        ensure!(
            ptr(jobs) == sv.jobs_type
                && slot(jobs, 48) == sv.update_jobs
                && ptr(sv.boundary_event) == ptr(base + 0x5b8610),
            "Practice job scheduling changed"
        );
        let mut delta = float(self.srv + 0xac);
        ensure!(delta == 1. / RATE as f32, "Unexpected practice interval");
        let clock = int(self.srv + 0x44);
        if int(sv.pending_jobs) != 0 || clock < 70 {
            method!(jobs,48,B,P=>out(&mut delta));
        }
        if clock < 76 || clock % 64 == 0 {
            self.check()?
        }
        Ok(())
    }
    fn alloc(&self, len: usize) -> Result<P> {
        let mem = ptr(self.rt.host.module("tier0")?.symbol(c"g_pMemAlloc")?);
        let obj = method!(mem,1,P,usize=>len);
        ensure!(obj != 0, "Insufficient recorder memory");
        Ok(obj)
    }
    fn observer(&mut self) -> Result<P> {
        let srv = self.srv;
        let base = self.rt.base;
        let ns = self.rt.host.get("NetworkSystemVersion001")?;
        self.check()?;
        ensure!(
            ptr(base + 0x8b7080) == 0 && ptr(base + 0x8b7088) == 0 && ptr(base + 0x8b4550) == srv,
            "Unexpected additional server"
        );
        let net = int(base + 0x5b7618);
        let rate = self
            .settings
            .0
            .get("tv_snapshotrate")
            .context("Missing recording frequency")?
            .0
            .object();
        ensure!(
            rate == ptr(base + 0x874278) && net == 2 && int(srv + 64) == 1 && net < int(ns + 0x98),
            "Unexpected local channel configuration"
        );
        let fps = float(rate + 0x58);
        ensure!(
            fps == RATE as f32 && ptr(srv + 0x3a0) != 0,
            "Unexpected local observer interval"
        );
        let obj = self.alloc(0x2f9cb0)?;
        let tv = call!(base+0x127930,P,P=>obj,I=>net,P=>ptr(srv+0x3a0),B=>false,I=>0,f32=>fps);
        ensure!(
            tv == obj
                && ptr(tv) == base + 0x4fff18
                && ptr(tv + 0x740) != 0
                && ptr(ptr(tv + 0x740) + 0x4f0) == tv,
            "Local observer creation failed"
        );
        self.offline.check()?;
        let opts = method!(srv, 46, P);
        local(opts)?;
        let name = ptr(srv + 0x170);
        call!(base+0xaa4d0,(),P=>tv,P=>opts,P=>if name==0{base+0x4d532f}else{name});
        local(method!(tv, 46, P))?;
        self.offline.check()?;
        ensure!(
            cstring(base + 0x4ee758)? == "SourceTV",
            "Unexpected local spectator"
        );
        let mut idx: I = -1;
        call!(base+0xac330,P,P=>srv,P=>out(&mut idx),S=>c"SourceTV".as_ptr(),P=>tv+0x718);
        ensure!(
            (0..int(srv + 0x268)).contains(&idx),
            "No room for local spectator"
        );
        let spec = ptr(ptr(srv + 0x270) + 8 * idx as P);
        ensure!(
            spec != 0 && ptr(spec + 0x50) == srv,
            "Local spectator not present"
        );
        call!(base+0x127e60,(),P=>tv,P=>spec);
        self.offline.check()?;
        ensure!(
            int(tv + 0x38) == 3 && ptr(tv + 0x748) == spec,
            "Local observer failed"
        );
        Ok(tv)
    }
    fn record(&mut self, tv: P, dir: &Path) -> Result<(P, PathBuf)> {
        let dest = dir.join("practice.dem");
        let filename = dest
            .to_str()
            .context("Unsupported practice recording path")?;
        ensure!(
            dest.is_absolute()
                && !dest.try_exists()?
                && filename.is_ascii()
                && filename.len() < 248,
            "Choose a short ASCII recording destination"
        );
        let dir = CString::new(dir.to_str().context("Invalid practice path")?)?;
        let host = self.rt.host;
        let base = self.rt.base;
        for label in [c"MOD", c"DEFAULT_WRITE_PATH", c"GAME"] {
            core_call!(host,FS,31,(),S=>dir.as_ptr(),S=>label.as_ptr(),I=>0,I=>2,I=>0);
        }
        let backend = ptr(tv + 0x740);
        let rec = backend + 0x1c8;
        ensure!(
            ptr(rec) == base + 0x4ffe20 && !method!(rec, 9, B),
            "Recorder is busy"
        );
        self.check()?;
        let mut request = self.alloc(0x110)?;
        ensure!(
            ptr(base + 0x502870) == base + 0x135c30,
            "Unsupported local recording request"
        );
        let payload = unsafe { std::slice::from_raw_parts_mut(request as *mut u8, 0x110) };
        payload.fill(0);
        write(payload, 0, base + 0x502868);
        payload[8..8 + filename.len()].copy_from_slice(filename.as_bytes());
        call!(base+0x4d5e0,I,P=>backend+0x550,P=>out(&mut request));
        Ok((rec, dest))
    }
}

fn sample(rt: &Runtime, slots: impl Iterator<Item = u16>) -> Result<[Player; 12]> {
    let system = ptr(rt.server.entities);
    ensure!(system != 0, "Missing practice entity system");
    let mut list = Vec::with_capacity(12);
    for entity in slots {
        let n = usize::from(entity);
        let block = ptr(system + 16 + (n / 512) * 8);
        if block == 0 {
            continue;
        }
        let ident = block + (n % 512) * 112;
        let obj = ptr(ident);
        let handle = read::<u32>(ident + 16);
        let name = ptr(ident + 32);
        if obj == 0
            || handle & 32767 != u32::from(entity)
            || name == 0
            || cstring(name)? != "player"
        {
            continue;
        }
        ensure!(ptr(obj + 16) == ident, "Practice player identity changed");
        let serial = (handle >> 15).wrapping_sub(read::<u32>(ident + 0x30) & 1) & 0x1ffff;
        let body = ptr(obj + 0x30);
        let node = body + 0x80;
        ensure!(
            body != 0 && ptr(node + 0x30) == obj,
            "Player pose unavailable"
        );
        let model = ptr(node + 0x1c0);
        list.push(Player {
            entity,
            serial,
            team: byte(obj + 0x348),
            hero_id: read(obj + 0x1368),
            alive: int(obj + 0x2d0) > 0,
            model_loaded: model != 0 && ptr(model) != 0,
            origin: read(node + 0xc8),
        });
    }
    list.try_into().map_err(|rows: Vec<Player>| {
        anyhow::anyhow!("Expected twelve practice player slots, got {}", rows.len())
    })
}
pub(super) fn simulate(
    rt: &Runtime,
    offline: &mut Offline,
    settings: &BTreeMap<String, I>,
    dir: &Path,
    seconds: u32,
) -> Result<(u32, Vec<Row>)> {
    stage("starting", "practice");
    let mut m = LocalMatch::start(rt, settings, offline)?;
    stage("starting", "local observer");
    let tv = m.observer()?;
    let (rec, dest) = m.record(tv, dir)?;
    let first = u32::try_from(int(m.srv + 0x44) + 1)?;
    let count = seconds * RATE;
    let mut samples = Vec::with_capacity((count - BEGIN + 1) as usize);
    let mut slots = [0u16; 12];
    for step in 0..=count {
        if step % RATE == 0 {
            stage("practice tick", &step.to_string())
        }
        m.running()?;
        m.pump()?;
        m.advance()?;
        method!(tv, 19, ());
        let tick = read::<u32>(m.srv + 0x44);
        ensure!(tick == first + step, "Missing practice tick");
        if step >= BEGIN {
            ensure!(
                method!(rec, 9, B)
                    && method!(rec, 6, I) == step as I - 1
                    && read::<u32>(tv + 0x44) == tick - 1,
                "Practice recorder fell behind"
            );
            let players = if step % RATE == 0 {
                let all = sample(rt, 0..16384)?;
                slots = all.each_ref().map(|p| p.entity);
                all
            } else {
                sample(rt, slots.into_iter())?
            };
            samples.push(Row {
                tick: step,
                server_tick: tick,
                players,
            });
        }
    }
    m.check()?;
    method!(tv, 4, ());
    ensure!(
        !method!(rec, 9, B) && method!(rec, 6, I) == count as I && dest.is_file(),
        "Incomplete local recording"
    );
    call!(rt.base+0x127bc0,(),P=>tv,I=>1);
    m.offline.check()?;
    m.shutdown()?;
    Ok((first, samples))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn different_setting_types_keep_their_meaning() {
        assert!(!equals(Value::Bool(true), 2));
        assert!(equals(Value::Bool(false), 0));
        assert!(equals(Value::Float(64.), 64));
        assert!(!equals(Value::Float(64.5), 64));
        assert!(!equals(Value::Int(-1), 1));
    }
}
