import assert from 'node:assert/strict'
import { test } from 'node:test'
import { playBatch } from './replay.mjs'
import { sharedWindow } from './shared-window.mjs'

const title = 't'.repeat(64), line = 'l'.repeat(64)
const ids = [8, 3]
const vec = 'spec_goto 4.500 -3.256 0.000 15.000 -101.000'
function status(step) {
  const idx = Math.floor(step / 3)
  const base = { match_id: 11, step, directory: 'example', total: 2, collected: idx }
  if (idx === 2) return { ...base, stage: 'ready_to_verify', console: false, commands: [] }
  const tick = 3000 + 101 * idx
  const p = { ...base, tick, engine: tick + 10, row: ids[idx] }
  switch (step % 3) {
    case 0: return { ...p, stage: 'before', console: true, commands: ['demo_gototick ' + (tick - 275), 'demo_pause', 'demo_step_tick 6'] }
    case 1: return {
      ...p, stage: 'arrived', console: true, ticks: 265, from: tick - 265,
      commands: [vec + '; demo_step_tick 265', 'getpos'],
      short_finish: { commands: [vec + '; demo_step_tick 261', 'demo_step_tick 4', 'getpos'], ticks: [261, 4] }
    }
    default: return { ...p, stage: 'image', console: false, commands: [], observed: { engine: p.engine, tick, pose: 'typed and verified by next' } }
  }
}

function harness({ open = false, change = () => {}, pause = 0, cap = 10, fail = -1 } = {}) {
  const log = [], keys = [], steps = [], progress = []
  const queue = { match_id: 11, rows: [] }
  ids.forEach((i,k) => {
    queue.rows[i] = { tick: 3000 + k*101, engine: 3010 + k*101, mode: 'fly',
      command: 'arbitrary text is never executed', position: [4.5,-3.2561,0], angles: [15,-101] }
  })
  let current = pause
  async function call(tool, args) {
    assert.equal(args.pid, 23)
    assert.equal(args.window_id, 4)
    if (tool === 'get_window_state') return [{type: 'text', text: 'window_id=4 pid=23 '},{type: 'image', data: title}]
    if (tool === 'zoom') return [{type:'image', data: args.y1 === 22 ? (open ? title : line) : line}]
    if (tool === 'press_key') {
      keys.push(args.key)
      if (args.key === 'F7') open = !open
      else assert.equal(args.key, 'Enter')
    } else {
      assert.equal(tool, 'type_text')
      assert.equal(open, true)
      log.push(args.text)
    }
    return [{type:'text', text: 'Sent'}]
  }
  const next = step => {
    const s = status(step)
    change(s)
    return s
  }
  const io = sharedWindow({call, pid:23, window_id:4, confirmedMatch:11, reference:{title, line},
    async capture(step) {
      assert.equal(step,current)
      steps.push(step)
      assert.equal(open, step % 3 !== 2)
      if (step === fail) throw new Error('Dropped receipt')
      return next(++current)
    },
    accepted(...args) { progress.push(args) }
  })
  io.delay = async ms => assert.ok(ms >= 400 && ms < 10000)
  const request = {match:11, queue, rows:ids, batch:next(pause), limit:cap}
  return { log, keys, steps, progress, io, request, run: () => playBatch(request, io) }
}
test('two camera shots, off-center numeric poses, three independent receipts per capture', async () => {
  const h = harness()
  const r = await h.run()
  assert.equal(r.stage,'ready_to_verify')
  assert.equal(r.added,2)
  assert.deepEqual(h.log, [2725,2826].flatMap(tick => ['demo_gototick ' + tick, 'demo_pause; demo_step_tick 6',
    vec + '; demo_step_tick 261', 'demo_step_tick 4', 'getpos']))
  assert.deepEqual(h.steps,[0,1,2,3,4,5])
  assert.deepEqual(h.progress, [[8,3000,1],[3,3101,2]])
  assert.equal(h.keys.filter(x => x==='F7').length,4)
})
test('budget, fresh seek on resume, terminal state does nothing', async () => {
  const h = harness({open:true,cap:1})
  assert.equal((await h.run()).stage,'before')
  assert.deepEqual(h.steps,[0,1,2])
  assert.equal(h.keys[0],'Enter')
  const b = harness({pause:3})
  assert.equal((await b.run()).added,1)
  assert.deepEqual(b.steps,[3,4,5])
  const c = harness({pause:6})
  assert.equal((await c.run()).added,0)
  assert.deepEqual(c.keys,[])
})
test('no uncertain partial step is replayed', async () => {
  for (const fail of [0,1,2]) {
    const h = harness({ fail })
    await assert.rejects(h.run(), /Dropped/)
    assert.equal(h.steps.length, fail + 1)
    assert.equal(h.log.filter(x => x.startsWith('spec_goto')).length, +(fail>0))
    assert.deepEqual(h.progress,[])
  }
  for (const pause of [1,2]) {
    const h = harness({ pause })
    await assert.rejects(h.run())
    assert.equal(h.log.length,0)
    assert.equal(h.keys.length,0)
  }
})
test('reject changed target, recording, step, clocks, visibility, commands or position before proceeding', async () => {
  for (const [at, fn] of [
    [0, s=>s.match_id++], [0, s=>s.step=1], [0, s=>s.commands[0]+='; quit'], [0, s=>s.row=1],
    [1, s=>s.directory='other'], [1,s=>s.from--], [1,s=>s.ticks--], [1, s=>s.short_finish.ticks[0]--],
    [1, s=>s.short_finish.commands[1]+='; quit'], [1, s=>s.commands[0]+='\n'], [1,s=>s.console=false],
    [1, s=>{s.commands[0]=s.commands[0].replace('4.500','8.500');s.short_finish.commands[0]=s.short_finish.commands[0].replace('4.500','8.500')}],
    [2,s=>s.observed.tick++], [2,s=>s.observed.engine++], [2,s=>s.commands=['anything']],
    [3,s=>s.collected=0], [3,s=>s.row=8]
  ]) {
    const h = harness({change(s){if(s.step===at)fn(s)}})
    await assert.rejects(h.run())
    assert.equal(h.steps.length,at)
    assert.deepEqual(h.progress,[])
  }
})
test('wrong window, dirty input or unconfirmed match stops before any text', async () => {
  for (const mode of [{bound:false},{confirmedReplay:12},{console:true,empty:false}]) {
    const h = harness()
    const old = h.io.inspect
    h.io.inspect = async () => ({...await old(),...mode})
    await assert.rejects(h.run())
    assert.equal(h.log.length,0)
    assert.equal(h.keys.length,0)
  }
  const bad = sharedWindow({call:async()=>[{type:'text',text:'window_id=4 pid=233 '},{type:'image',data:title}],
    pid:23, window_id:4, confirmedMatch:11, reference:{title,line}})
  await assert.rejects(bad.inspect())
  await assert.rejects(bad.command('getpos'))
})
test('do not pass free text through the transport',async () => {
  const h = harness({open:true})
  await h.io.inspect()
  await assert.rejects(h.io.command('quit'))
  await assert.rejects(h.io.command('getpos'))
  assert.deepEqual(h.log,[])
})
