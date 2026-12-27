/** What the tests share: the real app, with a fake server behind it. */
import { act, cleanup, configure, render } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, vi } from 'vitest'
import { App } from './App.tsx'
import type { StoredAccess } from './access.ts'
import type { Agent } from './agents.ts'
import type { Message } from './chat.ts'
import type { AppEvent } from './events.ts'
import type { StoredFile } from './files.ts'
import { type Question, newFormatter } from './format.ts'
import { forgetKept } from './kept.ts'
import type { Note } from './notes.ts'
import type { Ssh } from './ssh.ts'
import type { Step } from './steps.ts'

// For a computer that is busy with something else. See also `vite.config.ts`.
configure({ asyncUtilTimeout: 5000 })

type Reply = [status: number, data?: unknown]
type Handler = (body: never) => Reply | Promise<Reply>

let routes: Record<string, Handler>
let requests: { route: string; body: unknown }[]

/** Sets the answer of a route, such as `PUT /api/agents/1`. */
export function answer(route: string, handler: Handler | Reply) {
  routes[route] = typeof handler === 'function' ? handler : () => handler
}

/** Keeps a route waiting until the returned function is called with its answer. */
export function hold(route: string) {
  let respond: (reply: Reply) => void = () => {}
  const reply = new Promise<Reply>((resolve) => (respond = resolve))
  answer(route, () => reply)
  return (reply: Reply) => act(async () => respond(reply))
}

/** The bodies of all requests that a route has received, and files as they are. */
export function received(route: string) {
  return requests.filter((request) => request.route === route).map((request) => request.body)
}

/** Everything that was sent to change something. */
export function changes() {
  return requests.filter((request) => !request.route.startsWith('GET '))
}

export const LOGGED_OUT: Reply = [401, { code: 'unauthorized', message: 'Log in first.' }]

/** A stream that opens and ends when the test says so. */
class FakeEventSource {
  static readonly CLOSED = 2
  static all: FakeEventSource[] = []
  readyState = 0
  onopen?: () => void
  onmessage?: (message: { data: string }) => void
  onerror?: () => void

  constructor(readonly url: string) {
    FakeEventSource.all.push(this)
  }

  close() {
    this.readyState = 2
  }
}

/** How many event streams the page has started, and how many it still uses. */
export function streams() {
  const { all } = FakeEventSource
  return { started: all.length, live: all.filter((stream) => stream.readyState !== 2).length }
}

function lastStream() {
  const stream = FakeEventSource.all.at(-1)
  if (!stream) throw new Error('the page has no event stream')
  return stream
}

export function streamOpens() {
  act(() => {
    lastStream().readyState = 1
    lastStream().onopen?.()
  })
}

export function streamSends(event: AppEvent) {
  act(() => lastStream().onmessage?.({ data: JSON.stringify(event) }))
}

/** The connection is lost, and the browser tries again by itself. */
export function streamDrops() {
  act(() => {
    lastStream().readyState = 0
    lastStream().onerror?.()
  })
}

/** The server answers with an error, and the browser gives up. */
export function streamIsRefused() {
  act(() => {
    lastStream().readyState = 2
    lastStream().onerror?.()
  })
}

export function agent(fields: Partial<Agent> = {}): Agent {
  return {
    id: '1',
    name: 'webmaster',
    description: 'Looks after the website',
    model: 'sonnet',
    effort: null,
    body: 'You look after the website.\n',
    state: 'active',
    role_hash: 'hash-1',
    changed_outside: false,
    problem: null,
    ...fields,
  }
}

/** One that the server has, but cannot read. */
export function unreadable(fields: Partial<Agent> = {}): Agent {
  const empty = { description: '', model: null, effort: null, body: '' }
  return agent({ ...empty, problem: 'The agent header (---) has a problem.', ...fields })
}

/** What an agent may use at first, which is nothing. */
export function access(fields: Partial<StoredAccess> = {}): StoredAccess {
  return {
    general: false,
    commands: false,
    internet: 'none',
    sites: [],
    work_dir: '~/Agents/webmaster',
    folders: [],
    work_dir_has_files: false,
    folder_problems: {},
    ...fields,
  }
}

/** What an agent has for SSH, which is nothing at first. */
export function ssh(fields: Partial<Ssh> = {}): Ssh {
  return { public_key: null, servers: [], ...fields }
}

/** A note that `agent()` wrote, unless the fields say otherwise. */
export function note(fields: Partial<Note> = {}): Note {
  const operators = fields.author === 'operator'
  return {
    id: 'n1',
    author: 'agent',
    author_id: operators ? null : '1',
    author_name: operators ? null : 'webmaster',
    body: 'The site is up.',
    mark: null,
    marked_by: null,
    marked_at: null,
    created_at: '2026-12-24T12:00:00Z',
    ...fields,
  }
}

/** A file that the operator has uploaded, unless the fields say otherwise. */
export function stored(fields: Partial<StoredFile> = {}): StoredFile {
  const agents = fields.author === 'agent'
  return {
    id: 'f1',
    name: 'prices.csv',
    kind: 'text',
    size: 1234,
    secret: false,
    author: 'operator',
    author_id: agents ? '1' : null,
    author_name: agents ? 'webmaster' : null,
    saved_at: '2026-12-24T12:00:00Z',
    converted: null,
    problem: null,
    missing: false,
    ...fields,
  }
}

/** A message of the operator, unless the fields say otherwise. */
export function message(fields: Partial<Message> = {}): Message {
  return {
    id: 'm1',
    author: 'operator',
    body: 'Is the site up?',
    state: 'done',
    error: null,
    created_at: '2026-12-24T12:00:00Z',
    steps: [],
    ...fields,
  }
}

/** The reply to `message()`, which has just begun. */
export function reply(fields: Partial<Message> = {}): Message {
  return message({ id: 'm2', author: 'agent', body: '', state: 'streaming', ...fields })
}

/** A command that has ended well, at the beginning of the reply. */
export function step(fields: Partial<Step> = {}): Step {
  return {
    id: 's1',
    kind: 'command',
    place: 0,
    title: 'python3 compare.py prices.csv',
    state: 'done',
    exit_code: 0,
    reason: null,
    created_at: '2026-12-24T12:00:00Z',
    started_at: '2026-12-24T12:00:00Z',
    duration_ms: 4200,
    folders_left_out: [],
    ...fields,
  }
}

/** Tells the page that its content has another size, which jsdom cannot see. */
class FakeResizeObserver {
  static all = new Set<FakeResizeObserver>()

  constructor(readonly tell: () => void) {}

  /** The first size is told too, a moment later. */
  observe() {
    FakeResizeObserver.all.add(this)
    queueMicrotask(() => FakeResizeObserver.all.has(this) && this.tell())
  }

  disconnect() {
    FakeResizeObserver.all.delete(this)
  }
}

/** Formats texts, which jsdom has no worker for. */
export class FakeWorker {
  /** All that the page has started, the newest last. */
  static all: FakeWorker[] = []
  /** A test sets this to say itself when a worker is ready and what it answers. */
  static byHand = false
  onmessage: ((event: { data: unknown }) => void) | null = null
  onerror: (() => void) | null = null
  ended = false
  questions: Question[] = []
  readonly #format = newFormatter()

  constructor() {
    FakeWorker.all.push(this)
    if (!FakeWorker.byHand) queueMicrotask(() => this.says('ready'))
  }

  postMessage(question: Question) {
    this.questions.push(question)
    if (!FakeWorker.byHand) queueMicrotask(() => this.answers())
  }

  terminate() {
    this.ended = true
  }

  says(data: unknown) {
    act(() => this.onmessage?.({ data: structuredClone(data) }))
  }

  /** Formats the text that it was asked for last. */
  answers() {
    this.says(this.#format(this.questions.at(-1)!))
  }

  fails() {
    act(() => this.onerror?.())
  }
}

let pageHeight = 0

/** The page now has this height. The window shows 800 of it. */
export function pageGrows(height: number) {
  pageHeight = height
  act(() => {
    for (const observer of [...FakeResizeObserver.all]) observer.tell()
  })
}

/**
 * The page gets another height while it is drawn. If it is shorter, the browser
 * moves the window up, and tells so only with the next `scroll` event.
 */
export function pageIsDrawn(height: number) {
  pageHeight = height
  vi.stubGlobal('scrollY', Math.min(window.scrollY, height - 800))
}

/** Scrolls, as the operator or the page does. */
export function scrollTo({ top }: { top: number }) {
  vi.stubGlobal('scrollY', Math.max(0, Math.min(top, pageHeight - 800)))
  window.dispatchEvent(new Event('scroll'))
}

/** Whether the browser would ask before it closes or reloads the page. */
export function asksBeforeLeaving() {
  const leaving = new Event('beforeunload', { cancelable: true })
  window.dispatchEvent(leaving)
  return leaving.defaultPrevented
}

/** Whether `a` comes before `b` on the page, and for a screen reader. */
export function isBefore(a: Element, b: Element) {
  return Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING)
}

/** Opens the app at a path, as if the operator had typed the address. */
export function open(path: string) {
  window.history.replaceState(null, '', path)
  render(<App />)
  return userEvent.setup()
}

beforeEach(() => {
  requests = []
  routes = {
    'GET /api/me': () => [204],
    'GET /api/agents': () => [200, []],
    'GET /api/agents/importable': () => [200, []],
    'GET /api/agents/1/access': () => [200, access()],
    'GET /api/agents/1/home': () => [200, { bytes: 0 }],
    'GET /api/agents/1/ssh': () => [200, ssh()],
    'GET /api/system': () => [200, { commands: null, browser: true, documents: [] }],
  }
  FakeEventSource.all = []
  vi.stubGlobal('EventSource', FakeEventSource)
  FakeWorker.all = []
  FakeWorker.byHand = false
  vi.stubGlobal('Worker', FakeWorker)
  FakeResizeObserver.all.clear()
  vi.stubGlobal('ResizeObserver', FakeResizeObserver)
  pageHeight = 0
  vi.stubGlobal('innerHeight', 800)
  vi.stubGlobal('scrollY', 0)
  vi.stubGlobal('scrollTo', scrollTo)
  vi.spyOn(document.documentElement, 'scrollHeight', 'get').mockImplementation(() => pageHeight)
  vi.stubGlobal('fetch', async (path: string, { method = 'GET', body }: RequestInit = {}) => {
    const route = `${method} ${path}`
    const sent: unknown = typeof body === 'string' ? JSON.parse(body) : (body ?? undefined)
    requests.push({ route, body: sent })
    const handler = routes[route] ?? (() => [404, { code: 'not_found', message: 'Not found.' }])
    const [status, data] = await handler(sent as never)
    // Not a real `Response`, which takes so long to read that the page changes
    // after the test has stopped waiting for it. React warns about that.
    const text = data === undefined ? '' : JSON.stringify(data)
    return { ok: status < 400, status, text: async () => text }
  })
})

afterEach(() => {
  // First, because the page can only stop a timer of the clock that is set.
  vi.useRealTimers()
  // Then this, because a page that is still there would show the changes below.
  cleanup()
  forgetKept()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})
