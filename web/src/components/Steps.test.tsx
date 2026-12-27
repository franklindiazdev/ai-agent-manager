import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, test, vi } from 'vitest'
import { useEvents } from '../events.ts'
import type { Step } from '../steps.ts'
import { answer, hold, received, step, streamDrops, streamOpens } from '../testing.tsx'
import { Steps } from './Steps.tsx'

const DETAIL = 'GET /api/steps/s1'
const ATTACK = '<img src=x onerror="document.title = 1">'

function detail(fields: object = {}) {
  const input = 'python3 compare.py prices.csv'
  const reached = { visits: [], ssh: [] }
  return { ...step(), input, output: 'ok\n', characters_left_out: null, ...reached, ...fields }
}

/** Shows the steps. The returned function shows others in their place. */
function show(...steps: Step[]) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const all = (steps: Step[]) => (
    <QueryClientProvider client={client}>
      <Steps steps={steps} />
    </QueryClientProvider>
  )
  const { rerender } = render(all(steps))
  return (...steps: Step[]) => rerender(all(steps))
}

const lines = () => screen.getAllByRole('button').map((line) => line.textContent)
const line = () => screen.getByRole('button')
/** What the operator sees below the line of an open step. */
const below = () => line().closest('li')!.textContent!.slice(line().textContent!.length)

test('is one list with a line for each step', () => {
  show(
    step({ id: 's1', kind: 'search', title: 'ssd 2tb price', exit_code: null, duration_ms: 1100 }),
    step({ id: 's2', kind: 'page', title: 'https://shop-a.example/ssd', exit_code: null }),
    step({ id: 's3' }),
  )
  const list = screen.getByRole('list', { name: 'What the agent did' })
  expect(within(list).getAllByRole('listitem')).toHaveLength(3)
  expect(lines()).toEqual([
    expect.stringMatching(/Searched.*ssd 2tb price.*1 s$/),
    expect.stringMatching(/Read.*shop-a\.example\/ssd.*4 s$/),
    expect.stringMatching(/Ran.*python3 compare\.py prices\.csv.*4 s.*OK$/),
  ])
})

test('begins the address of a page with the site, unless it is not encrypted', () => {
  const page = { kind: 'page', exit_code: null, duration_ms: null } as const
  show(
    step({ id: 's1', ...page, title: 'https://shop-a.example/ssd' }),
    step({ id: 's2', ...page, title: 'http://shop-b.example/' }),
    step({ id: 's3', title: 'https://not-a-page' }),
  )
  expect(lines()).toEqual([
    expect.stringMatching(/Readshop-a\.example\/ssd$/),
    expect.stringMatching(/Readhttp:\/\/shop-b\.example\/$/),
    expect.stringMatching(/Ranhttps:\/\/not-a-page/),
  ])
})

test.each<[string, Partial<Step>]>([
  ['4 sOK', {}],
  ['4 sfailed (1)', { state: 'failed', exit_code: 1 }],
  ['4 sfailed', { state: 'failed', exit_code: null, reason: 'It took longer than 2 minutes.' }],
  ['4 sfailed', { kind: 'page', state: 'failed', exit_code: null }],
  ['4 sstopped', { state: 'stopped', exit_code: null }],
  ['refused', { state: 'refused', exit_code: null, duration_ms: null }],
  ['waiting', { state: 'waiting', exit_code: null, duration_ms: null }],
])('says how a step is: %s', (words, fields) => {
  show(step({ title: 'x', ...fields }))
  expect(line().textContent!.split('x')[1]).toBe(words)
})

test('shows why a step was refused without a click', () => {
  const reason = 'example.net is not one of the sites of this agent.'
  show(step({ kind: 'page', state: 'refused', reason }))
  screen.getByText(reason)
  expect(line().getAttribute('aria-expanded')).toBe('false')
})

test('shows the reason of any other end only in the open step', async () => {
  const reason = 'It took longer than 2 minutes.'
  answer(DETAIL, [200, detail()])
  show(step({ state: 'failed', exit_code: null, reason }))
  expect(screen.queryByText(reason)).toBeNull()
  await userEvent.click(line())
  await screen.findByText(reason)
})

// Folders that a command had to do without

const GONE =
  '"~/Prices" does not exist. Put it back, or remove it in the settings of this agent.'
const REPLACED =
  'A Git repository was moved or replaced. If that is right, press "Check folders again" in the ' +
  'settings of this agent. It is "~/Projects/shop/.git".'

test('says without a click that a folder was left out, and in the open step why', async () => {
  answer(DETAIL, [200, detail()])
  show(step({ title: 'x', folders_left_out: [REPLACED] }))
  // A screen reader gets all of it, and the page shows what fits on one line.
  const short = screen.getByText(`Folder left out: ${REPLACED}`)
  expect(short.className).toContain('truncate')
  // The command ran, so this is no failure.
  expect(short.className).not.toContain('text-problem')
  expect(line().textContent!.split('x')[1]).toBe('4 sOK')

  await userEvent.click(line())
  const whole = screen.getByText(`Folder left out: ${REPLACED}`)
  expect(whole.className).toContain('wrap-anywhere')
  expect(whole.className).not.toContain('truncate')
  await screen.findByRole('group', { name: 'Output' })
})

test('says how many folders were left out, on one line until the step is open', async () => {
  answer(DETAIL, [200, detail()])
  show(step({ folders_left_out: [GONE, REPLACED] }))
  screen.getByText(`2 folders left out: ${GONE} ${REPLACED}`)
  await userEvent.click(line())
  screen.getByText(`Folder left out: ${GONE}`)
  screen.getByText(`Folder left out: ${REPLACED}`)
  expect(below()).not.toContain('2 folders')
})

test.each(['running', 'failed', 'stopped'] as const)(
  'says that a folder was left out also of a command that is %s',
  (state) => {
    show(step({ state, exit_code: null, duration_ms: null, folders_left_out: [GONE] }))
    screen.getByText(`Folder left out: ${GONE}`)
  },
)

test('says nothing of folders if there were all', () => {
  show(step(), step({ id: 's2', kind: 'page' }), step({ id: 's3', kind: 'search' }))
  expect(document.body.textContent).not.toContain('left out')
})

test('makes hidden characters visible in the reason for a folder', () => {
  show(step({ folders_left_out: ['"~/a\u202eb" does not exist.'] }))
  screen.getByText('Folder left out: "~/a⟨U+202E⟩b" does not exist.')
})

// The time

function clockIs(time: string) {
  vi.useFakeTimers()
  vi.setSystemTime(time)
}

const pass = (ms: number) => act(() => vi.advanceTimersByTime(ms))
const RUNNING = { state: 'running', exit_code: null, duration_ms: null, title: 'x' } as const
const time = () => line().textContent!.split('x')[1]

test('counts the seconds of a running step, and then shows its time', () => {
  clockIs('2026-12-24T12:00:03.500Z')
  const next = show(step(RUNNING))
  expect(time()).toBe('3 s')
  pass(1000)
  expect(time()).toBe('4 s')
  pass(60_000)
  expect(time()).toBe('1 min 4 s')
  next(step({ title: 'x', duration_ms: 64_900 }))
  expect(time()).toBe('1 min 4 sOK')
  expect(vi.getTimerCount()).toBe(0)
})

test('does not count the time in which a command had to wait', () => {
  clockIs('2026-12-24T12:00:00Z')
  const next = show(step({ ...RUNNING, state: 'waiting', started_at: null }))
  pass(90_000)
  expect(time()).toBe('waiting')
  // The page hears of it a moment later.
  next(step({ ...RUNNING, started_at: '2026-12-24T12:01:28Z' }))
  expect(time()).toBe('2 s')
  pass(2000)
  expect(time()).toBe('4 s')
})

test('knows how long a command has been running that waited before the page was open', () => {
  clockIs('2026-12-24T12:05:00Z')
  show(step({ ...RUNNING, started_at: '2026-12-24T12:04:50Z' }))
  expect(time()).toBe('10 s')
})

test('counts from 0 if the clock of the server is ahead', () => {
  clockIs('2026-12-24T11:00:00Z')
  show(step(RUNNING))
  expect(time()).toBe('< 1 s')
})

test('does not go on counting while there is no connection', () => {
  function Connected() {
    useEvents(() => {})
    return <Steps steps={[step(RUNNING)]} />
  }
  clockIs('2026-12-24T12:00:01Z')
  render(
    <QueryClientProvider client={new QueryClient()}>
      <Connected />
    </QueryClientProvider>,
  )
  streamOpens()
  streamDrops()
  pass(6000)
  const last = time()
  pass(10_000)
  expect(time()).toBe(last)
  streamOpens()
  pass(1000)
  expect(time()).toBe('18 s')
})

// An open step

test('opens the input, the output and the sites, and closes again', async () => {
  const input = 'python3 - <<END\nprint(1)\nEND'
  const visits = [
    { target: 'shop-a.example:443', refused: null },
    { target: 'example.net:443', refused: 'not one of the sites of this agent' },
  ]
  answer(DETAIL, [200, detail({ input, output: 'one\n  two\n', visits })])
  show(step({ title: 'python3 - <<END…' }))
  expect(received(DETAIL)).toHaveLength(0)

  await userEvent.click(line())
  expect(line().getAttribute('aria-expanded')).toBe('true')
  const output = await screen.findByText(/^one/)
  expect(output.textContent).toBe('one\n  two\n')
  expect(screen.getByText(/print/).textContent).toBe(input)
  const sites = within(screen.getByRole('list', { name: 'Sites' })).getAllByRole('listitem')
  expect(sites.map((site) => site.textContent)).toEqual([
    'shop-a.example:443',
    expect.stringMatching(/^example\.net:443.*refused.*not one of the sites of this agent/),
  ])

  await userEvent.click(line())
  expect(line().getAttribute('aria-expanded')).toBe('false')
  expect(below()).toBe('')
})

test.each<[Step['kind'], string, string]>([
  [
    'command',
    'The commands of an agent run one after the other. This one starts when those before it ' +
      'have ended and its folders are checked.',
    'The output is shown when the command has ended.',
  ],
  [
    'page',
    'At most 4 pages of a reply are read at the same time. This one starts when there is a ' +
      'place for it.',
    'The text is shown when the page has been read.',
  ],
  [
    'search',
    'This search has not started yet.',
    'The results are shown when the search has ended.',
  ],
])('says in an open step what a %s waits for, and what is still to come', async (kind, ...say) => {
  // What was fetched first, although the step has gone on since.
  const waiting = { kind, state: 'waiting', exit_code: null, output: '' } as const
  answer(DETAIL, [200, detail(waiting)])
  const next = show(step(waiting))
  await userEvent.click(line())
  const [waits, runs] = say
  await screen.findByText(waits)
  expect(screen.queryByText(runs)).toBeNull()

  next(step({ ...waiting, state: 'running' }))
  screen.getByText(runs)
  expect(screen.queryByText(waits)).toBeNull()

  answer(DETAIL, [200, detail({ kind, output: 'all of it' })])
  next(step({ kind }))
  await screen.findByText('all of it')
  expect(screen.queryByText(runs)).toBeNull()
})

test('lets a long output scroll, also with the keyboard, and wraps its lines', async () => {
  answer(DETAIL, [200, detail({ output: 'a long line '.repeat(2500) })])
  show(step())
  await userEvent.click(line())
  const output = await screen.findByRole('group', { name: 'Output' })
  expect(output.textContent).toMatch(/^a long line/)
  for (const look of ['24lh', 'overflow-y-auto', 'whitespace-pre-wrap', 'wrap-anywhere']) {
    expect(output.className).toContain(look)
  }
  await userEvent.tab()
  expect(document.activeElement).toBe(screen.getByRole('group', { name: 'Command' }))
  await userEvent.tab()
  expect(document.activeElement).toBe(output)
})

// A browser joins them otherwise, and the end of the line is cut without a sign.
test('keeps the spaces in a line, so that what is behind them shows as cut', () => {
  show(step({ title: `ls${' '.repeat(200)}; other` }))
  const title = screen.getByText(/^ls/)
  expect(title.className).toMatch(/whitespace-pre .*text-ellipsis/)
  expect(title.className).not.toContain('truncate')
})

test('has a mark and a frame that a text of an agent cannot have', () => {
  show(step())
  const group = screen.getByRole('list').parentElement!
  expect(group.className).toContain('border')
  expect(group.querySelector('svg[aria-hidden=true]')).not.toBeNull()
})

test.each([
  [49, false],
  [50, true],
])('with %i sites, says that there may be more: %s', async (count, says) => {
  const site = (_: unknown, n: number) => ({ target: `s${n}.example`, refused: null })
  const visits = Array.from({ length: count }, site)
  answer(DETAIL, [200, detail({ visits })])
  show(step())
  await userEvent.click(line())
  await screen.findByText('s48.example')
  const more = screen.queryByText('There may be more. Only 50 are kept.')
  expect(more !== null).toBe(says)
})

test('shows what a command did with the key', async () => {
  const unlisted = 'root on a server that is not in the list (ED25519 SHA256:abc)'
  const ssh = [
    { login: 'deploy@example.com', refused: null },
    { login: 'root@example.com', refused: 'not in the list' },
    { login: null, refused: unlisted },
  ]
  const visits = [{ target: 'example.com:22', refused: null }]
  answer(DETAIL, [200, detail({ visits, ssh })])
  show(step())
  await userEvent.click(line())
  const list = await screen.findByRole('list', { name: 'SSH' })
  const uses = within(list).getAllByRole('listitem')
  expect(uses.map((use) => use.textContent)).toEqual([
    'deploy@example.com',
    'root@example.com refused: not in the list',
    `refused: ${unlisted}`,
  ])
  const sites = screen.getByRole('list', { name: 'Sites' })
  expect(sites.compareDocumentPosition(list)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
})

test('makes hidden characters visible in a use of the key', async () => {
  const ssh = [{ login: 'a\u202eb@example.com', refused: 'c\u202ed' }]
  answer(DETAIL, [200, detail({ ssh })])
  show(step())
  await userEvent.click(line())
  const list = await screen.findByRole('list', { name: 'SSH' })
  expect(list.textContent).toBe('a⟨U+202E⟩b@example.com refused: c⟨U+202E⟩d')
})

test('has no list of uses of the key if there was none', async () => {
  answer(DETAIL, [200, detail()])
  show(step())
  await userEvent.click(line())
  await screen.findByRole('group', { name: 'Output' })
  expect(screen.queryByRole('list', { name: 'SSH' })).toBeNull()
})

test.each([
  [19, false],
  [20, true],
])('with %i uses of the key, says that there may be more: %s', async (count, says) => {
  const use = (_: unknown, n: number) => ({ login: `u${n}@example.com`, refused: null })
  answer(DETAIL, [200, detail({ ssh: Array.from({ length: count }, use) })])
  show(step())
  await userEvent.click(line())
  await screen.findByText('u18@example.com')
  const more = screen.queryByText('There may be more. Only 20 are kept.')
  expect(more !== null).toBe(says)
})

test('fetches again when the step has ended, and keeps what it shows until then', async () => {
  answer(DETAIL, [200, detail({ ...RUNNING, input: 'make all', output: '' })])
  const next = show(step(RUNNING))
  await userEvent.click(line())
  await screen.findByText('make all')
  expect(below()).not.toContain('No output')
  expect(received(DETAIL)).toHaveLength(1)
  // Each second, or a place that was corrected, is no reason.
  next(step({ ...RUNNING, place: 5 }))
  await act(async () => {})
  expect(received(DETAIL)).toHaveLength(1)

  const release = hold(DETAIL)
  next(step({ title: 'x' }))
  await act(async () => {})
  expect(received(DETAIL)).toHaveLength(2)
  screen.getByText('make all')
  expect(below()).not.toContain('No output')
  await release([200, detail({ input: 'make all', output: 'Built.' })])
  await screen.findByText('Built.')
})

test('says that there was no output', async () => {
  answer(DETAIL, [200, detail({ output: '' })])
  show(step())
  await userEvent.click(line())
  await screen.findByText('No output.')
})

test.each([
  ['command', 'Output', 'output'],
  ['page', 'Text', 'text'],
] as const)('says above the output of a %s how much of it is missing', async (kind, name, word) => {
  const output = 'first\n[... 18,894 characters left out ...]\nlast\n'
  answer(DETAIL, [200, detail({ kind, output, characters_left_out: 18_894 })])
  show(step({ kind }))
  await userEvent.click(line())
  const sentence = await screen.findByText(
    `18,894 characters were left out in the middle of the ${word}.`,
  )
  const block = screen.getByRole('group', { name })
  expect(sentence.compareDocumentPosition(block)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
  expect(block.textContent).toBe(output)
  // Who goes from one block to the next with the keyboard hears it, too.
  expect(block.getAttribute('aria-describedby')).toBe(sentence.id)
})

test('says nothing of it if only the program has printed that line', async () => {
  const output = '[... 18,894 characters left out ...]\n'
  answer(DETAIL, [200, detail({ output })])
  show(step())
  await userEvent.click(line())
  const block = await screen.findByRole('group', { name: 'Output' })
  expect(block.textContent).toBe(output)
  expect(below()).not.toContain('were left out')
  expect(block.getAttribute('aria-describedby')).toBeNull()
})

test('says why a step cannot be loaded, and tries again', async () => {
  answer(DETAIL, [404, { code: 'not_found', message: 'There is no such step.' }])
  show(step())
  await userEvent.click(line())
  await screen.findByText('There is no such step.')
  answer(DETAIL, [200, detail({ output: 'Found.' })])
  await userEvent.click(screen.getByRole('button', { name: 'Try again' }))
  await screen.findByText('Found.')
})

// What comes from an agent or a site is not trusted.

test('shows HTML, addresses and formatting as text', async () => {
  const text = `${ATTACK} https://evil.example [a](https://evil.example) **b**`
  const visits = [{ target: text, refused: text }]
  answer(DETAIL, [200, detail({ input: text, output: text, visits })])
  show(step({ title: text, state: 'failed', exit_code: 1, reason: text }))
  expect(line().textContent).toContain(text)
  await userEvent.click(line())
  await screen.findByText('Sites')
  // The input, the output, the reason, and a site with why it was refused.
  expect(below().split(text)).toHaveLength(6)
  expect(document.querySelector('img, a, strong')).toBeNull()
})

test('makes hidden characters visible, and is less strict only with an output', async () => {
  const text = 'a\u202eb\u00a0\x1b[;c\r'
  const shown = 'a⟨U+202E⟩b⟨U+00A0⟩⟨U+001B⟩[;c⟨U+000D⟩'
  const visits = [{ target: text, refused: text }]
  answer(DETAIL, [200, detail({ input: text, output: text, visits })])
  show(step({ title: text, state: 'failed', exit_code: 1, reason: text }))
  expect(line().textContent).toContain(shown)
  await userEvent.click(line())
  await screen.findByText('Sites')
  // The input, the reason, and a site with why it was refused.
  expect(below().split(shown)).toHaveLength(5)
  expect(screen.getByRole('group', { name: 'Output' }).textContent).toBe('a⟨U+202E⟩b\u00a0\n')
  expect(document.body.textContent).not.toMatch(/[\u202e\x1b\r]/)
})

test('shows the reason of a refused step without leaving anything out', () => {
  show(step({ state: 'refused', exit_code: null, reason: '\x1b[;x is not allowed' }))
  screen.getByText('⟨U+001B⟩[;x is not allowed')
})
