// Pass a computer_call function scoped by the host to one shared computer.
// A human or supervising operator must confirm the currently paused recording,
// the game window and an empty reference console before invoking the driver.
export function sharedWindow({ call, pid, window_id, reference, confirmedMatch, capture, accepted }) {
  for (const n of [pid, window_id, confirmedMatch]) {
    if (!Number.isSafeInteger(n) || n <= 0) throw new Error('Invalid replay binding')
  }
  const { title, line } = reference
  if (typeof title !== 'string' || typeof line !== 'string' || title.length < 20 || line.length < 20 ||
      title === line) throw new Error('Missing console calibration')
  const target = {pid, window_id}
  const extract = blocks => {
    const data = blocks.find(c => c.type === 'image')?.data
    if (!data) throw new Error('Missing window pixels')
    return data
  }
  async function zoom(x1,y1,x2,y2) {
    return extract(await call('zoom', { ...target, x1,y1,x2,y2 }))
  }
  let armed = null
  async function inspect() {
    armed = null
    const w = await call('get_window_state', {...target})
    const meta = w[0]?.text || ''
    if (!new RegExp('window_id=' + window_id + ' pid=' + pid + '(?![0-9])').test(meta) || !extract(w)) {
      throw new Error('Lost original game window')
    }
    const console = (await zoom(36,22,72,27)) === title
    const empty = console && (await zoom(33,655,83,661)) === line
    armed = { console, empty }
    return { ...armed, confirmedReplay: confirmedMatch, bound: true }
  }
  function consume(open = false) {
    const last = armed
    armed = null
    if (!last || (open && !last.console) || (last.console && !last.empty)) throw new Error('Inspect the game before acting')
  }
  async function send(tool, args) {
    const result = await call(tool, { ...target, ...args })
    if (!result.some(m => m.type === 'text' && /effect not verified|Sent|Typed/.test(m.text))) {
      throw new Error('Uncertain delivery. Inspect before resuming.')
    }
  }
  return {
    inspect,
    async toggle() {
      consume()
      await send('press_key', { key: 'F7' })
    },
    async command(text) {
      consume(true)
      if (!/^(?:demo_gototick \d+|demo_pause; demo_step_tick 6|getpos|spec_goto(?: -?\d{1,5}\.\d{3}){5}; demo_step_tick \d+|demo_step_tick 4)$/.test(text)) {
        throw new Error('Unexpected console operation')
      }
      await send('type_text', { text })
      await send('press_key', { key: 'Enter' })
    },
    async capture(step) {
      consume(step % 3 !== 2)
      return capture(step)
    },
    delay: ms => new Promise(resolve => setTimeout(resolve, ms)),
    accepted
  }
}
