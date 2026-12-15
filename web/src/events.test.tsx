import { act, screen, waitFor, within } from '@testing-library/react'
import { expect, test, vi } from 'vitest'
import {
  LOGGED_OUT,
  agent,
  answer,
  hold,
  open,
  received,
  streamDrops,
  streamIsRefused,
  streamOpens,
  streams,
} from './testing.tsx'

test('fetches everything again after a reconnect', async () => {
  answer('GET /api/agents', [200, [agent()]])
  open('/')
  await screen.findByRole('link', { name: /webmaster/ })
  streamOpens()
  await waitFor(() => expect(received('GET /api/agents').length).toBeGreaterThan(1))

  answer('GET /api/agents', [200, [agent({ name: 'renamed' })]])
  streamDrops()
  streamOpens()

  await screen.findByRole('link', { name: /renamed/ })
  expect(streams()).toEqual({ started: 1, live: 1 })
})

test('does not trust a first fetch that began before the stream was open', async () => {
  const first = hold('GET /api/agents')
  open('/')
  await waitFor(() => expect(received('GET /api/agents')).toHaveLength(1))
  answer('GET /api/agents', [200, [agent({ name: 'renamed' })]])
  streamOpens()
  await first([200, [agent()]])

  await screen.findByRole('link', { name: /renamed/ })
})

test('goes to login when the stream ends with the login', async () => {
  answer('GET /api/agents', [200, [agent()]])
  open('/agents/1/notes')
  await screen.findByRole('heading', { name: 'webmaster' })
  streamOpens()

  vi.useFakeTimers({ shouldAdvanceTime: true })
  answer('GET /api/me', LOGGED_OUT)
  streamDrops()

  await screen.findByLabelText('Password')
  await act(() => vi.advanceTimersByTimeAsync(60_000))
  expect(streams()).toEqual({ started: 1, live: 0 })
})

test('starts a new stream when the server refused the last one', async () => {
  answer('GET /api/agents', [200, [agent()]])
  open('/')
  await screen.findByRole('link', { name: /webmaster/ })

  vi.useFakeTimers({ shouldAdvanceTime: true })
  streamIsRefused()
  await act(() => vi.advanceTimersByTimeAsync(10_000))

  expect(streams()).toEqual({ started: 2, live: 1 })
  answer('GET /api/agents', [200, [agent({ name: 'renamed' })]])
  streamOpens()
  await screen.findByRole('link', { name: /renamed/ })
})

/** The browser puts the page away or shows it again, or shows it the first time. */
function transition(type: 'pagehide' | 'pageshow', persisted = true) {
  act(() => void window.dispatchEvent(new PageTransitionEvent(type, { persisted })))
}

test('has no connection while the browser keeps the page for its button to go back', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  answer('GET /api/agents', [200, [agent()]])
  open('/')
  transition('pageshow', false)
  await screen.findByRole('link', { name: /webmaster/ })
  streamOpens()
  // The next try of the page itself is waiting, which must not come now.
  streamIsRefused()

  transition('pagehide')
  await pass(60_000)
  expect(streams()).toEqual({ started: 1, live: 0 })
  expect(screen.queryByText(LOST)).toBeNull()

  answer('GET /api/agents', [200, [agent({ name: 'renamed' })]])
  transition('pageshow')
  expect(streams()).toEqual({ started: 2, live: 1 })
  await pass(4000)
  expect(screen.queryByText(LOST)).toBeNull()
  streamOpens()
  await screen.findByRole('link', { name: /renamed/ })
  await pass(60_000)
  expect(screen.queryByText(LOST)).toBeNull()
})

test('says that there is no connection if it is gone when the page comes back', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  answer('GET /api/agents', [200, [agent()]])
  open('/')
  await screen.findByRole('link', { name: /webmaster/ })
  streamOpens()
  transition('pagehide')
  transition('pageshow')
  streamDrops()
  await pass(6000)
  screen.getByText(LOST)
})

test('does not connect when the login comes back', async () => {
  answer('GET /api/me', LOGGED_OUT)
  open('/login')
  await screen.findByLabelText('Password')
  transition('pagehide')
  transition('pageshow')
  expect(streams()).toEqual({ started: 0, live: 0 })
})

const LOST = 'No connection to AI Agent Manager. Trying again…'

function pass(milliseconds: number) {
  return act(() => vi.advanceTimersByTimeAsync(milliseconds))
}

test('says once that there is no connection, until there is one again', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  answer('GET /api/agents', [200, [agent()]])
  open('/agents/1/notes')
  await screen.findByRole('heading', { name: 'webmaster' })
  streamOpens()
  await pass(60_000)
  expect(screen.queryByText(LOST)).toBeNull()

  answer('GET /api/me', () => {
    throw new TypeError('Failed to fetch')
  })
  streamDrops()
  await pass(4000)
  expect(screen.queryByText(LOST)).toBeNull()
  await pass(2000)
  const notice = screen.getByText(LOST)
  expect(notice.getAttribute('role')).toBe('status')

  // A screen reader says it again if the text changes.
  const changed = vi.fn()
  const observer = new MutationObserver(changed)
  observer.observe(notice, { childList: true, characterData: true, subtree: true })
  for (let tries = 0; tries < 5; tries++) {
    streamDrops()
    await pass(1000)
  }
  expect(changed).not.toHaveBeenCalled()
  observer.disconnect()

  streamOpens()
  expect(screen.queryByText(LOST)).toBeNull()
  await pass(60_000)
  expect(screen.queryByText(LOST)).toBeNull()
})

test('does not mention a short break, such as a restart of the server', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  answer('GET /api/agents', [200, [agent()]])
  open('/')
  await screen.findByRole('link', { name: /webmaster/ })
  streamOpens()

  for (let restart = 0; restart < 3; restart++) {
    streamDrops()
    await pass(1500)
    streamDrops()
    await pass(1500)
    streamOpens()
    await pass(100)
    expect(screen.queryByText(LOST)).toBeNull()
  }
})

test('says that there is no connection also if there never was one', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  open('/new')
  await screen.findByRole('heading', { name: 'New agent' })

  streamIsRefused()
  await pass(6000)

  screen.getByText(LOST)
})

test('does not go on about the connection at the login', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  open('/new')
  await screen.findByRole('heading', { name: 'New agent' })
  streamDrops()
  await pass(6000)
  screen.getByText(LOST)

  answer('GET /api/me', LOGGED_OUT)
  streamDrops()

  const login = await screen.findByLabelText('Password')
  expect(within(document.body).queryByText(LOST)).toBeNull()
  expect(login).toBeTruthy()
})
