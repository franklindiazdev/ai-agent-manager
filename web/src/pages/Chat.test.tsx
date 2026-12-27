import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { beforeEach, expect, test, vi } from 'vitest'
import type { Conversation, Message } from '../chat.ts'
import type { Step } from '../steps.ts'
import {
  LOGGED_OUT,
  agent,
  answer,
  asksBeforeLeaving,
  changes,
  hold,
  message,
  open,
  pageGrows,
  pageIsDrawn,
  received,
  reply,
  scrollTo,
  step,
  streamDrops,
  streamOpens,
  streamSends,
} from '../testing.tsx'

const LIST = 'GET /api/agents/1/conversations'
const CREATE = 'POST /api/agents/1/conversations'
const MESSAGES = 'GET /api/conversations/c1/messages'
const SEND = 'POST /api/conversations/c1/messages'
const STOP = 'POST /api/conversations/c1/stop'

const FAILURE = 'Invalid API key · Fix external API key'

function conversation(id: string, preview = 'Is the site up?', day = 24): Conversation {
  return { id, preview, title: null, created_at: `2026-12-${day}T12:00:00Z` }
}

function delta(offset: number, text: string, message_id = 'm2') {
  streamSends({ type: 'chat.delta', conversation_id: 'c1', message_id, offset, text })
}

function ended(message_id = 'm2') {
  streamSends({ type: 'chat.ended', conversation_id: 'c1', message_id })
}

function stepChanged(fields: Partial<Step>) {
  streamSends({ type: 'chat.step', conversation_id: 'c1', message_id: 'm2', step: step(fields) })
}

/** What the server has stored. A test changes it as the server would. */
let stored: Message[]

beforeEach(() => {
  stored = []
  answer('GET /api/agents', [200, [agent()]])
  answer(LIST, [200, [conversation('c1')]])
  answer(MESSAGES, () => [200, stored])
  answer(SEND, ({ text }: { text: string }) => {
    const ids = stored.length + 1
    stored = [...stored, message({ id: `m${ids}`, body: text }), reply({ id: `m${ids + 1}` })]
    return [202, { message_id: `m${ids + 1}` }]
  })
})

/** Opens the conversation, with its messages and the event stream. */
async function openChat() {
  const user = open('/agents/1/chat/c1')
  await screen.findByLabelText('Message')
  streamOpens()
  await waitFor(() => expect(received(MESSAGES).length).toBeGreaterThan(1))
  if (stored.length > 0) await screen.findByRole('list', { name: 'Messages' })
  return user
}

const field = () => screen.getByLabelText<HTMLTextAreaElement>('Message')
const path = () => window.location.pathname

// Live text

test('adds arriving text to the right message', async () => {
  stored = [message(), reply({ body: 'Yes.', state: 'done' }), message({ id: 'm3' }), reply({ id: 'm4' })]
  await openChat()
  delta(0, 'It is', 'm4')
  await screen.findByText('It is')
  delta(5, ' down.', 'm4')
  streamSends({
    type: 'chat.delta',
    conversation_id: 'c2',
    message_id: 'm9',
    offset: 0,
    text: 'Another conversation',
  })
  await screen.findByText('It is down.')
  screen.getByText('Yes.')
  expect(screen.queryByText('Another conversation')).toBeNull()
})

test('loads partial text on reload, then continues', async () => {
  stored = [message(), reply({ body: 'The site' })]
  await openChat()
  await screen.findByText('The site')
  const fetched = received(MESSAGES).length
  delta(4, 'site')
  delta(8, ' is up')
  await screen.findByText('The site is up')
  expect(received(MESSAGES)).toHaveLength(fetched)
})

test('shows what is stored at the end, even if it is not what arrived', async () => {
  stored = [message(), reply()]
  await openChat()
  delta(0, 'A preview')
  await screen.findByText('A preview')
  stored = [message(), reply({ body: 'The whole reply.', state: 'done' })]
  ended()
  await screen.findByText('The whole reply.')
  expect(screen.queryByText('A preview')).toBeNull()
  screen.getByRole('button', { name: 'Send' })
})

test('fetches once for a gap, however many parts follow', async () => {
  stored = [message(), reply()]
  await openChat()
  const release = hold(MESSAGES)
  const fetched = received(MESSAGES).length
  delta(10, 'k')
  delta(11, 'l')
  delta(12, 'm')
  await waitFor(() => expect(received(MESSAGES).length).toBe(fetched + 1))
  await release([200, [message(), reply({ body: 'abcdefghijk' })]])
  await screen.findByText('abcdefghijklm')
  expect(received(MESSAGES)).toHaveLength(fetched + 1)
})

test('shows a message that another tab has sent', async () => {
  await openChat()
  stored = [message(), reply({ body: 'It' })]
  delta(0, 'It')
  await screen.findByText('Is the site up?', { selector: 'li *' })
  screen.getByRole('button', { name: 'Stop' })
  delta(2, ' is up.')
  await screen.findByText('It is up.')
})

/**
 * A reply of three parts goes on while the page is loading. The first fetch
 * reads what is stored at one moment and lands at another one, and the event
 * stream opens at a third. Whatever the order, the page must end with the
 * stored reply, or with all the text so far if the reply has not ended.
 */
const PARTS = ['One', ' two', ' three']
const orders: { opens: number; reads: number; lands: number; end: boolean }[] = []
for (const end of [true, false]) {
  const moments = PARTS.length + (end ? 1 : 0)
  for (let reads = 0; reads <= moments; reads++) {
    for (let lands = reads; lands <= moments; lands++) {
      for (let opens = 0; opens <= moments; opens++) orders.push({ opens, reads, lands, end })
    }
  }
}

test.each(orders)(
  'has the whole text: stream opens at $opens, fetch reads at $reads and lands at $lands, end $end',
  async ({ opens, reads, lands, end }) => {
    stored = [message(), reply()]
    open('/agents/1/chat/c1')
    const first = hold(MESSAGES)
    await screen.findByLabelText('Message')
    let answered: Message[] = []
    let listens = false
    for (let moment = 0; ; moment++) {
      if (moment === reads) answered = stored
      if (moment === opens) {
        listens = true
        // Later fetches are answered at once.
        answer(MESSAGES, () => [200, stored])
        streamOpens()
      }
      if (moment === lands) await first([200, answered])
      const text = PARTS.slice(0, moment).join('')
      const part = PARTS[moment]
      if (part !== undefined) {
        stored = [message(), reply({ body: text + part })]
        if (listens) delta(text.length, part)
      } else if (end && moment === PARTS.length) {
        stored = [message(), reply({ body: 'As stored', state: 'done' })]
        if (listens) ended()
      } else break
    }
    await screen.findByText(end ? 'As stored' : 'One two three')
    screen.getByRole('button', { name: end ? 'Send' : 'Stop' })
  },
)

test('loses no part that arrives while a later fetch is running', async () => {
  stored = [message(), reply()]
  await openChat()
  delta(0, 'One')
  const release = hold(MESSAGES)
  // The window gets the focus, and React Query fetches again.
  act(() => void window.dispatchEvent(new Event('visibilitychange')))
  delta(3, ' two')
  await release([200, [message(), reply({ body: 'One' })]])
  delta(7, ' three')
  await screen.findByText('One two three')
})

test('is complete again after a break of the connection', async () => {
  stored = [message(), reply()]
  await openChat()
  delta(0, 'One')
  await screen.findByText('One')
  streamDrops()
  stored = [message(), reply({ body: 'One two' })]
  streamOpens()
  delta(7, ' three')
  await screen.findByText('One two three')
})

test('does not go on with a reply while there is no connection', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true })
  stored = [message(), reply({ body: 'It is' })]
  const user = await openChat()
  screen.getByText('Writing…')
  await user.type(field(), 'And the shop?')

  for (const route of ['GET /api/me', MESSAGES, SEND]) {
    answer(route, () => {
      throw new TypeError('Failed to fetch')
    })
  }
  streamDrops()
  await act(() => vi.advanceTimersByTimeAsync(6000))

  expect(screen.queryByText('Writing…')).toBeNull()
  expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull()
  screen.getByText('Waiting for the connection…')
  screen.getByText('It is')

  // It is tried, so that the page can say why it does not work.
  await user.type(field(), '{Enter}')
  await waitFor(() => expect(received(SEND)).toHaveLength(1))
  await act(async () => {})
  // Once, although the messages could not be fetched either.
  expect(screen.getByRole('alert').textContent).toContain('The server does not answer.')
  expect(field().value).toBe('And the shop?')

  // The app was restarted meanwhile.
  const error = 'The app was restarted while the agent was replying.'
  stored = [message(), reply({ body: 'It is', state: 'failed', error })]
  answer(MESSAGES, () => [200, stored])
  streamOpens()
  await screen.findByText(error)
  expect(screen.queryByText('Waiting for the connection…')).toBeNull()
  expect(field().value).toBe('And the shop?')
})

test('does not draw a slow page again for every part', async () => {
  stored = [message(), reply()]
  await openChat()
  delta(0, 'x')
  // React changes a text with this. It now takes as long as a very long text.
  const { set } = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeValue')!
  const drawn = vi.spyOn(Node.prototype, 'nodeValue', 'set').mockImplementation(function (
    this: Node,
    value,
  ) {
    const end = performance.now() + 30
    while (performance.now() < end);
    set!.call(this, value)
  })
  for (let i = 1; i < 20; i++) delta(i, 'x')
  expect(drawn).toHaveBeenCalledOnce()
  await screen.findByText('x'.repeat(20))
  expect(drawn).toHaveBeenCalledTimes(2)
})

// How a reply ends

test("shows Claude's error with a Retry that sends the same text", async () => {
  stored = [message({ body: '/status  please\n' }), reply()]
  const user = await openChat()
  stored = [stored[0]!, reply({ body: 'Let me', state: 'failed', error: FAILURE })]
  ended()
  await screen.findByText(FAILURE)
  screen.getByText('Let me')
  await user.type(field(), 'something else')

  await user.click(screen.getByRole('button', { name: 'Retry' }))

  await screen.findByRole('button', { name: 'Stop' })
  expect(received(SEND)).toEqual([{ text: '/status  please\n' }])
  expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
  // The button that had the focus is gone.
  expect(document.activeElement?.textContent).toBe('webmaster is writing a reply.')
  // It belongs to another message.
  expect(field().value).toBe('something else')
})

test('never leaves a failed reply looking busy', async () => {
  stored = [message(), reply()]
  await openChat()
  screen.getByText('Working…')
  screen.getByRole('button', { name: 'Stop' })
  stored = [message(), reply({ state: 'failed', error: FAILURE })]
  ended()
  await screen.findByText(FAILURE)
  expect(screen.queryByText('Working…')).toBeNull()
  expect(screen.queryByRole('button', { name: /Stop/ })).toBeNull()
  screen.getByRole('button', { name: 'Send' })
})

test('says so if the end of a reply cannot be fetched, and tries again', async () => {
  stored = [message(), reply({ body: 'Half' })]
  const user = await openChat()
  answer(MESSAGES, [500, { code: 'internal', message: 'Something went wrong.' }])
  ended()
  await screen.findByText('Something went wrong.')
  screen.getByText('Half')
  answer(MESSAGES, [200, [message(), reply({ body: 'Whole', state: 'done' })]])
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  await screen.findByText('Whole')
  expect(screen.queryByText('Something went wrong.')).toBeNull()
})

test('says that it is stopping until the reply has ended, also after a look elsewhere', async () => {
  stored = [message(), reply({ body: 'Half' })]
  const user = await openChat()
  answer(STOP, [204])
  await user.click(screen.getByRole('button', { name: 'Stop' }))
  await screen.findByRole('button', { name: 'Stopping…' })
  await waitFor(() => expect(received(STOP)).toHaveLength(1))

  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await user.click(screen.getByRole('link', { name: 'Chat' }))
  await user.click(await screen.findByRole('button', { name: 'Stopping…' }))
  expect(received(STOP)).toHaveLength(1)

  stored = [message(), reply({ body: 'Half', state: 'stopped' })]
  ended()
  await screen.findByText('This reply was stopped.')
  screen.getByRole('button', { name: 'Send' })

  // The next reply can be stopped too.
  await user.type(field(), 'Go on{Enter}')
  await screen.findByRole('button', { name: 'Stop' })
})

test('offers Stop again if stopping failed', async () => {
  stored = [message(), reply()]
  const user = await openChat()
  answer(STOP, [500, { code: 'internal', message: 'Something went wrong.' }])
  await user.click(screen.getByRole('button', { name: 'Stop' }))
  await screen.findByText('Something went wrong.')
  screen.getByRole('button', { name: 'Stop' })
})

test('tells a screen reader when a reply is complete, not every part', async () => {
  stored = [message(), reply({ id: 'm0', body: 'Old', state: 'done' }), message({ id: 'm3' }), reply({ id: 'm4' })]
  await openChat()
  const status = () => screen.getAllByRole('status').map((region) => region.textContent).join('')
  expect(status()).toBe('webmaster is writing a reply.')
  delta(0, 'It is up.', 'm4')
  await screen.findByText('It is up.')
  expect(status()).toBe('webmaster is writing a reply.')
  expect(screen.getByText('It is up.').closest('[aria-live], [role=log], [role=status]')).toBeNull()
  stored = [...stored.slice(0, 3), reply({ id: 'm4', body: 'It is up.', state: 'done' })]
  ended('m4')
  await waitFor(() => expect(status()).toBe('webmaster has replied.'))
})

test('says nothing about a reply that was complete before', async () => {
  stored = [message(), reply({ body: 'Yes.', state: 'done' })]
  await openChat()
  await screen.findByText('Yes.')
  expect(screen.getAllByRole('status').map((region) => region.textContent).join('')).toBe('')
})

// Sending

test('sends with Enter, and shows the message and the reply', async () => {
  const user = await openChat()
  await user.type(field(), 'Is it up?{Enter}')
  await screen.findByText('Is it up?', { selector: 'li *' })
  screen.getByText('Working…')
  expect(received(SEND)).toEqual([{ text: 'Is it up?' }])
  expect(field().value).toBe('')
  expect(document.activeElement).toBe(field())
})

test('keeps the unsent text when sending fails', async () => {
  const user = await openChat()
  answer(SEND, [429, { code: 'too_many_replies', message: '4 replies are being written.' }])
  await user.type(field(), 'Is it up?{Enter}')
  await screen.findByText('4 replies are being written.')
  expect(field().value).toBe('Is it up?')

  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await user.click(screen.getByRole('link', { name: 'Chat' }))
  await waitFor(() => expect(field().value).toBe('Is it up?'))
})

test('keeps the unsent text through a new login', async () => {
  const user = await openChat()
  answer(SEND, LOGGED_OUT)
  await user.type(field(), 'Is it up?{Enter}')
  answer('POST /api/login', [204])
  await user.type(await screen.findByLabelText('Password'), 'secret{Enter}')
  await waitFor(() => expect(field().value).toBe('Is it up?'))
  expect(path()).toBe('/agents/1/chat/c1')
})

test('keeps what was typed while a message was sent', async () => {
  const user = await openChat()
  const release = hold(SEND)
  await user.type(field(), 'One{Enter}')
  expect(field().value).toBe('One')
  // A second Enter does not send it twice.
  await user.type(field(), '{Enter} and two')
  await release([202, { message_id: 'm2' }])
  await waitFor(() => expect(field().value).toBe('and two'))
  expect(received(SEND)).toEqual([{ text: 'One' }])
})

test('does not cut a new text that begins like the one that was sent', async () => {
  const user = await openChat()
  const release = hold(SEND)
  await user.type(field(), 'ok{Enter}')
  await user.clear(field())
  await user.type(field(), 'okay, one more thing')
  await release([202, { message_id: 'm2' }])
  expect(received(SEND)).toEqual([{ text: 'ok' }])
  expect(field().value).toBe('okay, one more thing')
})

test('shows a reply that was started elsewhere when the server says busy', async () => {
  const user = await openChat()
  answer(SEND, () => {
    stored = [message(), reply()]
    return [409, { code: 'busy', message: 'Wait for the reply in this conversation.' }]
  })
  await user.type(field(), 'Hello{Enter}')
  await screen.findByRole('button', { name: 'Stop' })
  screen.getByText('Is the site up?', { selector: 'li *' })
  screen.getByText('Wait for the reply in this conversation.')
  expect(field().value).toBe('Hello')
})

test('says that a message is too long before it is sent', async () => {
  const user = await openChat()
  fireEvent.change(field(), { target: { value: 'x'.repeat(20_001) } })
  screen.getByText(/20,001 characters/)
  await user.click(screen.getByRole('button', { name: 'Send' }))
  expect(changes()).toEqual([])
})

// Conversations

test('opens the latest conversation', async () => {
  stored = [message({ body: 'The newest' })]
  answer(LIST, [200, [conversation('c1'), conversation('c0')]])
  open('/agents/1/chat')
  await screen.findByText('The newest')
  expect(path()).toBe('/agents/1/chat/c1')
})

test('opens a conversation that is newer than the list it had', async () => {
  answer(LIST, [200, [conversation('c0')]])
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  stored = [message({ body: 'The newest' })]
  const user = open('/agents/1/chat')
  await screen.findByText('An older one')
  answer(LIST, [200, [conversation('c1'), conversation('c0')]])
  await user.click(screen.getByRole('link', { name: 'Chat' }))
  await screen.findByText('The newest')
})

test('lists the earlier conversations, each with its own address', async () => {
  answer(LIST, [200, [conversation('c1', 'Newer', 25), conversation('c0', 'Older', 23)]])
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  const user = await openChat()
  await user.click(screen.getByRole('link', { name: 'All conversations' }))
  const links = await screen.findAllByRole('link', { name: /Newer|Older/ })
  expect(links.map((link) => link.textContent)).toEqual([
    expect.stringMatching(/25 Dec 2026.*Newer/),
    expect.stringMatching(/23 Dec 2026.*Older/),
  ])
  await user.click(links[1]!)
  await screen.findByText('An older one')
  expect(path()).toBe('/agents/1/chat/c0')
})

test('says why the conversations cannot be loaded, and tries again', async () => {
  answer(LIST, [500, { code: 'internal', message: 'Something went wrong.' }])
  const user = open('/agents/1/chat')
  await screen.findByText('Something went wrong.')
  stored = [message()]
  answer(LIST, [200, [conversation('c1')]])
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  await screen.findByText('Is the site up?')
})

test('takes back that the server does not answer when it answers again', async () => {
  const user = await openChat()
  answer(SEND, () => {
    throw new TypeError('Failed to fetch')
  })
  await user.type(field(), 'Is it up?{Enter}')
  await screen.findByText(/The server does not answer/)
  streamDrops()
  screen.getByText(/The server does not answer/)

  streamOpens()
  streamSends({ type: 'web.version', id: 'any' })

  expect(screen.queryByText(/The server does not answer/)).toBeNull()
  expect(field().value).toBe('Is it up?')
})

test('keeps any other reason after a break of the connection', async () => {
  const user = await openChat()
  answer(SEND, [429, { code: 'too_many_replies', message: '4 replies are being written.' }])
  await user.type(field(), 'Is it up?{Enter}')
  await screen.findByText('4 replies are being written.')
  streamDrops()
  streamOpens()
  streamSends({ type: 'web.version', id: 'any' })
  screen.getByText('4 replies are being written.')
})

test('creates a conversation only with its first message', async () => {
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  answer(LIST, [200, [conversation('c0')]])
  answer(CREATE, [201, conversation('c1', '')])
  const user = open('/agents/1/chat')
  await screen.findByText('An older one')
  await user.click(screen.getByRole('link', { name: 'New conversation' }))
  await waitFor(() => expect(screen.queryByText('An older one')).toBeNull())
  expect(changes()).toEqual([])

  await user.type(field(), 'Hello{Enter}')

  await screen.findByText('Hello', { selector: 'li *' })
  expect(changes().map(({ route }) => route)).toEqual([CREATE, SEND])
  expect(path()).toBe('/agents/1/chat/c1')
  expect(field().value).toBe('')
  expect(document.activeElement).toBe(field())
})

test('uses the conversation that was created if sending its first message failed', async () => {
  answer(LIST, [200, []])
  answer(CREATE, [201, conversation('c1', '')])
  const user = open('/agents/1/chat')
  await user.type(await screen.findByLabelText('Message'), 'Hello')
  const accept = [202, { message_id: 'm2' }] as [number, unknown]
  answer(SEND, [500, { code: 'internal', message: 'Something went wrong.' }])
  await user.keyboard('{Enter}')
  await screen.findByText('Something went wrong.')
  expect(field().value).toBe('Hello')

  answer(SEND, () => {
    stored = [message({ body: 'Hello' }), reply()]
    return accept
  })
  await user.type(field(), '{Enter}')
  await screen.findByText('Hello', { selector: 'li *' })
  expect(changes().map(({ route }) => route)).toEqual([CREATE, SEND, SEND])
  expect(screen.queryByText('Something went wrong.')).toBeNull()
})

test('keeps the text and stays when a conversation cannot be created', async () => {
  answer(LIST, [200, []])
  answer(CREATE, [500, { code: 'internal', message: 'Something went wrong.' }])
  const user = open('/agents/1/chat')
  await user.type(await screen.findByLabelText('Message'), 'Hello{Enter}')
  await screen.findByText('Something went wrong.')
  expect(field().value).toBe('Hello')
})

test('stays where the operator went while a conversation was created', async () => {
  answer(LIST, [200, []])
  const release = hold(CREATE)
  const user = open('/agents/1/chat')
  await user.type(await screen.findByLabelText('Message'), 'Hello{Enter}')
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await release([201, conversation('c1', '')])
  await waitFor(() => expect(received(SEND)).toEqual([{ text: 'Hello' }]))
  expect(path()).toBe('/agents/1/settings')

  answer(LIST, [200, [conversation('c1', 'Hello')]])
  await user.click(screen.getByRole('link', { name: 'Chat' }))
  await screen.findByText('Hello', { selector: 'li *' })
  expect(field().value).toBe('')
})

test('does not show the failure of one conversation in another', async () => {
  answer(LIST, [200, [conversation('c1', 'This one'), conversation('c0', 'The other')]])
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  const user = await openChat()
  answer(SEND, [429, { code: 'too_many_replies', message: '4 replies are being written.' }])
  await user.type(field(), 'Hello{Enter}')
  await screen.findByText('4 replies are being written.')
  act(() => void window.history.pushState(null, '', '/agents/1/chat/c0'))
  act(() => void window.dispatchEvent(new PopStateEvent('popstate')))
  await screen.findByText('An older one')
  expect(screen.queryByText('4 replies are being written.')).toBeNull()
})

test('an archived agent can be read, but not written to', async () => {
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  stored = [message(), reply({ state: 'failed', error: FAILURE })]
  open('/agents/1/chat')
  await screen.findByText(FAILURE)
  screen.getByText('Is the site up?', { selector: 'li *' })
  expect(screen.queryByLabelText('Message')).toBeNull()
  for (const name of ['Send', 'Retry']) expect(screen.queryByRole('button', { name })).toBeNull()
  expect(screen.queryByRole('link', { name: 'New conversation' })).toBeNull()
  screen.getByRole('link', { name: 'All conversations' })
  const settings = screen.getAllByRole('link', { name: 'Settings' })
  expect(settings).toHaveLength(2)
})

// Titles

const TITLE = 'PUT /api/conversations/c1/title'
const DELETE = 'DELETE /api/conversations/c1'
const NOT_THERE: [number, unknown] = [
  404,
  { code: 'not_found', message: 'There is no such conversation.' },
]
const WENT_WRONG: [number, unknown] = [
  500,
  { code: 'internal', message: 'Something went wrong.' },
]
const QUESTION =
  'Delete this conversation, with its commands and their results? This cannot be undone. The ' +
  'agent keeps its notes and its files.'
const EMPTY_TITLE = 'An empty title brings back the start of the first message.'

/** What the server lists. Requests change it as the server would. */
let listed: Conversation[]

/** The server has these conversations, and renames and deletes them. */
function serve(...conversations: Conversation[]) {
  listed = conversations
  answer(LIST, () => [200, listed])
  for (const { id } of conversations) {
    answer(`PUT /api/conversations/${id}/title`, ({ title }: { title: string }) => {
      const words = title.trim().split(/\s+/).join(' ')
      listed = listed.map((one) => (one.id === id ? { ...one, title: words || null } : one))
      return [200, listed.find((one) => one.id === id)]
    })
    answer(`DELETE /api/conversations/${id}`, () => {
      if (!listed.some((one) => one.id === id)) return NOT_THERE
      listed = listed.filter((one) => one.id !== id)
      answer(`GET /api/conversations/${id}/messages`, NOT_THERE)
      return [204]
    })
  }
}

/** Another tab has renamed or deleted a conversation of the agent. */
function changed(agent_id = '1') {
  streamSends({ type: 'conversation.changed', agent_id })
}

const button = (name: string, at = 0) => screen.getAllByRole('button', { name })[at]!
const items = () => {
  const list = screen.getByRole('list', { name: 'Conversations' })
  return within(list).queryAllByRole('listitem')
}
const title = () => screen.getByLabelText<HTMLInputElement>('Title')
const heading = (name: string) => screen.findByRole('heading', { level: 2, name })

/** Opens the page with all conversations, and the event stream. */
async function openList() {
  const user = open('/agents/1/chat/all')
  await screen.findAllByText(/2026/)
  streamOpens()
  await waitFor(() => expect(received(LIST).length).toBeGreaterThan(1))
  return user
}

test('shows the title, or the start of the first message, or that there is none', async () => {
  const named = { ...conversation('c1', 'Is the site up?'), title: 'The site' }
  serve(named, conversation('c2', 'And the shop?'), conversation('c3', ''))
  await openList()
  expect(items().map((item) => item.querySelector('a')?.textContent)).toEqual([
    expect.stringMatching(/2026.*The site$/),
    expect.stringMatching(/2026.*And the shop\?$/),
    expect.stringMatching(/2026.*No messages yet$/),
  ])
})

test('shows the title above the messages too, as soon as there is something', async () => {
  serve({ ...conversation('c1'), title: 'The site' })
  stored = [message()]
  await openChat()
  await heading('The site')

  // Renamed in another tab.
  listed = [conversation('c1', 'Is the site up?')]
  changed()
  await heading('Is the site up?')
  const fetched = received(LIST).length
  changed('2')
  expect(received(LIST)).toHaveLength(fetched)
})

test('the first message becomes the name of a new conversation, in every tab', async () => {
  serve(conversation('c1', ''))
  const user = await openChat()
  await heading('No messages yet')
  listed = [conversation('c1', 'Is it up?')]
  await user.type(field(), 'Is it up?{Enter}')
  await heading('Is it up?')

  // Another tab has sent it to the same conversation.
  listed = [conversation('c1', '')]
  changed()
  await heading('No messages yet')
  listed = [conversation('c1', 'Is it up?')]
  ended()
  await heading('Is it up?')
})

test.each([
  ['the list', openList],
  ['the conversation', openChat],
])('renames a conversation with the keyboard only, at %s', async (_, openIt) => {
  serve(conversation('c1'))
  stored = [message()]
  const user = await openIt()
  await screen.findByRole('button', { name: 'Rename' })
  act(() => button('Rename').focus())
  // A key that is held down must not save it at once.
  await user.keyboard('{Enter>20/}')
  expect(title().value).toBe('Is the site up?')
  expect(document.activeElement).toBe(title())
  expect(title().selectionEnd).toBe(title().value.length)
  screen.getByText(EMPTY_TITLE)
  expect(asksBeforeLeaving()).toBe(false)

  await user.keyboard('The  shop ')
  expect(asksBeforeLeaving()).toBe(true)
  await user.keyboard('{Enter>20/}')

  await waitFor(() => expect(document.activeElement).toBe(button('Rename')))
  expect(received(TITLE)).toEqual([{ title: 'The  shop ' }])
  screen.getByText('The shop')
  expect(screen.queryByLabelText('Title')).toBeNull()
  expect(asksBeforeLeaving()).toBe(false)

  // It begins with the title now. Without one, the start of the message is back.
  await user.keyboard('{Enter}')
  expect(title().value).toBe('The shop')
  await user.clear(title())
  await user.keyboard('{Enter}')
  await waitFor(() => expect(document.activeElement).toBe(button('Rename')))
  expect(received(TITLE)[1]).toEqual({ title: '' })
  expect(screen.queryByText('The shop')).toBeNull()
})

test('Escape and Cancel leave the title as it is', async () => {
  serve({ ...conversation('c1'), title: 'The site' })
  const user = await openList()
  for (const leave of [
    () => user.keyboard('{Escape}'),
    () => user.click(button('Cancel')),
  ]) {
    await user.click(button('Rename'))
    await user.keyboard('Another')
    await leave()
    expect(screen.queryByLabelText('Title')).toBeNull()
    expect(document.activeElement).toBe(button('Rename'))
    expect(asksBeforeLeaving()).toBe(false)
  }
  await user.click(button('Rename'))
  expect(title().value).toBe('The site')
  expect(changes()).toEqual([])
})

test('the Enter and Escape that end a composition do not end renaming', async () => {
  serve(conversation('c1'))
  const user = await openList()
  await user.click(button('Rename'))
  fireEvent.keyDown(title(), { key: 'Escape', isComposing: true })
  title()
})

test('keeps a title that could not be saved, also after a look elsewhere', async () => {
  serve(conversation('c1'))
  stored = [message()]
  const user = await openChat()
  answer(TITLE, WENT_WRONG)
  await user.click(await screen.findByRole('button', { name: 'Rename' }))
  await user.keyboard('The shop{Enter}')
  await screen.findByText('Something went wrong.')
  expect(title().value).toBe('The shop')

  await user.click(screen.getByRole('link', { name: 'All conversations' }))
  await waitFor(() => expect(title().value).toBe('The shop'))
  serve(...listed)
  await user.type(title(), '{Enter}')
  await screen.findByText('The shop')
})

test('says that a title is too long, and counts as the server does', async () => {
  serve(conversation('c1'))
  const user = await openList()
  await user.click(button('Rename'))
  // Two units each in JavaScript, and spaces that the server does not keep.
  fireEvent.change(title(), { target: { value: `  ${'🛒'.repeat(50)}   ${'é'.repeat(49)} ` } })
  expect(screen.queryByText(/too long/)).toBeNull()
  fireEvent.change(title(), { target: { value: 'é'.repeat(101) } })
  screen.getByText('This title is too long: 101 characters. The limit is 100.')
  await user.type(title(), '{Enter}')
  await user.click(button('Save'))
  expect(changes()).toEqual([])
})

// Deleting

test('deletes conversations from the list with the keyboard only', async () => {
  serve(conversation('c2', 'Newer'), conversation('c1'), conversation('c0', 'Older'))
  const user = await openList()
  act(() => button('Delete', 1).focus())
  await user.keyboard('{Enter>20/}')
  screen.getByText(QUESTION)
  expect(document.activeElement?.textContent).toBe(QUESTION)
  expect(changes()).toEqual([])
  // Cancel is there too, and gives the focus back.
  await user.keyboard('{Tab}{Tab}{Enter}')
  expect(document.activeElement).toBe(button('Delete', 1))
  await user.keyboard('{Enter}{Tab}{Enter>20/}')

  await waitFor(() => expect(items()).toHaveLength(2))
  expect(received(DELETE)).toHaveLength(1)
  expect(document.activeElement).toBe(items()[1])
  expect(path()).toBe('/agents/1/chat/all')

  // The last one of the list, and then the only one. Link, Rename, Delete.
  await user.keyboard('{Tab}{Tab}{Tab}{Enter}{Tab}{Enter}')
  await waitFor(() => expect(items()).toHaveLength(1))
  expect(document.activeElement).toBe(items()[0])
  await user.keyboard('{Tab}{Tab}{Tab}{Enter}{Tab}{Enter}')
  await screen.findByText('There are no conversations with this agent yet.')
  expect(document.activeElement).toBe(await heading('Conversations'))
})

test('several deletions at the same time do not get in the way of each other', async () => {
  serve(conversation('c2', 'Newer'), conversation('c1'), conversation('c0', 'Older'))
  const user = await openList()
  const first = hold('DELETE /api/conversations/c2')
  const second = hold(DELETE)
  for (const at of [0, 1]) {
    await user.click(button('Delete', at))
    await user.click(button('Delete', at))
  }
  listed = listed.slice(1)
  await first([204])
  await waitFor(() => expect(items()).toHaveLength(2))
  screen.getByText(QUESTION)
  // Another tab was faster.
  listed = listed.slice(1)
  await second(NOT_THERE)
  await waitFor(() => expect(items()).toHaveLength(1))
  screen.getByText('Older')
  expect(screen.queryByRole('alert')).toBeNull()
})

test('the second click of a double click does nothing at the controls of a conversation', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  stored = [message({ body: 'Hello' }), reply({ body: 'See https://shop.example/', state: 'done' })]
  const again = async (name: string) => {
    const before = screen.getAllByRole('button').map((one) => one.textContent)
    fireEvent.click(button(name), { detail: 2 })
    await act(async () => {})
    expect(screen.getAllByRole('button').map((one) => one.textContent), name).toEqual(before)
    expect(changes(), name).toEqual([])
  }
  const all = async (user: UserEvent) => {
    await again('Rename')
    await again('Delete')
    await user.click(button('Rename'))
    await again('Save')
    await again('Cancel')
    await user.click(button('Cancel'))
    await user.click(button('Delete'))
    await again('Delete')
    await again('Cancel')
    await user.click(button('Cancel'))
  }
  const user = await openList()
  await all(user)
  // What moves up can be the next conversation.
  const link = screen.getByRole('link', { name: /Older/ })
  expect(fireEvent.click(link, { detail: 2 })).toBe(false)
  expect(path()).toBe('/agents/1/chat/all')

  await user.click(screen.getByRole('link', { name: /site up/ }))
  await screen.findByText('Hello')
  await all(user)
  const inText = await screen.findByRole('link', { name: 'https://shop.example/' })
  expect(fireEvent.click(inText, { detail: 2 })).toBe(false)
})

test('goes to the list after deleting the open conversation, and drops its text', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  stored = [message({ body: 'Secret' })]
  const user = await openChat()
  await user.type(field(), 'Typed for this one')
  act(() => button('Delete').focus())
  const release = hold(DELETE)
  await user.keyboard('{Enter}{Tab}{Enter>20/}')
  screen.getByText(QUESTION)

  // The event can be faster than the answer.
  listed = listed.slice(1)
  answer(MESSAGES, NOT_THERE)
  changed()
  await act(async () => {})
  expect(screen.queryByText(/no longer there|no such conversation/)).toBeNull()
  await release([204])

  await waitFor(() => expect(path()).toBe('/agents/1/chat/all'))
  expect(received(DELETE)).toHaveLength(1)
  expect(items()).toHaveLength(1)
  expect(document.activeElement).toBe(await heading('Conversations'))
  expect(asksBeforeLeaving()).toBe(false)
  await user.click(screen.getByRole('link', { name: 'Chat' }))
  await waitFor(() => expect(path()).toBe('/agents/1/chat/c0'))
  await screen.findByText('An older one')
  expect(field().value).toBe('')
})

test('deleting drops only what was typed for that conversation', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  const user = await openChat()
  await user.type(field(), 'Typed for this one')
  await user.click(screen.getByRole('link', { name: 'All conversations' }))
  await screen.findByText('Older')
  await user.click(button('Delete', 1))
  await user.click(button('Delete', 1))
  await waitFor(() => expect(items()).toHaveLength(1))
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(button('Delete'))
  await user.click(button('Delete'))
  await screen.findByText('There are no conversations with this agent yet.')
  expect(asksBeforeLeaving()).toBe(false)
})

test('drops the first message that was refused with the conversation that it began', async () => {
  serve()
  answer(CREATE, () => {
    serve(conversation('c1', ''))
    return [201, listed[0]]
  })
  answer(SEND, [429, { code: 'too_many_replies', message: '4 replies are being written.' }])
  const user = open('/agents/1/chat')
  await user.type(await screen.findByLabelText('Message'), 'Hello{Enter}')
  await screen.findByText('4 replies are being written.')
  await user.click(await screen.findByRole('button', { name: 'Delete' }))
  await user.click(button('Delete'))
  await screen.findByText('There are no conversations with this agent yet.')
  expect(asksBeforeLeaving()).toBe(false)
})

test('says why a conversation could not be deleted, and stays there', async () => {
  serve(conversation('c1'))
  stored = [message({ body: 'Hello' }), reply({ body: 'It is' })]
  const user = await openChat()
  const busy = 'Wait for the reply in this conversation, or stop it.'
  answer(DELETE, [409, { code: 'busy', message: busy }])
  await user.click(await screen.findByRole('button', { name: 'Delete' }))
  await user.click(button('Delete'))
  await screen.findByText(busy)
  screen.getByText('It is')
  serve(...listed)
  await user.click(button('Delete'))
  await waitFor(() => expect(path()).toBe('/agents/1/chat/all'))
})

test('says that the open conversation was deleted elsewhere, and keeps the text', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  stored = [message({ body: 'Hello' })]
  const user = await openChat()
  await user.type(field(), 'Still typing')

  listed = listed.slice(1)
  answer(MESSAGES, NOT_THERE)
  changed()

  const notice = await screen.findByText('This conversation is no longer there.')
  expect(document.activeElement).toBe(notice)
  expect(screen.queryByText('Hello')).toBeNull()
  expect(screen.queryByLabelText('Message')).toBeNull()
  for (const name of ['Rename', 'Delete', 'Try again']) {
    expect(screen.queryByRole('button', { name })).toBeNull()
  }
  screen.getByText(/What you typed/)
  expect(asksBeforeLeaving()).toBe(true)
  await user.keyboard('{Tab}{Enter}')
  expect(path()).toBe('/agents/1/chat/all')
  await user.click(await screen.findByRole('link', { name: /Older/ }))
  await waitFor(() => expect(field().value).toBe('Still typing'))
})

test('the way back to a deleted conversation says so, without its messages', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  answer('GET /api/conversations/c0/messages', [200, [message({ body: 'An older one' })]])
  stored = [message({ body: 'Secret' })]
  const user = await openChat()
  await user.click(screen.getByRole('link', { name: 'All conversations' }))
  await user.click(await screen.findByRole('link', { name: /Is the site up/ }))
  await screen.findByText('Secret')
  await user.click(button('Delete'))
  await user.click(button('Delete'))
  await waitFor(() => expect(path()).toBe('/agents/1/chat/all'))
  const release = hold(MESSAGES)
  act(() => window.history.go(-2))
  await screen.findByText('Loading the conversation…')
  expect(screen.queryByText('Secret')).toBeNull()
  await release(NOT_THERE)
  await screen.findByText('This conversation is no longer there.')
  expect(screen.queryByText(/What you typed/)).toBeNull()
})

test('says so too if the operator had left before it was deleted', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  stored = [message({ body: 'Secret' })]
  const user = await openChat()
  await user.click(await screen.findByRole('button', { name: 'Delete' }))
  const release = hold(DELETE)
  await user.click(button('Delete'))
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  serve(conversation('c0', 'Older'))
  answer(MESSAGES, NOT_THERE)
  await release([204])
  expect(path()).toBe('/agents/1/notes')

  act(() => window.history.back())

  await screen.findByText('This conversation is no longer there.')
  expect(screen.queryByLabelText('Message')).toBeNull()
  expect(screen.queryByText('There is no such conversation.')).toBeNull()
})

test('drops an unsaved title when its conversation is deleted elsewhere', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  const user = await openList()
  await user.click(button('Rename'))
  await user.keyboard('The site')
  await user.click(button('Rename'))
  await user.keyboard('The shop')
  expect(asksBeforeLeaving()).toBe(true)

  listed = listed.slice(1)
  changed()
  await waitFor(() => expect(items()).toHaveLength(1))
  expect(title().value).toBe('The shop')
  expect(asksBeforeLeaving()).toBe(true)

  // This one while the operator is somewhere else.
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  listed = []
  await user.click(screen.getByRole('link', { name: 'Chat' }))
  await screen.findByText('There are no messages here yet.')
  expect(asksBeforeLeaving()).toBe(false)
})

test('keeps an unsaved title while the operator looks at another agent', async () => {
  answer('GET /api/agents', [200, [agent(), agent({ id: '2', name: 'translator' })]])
  answer('GET /api/agents/2/conversations', [200, [conversation('c2', 'Bonjour')]])
  serve(conversation('c1'))
  const user = await openList()
  await user.click(button('Rename'))
  await user.type(title(), 'The site')
  await user.click(screen.getByRole('link', { name: /translator/ }))
  await user.click(await screen.findByRole('link', { name: 'All conversations' }))
  await screen.findByText('Bonjour')
  expect(asksBeforeLeaving()).toBe(true)
})

test('does not lose the focus when a conversation is deleted elsewhere', async () => {
  serve(conversation('c1'), conversation('c0', 'Older'))
  const user = await openList()
  await user.click(button('Rename'))
  listed = listed.slice(1)
  changed()
  await waitFor(() => expect(items()).toHaveLength(1))
  expect(document.activeElement).toBe(items()[0])
})

test('the conversations of an archived agent are not renamed or deleted', async () => {
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  serve({ ...conversation('c1'), title: 'The site' })
  stored = [message()]
  const user = open('/agents/1/chat')
  await heading('The site')
  const none = () => {
    for (const name of ['Rename', 'Delete']) {
      expect(screen.queryByRole('button', { name })).toBeNull()
    }
    expect(screen.getAllByRole('link', { name: 'Settings' })).toHaveLength(2)
  }
  none()
  await user.click(screen.getByRole('link', { name: 'All conversations' }))
  await screen.findByText(/2026/)
  none()
})

// Steps

const RUNNING = { state: 'running', exit_code: null, duration_ms: null } as const

test('shows a step from its beginning to its end without fetching the messages', async () => {
  stored = [message(), reply({ body: 'I will ch' })]
  await openChat()
  const fetched = received(MESSAGES).length
  stepChanged({ place: 9, ...RUNNING })
  const line = await screen.findByRole('button', { name: /compare\.py/ })
  delta(9, 'eck.')
  stepChanged({ place: 13, ...RUNNING })
  await screen.findByText('I will check.')
  stepChanged({ place: 13, state: 'failed', exit_code: 1 })
  await waitFor(() => expect(line.textContent).toContain('failed (1)'))
  delta(13, '\n\nIt failed.')
  await screen.findByText('It failed.')
  expect(received(MESSAGES)).toHaveLength(fetched)
  expect(line.isConnected).toBe(true)
})

test('says that a folder was left out as soon as the command runs', async () => {
  stored = [message(), reply()]
  await openChat()
  const fetched = received(MESSAGES).length
  stepChanged({ state: 'waiting', exit_code: null, started_at: null, duration_ms: null })
  await screen.findByRole('button', { name: /waiting/ })
  const left_out = { folders_left_out: ['"~/Prices" does not exist.'] }
  stepChanged({ ...RUNNING, ...left_out })
  await screen.findByText('Folder left out: "~/Prices" does not exist.')
  stepChanged(left_out)
  await screen.findByRole('button', { name: /OK/ })
  screen.getByText('Folder left out: "~/Prices" does not exist.')
  expect(received(MESSAGES)).toHaveLength(fetched)
})

test('shows a step that began before the messages were there', async () => {
  const release = hold(MESSAGES)
  open('/agents/1/chat/c1')
  await screen.findByLabelText('Message')
  streamOpens()
  stepChanged({ place: 5, ...RUNNING })
  await release([200, [message(), reply({ body: 'First' })]])
  await screen.findByRole('button', { name: /compare\.py/ })
  screen.getByText('First')
})

test('fetches the messages for a step of a message that it does not know', async () => {
  await openChat()
  const fetched = received(MESSAGES).length
  stored = [message(), reply({ steps: [step(RUNNING)] })]
  stepChanged(RUNNING)
  await screen.findByRole('button', { name: /compare\.py/ })
  stepChanged({})
  await screen.findByRole('button', { name: /OK/ })
  expect(received(MESSAGES)).toHaveLength(fetched + 1)
})

test('shows the steps that are stored at the end', async () => {
  stored = [message(), reply()]
  await openChat()
  stepChanged(RUNNING)
  await screen.findByRole('button', { name: /compare\.py/ })
  const stopped = step({ state: 'stopped', exit_code: null })
  stored = [message(), reply({ state: 'stopped', steps: [stopped] })]
  ended()
  await screen.findByRole('button', { name: /stopped/ })
})

test('shows the messages of a server that knows no steps', async () => {
  const { steps: _, ...old } = reply({ body: 'It is up.', state: 'done' })
  answer(MESSAGES, [200, [old]])
  open('/agents/1/chat/c1')
  await screen.findByText('It is up.')
})

// Reading

test('stays at the end of the page while steps appear, unless the operator reads above', async () => {
  stored = [message(), reply()]
  await openChat()
  pageGrows(2000)
  pageIsDrawn(2044)
  stepChanged(RUNNING)
  await screen.findByRole('button', { name: /compare\.py/ })
  expect(window.scrollY).toBe(1244)

  act(() => scrollTo({ top: 500 }))
  pageIsDrawn(2088)
  stepChanged({ id: 's2', title: 'make all', ...RUNNING })
  await screen.findByRole('button', { name: /make all/ })
  expect(window.scrollY).toBe(500)
})

test('leaves a step where it is when it is opened at the end of the page', async () => {
  const detail = { ...step(), input: 'make', output: 'Built.', visits: [], ssh: [] }
  answer('GET /api/steps/s1', [200, detail])
  stored = [message(), reply({ steps: [step()] })]
  const user = await openChat()
  pageGrows(2000)
  expect(window.scrollY).toBe(1200)
  const line = await screen.findByRole('button', { name: /compare\.py/ })
  await user.click(line)
  await screen.findByText('Built.')
  pageGrows(2500)
  expect(window.scrollY).toBe(1200)

  // Closed again, the end is in view, and the page follows as before.
  pageIsDrawn(2000)
  await user.click(line)
  await act(() => new Promise(requestAnimationFrame))
  pageGrows(2100)
  expect(window.scrollY).toBe(1300)
})

test('follows new text only if the operator is at the bottom', async () => {
  stored = [message(), reply()]
  await openChat()
  pageGrows(2000)
  expect(window.scrollY).toBe(1200)
  pageGrows(2100)
  expect(window.scrollY).toBe(1300)

  act(() => scrollTo({ top: 1290 }))
  pageGrows(2200)
  expect(window.scrollY).toBe(1290)

  act(() => scrollTo({ top: 1400 }))
  pageGrows(2300)
  expect(window.scrollY).toBe(1500)

  // One turn of some wheels, on a page that has moved on in the meantime.
  act(() => scrollTo({ top: 1499 }))
  pageGrows(2400)
  expect(window.scrollY).toBe(1499)
})

test.each([
  ['Chat, after the notes', async (user: UserEvent) => {
    await user.click(screen.getByRole('link', { name: 'Notes' }))
    // There the operator reads on.
    act(() => scrollTo({ top: 500 }))
    await user.click(screen.getByRole('link', { name: 'Chat' }))
  }],
  ['the list', async (user: UserEvent) => {
    await user.click(screen.getByRole('link', { name: 'All conversations' }))
    await user.click(await screen.findByRole('link', { name: /24 Dec 2026/ }))
  }],
  ['Back', async (user: UserEvent) => {
    await user.click(screen.getByRole('link', { name: 'Notes' }))
    act(() => scrollTo({ top: 500 }))
    act(() => window.history.back())
  }],
])('opens a conversation that it has already at its end, and follows: from %s', async (_, goBack) => {
  stored = [message(), reply({ body: 'It is' })]
  const user = await openChat()
  pageGrows(3000)
  await goBack(user)
  await screen.findByText('It is')
  await waitFor(() => expect(window.scrollY).toBe(2200))
  pageGrows(3100)
  expect(window.scrollY).toBe(2300)
})

test('goes on following when the page gets shorter while it is drawn', async () => {
  stored = [message(), reply()]
  await openChat()
  pageGrows(2000)
  // A text is formatted, and more text is there before the browser tells of it.
  pageIsDrawn(1900)
  delta(0, 'It is')
  await screen.findByText('It is')
  pageIsDrawn(1950)
  act(() => void window.dispatchEvent(new Event('scroll')))
  pageGrows(2100)
  expect(window.scrollY).toBe(1300)
})

test('does not scroll away from the title while the operator is there', async () => {
  stored = [message(), reply()]
  const user = await openChat()
  pageGrows(880)
  expect(window.scrollY).toBe(80)
  await user.click(await screen.findByRole('button', { name: 'Rename' }))
  pageGrows(1000)
  expect(window.scrollY).toBe(80)

  await user.keyboard('{Escape}')
  pageGrows(880)
  await user.click(field())
  pageGrows(980)
  expect(window.scrollY).toBe(180)
})

test('goes to the bottom when a message is sent', async () => {
  stored = [message(), reply({ body: 'Yes.', state: 'done' })]
  const user = await openChat()
  pageGrows(3000)
  act(() => scrollTo({ top: 100 }))
  await user.type(field(), 'And now?{Enter}')
  await screen.findByText('And now?', { selector: 'li *' })
  pageGrows(3200)
  expect(window.scrollY).toBe(2400)
})

test('opens the other tabs at their top', async () => {
  stored = [message()]
  const user = await openChat()
  pageGrows(3000)
  expect(window.scrollY).toBe(2200)
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await waitFor(() => expect(window.scrollY).toBe(0))
})
