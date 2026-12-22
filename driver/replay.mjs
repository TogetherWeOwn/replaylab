// Deterministic, bounded offline replay driver. Host callbacks own the shared
// computer, the chosen window and the already-open recording. No direct input,
// network, clipboard, process launch, model, credentials or file access here.
// A host may signal either of two explicit first-image rejections from
// the sequence reader. Always supply a fresh read of the same batch.
// Delivery failures and missing replies must remain ordinary errors.
export class RejectedSeek extends Error {
  constructor(reason, current) {
    super(reason)
    this.current = current
  }
}

export async function playBatch({ match, queue, rows, batch, limit = 16 }, io) {
  function check(condition, message) {
    if (!condition) throw new Error(message)
  }
  const whole = (x, lo, hi) => Number.isSafeInteger(x) && x >= lo && x <= hi
  const exact = (a, b) => Array.isArray(a) && a.length === b.length && b.every((v, i) => v === a[i])
  check(whole(match, 1, 0xffffffff) && queue.match_id === match, 'Different match')
  check(whole(limit, 1, 512) && Array.isArray(rows) && whole(rows.length, 1, 512) &&
    new Set(rows).size === rows.length && rows.every(i => whole(i, 0, queue.rows.length - 1)), 'Wrong row list')
  const plan = rows.map(i => {
    const { tick, engine, mode, angles, position } = queue.rows[i]
    check(mode === 'fly' && whole(tick, 1920, 4000000) && whole(engine, 275, 0xffffffff), 'Wrong camera or tick')
    check(Array.isArray(position) && position.length === 3 && Array.isArray(angles) && angles.length === 2 &&
      position.every(x => Number.isFinite(x) && Math.abs(x) < 32768) &&
      angles.every(x => Number.isFinite(x) && Math.abs(x) <= 360), 'Invalid numeric pose')
    return { row: i, tick, engine, vector: [...position, ...angles] }
  })
  // Take a snapshot before sending anything. Ignore all queue command text.
  const key = batch.directory
  check(typeof key === 'string' && key.length > 0 && whole(batch.collected, 0, plan.length), 'Unknown batch')
  let completed = batch.collected
  const stop = Math.min(plan.length, completed + limit)
  let state = batch
  function confirm(stage) {
    check(state.directory === key && state.match_id === match && state.total === plan.length &&
      state.collected === completed && state.stage === stage, 'Unexpected sequence state')
    const index = ['before', 'arrived', 'image'].indexOf(stage)
    check(state.step === 3 * completed + Math.max(0, index), 'Wrong step')
    if (index < 0) {
      check(state.console === false && exact(state.commands, []) && completed === plan.length, 'Incomplete sheet')
      return
    }
    const p = plan[completed]
    check(p && state.row === p.row && state.tick === p.tick && state.engine === p.engine &&
      state.console === (index !== 2), 'Unexpected target')
    return p
  }
  async function inspect() {
    const s = await io.inspect()
    check(s.confirmedReplay === match && s.bound === true && typeof s.console === 'boolean', 'Replay window not confirmed')
    check(!s.console || s.empty === true, 'Console not clear')
    return s.console
  }
  async function command(line, delay, confirmed = false) {
    check(confirmed || await inspect(), 'Console closed')
    await io.command(line)
    await io.delay(delay)
  }
  async function capture(open, allowFreshSeek = false) {
    check(await inspect() === open, 'Capture visibility changed')
    // io.capture returns the actual JSON after "next --image ... --step ...".
    // Never retry a relative move on a lost response. Re-inspect the batch.
    try {
      state = await io.capture(state.step)
    } catch (error) {
      if (!allowFreshSeek || !(error instanceof RejectedSeek) ||
          !['Different engine clocks', 'Console activity after pause. Read again'].includes(error.message)) throw error
      // Only a rejected initial read can restart from the absolute seek.
      // Never replay an advance, even if the same error occurs later.
      state = error.current
      confirm('before')
      return false
    }
    return true
  }
  const begin = completed
  while (completed < stop) {
    const p = confirm('before')
    const seek = 'demo_gototick ' + (p.tick - 275)
    for (let attempt = 0; attempt < 2; attempt++) {
      check(exact(state.commands, [seek, 'demo_pause', 'demo_step_tick 6']), 'Unexpected seek')
      const opened = await inspect()
      if (!opened) {
        check(attempt === 0, 'Console closed after rejected seek')
        await io.toggle()
        await io.delay(420)
      }
      await command(seek, 2640, opened)
      await command('demo_pause; demo_step_tick 6', 1140)
      if (await capture(true, attempt === 0)) break
    }
    confirm('arrived')
    const count = state.ticks
    check(whole(count, 128, 5500) && whole(state.from, 0, p.tick) &&
      p.tick - state.from === count, 'Different clock')
    const [main, read] = state.commands
    check(typeof main === 'string' && main.length < 128 && state.commands.length === 2 &&
      read === 'getpos' && /^spec_goto(?: -?\d{1,5}\.\d{3}){5}; demo_step_tick \d{3,4}$/.test(main) &&
      main.endsWith('; demo_step_tick ' + count), 'Unexpected advance')
    const prefix = main.split(';')[0]
    const vector = prefix.split(' ').slice(1).map(Number)
    check(vector.length === 5 && vector.every((x, i) => Math.abs(x - p.vector[i]) <= 0.000501), 'Different pose')
    const first = prefix + '; demo_step_tick ' + (count - 4)
    check(exact(state.short_finish?.commands, [first, 'demo_step_tick 4', 'getpos']) &&
      exact(state.short_finish?.ticks, [count - 4, 4]), 'Bad final step')
    await command(first, Math.ceil(1000 * (count - 4) / 64) + 1120)
    await command('demo_step_tick 4', 870)
    await command('getpos', 850)
    await capture(true)
    confirm('image')
    const receipt = state.observed
    check(exact(state.commands, []) && receipt?.engine === p.engine && receipt.tick === p.tick &&
      typeof receipt.pose === 'string' && receipt.pose.length > 0, 'Unconfirmed arrival')
    check(await inspect(), 'Console closed before capture')
    await io.toggle()
    await io.delay(885)
    await capture(false)
    completed++
    confirm(completed < plan.length ? 'before' : 'ready_to_verify')
    if (io.accepted) await io.accepted(p.row, p.tick, completed)
  }
  confirm(completed < plan.length ? 'before' : 'ready_to_verify')
  return { collected: completed, added: completed - begin, stage: state.stage, batch: state }
}
