import { act, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, expect, test } from 'vitest'
import type { Note } from '../notes.ts'
import {
  agent,
  answer,
  changes,
  hold,
  isBefore,
  note,
  open,
  pageGrows,
  received,
  scrollTo,
  streamOpens,
  streamSends,
} from '../testing.tsx'

const NOTES = 'GET /api/general/notes?limit=51'
const ADD = 'POST /api/general/notes'
const MARK = 'POST /api/notes/n1/mark'
const AGENTS_NOTES = 'GET /api/agents/1/notes?limit=51'
const AGENTS_ADD = 'POST /api/agents/1/notes'
const WENT_WRONG: [number, unknown] = [500, { code: 'internal', message: 'Something went wrong.' }]

beforeEach(() => {
  answer('GET /api/agents', [200, [agent()]])
  answer(NOTES, [200, [note()]])
  answer(AGENTS_NOTES, [200, []])
})

/** What the side bar has. On a phone, it is the page at `/`. */
const inSideBar = () => within(screen.getByRole('complementary'))
const findLink = () =>
  inSideBar().findByRole('link', { name: 'General Notes and files for all agents' })
const items = () => within(screen.getByRole('list', { name: 'Notes' })).getAllByRole('listitem')

function button(name: string, item = 0) {
  return within(items()[item]!).getByRole('button', { name })
}

/** Something has changed in the notes of General, or in those of this agent. */
function changed(agent_id: string | null = null) {
  streamSends({ type: 'note.changed', agent_id })
}

test.each(['/', '/agents/1/notes'])(
  'is below the agents and above Log out in the side bar at %s',
  async (path) => {
    const retired = agent({ id: '2', name: 'retired', state: 'archived' })
    answer('GET /api/agents', [200, [agent(), retired]])
    const user = open(path)
    const link = await findLink()
    expect(isBefore(await inSideBar().findByRole('link', { name: /webmaster/ }), link)).toBe(true)
    expect(isBefore(inSideBar().getByText('Archived (1)'), link)).toBe(true)
    expect(isBefore(link, inSideBar().getByRole('button', { name: 'Log out' }))).toBe(true)
    // Not one of the agents, and not called like the tabs of its page.
    const around = screen.getByRole('navigation', { name: 'For all agents' })
    expect(within(around).getAllByRole('link')).toEqual([link])
    expect(link.getAttribute('aria-current')).toBeNull()

    await user.click(link)

    await screen.findByRole('heading', { name: 'General', level: 1 })
    expect(window.location.pathname).toBe('/general/notes')
    expect(document.title).toBe('General - AI agent manager')
    expect(link.getAttribute('aria-current')).toBe('page')
    const tabs = within(screen.getByRole('navigation', { name: 'General' })).getAllByRole('link')
    expect(tabs.map((tab) => tab.textContent)).toEqual(['Notes', 'Files'])
    expect(tabs[0]!.getAttribute('aria-current')).toBe('page')
  },
)

test('needs no agent, and no answer about the agents', async () => {
  answer('GET /api/agents', WENT_WRONG)
  const user = open('/')
  await screen.findByText('Something went wrong.')

  await user.click(await findLink())

  await screen.findByText('The site is up.')
  expect(within(screen.getByRole('main')).queryByRole('alert')).toBeNull()
})

test('opens at its top, also from the end of a long page', async () => {
  const user = open('/agents/1/notes')
  const link = await findLink()
  pageGrows(3000)
  scrollTo({ top: 2000 })

  await user.click(link)

  await screen.findByRole('heading', { name: 'General' })
  expect(window.scrollY).toBe(0)
})

test('shows who wrote and who marked each note, also if that agent is archived', async () => {
  const retired = { author_id: '2', author_name: 'retired' }
  const marked = { mark: 'outdated', marked_at: '2026-12-25T01:30:00Z' } as const
  answer('GET /api/agents', [
    200,
    [agent(), agent({ id: '2', name: 'retired', state: 'archived' })],
  ])
  answer(NOTES, [
    200,
    [
      note({ id: 'n4', author: 'operator', body: 'Closed in August.' }),
      note({ id: 'n3', body: 'The shop is open.' }),
      note({ id: 'n2', body: 'The price is 10.', ...retired, ...marked, marked_by: 'agent' }),
      note({ body: 'The price is 9.', ...retired, ...marked, marked_by: 'operator' }),
    ],
  ])
  open('/general')
  await screen.findByText('Closed in August.')
  const texts = items().map((item) => item.textContent)
  expect(texts[0]).toMatch(/^You 24 Dec 2026/)
  expect(texts[1]).toMatch(/^webmaster 24 Dec 2026/)
  expect(texts[2]).toMatch(/^retired 24 Dec 2026.*Outdated since .*, marked by retired/)
  expect(texts[3]).toMatch(/^retired 24 Dec 2026.*Outdated since .*, marked by you/)
})

test('adds a note that every agent can read', async () => {
  const mine = note({ id: 'n2', author: 'operator', body: 'Closed in August.' })
  answer(ADD, () => {
    answer(NOTES, [200, [mine, note()]])
    return [201, mine]
  })
  const user = open('/general/notes')
  const field = await screen.findByLabelText('New note')
  expect(document.getElementById(field.getAttribute('aria-describedby')!)?.textContent).toBe(
    'Every agent can read it.',
  )

  await user.type(field, 'Closed in August.')
  await user.click(screen.getByRole('button', { name: 'Add note' }))

  await screen.findByText('Closed in August.', { selector: 'li *' })
  expect(changes()).toEqual([{ route: ADD, body: { body: 'Closed in August.' } }])
  expect(field).toHaveProperty('value', '')
})

test('marks and deletes notes, and keeps the focus', async () => {
  const marks = (fields: Partial<Note>, ...others: Note[]) =>
    answer(MARK, () => {
      answer(NOTES, [200, [...others, note(fields)]])
      return [200, note(fields)]
    })
  const marked_at = '2026-12-25T01:30:00Z'
  const user = open('/general/notes')
  await screen.findByText('The site is up.')

  marks({ mark: 'wrong', marked_by: 'operator', marked_at })
  await user.click(button('Mark as wrong'))
  await screen.findByText('Marked as wrong')
  expect(document.activeElement).toBe(button('Remove the mark'))
  marks({})
  await user.keyboard('{Enter}')
  await waitFor(() => expect(document.activeElement).toBe(button('Mark as wrong')))

  const now = note({ id: 'n2', author: 'operator', body: 'The site has moved.' })
  marks({ mark: 'outdated', marked_by: 'operator', marked_at }, now)
  await user.click(button('Mark as outdated'))
  await user.keyboard('The site has moved.{Tab}{Enter}')
  await screen.findByText('The site has moved.', { selector: 'li *' })
  expect(received(MARK)).toEqual([
    { mark: 'wrong' },
    { mark: null },
    { mark: 'outdated', now: 'The site has moved.' },
  ])

  answer('DELETE /api/notes/n2', () => {
    answer(NOTES, [200, [note()]])
    return [204]
  })
  await user.click(button('Delete'))
  screen.getByText('Delete this note? This cannot be undone.')
  await user.click(button('Delete'))
  await waitFor(() => expect(items()).toHaveLength(1))
  expect(document.activeElement).toBe(items()[0])
  // Nothing of it went to an agent.
  expect(changes().filter(({ route }) => route.includes('agents'))).toEqual([])
})

test('fetches its notes again only for an event without an agent', async () => {
  open('/general/notes')
  await screen.findByText('The site is up.')
  streamOpens()
  await waitFor(() => expect(received(NOTES).length).toBeGreaterThan(1))
  answer(NOTES, [200, [note({ id: 'n2', body: 'The site is down.' }), note()]])
  const fetched = received(NOTES).length
  changed('1')
  expect(received(NOTES)).toHaveLength(fetched)

  changed()

  await screen.findByText('The site is down.')
  expect(received(AGENTS_NOTES)).toEqual([])
})

test('keeps what was typed apart from that of an agent', async () => {
  const user = open('/general/notes')
  await user.type(await screen.findByLabelText('New note'), 'For all')

  await user.click(await inSideBar().findByRole('link', { name: /webmaster/ }))
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await screen.findByText('webmaster can read it.')
  const agents = screen.getByLabelText('New note')
  expect(agents).toHaveProperty('value', '')
  await user.type(agents, 'For one')

  await user.click(await findLink())
  await screen.findByText('Every agent can read it.')
  expect(screen.getByLabelText('New note')).toHaveProperty('value', 'For all')
})

test('a request of General has nothing to do with one of an agent', async () => {
  const release = hold(ADD)
  const user = open('/general/notes')
  await user.type(await screen.findByLabelText('New note'), 'For all')
  await user.click(screen.getByRole('button', { name: 'Add note' }))

  await user.click(await inSideBar().findByRole('link', { name: /webmaster/ }))
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await screen.findByText('webmaster can read it.')
  answer(AGENTS_ADD, [201, note({ id: 'n3', author: 'operator', body: 'For one' })])
  await user.type(screen.getByLabelText('New note'), 'For one')
  await user.click(screen.getByRole('button', { name: 'Add note' }))
  await waitFor(() => expect(received(AGENTS_ADD)).toEqual([{ body: 'For one' }]))
  await release(WENT_WRONG)
  await act(async () => {})
  expect(screen.queryByRole('alert')).toBeNull()

  // The failure is said where it belongs, next to the text.
  await user.click(await findLink())
  await screen.findByText('Something went wrong.')
  expect(screen.getByLabelText('New note')).toHaveProperty('value', 'For all')
})
