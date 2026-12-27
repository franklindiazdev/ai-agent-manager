import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, test, vi } from 'vitest'
import { FakeWorker, answer, message, reply, step } from '../testing.tsx'
import { MessageList } from './MessageList.tsx'

function texts() {
  const list = screen.getByRole('list', { name: 'Messages' })
  return [...list.children].map((item) => item.textContent)
}

test('shows the messages in the order of the server', () => {
  const lost = 'Earlier context for this conversation was lost.'
  render(
    <MessageList
      agentName="webmaster"
      messages={[
        message({ created_at: '2026-12-24T12:05:00Z' }),
        message({ id: 'm3', author: 'system', body: lost, created_at: '2026-12-24T12:09:00Z' }),
        reply({ body: 'Yes.', state: 'done', created_at: '2026-12-24T12:01:00Z' }),
      ]}
    />,
  )
  const [question, notice, answer] = texts()
  expect(question).toMatch(/^You.*Is the site up\?$/)
  expect(notice).toContain(lost)
  expect(answer).toMatch(/^webmaster.*Yes\.$/)
})

test("shows the operator's own message as it was typed", () => {
  const body = '# not a heading\n<b>*x*</b>  https://example.com'
  render(<MessageList agentName="webmaster" messages={[message({ body })]} />)
  const text = screen.getByText(/not a heading/)
  expect(text.textContent).toBe(body)
  expect(text.className).toContain('whitespace-pre-wrap')
  expect(screen.queryByRole('link')).toBeNull()
})

test('shows that the agent is working before there is any text', () => {
  const page = render(<MessageList agentName="webmaster" messages={[message(), reply()]} />)
  screen.getByText('Working…')
  page.rerender(<MessageList agentName="webmaster" messages={[message(), reply({ body: 'Yes' })]} />)
  expect(screen.queryByText('Working…')).toBeNull()
  screen.getByText('Yes')
})

test('has a sentence for a reply that ended without text', () => {
  const messages = [message(), reply({ state: 'done' })]
  render(<MessageList agentName="webmaster" messages={messages} />)
  screen.getByText('The agent finished without a reply.')
})

test('keeps the text of a stopped and of a failed reply, and says what happened', () => {
  const messages = [
    reply({ body: 'First half', state: 'stopped' }),
    reply({ id: 'm4', body: 'Second half', state: 'failed', error: 'Invalid API key' }),
  ]
  render(<MessageList agentName="webmaster" messages={messages} />)
  screen.getByText('First half')
  screen.getByText('This reply was stopped.')
  screen.getByText('Second half')
  screen.getByText('Invalid API key')
})

test('offers Retry only for the last reply, and with the message before it', async () => {
  const failed = { state: 'failed', error: 'Invalid API key' } as const
  const first = [message({ body: 'first' }), reply(failed)]
  const onRetry = vi.fn<(text: string) => void>()
  const user = userEvent.setup()
  const list = (messages: typeof first) => (
    <MessageList agentName="webmaster" messages={messages} onRetry={onRetry} />
  )
  const page = render(list([...first, message({ id: 'm3', body: 'second' })]))
  expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()

  const notice = message({ id: 'm5', author: 'system', body: 'Context was lost.' })
  const second = [message({ id: 'm3', body: 'second' }), notice, reply({ id: 'm4', ...failed })]
  page.rerender(list([...first, ...second]))
  await user.click(screen.getByRole('button', { name: 'Retry' }))
  expect(onRetry.mock.calls).toEqual([['second']])

  page.rerender(<MessageList agentName="webmaster" messages={first} />)
  expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
})

test('shows the text of a message that cannot be drawn, and all others', () => {
  // React reports the error, which is right.
  vi.spyOn(console, 'error').mockImplementation(() => {})
  const messages = [
    message(),
    reply({ body: 'Before', state: 'done' }),
    reply({ id: 'm3', body: 'One\n**two**', state: 'done', created_at: 'no time' }),
    message({ id: 'm4', body: 'After' }),
  ]
  render(<MessageList agentName="webmaster" messages={messages} />)
  expect(texts()[1]).toMatch(/^webmaster.*Before$/)
  expect(texts()[2]).toBe('One\n**two**')
  expect(texts()[3]).toMatch(/^You.*After$/)
})

/** The list, and how often it draws something that is formatted. */
async function watched(draw?: () => never) {
  const drawn = vi.fn(draw)
  // The setup of the tests has loaded the app already.
  vi.resetModules()
  vi.doMock('hast-util-to-jsx-runtime', async (original) => {
    const real = await original<typeof import('hast-util-to-jsx-runtime')>()
    const toJsxRuntime: typeof real.toJsxRuntime = (...given) => {
      drawn()
      return real.toJsxRuntime(...given)
    }
    return { ...real, toJsxRuntime }
  })
  const { MessageList } = await import('./MessageList.tsx')
  return { MessageList, drawn }
}

/**
 * Stops the clock of the page, so that no drawing takes long. One that does is followed by
 * a pause, in which nothing is drawn, and on a busy computer any can.
 */
function stopClock() {
  vi.spyOn(performance, 'now').mockReturnValue(0)
}

/** The texts that the page has had formatted. */
const formatted = () => FakeWorker.all.flatMap(({ questions }) => questions.map(({ text }) => text))

test('keeps the rest of a message if its formatted text cannot be drawn', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {})
  const { MessageList, drawn } = await watched(() => {
    throw new Error('cannot be drawn')
  })
  const stopped = reply({ body: '**One**', state: 'stopped' })
  render(<MessageList agentName="webmaster" messages={[message(), stopped]} />)
  await act(async () => {})
  expect(drawn).toHaveBeenCalled()
  expect(texts()[1]).toMatch(/^webmaster.*\*\*One\*\*This reply was stopped\.$/)
})

test('draws and formats only the reply that grows', async () => {
  const { MessageList, drawn } = await watched()
  stopClock()
  const old = [message(), reply({ body: 'An older reply.', state: 'done' }), message({ id: 'm3' })]
  let read = 0
  for (const message of old) {
    const { body } = message
    Object.defineProperty(message, 'body', { get: () => (read++, body) })
  }
  const list = (body: string) => (
    <MessageList agentName="webmaster" messages={[...old, reply({ id: 'm4', body })]} />
  )
  const page = render(list('The'))
  await act(async () => {})
  expect(formatted()).toEqual(['The', 'An older reply.'])
  expect(drawn).toHaveBeenCalledTimes(2)
  expect(read).toBeGreaterThan(0)
  read = 0
  for (const body of ['The site', 'The site is up']) {
    page.rerender(list(body))
    await act(async () => {})
  }
  expect(read).toBe(0)
  expect(formatted().slice(2)).toEqual(['The site', 'The site is up'])
  expect(drawn).toHaveBeenCalledTimes(4)
})

test('draws neither the steps nor the text before them again when text arrives', async () => {
  const { MessageList, drawn } = await watched()
  stopClock()
  let read = 0
  const old = step({ place: 3 })
  Object.defineProperty(old, 'title', { get: () => (read++, 'make all') })
  const list = (body: string) => (
    <MessageList agentName="webmaster" messages={[reply({ body, steps: [old] })]} />
  )
  const page = render(list('One\n\nTwo'))
  await act(async () => {})
  expect(read).toBeGreaterThan(0)
  read = 0
  drawn.mockClear()
  page.rerender(list('One\n\nTwo and'))
  await act(async () => {})
  expect(read).toBe(0)
  expect(drawn).toHaveBeenCalledTimes(1)
  expect(formatted().at(-1)).toBe('Two and')
})

// Drawing that takes long is followed by a pause, in which nothing is drawn.
test.each([
  ['fast', 1],
  ['slow', 50],
])('draws only the end of a long reply again: %s drawing', async (_, takes) => {
  const { MessageList, drawn } = await watched()
  const long = 'Some words of a reply. '.repeat(100).concat('\n\n').repeat(40)
  const list = (body: string) => (
    <MessageList agentName="webmaster" messages={[message(), reply({ body })]} />
  )
  vi.useFakeTimers()
  // By the clock of the page. How busy this computer is does not matter.
  let now = 0
  vi.spyOn(performance, 'now').mockImplementation(() => (now += takes))
  const page = render(list(long))
  await act(async () => {})
  expect(drawn.mock.calls.length).toBeGreaterThan(30)
  drawn.mockClear()
  page.rerender(list(`${long}And`))
  await act(async () => {})
  expect(vi.getTimerCount()).toBe(takes < 16 ? 0 : 1)
  await act(() => vi.runAllTimersAsync())
  screen.getByText('And')
  expect(drawn).toHaveBeenCalledTimes(1)
})

test('shows times in the time zone of the browser', () => {
  render(<MessageList agentName="webmaster" messages={[message()]} />)
  const time = screen.getByText('24 Dec 2026, 21:00')
  expect(time.getAttribute('datetime')).toBe('2026-12-24T12:00:00Z')
})

// Steps

const RUNNING = { state: 'running', exit_code: null, duration_ms: null } as const

/** The texts and the lines of steps of the last message, from top to bottom. */
function parts() {
  const item = screen.getByRole('list', { name: 'Messages' }).lastElementChild!
  return [...item.querySelectorAll('.formatted, ol[aria-label]')].map((part) =>
    part.matches('ol')
      ? within(part as HTMLElement).getAllByRole('button').map((line) => line.textContent)
      : part.textContent,
  )
}

test('shows the steps where they happened, in one list for each place', () => {
  const body = 'I will check.\n\nNow the chart.\n\nDone.'
  const steps = [
    step({ id: 's1', place: 13, title: 'first' }),
    step({ id: 's2', place: 13, title: 'second' }),
    step({ id: 's3', place: 29, title: 'third' }),
  ]
  const messages = [message(), reply({ body, steps, state: 'done' })]
  render(<MessageList agentName="webmaster" messages={messages} />)
  expect(parts()).toEqual([
    'I will check.',
    [expect.stringContaining('first'), expect.stringContaining('second')],
    // Without the empty lines before it, also as long as it is not formatted.
    'Now the chart.',
    [expect.stringContaining('third')],
    'Done.',
  ])
  expect(screen.getAllByRole('list', { name: 'What the agent did' })).toHaveLength(2)
})

test.each([
  ['[^1]: Without tax.', 'It is 129 €.[^1]'],
  ['[1]: https://shop-a.example', 'I look at [the shop][1].'],
])('loses no text if a step is between a reference and what it is for: %s', async (note, text) => {
  const show = async (before: string, behind: string) => {
    const body = `${before}\n\n${behind}`
    const steps = [step({ place: before.length })]
    const list = <MessageList agentName="webmaster" messages={[reply({ body, steps })]} />
    const { unmount } = render(list)
    await act(async () => {})
    const shown = parts().filter((part) => typeof part === 'string')
    unmount()
    return shown.map((part) => part!.replace(/\s+/g, ' ').trim())
  }
  expect(await show(text, `${note}\n\nDone.`)).toEqual([text, `${note} Done.`])
  expect(await show(note, text)).toEqual([note, text])
})

test('says so if a step cannot be drawn, and shows the others', () => {
  // React reports the error, which is right.
  vi.spyOn(console, 'error').mockImplementation(() => {})
  const newer = step({ id: 's2', place: 3, kind: 'picture' as 'page' })
  const steps = [step({ id: 's1', place: 3 }), newer, step({ id: 's3', place: 3, title: 'ls' })]
  const messages = [reply({ body: 'One\n\nTwo', steps, state: 'done' })]
  render(<MessageList agentName="webmaster" messages={messages} />)
  const list = screen.getByRole('list', { name: 'What the agent did' })
  expect([...list.children].map((item) => item.textContent)).toEqual([
    expect.stringContaining('compare.py'),
    'This step cannot be shown.',
    expect.stringContaining('ls'),
  ])
  screen.getByText('One')
  screen.getByText('Two')
})

test('shows the steps of a reply without text, and that it had none', () => {
  const messages = [message(), reply({ state: 'done', steps: [step()] })]
  render(<MessageList agentName="webmaster" messages={messages} />)
  expect(parts()).toEqual([[expect.stringContaining('compare.py')]])
  screen.getByText('The agent finished without a reply.')
})

test('says that the agent is writing only while no step is running', () => {
  const list = (steps: ReturnType<typeof step>[]) => (
    <MessageList agentName="webmaster" messages={[reply({ body: 'First', steps })]} />
  )
  const page = render(list([step({ place: 5, ...RUNNING })]))
  screen.getByText('Working…')
  page.rerender(list([step({ place: 5, ...RUNNING, state: 'waiting' })]))
  screen.getByText('Working…')
  page.rerender(list([step({ place: 5 })]))
  screen.getByText('Writing…')
})

test('keeps a step open while the reply grows, when its place changes and when it ends', async () => {
  const client = new QueryClient()
  const detail = { ...step(), input: 'make all', output: 'Built.', visits: [], ssh: [] }
  answer('GET /api/steps/s2', [200, detail])
  const first = step({ id: 's1', place: 3 })
  const show = (fields: Parameters<typeof reply>[0]) => (
    <QueryClientProvider client={client}>
      <MessageList agentName="webmaster" messages={[reply(fields)]} />
    </QueryClientProvider>
  )
  const second = step({ id: 's2', place: 3, ...RUNNING })
  const page = render(show({ body: 'One', steps: [first, second] }))
  await userEvent.click(screen.getAllByRole('button')[1]!)
  await screen.findByText('Built.')

  const open = () => screen.getAllByRole('button').map((line) => line.ariaExpanded)
  page.rerender(show({ body: 'One two', steps: [first, { ...second, place: 7 }] }))
  expect(parts()).toHaveLength(4)
  expect(open()).toEqual(['false', 'true'])
  screen.getByText('Built.')

  const ended = step({ id: 's2', place: 7 })
  page.rerender(show({ body: 'One two three', steps: [first, ended], state: 'done' }))
  await act(async () => {})
  expect(open()).toEqual(['false', 'true'])
  screen.getByText('Built.')
})

test('keeps the formatted text when a step moves behind it', async () => {
  const list = (body: string, ...places: number[]) => {
    const steps = places.map((place, index) => step({ id: `s${index}`, place }))
    return <MessageList agentName="webmaster" messages={[reply({ body, steps })]} />
  }
  const texts = () => [...document.querySelectorAll('.formatted')]
  // The step came a moment before the first text, or before the next one.
  const page = render(list('One **two**', 0))
  await act(async () => {})
  const [first] = texts()
  page.rerender(list('One **two**', 11))
  expect(texts()).toEqual([first])
  page.rerender(list('One **two** three', 11, 11))
  await act(async () => {})
  const both = texts()
  page.rerender(list('One **two** three', 11, 17))
  expect(both).toHaveLength(2)
  expect(texts()).toEqual(both)
  expect(both.map((text) => text.querySelector('.whitespace-pre-wrap'))).toEqual([null, null])
})

const AGAIN = 'This reply had run commands. The agent may run them again.'

test.each([
  [true, 'a command that ended', step()],
  [true, 'a command that was stopped', step({ state: 'stopped', exit_code: null })],
  [false, 'a page', step({ kind: 'page', exit_code: null })],
  [false, 'a command that was refused', step({ state: 'refused', exit_code: null })],
])('next to Retry, says %s that commands can run again: %s', (says, _, done) => {
  const failed = reply({ state: 'failed', error: 'Overloaded', steps: [done] })
  const list = (onRetry?: () => void) => (
    <MessageList agentName="webmaster" messages={[message(), failed]} onRetry={onRetry} />
  )
  const page = render(list(() => {}))
  screen.getByRole('button', { name: 'Retry' })
  expect(screen.queryByText(AGAIN) !== null).toBe(says)
  page.rerender(list())
  expect(screen.queryByText(AGAIN)).toBeNull()
})
