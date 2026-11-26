import { screen, waitFor, within } from '@testing-library/react'
import { expect, test } from 'vitest'
import {
  agent,
  answer,
  changes,
  open,
  streamOpens,
  streamSends,
  unreadable,
} from '../testing.tsx'

test('shows agents and updates when agent.changed arrives', async () => {
  answer('GET /api/agents', [200, [agent()]])
  open('/')
  const list = await screen.findByRole('navigation', { name: 'Agents' })
  await within(list).findByRole('link', { name: /webmaster.*Looks after the website/ })
  streamOpens()

  answer('GET /api/agents', [
    200,
    [agent({ id: '2', name: 'sysadmin' }), agent({ description: 'Writes the pages' })],
  ])
  streamSends({ type: 'agent.changed', agent_id: '2' })

  await within(list).findByRole('link', { name: /sysadmin/ })
  within(list).getByRole('link', { name: /webmaster.*Writes the pages/ })
})

test('keeps archived agents in a closed group', async () => {
  answer('GET /api/agents', [
    200,
    [agent(), agent({ id: '2', name: 'retired', state: 'archived' })],
  ])
  open('/')

  const group = (await screen.findByText('Archived (1)')).closest('details')

  expect(group?.open).toBe(false)
  expect(group?.textContent).toContain('retired')
  expect(group?.textContent).not.toContain('webmaster')
})

test('has a page for chat, notes, files and settings', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const user = open('/')

  await user.click(await screen.findByRole('link', { name: /webmaster/ }))

  await screen.findByRole('heading', { name: 'webmaster', level: 1 })
  expect(window.location.pathname).toBe('/agents/1/chat')
  const tabs = within(screen.getByRole('navigation', { name: 'webmaster' }))
  expect(tabs.getAllByRole('link').map((link) => link.textContent)).toEqual([
    'Chat',
    'Notes',
    'Files',
    'Settings',
  ])
  await user.click(tabs.getByRole('link', { name: 'Notes' }))
  expect(window.location.pathname).toBe('/agents/1/notes')
  expect(tabs.getByRole('link', { name: 'Notes' }).getAttribute('aria-current')).toBe('page')
})

test('says so when there is no such agent', async () => {
  answer('GET /api/agents', [200, [agent()]])
  open('/agents/9/chat')

  await screen.findByText('There is no such agent.')
})

test('offers another try when the agents cannot be loaded', async () => {
  answer('GET /api/agents', () => {
    throw new TypeError('Failed to fetch')
  })
  const user = open('/')
  await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('does not answer'))

  answer('GET /api/agents', [200, [agent()]])
  await user.click(screen.getByRole('button', { name: 'Try again' }))

  await screen.findByRole('link', { name: /webmaster/ })
  expect(screen.queryByRole('alert')).toBeNull()
})

test('offers another try on the page itself, because a phone hides the list there', async () => {
  answer('GET /api/agents', [500, { code: 'io', message: 'The database is locked.' }])
  const user = open('/agents/1/settings')
  const page = within(screen.getByRole('main'))

  expect((await page.findByRole('alert')).textContent).toBe('The database is locked.')
  answer('GET /api/agents', [200, [agent()]])
  await user.click(page.getByRole('button', { name: 'Try again' }))

  await page.findByLabelText('Role')
  expect(page.queryByRole('alert')).toBeNull()
})

test('shows an agent that cannot be read next to the others, with the reason', async () => {
  answer('GET /api/agents', [200, [agent({ id: '2', name: 'sysadmin' }), unreadable()]])
  answer('GET /api/agents/1/notes', [200, []])
  answer('POST /api/agents/1/archive', [200, unreadable({ state: 'archived' })])
  const user = open('/agents/1/settings')
  const list = within(await screen.findByRole('navigation', { name: 'Agents' }))
  await list.findByRole('link', { name: /sysadmin.*Looks after the website/ })
  list.getByRole('link', { name: /webmaster.*Cannot be read/ })

  const page = within(screen.getByRole('main'))
  const notice = await page.findByText(/The agent header \(---\) has a problem\./)
  expect(notice.parentElement?.textContent).toContain('~/.claude/agents/webmaster.md')
  // A form with empty fields would look like the agent.
  expect(page.queryByLabelText('Role')).toBeNull()
  expect(page.queryByRole('button', { name: 'Save changes' })).toBeNull()

  await user.click(page.getByRole('link', { name: 'Notes' }))
  await page.findByText(/has a problem/)
  await user.click(page.getByRole('link', { name: 'Settings' }))
  await user.click(page.getByRole('button', { name: 'Archive agent' }))

  await page.findByRole('button', { name: 'Restore agent' })
  expect(page.queryByLabelText('Role')).toBeNull()
  expect(changes()).toHaveLength(1)
})
