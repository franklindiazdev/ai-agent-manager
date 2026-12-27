import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, expect, test, vi } from 'vitest'
import type { Note } from '../notes.ts'
import {
  agent,
  answer,
  asksBeforeLeaving,
  changes,
  hold,
  note,
  open,
  received,
  streamOpens,
  streamSends,
} from '../testing.tsx'

// One more than a page shows, to know whether there are more.
const NOTES = 'GET /api/agents/1/notes?limit=51'
const ADD = 'POST /api/agents/1/notes'
const MARK = 'POST /api/notes/n1/mark'
const DELETE = 'DELETE /api/notes/n1'
const WENT_WRONG: [number, unknown] = [500, { code: 'internal', message: 'Something went wrong.' }]
const NOT_THERE: [number, unknown] = [404, { code: 'not_found', message: 'There is no such note.' }]

/** Something has changed in the notes of this agent, or in those of General. */
function changed(agent_id: string | null = '1') {
  streamSends({ type: 'note.changed', agent_id })
}

beforeEach(() => {
  answer('GET /api/agents', [200, [agent()]])
  answer(NOTES, [200, [note()]])
})

function openNotes() {
  return open('/agents/1/notes')
}

const items = () => within(screen.getByRole('list', { name: 'Notes' })).getAllByRole('listitem')

test('shows the notes newest first, with author and time', async () => {
  const mine = note({ id: 'n2', author: 'operator', body: 'Check **weekly**.' })
  answer(NOTES, [200, [mine, note()]])
  openNotes()
  await screen.findByText('The site is up.')
  const [first, second] = items()
  expect(first?.textContent).toMatch(/^You.*24 Dec 2026.*Check weekly\./)
  expect(second?.textContent).toMatch(/^webmaster.*24 Dec 2026.*The site is up\./)
})

test('takes the name of the author from the note, and not from the page', async () => {
  const older = note({ id: 'n0', body: 'Older', author_id: '9', author_name: 'webmaster-old' })
  answer(NOTES, [200, [note(), older]])
  openNotes()
  await screen.findByText('Older')
  expect(items()[0]?.textContent).toMatch(/^webmaster 24 Dec/)
  expect(items()[1]?.textContent).toMatch(/^webmaster-old 24 Dec/)
})

test('formats notes like replies, without HTML', async () => {
  answer(NOTES, [200, [note({ body: '<img src=x> ![x](https://evil.example/a.png)' })]])
  openNotes()
  await screen.findByRole('link', { name: 'x' })
  screen.getByText(/<img src=x>/)
  expect(document.querySelector('img')).toBeNull()
})

test('shows the text of a note that cannot be drawn, and all others', async () => {
  // React reports the error, which is right.
  vi.spyOn(console, 'error').mockImplementation(() => {})
  const broken = note({ id: 'n2', body: 'One\n**two**', created_at: 'no time' })
  answer(NOTES, [200, [note({ id: 'n3', body: 'Newer' }), broken, note()]])
  openNotes()
  await screen.findByText('The site is up.')
  screen.getByText('Newer')
  expect(items()[1]?.textContent).toBe('One\n**two**')
})

/** The server stores the mark, and has these notes from now on. */
function marks(fields: Partial<Note>, ...others: Note[]) {
  answer(MARK, () => {
    answer(NOTES, [200, [...others, note(fields)]])
    return [200, note(fields)]
  })
}

const outdated: Partial<Note> = {
  mark: 'outdated',
  marked_by: 'operator',
  marked_at: '2026-12-25T01:30:00Z',
}

function button(name: string, item = 0) {
  return within(items()[item]!).getByRole('button', { name })
}

/** What the buttons of a note are, from the first to the last. */
function buttons(item = 0) {
  return within(items()[item]!)
    .queryAllByRole('button')
    .map(({ textContent }) => textContent)
}

test('marks a note as wrong, and removes the mark', async () => {
  marks({ mark: 'wrong', marked_by: 'operator', marked_at: '2026-12-25T01:30:00Z' })
  const user = openNotes()
  await screen.findByText('The site is up.')
  expect(buttons()).toEqual(['Mark as outdated', 'Mark as wrong', 'Delete'])
  await user.click(button('Mark as wrong'))
  await screen.findByText('Marked as wrong')
  expect(received(MARK)).toEqual([{ mark: 'wrong' }])
  expect(screen.getByText('The site is up.').closest('del')).not.toBeNull()
  expect(buttons()).toEqual(['Remove the mark', 'Delete'])
  // Not lost, and above all not on Delete.
  expect(document.activeElement).toBe(button('Remove the mark'))

  marks({})
  await user.keyboard('{Enter}')
  await waitFor(() => expect(buttons()).toEqual(['Mark as outdated', 'Mark as wrong', 'Delete']))
  expect(received(MARK)[1]).toEqual({ mark: null })
  expect(document.querySelector('del')).toBeNull()
  expect(document.activeElement).toBe(button('Mark as wrong'))
})

test('marks a note as outdated and says how it is now, with the keyboard only', async () => {
  const now = note({ id: 'n2', author: 'operator', body: 'The site has moved.' })
  marks(outdated, now)
  const user = openNotes()
  await screen.findByText('The site is up.')
  act(() => button('Mark as outdated').focus())
  await user.keyboard('{Enter}')
  const field = screen.getByLabelText('How is it now? (optional)')
  expect(document.activeElement).toBe(field)
  expect(buttons()).toEqual(['Mark as outdated', 'Cancel'])
  await user.keyboard('The site has moved.{Tab}{Enter}')

  await screen.findByText('The site has moved.', { selector: 'li *' })
  expect(received(MARK)).toEqual([{ mark: 'outdated', now: 'The site has moved.' }])
  expect(changes()).toHaveLength(1)
  const [first, second] = items()
  expect(first?.textContent).toMatch(/^You.*The site has moved\./)
  // The time is the one of the browser.
  expect(second?.textContent).toMatch(/Outdated since 25 Dec 2026, 10:30, marked by you/)
  // Other than a wrong one, also without colours.
  expect(document.querySelector('del')).toBeNull()
  expect(buttons(1)).toEqual(['Remove the mark', 'Delete'])
  expect(document.activeElement).toBe(button('Remove the mark', 1))
  expect(asksBeforeLeaving()).toBe(false)
})

test('marks a note as outdated without a new text', async () => {
  marks({ ...outdated, marked_by: 'agent' })
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Mark as outdated'))
  await user.type(screen.getByLabelText('How is it now? (optional)'), ' {Enter} ')
  await user.click(button('Mark as outdated'))
  await screen.findByText(/Outdated since .*, marked by webmaster/)
  expect(received(MARK)).toEqual([{ mark: 'outdated' }])
  expect(items()).toHaveLength(1)
})

test('names the agent that marked a note of the operator', async () => {
  const mine = note({ author: 'operator', ...outdated, marked_by: 'agent' })
  answer(NOTES, [200, [mine]])
  openNotes()
  await screen.findByText(/^Outdated since .*, marked by webmaster$/)
  expect(items()[0]?.textContent).toMatch(/^You /)
})

test('drops how it is now with an agent that is deleted elsewhere', async () => {
  let agents = [agent(), agent({ id: '2', name: 'helper' })]
  answer('GET /api/agents', () => [200, agents])
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Mark as outdated'))
  await user.type(screen.getByLabelText('How is it now? (optional)'), 'It is')
  await user.click(screen.getByRole('link', { name: /^helper/ }))
  expect(asksBeforeLeaving()).toBe(true)

  agents = agents.slice(1)
  streamSends({ type: 'agent.changed', agent_id: '1' })

  await waitFor(() => expect(asksBeforeLeaving()).toBe(false))
})

test('leaves a note as it is after Cancel', async () => {
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Mark as outdated'))
  await user.type(screen.getByLabelText('How is it now? (optional)'), 'It is')
  await user.click(button('Cancel'))
  expect(document.activeElement).toBe(button('Mark as outdated'))
  expect(asksBeforeLeaving()).toBe(false)
  await user.keyboard('{Enter}')
  expect(screen.getByLabelText('How is it now? (optional)')).toHaveProperty('value', '')
  await user.click(button('Cancel'))

  await user.click(button('Delete'))
  screen.getByText('Delete this note? This cannot be undone.')
  await user.click(button('Cancel'))
  expect(document.activeElement).toBe(button('Delete'))
  expect(changes()).toEqual([])
})

test('keeps how it is now when marking fails, and through other tabs', async () => {
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Mark as outdated'))
  await user.type(screen.getByLabelText('How is it now? (optional)'), 'It has moved.')
  answer(MARK, WENT_WRONG)
  await user.click(button('Mark as outdated'))
  await screen.findByText('Something went wrong.')
  expect(asksBeforeLeaving()).toBe(true)

  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  const field = await screen.findByLabelText('How is it now? (optional)')
  expect(field).toHaveProperty('value', 'It has moved.')
  // Only a click puts the focus there.
  expect(document.activeElement).not.toBe(field)

  fireEvent.change(field, { target: { value: 'x'.repeat(4001) } })
  screen.getByText('This note is too long: 4,001 characters. The limit is 4,000.')
  await user.click(button('Mark as outdated'))
  expect(received(MARK)).toHaveLength(1)
})

/** Three notes, and what the server has after it has deleted the one in the middle. */
function three() {
  const [newer, older] = [note({ id: 'n2', body: 'Newer' }), note({ id: 'n0', body: 'Older' })]
  answer(NOTES, [200, [newer, note(), older]])
  const deletes = (status: [number, unknown?] = [204]) =>
    answer(DELETE, () => {
      answer(NOTES, [200, [newer, older]])
      return status
    })
  return { newer, older, deletes }
}

test('deletes a note after a question, with the keyboard only', async () => {
  const { newer, older, deletes } = three()
  deletes()
  const user = openNotes()
  await screen.findByText('The site is up.')
  act(() => button('Delete', 1).focus())
  // A key that is held down must not answer the question.
  await user.keyboard('{Enter}{Enter}{Enter}')
  screen.getByText('Delete this note? This cannot be undone.')
  expect(changes()).toEqual([])
  await user.keyboard('{Tab}{Enter}')

  await waitFor(() => expect(items()).toHaveLength(2))
  expect(received(DELETE)).toHaveLength(1)
  // On the note that took its place.
  expect(document.activeElement).toBe(items()[1])
  expect(items()[1]?.textContent).toContain('Older')

  // The last one of the list.
  answer('DELETE /api/notes/n0', () => {
    answer(NOTES, [200, [newer]])
    return [204]
  })
  await user.keyboard('{Tab}{Tab}{Tab}{Enter}{Tab}{Enter}')
  await waitFor(() => expect(screen.queryByText(older.body)).toBeNull())
  expect(document.activeElement).toBe(items()[0])

  // The only one.
  answer('DELETE /api/notes/n2', () => {
    answer(NOTES, [200, []])
    return [204]
  })
  await user.keyboard('{Tab}{Tab}{Tab}{Enter}{Tab}{Enter}')
  await screen.findByText('There are no notes yet.')
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'Notes' }))
})

test('each button and question says which note it is about', async () => {
  // What the page shows, and of a long one only the beginning.
  const long = `The prices of\n\n${'very '.repeat(30)}many things`
  answer(NOTES, [200, [note({ id: 'n2', body: long }), note({ body: 'It is **up**.' })]])
  const user = openNotes()
  await screen.findByText('up')
  const about = `The prices of ${'very '.repeat(12)}very…`
  const described = (item: HTMLElement) =>
    within(item)
      .getAllByRole('button')
      .map((one) => document.getElementById(one.getAttribute('aria-describedby')!)?.textContent)
  expect(described(items()[0]!)).toEqual([about, about, about])
  expect(described(items()[1]!)).toEqual(['It is up.', 'It is up.', 'It is up.'])

  await user.click(button('Delete', 0))
  screen.getByRole('group', { name: `${about} Delete this note? This cannot be undone.` })
  await user.click(button('Mark as outdated', 1))
  // The answer to the question how it is now.
  expect(described(items()[1]!)[0]).toBe('It is up.')
})

test('the second click on the answer Delete leaves the next note alone', async () => {
  const newer = note({ id: 'n2', body: 'Newer' })
  const older = note({ id: 'n0', body: 'Older', ...outdated })
  answer(NOTES, [200, [newer, note(), older]])
  answer(DELETE, () => {
    answer(NOTES, [200, [newer, older]])
    return [204]
  })
  answer('POST /api/notes/n0/mark', [200, { ...older, mark: null }])
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Delete', 1))
  await user.click(button('Delete', 1))
  await waitFor(() => expect(items()).toHaveLength(2))

  // The next note has moved up, and its button is where the answer was.
  fireEvent.click(button('Remove the mark', 1), { detail: 2 })
  await act(async () => {})
  expect(received('POST /api/notes/n0/mark')).toEqual([])
  screen.getByText(/Outdated since/)

  // A click of its own does something.
  fireEvent.click(button('Remove the mark', 1), { detail: 1 })
  await waitFor(() => expect(received('POST /api/notes/n0/mark')).toEqual([{ mark: null }]))
})

test('the second click of a double click does nothing at any control of a note', async () => {
  const marked = note({ id: 'n0', body: 'See https://shop.example/', ...outdated })
  answer(NOTES, [200, [note(), marked]])
  const user = openNotes()
  await screen.findByText('The site is up.')
  const clickAll = async (item: number, names: string[]) => {
    expect(buttons(item)).toEqual(names)
    for (const name of names) {
      fireEvent.click(button(name, item), { detail: 2 })
      await act(async () => {})
      expect(buttons(item), name).toEqual(names)
      expect(changes(), name).toEqual([])
    }
  }
  await clickAll(0, ['Mark as outdated', 'Mark as wrong', 'Delete'])
  await clickAll(1, ['Remove the mark', 'Delete'])
  await user.click(button('Mark as outdated'))
  await clickAll(0, ['Mark as outdated', 'Cancel'])
  await user.click(button('Cancel'))
  await user.click(button('Delete'))
  await clickAll(0, ['Delete', 'Cancel'])
  // Also a link in the text can come to lie there. False: it is not opened.
  const link = screen.getByRole('link', { name: 'https://shop.example/' })
  expect(fireEvent.click(link, { detail: 2 })).toBe(false)
  expect(fireEvent.click(link, { detail: 1 })).toBe(true)
})

test('a key that is held down counts once', async () => {
  marks({ mark: 'wrong', marked_by: 'operator', marked_at: '2026-12-25T01:30:00Z' })
  const user = openNotes()
  await screen.findByText('The site is up.')
  act(() => button('Mark as wrong').focus())
  await user.keyboard('{Enter>20/}')
  expect(received(MARK)).toEqual([{ mark: 'wrong' }])
  expect(document.activeElement).toBe(button('Remove the mark'))

  // Pressed again, it does something, and so does the space bar.
  marks({})
  await user.keyboard('{Enter}')
  await waitFor(() => expect(received(MARK)).toHaveLength(2))
  marks(outdated)
  act(() => button('Mark as outdated').focus())
  await user.keyboard(' ')
  // In a text it writes, as everywhere.
  await user.keyboard('{Enter>3/}')
  const field = screen.getByLabelText('How is it now? (optional)')
  expect(field).toHaveProperty('value', '\n\n\n')
  // The focus goes from this button to Remove the mark, which must not hear it.
  await user.keyboard('{Tab}{Enter>20/}')
  expect(document.activeElement).toBe(button('Remove the mark'))
  expect(received(MARK).slice(2)).toEqual([{ mark: 'outdated' }])
})

test('a note that was already deleted elsewhere is just gone', async () => {
  const { deletes } = three()
  deletes(NOT_THERE)
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Delete', 1))
  await user.click(button('Delete', 1))
  await waitFor(() => expect(items()).toHaveLength(2))
  expect(screen.queryByRole('alert')).toBeNull()
})

test('does not lose the focus when the note is deleted elsewhere', async () => {
  three().deletes()
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Mark as outdated', 1))
  answer(NOTES, [200, [note({ id: 'n2', body: 'Newer' }), note({ id: 'n0', body: 'Older' })]])
  changed()
  await waitFor(() => expect(items()).toHaveLength(2))
  expect(document.activeElement).toBe(items()[1])
})

test('says why a note could not be deleted, and can try again', async () => {
  const { deletes } = three()
  answer(DELETE, WENT_WRONG)
  const user = openNotes()
  await screen.findByText('The site is up.')
  await user.click(button('Delete', 1))
  await user.click(button('Delete', 1))
  await screen.findByText('Something went wrong.')
  expect(items()[1]?.textContent).toContain('Something went wrong.')
  deletes()
  await user.click(button('Delete', 1))
  await waitFor(() => expect(items()).toHaveLength(2))
  expect(screen.queryByText('Something went wrong.')).toBeNull()
})

test('says at the note why it could not be marked', async () => {
  answer(NOTES, [200, [note(), note({ id: 'n0', body: 'An older note' })]])
  answer('POST /api/notes/n0/mark', WENT_WRONG)
  const user = openNotes()
  await screen.findByText('An older note')
  await user.click(button('Mark as wrong', 1))
  await screen.findByText('Something went wrong.')
  expect(items()[0]?.textContent).not.toContain('Something went wrong.')
  expect(items()[1]?.textContent).toContain('Something went wrong.')
})

test('adds a note', async () => {
  answer(ADD, ({ body }: { body: string }) => {
    answer(NOTES, [200, [note({ id: 'n2', author: 'operator', body }), note()]])
    return [201, note({ id: 'n2', author: 'operator', body })]
  })
  const user = openNotes()
  await user.type(await screen.findByLabelText('New note'), 'Check weekly.')
  await user.click(screen.getByRole('button', { name: 'Add note' }))
  await screen.findByText('Check weekly.', { selector: 'li *' })
  expect(received(ADD)).toEqual([{ body: 'Check weekly.' }])
  expect(screen.getByLabelText('New note')).toHaveProperty('value', '')
})

test('keeps a typed note when adding fails, and through other tabs', async () => {
  const user = openNotes()
  await user.type(await screen.findByLabelText('New note'), 'Check weekly.')
  answer(ADD, [500, { code: 'internal', message: 'Something went wrong.' }])
  await user.click(screen.getByRole('button', { name: 'Add note' }))
  await screen.findByText('Something went wrong.')
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  expect(await screen.findByLabelText('New note')).toHaveProperty('value', 'Check weekly.')
})

test('keeps what was typed while a note was added', async () => {
  const release = hold(ADD)
  const user = openNotes()
  await user.type(await screen.findByLabelText('New note'), 'One.')
  await user.click(screen.getByRole('button', { name: 'Add note' }))
  await user.type(screen.getByLabelText('New note'), '{Enter}Two.')
  await release([201, note({ id: 'n2', body: 'One.' })])
  await waitFor(() => expect(screen.getByLabelText('New note')).toHaveProperty('value', 'Two.'))
})

test('says that a note is too long before it is sent', async () => {
  const user = openNotes()
  fireEvent.change(await screen.findByLabelText('New note'), {
    target: { value: 'x'.repeat(4001) },
  })
  screen.getByText('This note is too long: 4,001 characters. The limit is 4,000.')
  await user.click(screen.getByRole('button', { name: 'Add note' }))
  expect(changes()).toEqual([])
})

test('shows a change of this agent at once', async () => {
  openNotes()
  await screen.findByText('The site is up.')
  streamOpens()
  await waitFor(() => expect(received(NOTES).length).toBeGreaterThan(1))
  answer(NOTES, [200, [note({ id: 'n2', body: 'The site is down.' }), note()]])
  const fetched = received(NOTES).length
  changed('2')
  changed(null)
  expect(received(NOTES)).toHaveLength(fetched)
  changed()
  await screen.findByText('The site is down.')
})

test('does not miss a change during the first fetch', async () => {
  const release = hold(NOTES)
  openNotes()
  await screen.findByLabelText('New note')
  await waitFor(() => expect(received(NOTES)).toHaveLength(1))
  answer(NOTES, [200, [note({ id: 'n2', body: 'The site is down.' }), note()]])
  changed()
  await release([200, [note()]])
  await screen.findByText('The site is down.')
})

test('has more notes on request, only if the server has more', async () => {
  const notes = Array.from({ length: 51 }, (_, i) => note({ id: `n${i}`, body: `Note ${i}` }))
  answer(NOTES, [200, notes])
  answer(`${NOTES}&before=n49`, [200, [notes[50]]])
  const user = openNotes()
  await screen.findByText('Note 49')
  expect(screen.queryByText('Note 50')).toBeNull()
  await user.click(screen.getByRole('button', { name: 'Show older notes' }))
  await screen.findByText('Note 50')
  expect(items()).toHaveLength(51)
  expect(screen.queryByRole('button', { name: 'Show older notes' })).toBeNull()
})

test('goes on with the older notes if the last ones it shows were just deleted', async () => {
  const notes = Array.from({ length: 51 }, (_, i) => note({ id: `n${i}`, body: `Note ${i}` }))
  answer(NOTES, [200, notes])
  answer(`${NOTES}&before=n49`, NOT_THERE)
  answer(`${NOTES}&before=n48`, NOT_THERE)
  answer(`${NOTES}&before=n47`, [200, [notes[50]]])
  const user = openNotes()
  await screen.findByText('Note 49')
  await user.click(screen.getByRole('button', { name: 'Show older notes' }))
  await screen.findByText('Note 50')
  expect(screen.queryByRole('alert')).toBeNull()

  // Then the page learns that they are gone, and shows the others once.
  const left = notes.filter(({ id }) => id !== 'n48' && id !== 'n49')
  answer(NOTES, [200, left])
  changed()
  await waitFor(() => expect(items()).toHaveLength(49))
  screen.getByText('Note 50')
})

test('says that there are no notes, or why they cannot be loaded', async () => {
  answer(NOTES, [500, { code: 'internal', message: 'Something went wrong.' }])
  const user = openNotes()
  await screen.findByText('Something went wrong.')
  answer(NOTES, [200, []])
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  await screen.findByText('There are no notes yet.')
})

test('the notes of an archived agent can only be read', async () => {
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  answer(NOTES, [200, [note(), note({ id: 'n0', body: 'Old', ...outdated })]])
  openNotes()
  await screen.findByText('The site is up.')
  expect(screen.queryByLabelText('New note')).toBeNull()
  expect(buttons(0)).toEqual([])
  expect(buttons(1)).toEqual([])
  screen.getByText(/Outdated since/)
  expect(screen.getAllByRole('link', { name: 'Settings' })).toHaveLength(2)
})

test('a note on its way does not come back after a logout', async () => {
  const release = hold(ADD)
  const user = openNotes()
  await user.type(await screen.findByLabelText('New note'), 'Secret')
  await user.click(screen.getByRole('button', { name: 'Add note' }))
  answer('POST /api/logout', [204])
  await user.click(screen.getByRole('button', { name: 'Log out' }))
  await screen.findByLabelText('Password')
  await release([500, { code: 'internal', message: 'Something went wrong.' }])
  act(() => void window.history.pushState(null, '', '/agents/1/notes'))
  act(() => void window.dispatchEvent(new PopStateEvent('popstate')))
  expect(await screen.findByLabelText('New note')).toHaveProperty('value', '')
})
