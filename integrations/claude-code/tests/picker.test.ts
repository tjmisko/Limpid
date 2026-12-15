import type { On } from 'claude-code'
import { expect, test } from 'claude-code/testing'

type Run = { argv: string[], stdin?: string }
type Result = { exitCode: number, stdout: string, stderr: string }

type State = {
  registered: string[]
  runs: Run[]
  // What each binary answers, by its name (the last path segment of argv[0]).
  // A missing entry answers success with no output; `missing` names binaries
  // that cannot start from PATH.
  answers: Map<string, Result>
  missing: Set<string>
}

// Stands in for the engine: one session with a working directory, a listener
// that never exits, and limpid-core / limpid runs that are recorded.
function engine(on: On, state: State) {
  on('command.register', (_, e) => {
    state.registered.push(e.name)
    return { value: { command: e.name } }
  })
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('session.end', (_, e) => ({ sessionId: e.sessionId }))
  on('session.id', () => ({ value: 'first' }))
  on('session.messages', () => ({ value: [{ role: 'user', content: 'hello' }] }))
  on('session.model', () => ({ value: 'test-model' }))
  on('session.cwd', () => ({ value: '/work/project' }))
  on('env.get', (_, e) => ({ value: e.name === 'XDG_RUNTIME_DIR' ? '/run/test' : e.name === 'OS' ? undefined : '/home/test' }))
  on('process.spawn', async function* () {
    await new Promise(() => {})
    return { code: 0, signal: null }
  })
  on('process.run', (_, e) => {
    const binary = e.argv[0] ?? ''
    if (state.missing.has(binary)) throw new Error(`${binary}: not found`)
    state.runs.push({ argv: [...e.argv], stdin: e.init?.stdin })
    const name = binary.split('/').at(-1) ?? ''
    const answer = state.answers.get(name) ?? { exitCode: 0, stdout: '', stderr: '' }
    return { value: { ...answer, isStdoutTruncated: false, isStderrTruncated: false } }
  })
}

function fresh(): State {
  return {
    registered: [],
    runs: [],
    answers: new Map([['limpid-core', { exitCode: 0, stdout: '/cache/claude-abc-index.json\n', stderr: '' }]]),
    missing: new Set(),
  }
}

// The runs of limpid's own binaries, from PATH or from ~/.local/bin, leaving
// out the herdr record and such.
function limpidRuns(state: State): Run[] {
  return state.runs.filter(run => /(^|\/)limpid(-core)?$/.test(run.argv[0] ?? ''))
}

async function openPicker($: Parameters<Parameters<typeof test>[1]>[0], args = '?'): Promise<unknown> {
  return $.command.run({ command: 'read', args } as never)
}

test('should index the session and open the turn picker when /read ? runs', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  const result = await openPicker($)

  const runs = limpidRuns(state)
  expect(runs.map(run => run.argv)).toEqual([
    ['limpid-core', 'claude-index'],
    ['limpid', '--turns', '/cache/claude-abc-index.json'],
  ])
  expect(JSON.parse(runs[0]!.stdin ?? '{}')).toEqual({
    model: 'test-model',
    session_id: 'first',
    messages: [{ role: 'user', content: 'hello' }],
    feedback_sock: '/run/test/limpid/claude-first.sock',
    cwd: '/work/project',
  })
  expect(JSON.stringify(result)).toContain('response picker')
})

test('should open the turn picker when ? has whitespace around it', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  await openPicker($, '  ? ')

  expect(limpidRuns(state).map(run => run.argv)).toEqual([
    ['limpid-core', 'claude-index'],
    ['limpid', '--turns', '/cache/claude-abc-index.json'],
  ])
})

test('should pass the spec to limpid-core when ? is not the whole argument', async ($, on) => {
  const state = fresh()
  state.answers.set('limpid-core', { exitCode: 1, stdout: '', stderr: 'limpid-core: Invalid argument\n' })
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  const result = await openPicker($, '? 2')

  expect(limpidRuns(state).map(run => run.argv)).toEqual([['limpid-core', 'claude', '? 2']])
  expect(JSON.stringify(result)).toContain('Invalid argument')
})

test('should register /read alone when the session starts', async ($, on) => {
  const state = fresh()
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  expect(state.registered).toEqual(['read'])
})

test('should report the first stderr line when claude-index fails', async ($, on) => {
  const state = fresh()
  state.answers.set('limpid-core', { exitCode: 1, stdout: '', stderr: 'limpid-core: no assistant responses in this session\nsecond line\n' })
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  const result = await openPicker($)

  expect(JSON.stringify(result)).toContain('limpid-core: no assistant responses in this session')
  expect(JSON.stringify(result)).not.toContain('second line')
  expect(limpidRuns(state).map(run => run.argv[0])).toEqual(['limpid-core'])
})

test('should report the exit code when claude-index fails without stderr', async ($, on) => {
  const state = fresh()
  state.answers.set('limpid-core', { exitCode: 3, stdout: '', stderr: '  \n' })
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  expect(JSON.stringify(await openPicker($))).toContain('limpid-core exited with 3')
})

test('should report a missing index path when claude-index prints nothing', async ($, on) => {
  const state = fresh()
  state.answers.set('limpid-core', { exitCode: 0, stdout: '\n', stderr: '' })
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  expect(JSON.stringify(await openPicker($))).toContain('limpid-core did not return an index path')
  expect(limpidRuns(state).map(run => run.argv[0])).toEqual(['limpid-core'])
})

test('should fall back to ~/.local/bin when neither binary is on PATH', async ($, on) => {
  const state = fresh()
  state.missing = new Set(['limpid-core', 'limpid'])
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  await openPicker($)

  expect(limpidRuns(state).map(run => run.argv)).toEqual([
    ['/home/test/.local/bin/limpid-core', 'claude-index'],
    ['/home/test/.local/bin/limpid', '--turns', '/cache/claude-abc-index.json'],
  ])
})

test('should say limpid-core was not found when it is missing everywhere', async ($, on) => {
  const state = fresh()
  state.missing = new Set(['limpid-core', '/home/test/.local/bin/limpid-core'])
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  expect(JSON.stringify(await openPicker($))).toContain('limpid-core was not found')
  expect(limpidRuns(state)).toEqual([])
})

test('should report the first stderr line when limpid --turns fails', async ($, on) => {
  const state = fresh()
  state.answers.set('limpid', { exitCode: 1, stdout: '', stderr: 'limpid: the turns index is malformed\n' })
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  const result = JSON.stringify(await openPicker($))

  expect(result).toContain('limpid: the turns index is malformed')
  expect(result).not.toContain('response picker')
})

test('should open the page from ~/.local/bin when /read runs and limpid is not on PATH',async ($, on) => {
  const state = fresh()
  state.answers.set('limpid-core', { exitCode: 0, stdout: '/cache/claude-page.md\n', stderr: '' })
  state.missing = new Set(['limpid'])
  engine(on, state)
  await $.session.start({ cwd: '/work/project', surface: 'terminal', isInteractive: true })

  const result = await $.command.run({ command: 'read', args: ' 2 ' } as never)

  const runs = limpidRuns(state)
  expect(runs.map(run => run.argv)).toEqual([
    ['limpid-core', 'claude', '2'],
    ['/home/test/.local/bin/limpid', '--source-backed', '/cache/claude-page.md'],
  ])
  expect(JSON.parse(runs[0]!.stdin ?? '{}').cwd).toBeUndefined()
  expect(JSON.stringify(result)).toContain('/cache/claude-page.md')
})
