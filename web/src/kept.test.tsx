import { act, screen, waitFor } from '@testing-library/react'
import { expect, test } from 'vitest'
import {
  LOGGED_OUT,
  agent,
  answer,
  asksBeforeLeaving,
  message,
  open,
  received,
  streamDrops,
  streamOpens,
} from './testing.tsx'

const FAILS = { code: 'io', message: 'A file or database operation failed.' }

test('asks before an unsent message is lost', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('GET /api/conversations/c1/messages', [200, [message({ state: 'done' })]])
  answer('POST /api/conversations/c1/messages', [500, FAILS])
  const user = open('/agents/1/chat/c1')
  const field = await screen.findByLabelText('Message')
  expect(asksBeforeLeaving()).toBe(false)

  await user.type(field, ' ')
  expect(asksBeforeLeaving()).toBe(false)
  await user.type(field, 'Hello')
  expect(asksBeforeLeaving()).toBe(true)
  await user.clear(field)
  expect(asksBeforeLeaving()).toBe(false)

  await user.type(field, 'Hello{Enter}')
  await screen.findByRole('alert')
  expect(asksBeforeLeaving()).toBe(true)
  answer('POST /api/conversations/c1/messages', [202, { message_id: 'm2' }])
  await user.type(field, '{Enter}')
  await waitFor(() => expect(field).toHaveProperty('value', ''))
  expect(asksBeforeLeaving()).toBe(false)
})

test('asks before an unsaved edit of an agent is lost, on every page', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('PUT /api/agents/1', [200, agent({ description: 'New' })])
  const user = open('/agents/1/settings')
  const description = await screen.findByLabelText('Description')
  expect(asksBeforeLeaving()).toBe(false)

  // An empty field is an edit too.
  await user.clear(description)
  await user.clear(screen.getByLabelText('Role'))
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await user.click(screen.getByRole('button', { name: 'Discard changes' }))
  expect(asksBeforeLeaving()).toBe(false)

  // An edit that is taken back by hand is none.
  const again = screen.getByLabelText('Description')
  await user.type(again, '!')
  expect(asksBeforeLeaving()).toBe(true)
  await user.type(again, '{Backspace}')
  expect(asksBeforeLeaving()).toBe(false)
  expect(screen.queryByRole('button', { name: 'Discard changes' })).toBeNull()

  await user.type(again, '!')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await screen.findByText('Saved.')
  expect(asksBeforeLeaving()).toBe(false)
})

test('asks before an unsent note is lost', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('GET /api/agents/1/notes?limit=50', [200, []])
  answer('POST /api/agents/1/notes', [201, {}])
  const user = open('/agents/1/notes')

  await user.type(await screen.findByLabelText('New note'), 'Remember')
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(screen.getByRole('button', { name: 'Add note' }))

  await waitFor(() => expect(asksBeforeLeaving()).toBe(false))
  expect(received('POST /api/agents/1/notes')).toHaveLength(1)
})

test('asks before a new agent is lost that was not created', async () => {
  const fields = { name: 'gardener', description: 'Looks after plants', body: 'You help.' }
  answer('POST /api/agents/draft', [200, fields])
  const created = agent({ id: '2', ...fields })
  answer('POST /api/agents', () => {
    answer('GET /api/agents', [200, [created]])
    return [201, created]
  })
  const user = open('/new')
  const sentence = await screen.findByLabelText('What should this agent do?')
  await user.type(sentence, 'Plants')
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(screen.getByRole('button', { name: 'Write a draft' }))
  await screen.findByLabelText('Name')
  await user.clear(sentence)
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  // Otherwise the app may only go there after the click on "New agent".
  await screen.findByRole('heading', { name: 'gardener' })
  expect(asksBeforeLeaving()).toBe(false)

  await user.click(screen.getByRole('link', { name: 'New agent' }))
  await user.click(screen.getByRole('link', { name: 'Fill in a form' }))
  expect(asksBeforeLeaving()).toBe(false)
  await user.type(await screen.findByLabelText('Name'), 'g')
  expect(asksBeforeLeaving()).toBe(true)
  await user.type(screen.getByLabelText('Name'), '{Backspace}')
  expect(asksBeforeLeaving()).toBe(false)
})

test('goes to the login without asking, and still has the text', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('POST /api/login', [204])
  answer('POST /api/logout', [204])
  const user = open('/agents/1/chat/new')
  await user.type(await screen.findByLabelText('Message'), 'Hello')
  streamOpens()

  answer('GET /api/me', LOGGED_OUT)
  streamDrops()
  const password = await screen.findByLabelText('Password')
  // Closing the tab here would still lose the text.
  expect(asksBeforeLeaving()).toBe(true)

  answer('GET /api/me', [204])
  await user.type(password, 'correct horse{Enter}')
  expect(await screen.findByLabelText('Message')).toHaveProperty('value', 'Hello')
  await act(async () => {})

  await user.click(screen.getByRole('button', { name: 'Log out' }))
  await screen.findByLabelText('Password')
  expect(asksBeforeLeaving()).toBe(false)
})
