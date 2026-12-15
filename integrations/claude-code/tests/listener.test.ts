import type { On } from 'claude-code'
import { expect, test } from 'claude-code/testing'

// The test runtime has timers; the plugin types leave them out.
declare function setTimeout(callback: () => void, ms: number): unknown

// A promise the test settles by hand.
function deferred<T>(): { promise: Promise<T>, resolve: (value: T) => void, reject: (error: Error) => void } {
  let resolve: (value: T) => void = () => {}
  let reject: (error: Error) => void = () => {}
  const promise = new Promise<T>((settle, fail) => { resolve = settle; reject = fail })
  return { promise, resolve, reject }
}

type Ack = { socket: string, id: string, ok: string, queued: boolean }
type Submit = { text: string, done: (result: { text: string } | { drop: string }) => void, fail: (error: Error) => void }

type State = {
  id: string
  sent: string[]
  // Each listener's stdout, by socket: the test pushes lines the plugin reads.
  emit: Map<string, (line: string) => void>
  submits: Submit[]
  // Submits started but not yet settled, to catch two running at once.
  running: number
  mostRunning: number
  acks: Ack[]
  // Every `limpid-core ack` run's argv, and every listener spawn's.
  ackRuns: string[][]
  spawns: string[][]
  // Executables that cannot start, as when limpid-core is not on PATH.
  missing: Set<string>
  // Sockets whose listener the plugin stopped.
  stopped: string[]
  // The QUEUED_ACK_MS sleeps the plugin started, settled by the test.
  sleeps: Array<() => void>
  // Every `limpid-core undeliver` run's argv.
  undelivers: string[][]
}

// Stands in for the engine: listeners whose stdout the test writes, a
// prompt.submit the test settles, and `limpid-core ack` runs that are recorded.
function engine(on: On, state: State) {
  on('command.register', () => ({ value: { command: 'read' } }))
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('session.end', (_, e) => ({ sessionId: e.sessionId }))
  on('session.id', () => ({ value: state.id }))
  on('session.messages', () => ({ value: [] }))
  on('session.model', () => ({ value: 'test-model' }))
  on('env.get', (_, e) => ({ value: e.name === 'XDG_RUNTIME_DIR' ? '/run/test' : e.name === 'OS' ? undefined : '/home/test' }))
  on('process.spawn', async function* (_, e) {
    state.spawns.push([...e.argv])
    if (state.missing.has(e.argv[0] ?? '')) throw new Error(`${e.argv[0]}: not found`)
    const socket = e.argv.at(-1) ?? ''
    const lines: string[] = []
    let wake = () => {}
    state.emit.set(socket, line => { lines.push(line); wake() })
    try {
      while (true) {
        while (lines.length === 0) await new Promise<void>(resolve => { wake = resolve })
        yield { stream: 'stdout' as const, text: `${lines.shift()}\n` }
      }
    } finally {
      state.stopped.push(socket)
    }
  })
  on('process.run', (_, e) => {
    if (e.argv.at(-2) === 'claude') {
      state.sent.push(e.init?.stdin ?? '')
      return { value: { exitCode: 0, stdout: '/tmp/page.md\n', stderr: '', isStdoutTruncated: false, isStderrTruncated: false } }
    }
    if (e.argv[1] === 'undeliver') state.undelivers.push([...e.argv])
    if (e.argv[1] === 'ack') {
      state.ackRuns.push([...e.argv])
      state.acks.push({ socket: e.argv[2] ?? '', id: e.argv[3] ?? '', ok: e.argv[4] ?? '', queued: e.argv[5] === 'queued' })
    }
    return { value: { exitCode: 0, stdout: '', stderr: '', isStdoutTruncated: false, isStderrTruncated: false } }
  })
  on('prompt.submit', async (_, e) => {
    state.running += 1
    state.mostRunning = Math.max(state.mostRunning, state.running)
    const settled = deferred<{ text: string } | { drop: string }>()
    state.submits.push({ text: e.text, done: settled.resolve, fail: settled.reject })
    try { return await settled.promise } finally { state.running -= 1 }
  })
  on('clock.sleep', async () => {
    await new Promise<void>(resolve => { state.sleeps.push(resolve) })
    return { value: undefined }
  })
}

function fresh(): State {
  return { id: 'first', sent: [], emit: new Map(), submits: [], running: 0, mostRunning: 0, acks: [], ackRuns: [], spawns: [], missing: new Set(), stopped: [], sleeps: [], undelivers: [] }
}

function pause(ms: number): Promise<void> {
  return new Promise<void>(resolve => { setTimeout(resolve, ms) })
}

// Lets the plugin's detached work catch up, polling until `ready` holds.
async function until(ready: () => boolean): Promise<void> {
  for (let tries = 0; tries < 200 && !ready(); tries++) await pause(5)
}

function frame(id: string, message: string, page?: string): string {
  return JSON.stringify({ id, message, page })
}

const FIRST = '/run/test/limpid/claude-first.sock'
const SECOND = '/run/test/limpid/claude-second.sock'

test('should listen and ack through limpid-core on PATH when it is there', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  expect(state.spawns).toEqual([['limpid-core', 'listen', FIRST]])

  state.emit.get(FIRST)!(frame('1', 'accepted'))
  await until(() => state.submits.length >= 1)
  state.submits[0]!.done({ text: 'accepted' })
  await until(() => state.acks.length >= 1)
  state.emit.get(FIRST)!(frame('2', 'refused'))
  await until(() => state.submits.length >= 2)
  state.submits[1]!.done({ drop: 'a hook refused it' })
  await until(() => state.acks.length >= 2)
  state.emit.get(FIRST)!(frame('3', 'mid-turn'))
  await until(() => state.submits.length >= 3 && state.sleeps.length >= 3)
  state.sleeps[2]!()
  await until(() => state.acks.length >= 3)

  expect(state.ackRuns).toEqual([
    ['limpid-core', 'ack', FIRST, '1', '1'],
    ['limpid-core', 'ack', FIRST, '2', '0'],
    ['limpid-core', 'ack', FIRST, '3', '1', 'queued'],
  ])
  expect(state.spawns.length).toBe(1)
})

test('should listen and ack through ~/.local/bin when limpid-core is not on PATH', async ($, on) => {
  const state = fresh()
  state.missing = new Set(['limpid-core'])
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await until(() => state.emit.has(FIRST))
  expect(state.spawns).toEqual([
    ['limpid-core', 'listen', FIRST],
    ['/home/test/.local/bin/limpid-core', 'listen', FIRST],
  ])

  // The socket was announced before the fallback started, and still stands.
  await $.command.run({ command: 'read', args: '' } as never)
  expect(JSON.parse(state.sent[0] ?? '{}').feedback_sock).toBe(FIRST)
  expect(state.spawns.length).toBe(2)

  state.emit.get(FIRST)!(frame('1', 'from the installed binary'))
  await until(() => state.submits.length >= 1)
  state.submits[0]!.done({ text: 'from the installed binary' })
  await until(() => state.acks.length >= 1)
  expect(state.ackRuns).toEqual([['/home/test/.local/bin/limpid-core', 'ack', FIRST, '1', '1']])
})

test('should try each place once when limpid-core is missing everywhere', async ($, on) => {
  const state = fresh()
  state.missing = new Set(['limpid-core', '/home/test/.local/bin/limpid-core'])
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await until(() => state.spawns.length >= 2)
  await pause(50)
  expect(state.spawns).toEqual([
    ['limpid-core', 'listen', FIRST],
    ['/home/test/.local/bin/limpid-core', 'listen', FIRST],
  ])
  expect(state.emit.size).toBe(0)
})

test('should not start a second listener when the first one is stopped after starting', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await until(() => state.emit.has(FIRST))
  await $.session.end({ reason: 'exit', sessionId: 'first' } as never)
  // The stand-in listener sees the stop only once its pending read wakes.
  state.emit.get(FIRST)!('')
  await until(() => state.stopped.length >= 1)
  await pause(50)
  expect(state.stopped).toEqual([FIRST])
  expect(state.spawns).toEqual([['limpid-core', 'listen', FIRST]])
})

test('should submit frames from two windows one after another, never concurrently', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  const emit = state.emit.get(FIRST)!
  emit(frame('1', 'from window one'))
  emit(frame('2', 'from window two'))
  await until(() => state.submits.length >= 1)
  // Give a second submit every chance to start early.
  await pause(50)
  expect(state.submits.map(s => s.text)).toEqual(['from window one'])
  state.submits[0]!.done({ text: 'from window one' })
  await until(() => state.submits.length >= 2)
  expect(state.submits.map(s => s.text)).toEqual(['from window one', 'from window two'])
  state.submits[1]!.done({ text: 'from window two' })
  await until(() => state.acks.length >= 2)
  expect(state.mostRunning).toBe(1)
  expect(state.acks.map(a => a.id)).toEqual(['1', '2'])
})

test('should ack each frame only after its own submit settles', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  const emit = state.emit.get(FIRST)!
  emit(frame('1', 'accepted one'))
  emit(frame('2', 'dropped one'))
  await until(() => state.submits.length >= 1)
  await pause(50)
  expect(state.acks).toEqual([])
  state.submits[0]!.done({ text: 'accepted one' })
  await until(() => state.acks.length >= 1 && state.submits.length >= 2)
  expect(state.acks).toEqual([{ socket: FIRST, id: '1', ok: '1', queued: false }])
  state.submits[1]!.done({ drop: 'a hook refused it' })
  await until(() => state.acks.length >= 2)
  expect(state.acks[1]).toEqual({ socket: FIRST, id: '2', ok: '0', queued: false })
})

test('should ack a frame as queued when its submit has not settled by the ack deadline', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  state.emit.get(FIRST)!(frame('1', 'mid-turn'))
  await until(() => state.submits.length >= 1 && state.sleeps.length >= 1)
  expect(state.acks).toEqual([])
  state.sleeps[0]!()
  await until(() => state.acks.length >= 1)
  expect(state.acks).toEqual([{ socket: FIRST, id: '1', ok: '1', queued: true }])
  state.submits[0]!.done({ text: 'mid-turn' })
  await pause(50)
  expect(state.acks.length).toBe(1)
})

test('should keep delivering to a page opened before /clear', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await $.command.run({ command: 'read', args: '' } as never)
  await $.session.end({ reason: 'clear', sessionId: 'first', resume: { sessionId: 'first' } } as never)
  state.id = 'second'
  await $.command.run({ command: 'read', args: '' } as never)
  expect(JSON.parse(state.sent[1] ?? '{}').feedback_sock).toBe(SECOND)

  state.emit.get(FIRST)!(frame('1', 'feedback on a page from before /clear'))
  await until(() => state.submits.length >= 1)
  expect(state.submits.map(s => s.text)).toEqual(['feedback on a page from before /clear'])
  state.submits[0]!.done({ text: 'feedback on a page from before /clear' })
  await until(() => state.acks.length >= 1)
  expect(state.acks).toEqual([{ socket: FIRST, id: '1', ok: '1', queued: false }])

  state.emit.get(FIRST)!(frame('2', 'more feedback on that page'))
  await until(() => state.submits.length >= 2)
  expect(state.submits.map(s => s.text).at(-1)).toBe('more feedback on that page')
  state.submits[1]!.done({ text: 'more feedback on that page' })
  await until(() => state.acks.length >= 2)
  expect(state.acks[1]).toEqual({ socket: FIRST, id: '2', ok: '1', queued: false })

  state.emit.get(SECOND)!(frame('1', 'feedback on a page from after /clear'))
  await until(() => state.submits.length >= 3)
  state.submits[2]!.done({ text: 'feedback on a page from after /clear' })
  await until(() => state.acks.length >= 3)
  expect(state.acks[2]).toEqual({ socket: SECOND, id: '1', ok: '1', queued: false })
  expect(state.stopped).toEqual([])
})

// Sends one frame for `page` and lets its ack deadline pass before the submit
// settles, so the plugin acks it as queued.
async function queuedFrame(state: State, page: string): Promise<void> {
  state.emit.get(FIRST)!(frame('1', 'mid-turn', page))
  await until(() => state.submits.length >= 1 && state.sleeps.length >= 1)
  state.sleeps[0]!()
  await until(() => state.acks.length >= 1)
  expect(state.acks).toEqual([{ socket: FIRST, id: '1', ok: '1', queued: true }])
}

const PAGE = '/home/test/.cache/limpid/claude-ab12.md'

test('should run undeliver for the page when a queued submit is later dropped', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await queuedFrame(state, PAGE)
  expect(state.undelivers).toEqual([])

  state.submits[0]!.done({ drop: 'a hook refused it' })
  await until(() => state.undelivers.length >= 1)

  expect(state.undelivers).toEqual([['limpid-core', 'undeliver', PAGE, '--reason', 'a hook refused it']])
  expect(state.acks.length).toBe(1)
})

test('should not run undeliver when the submit settles accepted after a queued ack', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await queuedFrame(state, PAGE)

  state.submits[0]!.done({ text: 'mid-turn' })
  await pause(50)

  expect(state.undelivers).toEqual([])
})

test('should not run undeliver when a dropped submit was acked not ok', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  state.emit.get(FIRST)!(frame('1', 'refused at once', PAGE))
  await until(() => state.submits.length >= 1)
  state.submits[0]!.done({ drop: 'a hook refused it' })
  await until(() => state.acks.length >= 1)
  await pause(50)

  expect(state.acks).toEqual([{ socket: FIRST, id: '1', ok: '0', queued: false }])
  expect(state.undelivers).toEqual([])
})

test('should not run undeliver when a queued frame names no page', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  state.emit.get(FIRST)!(frame('1', 'mid-turn'))
  await until(() => state.submits.length >= 1 && state.sleeps.length >= 1)
  state.sleeps[0]!()
  await until(() => state.acks.length >= 1)
  state.submits[0]!.done({ drop: 'gone' })
  await pause(50)

  expect(state.undelivers).toEqual([])
})

test('should run undeliver with the error when a queued submit later rejects', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await queuedFrame(state, PAGE)

  state.submits[0]!.fail(new Error('the session ended'))
  await until(() => state.undelivers.length >= 1)

  // The engine rewords a hook's throw before the plugin sees the rejection,
  // so only that a reason is passed is checked.
  expect(state.undelivers.length).toBe(1)
  expect(state.undelivers[0]!.slice(0, 4)).toEqual(['limpid-core', 'undeliver', PAGE, '--reason'])
  expect(state.undelivers[0]![4]!.length).toBeGreaterThan(0)
})
