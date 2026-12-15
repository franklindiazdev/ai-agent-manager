import { act, createEvent, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, expect, test, vi } from 'vitest'
import type { StoredFile } from '../files.ts'
import {
  LOGGED_OUT,
  agent,
  answer,
  asksBeforeLeaving,
  changes,
  hold,
  isBefore,
  open,
  received,
  stored,
  streamOpens,
  streamSends,
} from '../testing.tsx'

const FILES = 'GET /api/agents/1/files'
const GENERAL = 'GET /api/general/files'
const DELETE = 'DELETE /api/files/f1'
const SECRET = 'PUT /api/files/f1/secret'
const SYSTEM = 'GET /api/system'
const WENT_WRONG: [number, unknown] = [500, { code: 'internal', message: 'Something went wrong.' }]
const NOT_THERE: [number, unknown] = [404, { code: 'not_found', message: 'There is no such file.' }]
const TAKEN: [number, unknown] = [
  409,
  { code: 'name_taken', message: 'There is already a file with this name.' },
]
/** When a file was saved again. */
const later = '2026-12-24T12:30:00.123Z'
const BOX = 'Secret: agents only see its name'
const KEY = 'This looks like a key, so agents cannot read it.'
/** What an upload sends that may take the place of the file as `stored()` has it. */
const REPLACE = '&replace=true&seen=2026-12-24T12%3A00%3A00Z'
const STAYS = 'What agents have read before stays in their conversations.'

beforeEach(() => {
  answer('GET /api/agents', [200, [agent()]])
  answer(FILES, [200, [stored()]])
  answer(GENERAL, [200, []])
})

/** Opens the files of the agent, and waits for the one that is there. */
async function openFiles() {
  const user = open('/agents/1/files')
  await screen.findByText('prices.csv')
  return user
}

/** The route of an upload to the agent. The rest is what the operator has chosen. */
const uploadOf = (name: string, rest = '') =>
  `POST /api/agents/1/files?${new URLSearchParams({ name })}${rest}`

/** The server accepts this upload, and has the file from then on. */
function accepts(name: string, fields: Partial<StoredFile> = {}, rest = '') {
  const saved = stored({ id: `id of ${name}`, name, ...fields })
  answer(uploadOf(name, rest), () => {
    answer(FILES, [200, [saved, stored()]])
    return [201, saved]
  })
}

/** The agent deletes all files. */
async function agentDeletes() {
  answer(FILES, [200, []])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await screen.findByText('There are no files yet.')
}

/** The server marks the file, or removes the mark. */
function marks(secret: boolean, fields: Partial<StoredFile> = {}) {
  const marked = stored({ ...fields, secret })
  answer(`PUT /api/files/${marked.id}/secret`, () => {
    answer(FILES, [200, [marked]])
    return [200, marked]
  })
}

const file = (name: string, content = 'content') => new File([content], name)

/** The browser shows no field, but its dialog when the button is clicked. */
const input = () => document.querySelector<HTMLInputElement>('input[type=file]')!

const list = (name: string) => screen.queryByRole('list', { name })
const itemsOf = (name: string) => {
  const found = list(name)
  return found ? within(found).queryAllByRole('listitem') : []
}
const files = () => itemsOf('Files')
const uploads = () => itemsOf('Uploads')
const texts = (items: HTMLElement[]) => items.map((item) => item.textContent)

function button(name: string, item: HTMLElement) {
  return within(item).getByRole('button', { name })
}

function buttons(item: HTMLElement) {
  return within(item)
    .queryAllByRole('button')
    .map(({ textContent }) => textContent)
}

/** What a screen reader is told about the uploads. */
const told = () => {
  const part = screen.getByRole('heading', { name: 'Upload' }).closest('section')!
  return within(part).getByRole('status').textContent
}

/** Waits until these have ended well. The list has them then, so they have no row any more. */
async function uploaded(what: string) {
  await waitFor(() => expect(told()).toBe(`Uploaded: ${what}.`))
  expect(uploads()).toEqual([])
}

/** Drops files and folders somewhere on the page. */
function drop(...dropped: (File | { folder: string })[]) {
  const items = dropped.map((one) => ({
    kind: 'file',
    getAsFile: () => (one instanceof File ? one : new File([''], one.folder)),
    webkitGetAsEntry: () => ({
      isDirectory: !(one instanceof File),
      name: one instanceof File ? one.name : one.folder,
    }),
  }))
  return fireEvent.drop(screen.getByRole('main'), { dataTransfer: { types: ['Files'], items } })
}

// The list

test('has a tab between Notes and Settings', async () => {
  const user = open('/agents/1/notes')
  await user.click(await screen.findByRole('link', { name: 'Files' }))
  await screen.findByText('prices.csv')
  expect(window.location.pathname).toBe('/agents/1/files')
  const tabs = within(screen.getByRole('navigation', { name: 'webmaster' })).getAllByRole('link')
  expect(texts(tabs)).toEqual(['Chat', 'Notes', 'Files', 'Settings'])
})

test('is in General, with files of its own', async () => {
  answer(GENERAL, [200, [stored({ name: 'For all.txt', author: 'agent' })]])
  const user = open('/general/notes')
  await user.click(await screen.findByRole('link', { name: 'Files' }))
  await screen.findByText('For all.txt')
  expect(window.location.pathname).toBe('/general/files')
  expect(received(FILES)).toEqual([])
})

test('shows each file with its size, author and time, in the order of the server', async () => {
  answer(FILES, [
    200,
    [
      stored({ id: 'f3', name: 'new.md', author: 'agent' }),
      stored({ id: 'f2', name: 'old.md', author: 'agent', author_id: '9', author_name: 'retired' }),
      stored({ size: 20_500_000 }),
      stored({ id: 'f0', name: 'nothing', size: 0 }),
    ],
  ])
  await openFiles()
  const [first, second, third, last] = texts(files())
  expect(first).toMatch(/^new\.md.*1\.2 kB, added by webmaster, 24 Dec 2026, 21:00/)
  expect(second).toMatch(/^old\.md.*added by retired/)
  expect(third).toMatch(/^prices\.csv.*20\.5 MB, added by you/)
  expect(last).toMatch(/^nothing.*0 bytes/)
  // Only as a download, so that a click never leaves the page.
  const link = within(files()[2]!).getByRole('link', { name: 'Download' })
  expect(link.getAttribute('href')).toBe('/api/files/f1/content')
  expect(link.hasAttribute('download')).toBe(true)
  // 200 rows have the same buttons.
  expect(document.getElementById(link.getAttribute('aria-describedby')!)?.textContent).toBe(
    'prices.csv',
  )
})

test('says that there are no files', async () => {
  answer(FILES, [200, []])
  open('/agents/1/files')
  await screen.findByText('There are no files yet.')
})

test('says why the files cannot be loaded, and tries again', async () => {
  answer(FILES, WENT_WRONG)
  const user = open('/agents/1/files')
  await screen.findByText('Something went wrong.')
  answer(FILES, [200, [stored()]])
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  await screen.findByText('prices.csv')
})

test('shows a name as text, and what is hidden in it', async () => {
  const names = ['<img src=x>.png', 'gepj.\u202Eexe', 'bell\u0007', 'שלום.txt', 'x'.repeat(100)]
  answer(FILES, [200, names.map((name, i) => stored({ id: `f${i}`, name }))])
  open('/agents/1/files')
  await screen.findByText('<img src=x>.png')
  screen.getByText('gepj.⟨U+202E⟩exe')
  screen.getByText('bell⟨U+0007⟩')
  // Its direction stays in the name, so that the size does not change places with it.
  expect(screen.getByText('שלום.txt').tagName).toBe('BDI')
  expect(document.querySelector('img')).toBeNull()
})

test('shows the spaces of a name, so that two names never look the same', async () => {
  const names = ['a b.txt', 'a  b.txt', 'x.txt', 'x.txt ', '  x.txt', 'x.txt\u00a0']
  answer(FILES, [200, names.map((name, i) => stored({ id: `f${i}`, name }))])
  open('/agents/1/files')
  await waitFor(() => expect(files()).toHaveLength(6))
  const shown = files().map((item) => item.querySelector('bdi')!)
  expect(texts(shown)).toEqual([
    'a b.txt',
    'a  b.txt',
    'x.txt',
    'x.txt⟨U+0020⟩',
    '⟨U+0020 × 2⟩x.txt',
    'x.txt⟨U+00A0⟩',
  ])
  // Without this, the browser draws one space for several.
  expect(shown[1]!.className).toContain('whitespace-pre-wrap')
})

test('shows the name of a file that cannot be drawn, and all others', async () => {
  // React reports the error, which is right.
  vi.spyOn(console, 'error').mockImplementation(() => {})
  answer(FILES, [200, [stored({ id: 'f2', name: 'broken', saved_at: 'no time' }), stored()]])
  await openFiles()
  expect(texts(files())[0]).toBe('broken')
})

test('fetches its files again only for an event of its own section', async () => {
  await openFiles()
  streamOpens()
  await waitFor(() => expect(received(FILES).length).toBeGreaterThan(1))
  answer(FILES, [200, [stored({ id: 'f2', name: 'plan.md', author: 'agent' }), stored()]])
  const fetched = received(FILES).length
  streamSends({ type: 'file.changed', agent_id: null })
  streamSends({ type: 'note.changed', agent_id: '1' })
  expect(received(FILES)).toHaveLength(fetched)

  streamSends({ type: 'file.changed', agent_id: '1' })
  await screen.findByText('plan.md')
})

// What agents can do with a file

const NO_PDF = 'PDF files need pdftotext, which is not installed. Install it with: sudo apt …'
const NO_OFFICE = 'Word files need MarkItDown, which is not installed. Install it with: python3 …'
const MISSING = [
  { kinds: ['pdf'], problem: NO_PDF },
  { kinds: ['word', 'excel', 'old-excel', 'powerpoint', 'epub'], problem: NO_OFFICE },
]
const NOT_THIS_TYPE = 'Agents cannot read this type of file.'
const GONE = 'The content of this file is missing.'
const NO_COMMANDS = 'Commands do not work on this computer: Bubblewrap is missing.'

test.each<[string, Partial<StoredFile>, object, ...string[]]>([
  ['a text', {}, {}],
  ['a secret file', { secret: true }, {}],
  ['another type', { kind: 'other' }, {}, `${NOT_THIS_TYPE} Agents with Commands can use it.`],
  // Then it does not hold.
  ['another type without commands', { kind: 'other' }, { commands: NO_COMMANDS }, NOT_THIS_TYPE],
  // That it is secret is enough of a reason.
  ['a secret file of another type', { kind: 'other', secret: true }, {}],
  ['an image', { kind: 'image', size: 10 * 1024 * 1024 }, {}],
  [
    'a large image',
    { kind: 'image', size: 10 * 1024 * 1024 + 1 },
    {},
    'Agents can only see images of up to 10 MB.',
  ],
  ['a document', { kind: 'pdf' }, {}],
  ['a PDF without its program', { kind: 'pdf' }, { documents: MISSING }, NO_PDF],
  ['an old Excel file, too', { kind: 'old-excel' }, { documents: MISSING }, NO_OFFICE],
  // The text is kept.
  ['one that was read before', { kind: 'pdf', converted: 'cut' }, { documents: MISSING }],
  ['a secret document', { kind: 'pdf', secret: true }, { documents: MISSING }],
  [
    'a document without commands',
    { kind: 'word' },
    { commands: NO_COMMANDS, documents: MISSING },
    `Agents cannot read documents. ${NO_COMMANDS}`,
  ],
  [
    'a damaged document',
    { kind: 'word', converted: 'failed', problem: 'This document cannot be read.' },
    {},
    'This document cannot be read.',
  ],
  [
    'a scan',
    { kind: 'pdf', converted: 'empty' },
    { documents: MISSING },
    'Agents cannot read this document, because it has no text. It may be a scan.',
  ],
  ['a content that is gone', { missing: true, kind: 'other' }, {}, GONE],
  ['a secret one that is gone', { missing: true, secret: true }, {}, GONE],
])('says what agents can do with %s', async (_, fields, system, ...expected) => {
  answer(SYSTEM, [200, { commands: null, browser: true, documents: [], ...system }])
  answer(FILES, [200, [stored(fields)]])
  await openFiles()
  await waitFor(() => expect(received(SYSTEM)).toHaveLength(1))
  await act(async () => {})
  const item = files()[0]!
  const [title, about, ...remarks] = texts([...item.querySelectorAll('p')])
  expect(title?.trim()).toBe(fields.secret ? 'prices.csv Secret' : 'prices.csv')
  expect(about).toContain('added by you')
  expect(remarks).toEqual(expected)
  // There is nothing to download.
  const links = within(item).queryAllByRole('link', { name: 'Download' })
  expect(links).toHaveLength(fields.missing ? 0 : 1)
})

// The mark

test('marks a file as secret, and says what that does not undo', async () => {
  const user = await openFiles()
  marks(true)
  expect(buttons(files()[0]!)).toEqual(['Mark as secret', 'Delete'])
  await user.click(button('Mark as secret', files()[0]!))

  // It comes into a part that a screen reader watches.
  const said = await screen.findByText(STAYS)
  expect(said.closest('[role=status]')).not.toBeNull()
  within(files()[0]!).getByText('Secret')
  expect(buttons(files()[0]!)).toEqual(['Let agents read it', 'Delete'])
  expect(document.activeElement).toBe(button('Let agents read it', files()[0]!))

  marks(false)
  await user.keyboard('{Enter}')
  await waitFor(() => expect(buttons(files()[0]!)).toEqual(['Mark as secret', 'Delete']))
  expect(received(SECRET)).toEqual([{ secret: true }, { secret: false }])
  expect(screen.queryByText(STAYS)).toBeNull()
  expect(document.activeElement).toBe(button('Mark as secret', files()[0]!))
})

test('says at the file why it could not be marked', async () => {
  answer(FILES, [200, [stored(), stored({ id: 'f2', name: 'other.csv' })]])
  answer(SECRET, WENT_WRONG)
  const user = await openFiles()
  await user.click(button('Mark as secret', files()[0]!))
  await screen.findByText('Something went wrong.')
  expect(files()[0]!.textContent).toContain('Something went wrong.')
  expect(buttons(files()[0]!)).toEqual(['Mark as secret', 'Delete'])
})

// Deleting

test('deletes a file after a question, with the keyboard only', async () => {
  const newer = stored({ id: 'f2', name: 'newer.csv' })
  const older = stored({ id: 'f0', name: 'older.csv' })
  answer(FILES, [200, [newer, stored(), older]])
  answer(DELETE, () => {
    answer(FILES, [200, [newer, older]])
    return [204]
  })
  const user = await openFiles()
  act(() => button('Delete', files()[1]!).focus())
  // A key that is held down must not answer the question.
  await user.keyboard('{Enter}{Enter}{Enter}')
  screen.getByText('Delete this file? This cannot be undone.')
  expect(changes()).toEqual([])
  await user.keyboard('{Tab}{Tab}{Enter}')
  expect(document.activeElement).toBe(button('Delete', files()[1]!))
  await user.keyboard('{Enter}{Tab}{Enter}')

  await waitFor(() => expect(files()).toHaveLength(2))
  expect(received(DELETE)).toHaveLength(1)
  // On the one that took its place.
  expect(document.activeElement).toBe(files()[1])
  expect(files()[1]!.textContent).toContain('older.csv')
})

test('the question names the file, and goes when that is replaced', async () => {
  const user = await openFiles()
  await user.click(button('Delete', files()[0]!))
  const text = 'Delete this file? This cannot be undone.'
  const question = screen.getByRole('group', { name: `prices.csv ${text}` })
  expect(question.contains(document.activeElement)).toBe(true)

  // The agent has saved another version. It was not asked about.
  answer(FILES, [200, [stored({ author: 'agent', saved_at: later })]])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await waitFor(() => expect(screen.queryByText(text)).toBeNull())
  expect(document.activeElement).toBe(files()[0])
  expect(files()[0]!.textContent).toContain('added by webmaster')

  // Nor was it this one that could not be deleted.
  answer(DELETE, WENT_WRONG)
  await user.click(button('Delete', files()[0]!))
  await user.click(button('Delete', files()[0]!))
  await screen.findByText('Something went wrong.')
  answer(FILES, [200, [stored()]])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await waitFor(() => expect(screen.queryByText(text)).toBeNull())
  await user.click(button('Delete', files()[0]!))
  expect(screen.queryByRole('alert')).toBeNull()
  expect(changes()).toHaveLength(1)
})

test('the focus goes to the heading after the last file', async () => {
  answer(DELETE, () => {
    answer(FILES, [200, []])
    // Somebody else was faster.
    return NOT_THERE
  })
  const user = await openFiles()
  await user.click(button('Delete', files()[0]!))
  await user.click(button('Delete', files()[0]!))
  await screen.findByText('There are no files yet.')
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'Files' }))
  expect(screen.queryByRole('alert')).toBeNull()
})

test('says why a file could not be deleted', async () => {
  answer(DELETE, WENT_WRONG)
  const user = await openFiles()
  await user.click(button('Delete', files()[0]!))
  await user.click(button('Delete', files()[0]!))
  await screen.findByText('Something went wrong.')
  expect(files()).toHaveLength(1)
})

test('the second click of a double click does nothing at any control', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByRole('button', { name: 'Skip' })
  const before = changes().length
  const all = [...uploads(), ...files()].flatMap((item) => within(item).queryAllByRole('button'))
  expect(texts(all)).toEqual(['Replace', 'Keep both', 'Skip', 'Mark as secret', 'Delete'])
  for (const one of all) fireEvent.click(one, { detail: 2 })
  await act(async () => {})
  expect(changes()).toHaveLength(before)
  expect(uploads()).toHaveLength(1)
  expect(buttons(files()[0]!)).toEqual(['Mark as secret', 'Delete'])
})

// Uploading

test('says what agents do with these files', async () => {
  const user = open('/agents/1/files')
  const own =
    'webmaster can read these files, and what it reads is sent to Claude. ' +
    'Mark keys and passwords as secret. ' +
    'It can also change and delete the files here, so do not keep your only copy here.'
  const all =
    'Every agent can read these files, and what they read is sent to Claude. ' +
    'Mark keys and passwords as secret.'
  const hint = () => {
    const upload = screen.getByRole('button', { name: 'Upload' })
    return document.getElementById(upload.getAttribute('aria-describedby')!)?.textContent
  }
  await screen.findByRole('button', { name: 'Upload' })
  expect(hint()).toBe(own)
  screen.getByText('You can also drop files on this page.')
  // An upload begins at once, so the box is read before it.
  const box = screen.getByRole('checkbox', { name: BOX })
  expect(isBefore(box, screen.getByRole('button', { name: 'Upload' }))).toBe(true)

  await user.click(screen.getByRole('link', { name: /^General/ }))
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await screen.findByText('There are no files yet.')
  expect(hint()).toBe(all)
})

test('uploads a file as it is', async () => {
  const sends = vi.spyOn(globalThis, 'fetch')
  accepts('Año 2026 & más (final).pdf', { kind: 'pdf' })
  const user = await openFiles()
  const opened = vi.fn()
  input().addEventListener('click', opened)
  await user.click(screen.getByRole('button', { name: 'Upload' }))
  expect(opened).toHaveBeenCalledOnce()

  const chosen = file('Año 2026 & más (final).pdf')
  await user.upload(input(), chosen)
  await waitFor(() => expect(files()).toHaveLength(2))
  expect(received(uploadOf(chosen.name))).toEqual([chosen])
  const [, request] = sends.mock.calls.find(([, request]) => request?.method === 'POST')!
  expect(request?.body).toBe(chosen)
  expect(request?.headers).toEqual({ 'content-type': 'application/octet-stream' })
  expect(files()[0]!.textContent).toMatch(/^Año 2026 & más \(final\)\.pdf/)
  await uploaded('Año 2026 & más (final).pdf')
  // The same file can be chosen again.
  expect(input().value).toBe('')
})

test('uploads to General', async () => {
  const UPLOAD = 'POST /api/general/files?name=a.txt'
  answer(UPLOAD, [201, stored({ name: 'a.txt' })])
  const user = open('/general/files')
  await screen.findByText('There are no files yet.')
  await user.upload(input(), file('a.txt'))
  await uploaded('a.txt')
  expect(received(UPLOAD)).toHaveLength(1)
  expect(changes()).toHaveLength(1)
})

test('sends files as secret while the box says so, also after another page', async () => {
  accepts('b.key', { secret: true }, '&secret=true')
  const release = hold(uploadOf('a.key', '&secret=true'))
  const user = await openFiles()
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  await user.upload(input(), file('a.key'))
  // Another tick has nothing to add.
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  expect(texts(uploads())).toEqual(['a.key SecretUploading…'])
  await release([201, stored({ id: 'a', name: 'a.key', secret: true })])
  await uploaded('a.key')
  // The operator has said so.
  expect(screen.queryByText(KEY)).toBeNull()

  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await user.click(screen.getByRole('link', { name: 'Files' }))
  expect(await screen.findByRole('checkbox', { name: BOX })).toHaveProperty('checked', true)
  await user.upload(input(), file('b.key'))
  await uploaded('b.key')
})

test('sends one file after the other, and goes on after one that fails', async () => {
  const releases = ['a.txt', 'b.txt', 'c.txt'].map((name) => hold(uploadOf(name)))
  const user = await openFiles()
  await user.upload(input(), [file('a.txt'), file('b.txt')])
  expect(texts(uploads())).toEqual(['a.txtUploading…', 'b.txtWaiting'])
  expect(told()).toBe('Uploading: 2 files.')
  // More can be added meanwhile.
  await user.upload(input(), file('c.txt'))
  expect(texts(uploads())).toEqual(['a.txtUploading…', 'b.txtWaiting', 'c.txtWaiting'])
  expect(changes()).toHaveLength(1)

  await releases[0]!([
    422,
    { code: 'invalid_file', message: 'The name is too long. Use 100 characters or fewer.' },
  ])
  const alert = screen.getByRole('alert')
  expect(alert.textContent).toBe(
    'The name is too long. Use 100 characters or fewer. Rename it and upload it again.',
  )
  expect(uploads()[0]!.contains(alert)).toBe(true)
  expect(texts(uploads()).slice(1)).toEqual(['b.txtUploading…', 'c.txtWaiting'])
  expect(changes()).toHaveLength(2)

  await releases[1]!([201, stored({ id: 'b', name: 'b.txt' })])
  await releases[2]!([201, stored({ id: 'c', name: 'c.txt' })])
  // The one with the problem stays, because the operator has to do something.
  expect(uploads()).toHaveLength(1)
  expect(uploads()[0]!.contains(alert)).toBe(true)
  expect(told()).toBe('Uploaded: 2 files. Not uploaded: a.txt.')

  // The next ones begin a new list.
  accepts('d.txt')
  await user.upload(input(), file('d.txt'))
  await uploaded('d.txt')
})

test('refuses a file that is too large before it is sent', async () => {
  const sized = (name: string, size: number) =>
    Object.defineProperty(file(name), 'size', { value: size })
  accepts('fits.iso')
  const user = await openFiles()
  await user.upload(input(), [
    sized('large.iso', 20 * 1024 * 1024 + 1),
    sized('fits.iso', 20 * 1024 * 1024),
  ])
  await waitFor(() => expect(told()).toBe('Uploaded: fits.iso. Not uploaded: large.iso.'))
  expect(texts(uploads())).toEqual(['large.isoA file can have at most 20 MB.'])
  expect(changes()).toHaveLength(1)
})

test('says that a file cannot be read any more', async () => {
  const gone = file('gone.txt')
  // What browsers do when a file was changed or moved after it was chosen.
  gone.slice = () => {
    throw new DOMException('gone', 'NotReadableError')
  }
  answer(uploadOf('gone.txt'), () => Promise.reject(new TypeError('Failed to fetch')))
  answer(uploadOf('there.txt'), () => Promise.reject(new TypeError('Failed to fetch')))
  const user = await openFiles()
  await user.upload(input(), [gone, file('there.txt')])
  await screen.findByText(/^This file can no longer be read\./)
  // It is still there when the app is back, so it says what to do then.
  const why = 'The server did not answer. Check that ai-agent-manager is running. Choose it again.'
  await waitFor(() => expect(texts(uploads())[1]).toBe(`there.txt${why}`))
})

test('takes files that are dropped on the page, and refuses a folder by its name', async () => {
  accepts('a.txt')
  accepts('b.txt')
  await openFiles()
  // False: the browser does not open them in the place of the page.
  expect(drop(file('a.txt'), { folder: 'photos' }, file('b.txt'))).toBe(false)
  await waitFor(() => expect(told()).toBe('Uploaded: 2 files. Not uploaded: photos.'))
  expect(texts(uploads())).toEqual([
    'photosThis is a folder. Upload its files, or an archive of it.',
  ])
  expect(changes()).toHaveLength(2)
})

test('shows that files can be dropped, and leaves everything else to the browser', async () => {
  await openFiles()
  const main = screen.getByRole('main')
  const place = () => screen.queryByText('Drop files to upload them')
  const dataTransfer = { types: ['Files'], items: [] }
  expect(fireEvent.dragOver(main, { dataTransfer })).toBe(false)
  expect(place()).not.toBeNull()
  const leaves = (relatedTarget: Element | null) => {
    const event = createEvent.dragLeave(main, { dataTransfer })
    // jsdom has no events for dragging.
    fireEvent(main, Object.defineProperty(event, 'relatedTarget', { value: relatedTarget }))
  }
  leaves(document.body)
  expect(place()).not.toBeNull()
  leaves(null)
  expect(place()).toBeNull()
  fireEvent.dragOver(main, { dataTransfer })
  drop(file('a.txt'))
  expect(place()).toBeNull()
  await act(async () => {})

  const text = { types: ['text/plain'], items: [{ kind: 'string' }] }
  const before = changes().length
  expect(fireEvent.dragOver(main, { dataTransfer: text })).toBe(true)
  expect(fireEvent.drop(main, { dataTransfer: text })).toBe(true)
  expect(changes()).toHaveLength(before)
})

test('shows a list that changes during an upload', async () => {
  const release = hold(uploadOf('a.txt'))
  const user = await openFiles()
  await user.upload(input(), file('a.txt'))
  const plan = stored({ id: 'f2', name: 'plan.md', author: 'agent' })
  answer(FILES, [200, [plan]])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await screen.findByText('plan.md')
  expect(files()).toHaveLength(1)
  expect(texts(uploads())).toEqual(['a.txtUploading…'])

  const saved = stored({ id: 'f3', name: 'a.txt' })
  answer(FILES, [200, [saved, plan]])
  await release([201, saved])
  await waitFor(() => expect(files()).toHaveLength(2))
  await uploaded('a.txt')
})

// A name that is taken

const QUESTION = 'There is already a file with this name.'
const BY_YOU = `${QUESTION} It was added by you, 24 Dec 2026, 21:00.`
const CHANGED = 'It was changed since you were asked.'
const SECRET_TOO = 'It is secret, and the new one will be, too.'

test('asks when the name is taken, and goes on with the others meanwhile', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  accepts('b.txt')
  const user = await openFiles()
  await user.upload(input(), [file('prices.csv'), file('b.txt')])
  await waitFor(() => expect(told()).toBe('Uploaded: b.txt. Needs an answer: prices.csv.'))
  const question = screen.getByRole('group', { name: `prices.csv ${BY_YOU}` })
  expect(uploads()).toHaveLength(1)
  expect(uploads()[0]!.contains(question)).toBe(true)
  expect(buttons(question)).toEqual(['Replace', 'Keep both', 'Skip'])
  // It has not come from a click, so it does not take the focus.
  expect(question.contains(document.activeElement)).toBe(false)
  expect(asksBeforeLeaving()).toBe(true)
  // It waits, also when more files come.
  accepts('c.txt')
  await user.upload(input(), file('c.txt'))
  await waitFor(() => expect(told()).toBe('Uploaded: c.txt. Needs an answer: prices.csv.'))
  screen.getByRole('group', { name: `prices.csv ${BY_YOU}` })
})

test('replaces the file', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  const chosen = file('prices.csv')
  await user.upload(input(), chosen)
  await screen.findByText(QUESTION)
  const release = hold(uploadOf('prices.csv', REPLACE))
  act(() => button('Replace', uploads()[0]!).focus())
  await user.keyboard('{Enter}')
  expect(texts(uploads())).toEqual(['prices.csvUploading…'])
  // The button that had it is gone.
  expect(document.activeElement).toBe(uploads()[0])

  answer(FILES, [200, [stored({ size: 7 })]])
  await release([201, stored({ size: 7 })])
  await waitFor(() => expect(files()[0]!.textContent).toContain('7 bytes'))
  expect(received(uploadOf('prices.csv', REPLACE))).toEqual([chosen])
  // Its row has gone, too.
  await uploaded('prices.csv')
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'Upload' }))
  expect(asksBeforeLeaving()).toBe(false)
})

test('asks about the file as the server has it now, also if the page is behind', async () => {
  answer(uploadOf('prices.csv'), () => {
    const agents = { author: 'agent', secret: true, saved_at: later } as const
    answer(FILES, [200, [stored(agents)]])
    return TAKEN
  })
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByRole('group', {
    name: `prices.csv ${QUESTION} It was added by webmaster, 24 Dec 2026, 21:30. ${SECRET_TOO}`,
  })
})

test('asks again if the file was changed while the question was open', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByText(QUESTION)

  const newer = stored({ author: 'agent', saved_at: later })
  answer(FILES, [200, [newer]])
  answer(uploadOf('prices.csv', REPLACE), TAKEN)
  await user.click(button('Replace', uploads()[0]!))
  // The time can look the same as before.
  await screen.findByRole('group', {
    name: `prices.csv ${QUESTION} ${CHANGED} It was added by webmaster, 24 Dec 2026, 21:30.`,
  })
  expect(document.activeElement).toBe(uploads()[0])

  const SEEN = uploadOf('prices.csv', `&replace=true&seen=${encodeURIComponent(later)}`)
  answer(SEEN, [201, stored()])
  await user.click(button('Replace', uploads()[0]!))
  await uploaded('prices.csv')
  expect(received(SEEN)).toHaveLength(1)
})

test('what takes the place of a secret file is secret, also if that is gone by then', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  answer(FILES, [200, [stored({ secret: true })]])
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByText(QUESTION)

  await agentDeletes()
  const release = hold(uploadOf('prices.csv', `&secret=true${REPLACE}`))
  await user.click(button('Replace', uploads()[0]!))
  expect(texts(uploads())).toEqual(['prices.csv SecretUploading…'])
  const saved = stored({ id: 'f2', secret: true })
  answer(FILES, [200, [saved]])
  await release([201, saved])
  await waitFor(() => expect(files()).toHaveLength(1))
  await uploaded('prices.csv')
  // Not because of what is in it.
  expect(screen.queryByText(KEY)).toBeNull()
})

test('the question and Replace follow a mark that the old file gets meanwhile', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU}` })

  marks(true)
  await user.click(button('Mark as secret', files()[0]!))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU} ${SECRET_TOO}` })
  // The new one only gets the mark with the answer, because this one can still lose it.
  expect(texts(uploads())[0]).toMatch(/^prices\.csvThere is already/)
  marks(false)
  await user.click(button('Let agents read it', files()[0]!))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU}` })
  marks(true)
  await user.click(button('Mark as secret', files()[0]!))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU} ${SECRET_TOO}` })

  await agentDeletes()
  const REST = `&secret=true${REPLACE}`
  answer(uploadOf('prices.csv', REST), [201, stored({ id: 'f2', secret: true })])
  await user.click(button('Replace', uploads()[0]!))
  await uploaded('prices.csv')
  expect(received(uploadOf('prices.csv', REST))).toHaveLength(1)
})

test('what is kept beside a secret file is secret, too', async () => {
  answer(FILES, [200, [stored({ secret: true })]])
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU} ${SECRET_TOO}` })
  const release = hold(uploadOf('prices (2).csv', '&secret=true'))
  await user.click(button('Keep both', uploads()[0]!))
  expect(texts(uploads())).toEqual(['prices (2).csv SecretUploading…'])
  const saved = stored({ id: 'f2', name: 'prices (2).csv', secret: true })
  answer(FILES, [200, [saved, stored({ secret: true })]])
  await release([201, saved])
  await uploaded('prices (2).csv')
  // Not because of what is in it.
  expect(screen.queryByText(KEY)).toBeNull()
})

test.each([
  ['Replace', 'prices.csv', REPLACE],
  ['Keep both', 'prices (2).csv', ''],
])(
  'a mark of the old file also counts after %s, while the upload waits',
  async (answered, name, rest) => {
    answer(uploadOf('prices.csv'), TAKEN)
    const user = await openFiles()
    const release = hold(uploadOf('large.bin'))
    await user.upload(input(), [file('prices.csv'), file('large.bin')])
    await screen.findByText(QUESTION)
    await user.click(button(answered, uploads()[0]!))
    expect(texts(uploads())[0]).toBe(`${name}Waiting`)

    marks(true)
    await user.click(button('Mark as secret', files()[0]!))
    await waitFor(() => expect(texts(uploads())[0]).toBe(`${name} SecretWaiting`))
    await agentDeletes()
    answer(uploadOf(name, `&secret=true${rest}`), [201, stored({ id: 'f2', name, secret: true })])
    await release([201, stored({ id: 'large', name: 'large.bin' })])
    await uploaded('2 files')
  },
)

test('a mark of a newer version of the old file counts, too', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU}` })
  const newer = { author: 'agent', saved_at: later } as const
  answer(FILES, [200, [stored(newer)]])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await within(files()[0]!).findByText(/added by webmaster/)

  marks(true, newer)
  await user.click(button('Mark as secret', files()[0]!))
  // It still asks about the version before, and Replace is only for that one.
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU} ${SECRET_TOO}` })
  marks(false, newer)
  await user.click(button('Let agents read it', files()[0]!))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU}` })
  marks(true, newer)
  await user.click(button('Mark as secret', files()[0]!))
  await screen.findByRole('group', { name: `prices.csv ${BY_YOU} ${SECRET_TOO}` })
  await agentDeletes()
  const saved = stored({ id: 'f2', secret: true })
  answer(uploadOf('prices.csv', `&secret=true${REPLACE}`), [201, saved])
  await user.click(button('Replace', uploads()[0]!))
  await uploaded('prices.csv')
})

test('a list that is behind does not change the question', async () => {
  answer(uploadOf('prices.csv'), () => {
    // It was marked in another window, and the page has not heard of it.
    answer(FILES, [200, [stored({ secret: true })]])
    return TAKEN
  })
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  const name = `prices.csv ${BY_YOU} ${SECRET_TOO}`
  await screen.findByRole('group', { name })
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  hold(FILES)
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await screen.findByRole('group', { name })
})

test('of two uploads with one name, the second one asks about the first', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const first = stored({ size: 5, saved_at: later })
  answer(uploadOf('prices.csv', REPLACE), () => {
    answer(FILES, [200, [first]])
    answer(uploadOf('prices.csv', REPLACE), TAKEN)
    return [201, first]
  })
  const user = await openFiles()
  await user.upload(input(), [file('prices.csv', 'first'), file('prices.csv', 'second')])
  await waitFor(() => expect(screen.getAllByText(QUESTION)).toHaveLength(2))
  await user.click(button('Replace', uploads()[0]!))
  // The row of the first one has gone.
  await waitFor(() => expect(uploads()).toHaveLength(1))
  await user.click(button('Replace', uploads()[0]!))

  await waitFor(() =>
    expect(texts(uploads())).toEqual([
      `prices.csv${QUESTION} ${CHANGED}It was added by you, 24 Dec 2026, 21:30.ReplaceKeep bothSkip`,
    ]),
  )
  expect(received(uploadOf('prices.csv', REPLACE))).toHaveLength(2)

  // The answer before was only about the old one, and nobody was asked about this name.
  answer(uploadOf('prices (2).csv'), () => {
    answer(FILES, [200, [first, stored({ id: 'f2', name: 'prices (2).csv' })]])
    return TAKEN
  })
  await user.click(button('Keep both', uploads()[0]!))
  await screen.findByRole('group', { name: `prices (2).csv ${BY_YOU}` })
  accepts('prices (3).csv')
  await user.click(button('Keep both', uploads()[0]!))
  await uploaded('2 files')
})

test('sends a file again without a question if the name is free by then', async () => {
  answer(uploadOf('a.txt'), () => {
    accepts('a.txt')
    return TAKEN
  })
  const user = await openFiles()
  await user.upload(input(), file('a.txt'))
  await uploaded('a.txt')
  expect(received(uploadOf('a.txt'))).toHaveLength(2)
})

test('does not send a file for ever whose name the page cannot find', async () => {
  answer(uploadOf('a.txt'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('a.txt'))
  await waitFor(() => expect(texts(uploads())).toEqual([`a.txt${QUESTION}`]))
  screen.getByRole('alert')
  expect(received(uploadOf('a.txt'))).toHaveLength(2)
})

test('says why it could not look which file has the name', async () => {
  const user = await openFiles()
  answer(uploadOf('prices.csv'), () => {
    answer(FILES, WENT_WRONG)
    return TAKEN
  })
  accepts('b.txt')
  await user.upload(input(), [file('prices.csv'), file('b.txt')])
  await waitFor(() => expect(told()).toBe('Uploaded: b.txt. Not uploaded: prices.csv.'))
  expect(texts(uploads())).toEqual(['prices.csvSomething went wrong.'])
})

test('keeps both under a free name, and asks again if that is taken, too', async () => {
  answer(FILES, [200, [stored(), stored({ id: 'f2', name: 'Prices (2).csv' })]])
  answer(uploadOf('prices.csv', '&secret=true'), TAKEN)
  // The list on the page does not have it yet.
  answer(uploadOf('prices (3).csv', '&secret=true'), () => {
    const third = stored({ id: 'f3', name: 'prices (3).csv' })
    answer(FILES, [200, [third, stored(), stored({ id: 'f2', name: 'Prices (2).csv' })]])
    return TAKEN
  })
  accepts('prices (4).csv', { secret: true }, '&secret=true')
  const user = await openFiles()
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  await user.upload(input(), file('prices.csv', 'the content'))
  await screen.findByText(QUESTION)
  await user.click(button('Keep both', uploads()[0]!))
  await screen.findByRole('group', { name: `prices (3).csv ${BY_YOU}` })
  expect(document.activeElement).toBe(uploads()[0])
  await user.click(button('Keep both', uploads()[0]!))
  await uploaded('prices (4).csv')
  const [sent] = received(uploadOf('prices (4).csv', '&secret=true')) as [File]
  expect(await sent.text()).toBe('the content')
})

test('skips the file, and keeps the focus near', async () => {
  const names = ['a.txt', 'b.txt']
  answer(FILES, [200, [stored(), ...names.map((name) => stored({ id: name, name }))]])
  for (const name of names) answer(uploadOf(name), TAKEN)
  const user = await openFiles()
  await user.upload(input(), names.map((name) => file(name)))
  await waitFor(() => expect(screen.getAllByText(QUESTION)).toHaveLength(2))
  await user.click(button('Skip', uploads()[0]!))
  expect(uploads()).toHaveLength(1)
  expect(document.activeElement).toBe(uploads()[0])
  await user.click(button('Skip', uploads()[0]!))
  expect(uploads()).toHaveLength(0)
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'Upload' }))
  expect(changes()).toHaveLength(2)
  expect(asksBeforeLeaving()).toBe(false)
  expect(told()).toBe('')
})

// The box Secret, while files are not sent yet

test('a ticked box counts for the files that still wait', async () => {
  const release = hold(uploadOf('a.txt'))
  const user = await openFiles()
  await user.upload(input(), [file('a.txt'), file('passwords.txt'), file('c.txt')])
  const box = screen.getByRole('checkbox', { name: BOX })
  await user.click(box)
  // The first one is on its way, and gets its mark afterwards.
  expect(texts(uploads())).toEqual([
    'a.txtUploading…, then marked as secret',
    'passwords.txt SecretWaiting',
    'c.txt SecretWaiting',
  ])

  // This changes nothing for them.
  await user.click(box)
  await user.upload(input(), file('d.txt'))
  expect(texts(uploads())[1]).toBe('passwords.txt SecretWaiting')
  for (const name of ['passwords.txt', 'c.txt']) {
    answer(uploadOf(name, '&secret=true'), [201, stored({ id: name, name, secret: true })])
  }
  answer(uploadOf('d.txt'), [201, stored({ id: 'd', name: 'd.txt' })])
  marks(true, { id: 'a', name: 'a.txt' })
  await release([201, stored({ id: 'a', name: 'a.txt' })])
  await uploaded('4 files')
  expect(received('PUT /api/files/a/secret')).toEqual([{ secret: true }])
})

/** Ticks the box while `a.txt` is on its way, which the server then has as not secret. */
async function tickWhileSending() {
  const release = hold(uploadOf('a.txt'))
  const user = await openFiles()
  await user.upload(input(), file('a.txt'))
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  const saved = stored({ id: 'f2', name: 'a.txt' })
  answer(FILES, [200, [saved, stored()]])
  await release([201, saved])
  return user
}
const SECRET2 = 'PUT /api/files/f2/secret'

test('a file gets the mark of a box that was ticked while it was on its way', async () => {
  const release = hold(SECRET2)
  await tickWhileSending()
  await waitFor(() => expect(received(SECRET2)).toEqual([{ secret: true }]))
  // Agents can still read it.
  expect(texts(uploads())).toEqual(['a.txtUploading…, then marked as secret'])
  expect(told()).toBe('Uploading: a.txt.')
  expect(asksBeforeLeaving()).toBe(true)

  const marked = stored({ id: 'f2', name: 'a.txt', secret: true })
  answer(FILES, [200, [marked, stored()]])
  await release([200, marked])
  await uploaded('a.txt')
  expect(files()[0]!.textContent).toMatch(/^a\.txt Secret/)
  // Not because of what is in it.
  expect(screen.queryByText(KEY)).toBeNull()
  expect(asksBeforeLeaving()).toBe(false)
  // Whatever becomes of it.
  await agentDeletes()
  await uploaded('a.txt')
})

test('has a row for what is uploaded only while there is no list that has it', async () => {
  answer(FILES, WENT_WRONG)
  const user = open('/agents/1/files')
  await screen.findByText('Something went wrong.')
  const release = hold(uploadOf('a.txt'))
  await user.upload(input(), file('a.txt'))
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  answer(SECRET2, [200, stored({ id: 'f2', name: 'a.txt', secret: true })])
  await release([201, stored({ id: 'f2', name: 'a.txt' })])
  await waitFor(() => expect(texts(uploads())).toEqual(['a.txt SecretUploaded']))
  answer(FILES, [200, [stored({ id: 'f2', name: 'a.txt', secret: true })]])
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  await uploaded('a.txt')
})

test('does not mark a file afterwards that the server has made secret by itself', async () => {
  const release = hold(uploadOf('.env'))
  const user = await openFiles()
  await user.upload(input(), file('.env'))
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  const saved = stored({ id: 'f2', name: '.env', secret: true })
  answer(FILES, [200, [saved, stored()]])
  await release([201, saved])
  await screen.findByText(KEY)
  expect(uploads()).toEqual([])
  expect(changes()).toHaveLength(1)
})

test('a file gets the mark that the old one got while it was on its way', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByText(QUESTION)
  const release = hold(uploadOf('prices.csv', REPLACE))
  await user.click(button('Replace', uploads()[0]!))
  marks(true)
  await user.click(button('Mark as secret', files()[0]!))
  await within(files()[0]!).findByText('Secret')
  // So the server has no mark any more that it could give to the new one.
  await agentDeletes()
  marks(true, { id: 'f2' })
  await release([201, stored({ id: 'f2' })])
  await uploaded('prices.csv')
  expect(received(SECRET2)).toEqual([{ secret: true }])
})

test('says that agents can read a file that did not get its mark afterwards', async () => {
  answer(SECRET2, WENT_WRONG)
  const user = await tickWhileSending()
  const alert = await within(uploads()[0]!).findByRole('alert')
  expect(alert.textContent).toBe(
    'Agents can read this file, because it could not be marked as secret. Press Mark as secret.',
  )
  expect(texts(uploads())[0]).toMatch(/^a\.txtUploaded/)
  expect(asksBeforeLeaving()).toBe(false)

  // Until the operator marks it in the list.
  marks(true, { id: 'f2', name: 'a.txt' })
  await user.click(button('Mark as secret', files()[0]!))
  await uploaded('a.txt')
})

test('says so no more when that file is deleted', async () => {
  answer(SECRET2, WENT_WRONG)
  await tickWhileSending()
  await within(uploads()[0]!).findByRole('alert')
  await agentDeletes()
  expect(uploads()).toEqual([])
})

test('says nothing about the mark of a file that is gone by then', async () => {
  // The page has not heard yet that it was deleted.
  answer(SECRET2, NOT_THERE)
  await tickWhileSending()
  await uploaded('a.txt')
  expect(received(SECRET2)).toHaveLength(1)
  expect(screen.queryByRole('alert')).toBeNull()
})

test.each(['before it asks', 'before it asks, and not any more', 'while it asks'])(
  'a ticked box counts for a file whose name was taken, ticked %s',
  async (when) => {
    const release = hold(uploadOf('prices.csv'))
    const user = await openFiles()
    await user.upload(input(), file('prices.csv'))
    const click = () => user.click(screen.getByRole('checkbox', { name: BOX }))
    if (when !== 'while it asks') await click()
    if (when === 'before it asks, and not any more') await click()
    // It goes as it was sent.
    const then = when === 'while it asks' ? '' : ', then marked as secret'
    expect(texts(uploads())).toEqual([`prices.csvUploading…${then}`])
    await release(TAKEN)
    await screen.findByText(QUESTION)
    if (when === 'while it asks') await click()
    expect(texts(uploads())[0]).toMatch(/^prices\.csv SecretThere is already/)

    const kept = stored({ id: 'f2', name: 'prices (2).csv', secret: true })
    answer(uploadOf('prices (2).csv', '&secret=true'), [201, kept])
    await user.click(button('Keep both', uploads()[0]!))
    await uploaded('prices (2).csv')
  },
)

test('a ticked box counts for a file that takes the place of another one', async () => {
  answer(uploadOf('prices.csv'), TAKEN)
  const user = await openFiles()
  await user.upload(input(), file('prices.csv'))
  await screen.findByText(QUESTION)
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  answer(uploadOf('prices.csv', `&secret=true${REPLACE}`), () => {
    answer(FILES, [200, [stored({ secret: true })]])
    return [201, stored({ secret: true })]
  })
  await user.click(button('Replace', uploads()[0]!))
  await uploaded('prices.csv')
})

test('says while files are held over the page that they will be secret', async () => {
  const user = await openFiles()
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  const dataTransfer = { types: ['Files'], items: [] }
  fireEvent.dragOver(screen.getByRole('main'), { dataTransfer })
  screen.getByText('Drop files to upload them as secret')
})

// Keys that the server has recognised

test('says that a file looks like a key, and lets agents read it', async () => {
  accepts('.env', { secret: true })
  const user = await openFiles()
  await user.upload(input(), file('.env'))
  const note = await screen.findByText(KEY)
  expect(files()[0]!.contains(note)).toBe(true)
  within(files()[0]!).getByText('Secret')
  expect(uploads()).toEqual([])
  expect(told()).toBe('Uploaded: .env. Looks like a key, so agents cannot read it: .env.')

  answer('PUT /api/files/id of .env/secret', () => {
    answer(FILES, [200, [stored({ id: 'id of .env', name: '.env' }), stored()]])
    return [200, stored({ id: 'id of .env', name: '.env' })]
  })
  await user.click(button('Let agents read it', files()[0]!))
  await waitFor(() => expect(buttons(files()[0]!)).toEqual(['Mark as secret', 'Delete']))
  expect(screen.queryByText(KEY)).toBeNull()

  // Marked in another window. This one knows neither why nor what was there before.
  answer(FILES, [200, [stored({ id: 'id of .env', name: '.env', secret: true }), stored()]])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await within(files()[0]!).findByText('Secret')
  expect(screen.queryByText(KEY)).toBeNull()
  expect(screen.queryByText(STAYS)).toBeNull()
  await user.click(button('Let agents read it', files()[0]!))
  await waitFor(() => expect(buttons(files()[0]!)).toEqual(['Mark as secret', 'Delete']))

  // The next mark is one of the operator.
  answer('PUT /api/files/id of .env/secret', () => {
    answer(FILES, [200, [stored({ id: 'id of .env', name: '.env', secret: true }), stored()]])
    return [200, stored({ id: 'id of .env', name: '.env', secret: true })]
  })
  await user.click(button('Mark as secret', files()[0]!))
  await screen.findByText(STAYS)
  expect(screen.queryByText(KEY)).toBeNull()
})

test('says again that it looks like a key when it is uploaded again', async () => {
  const env = (fields: Partial<StoredFile>) => stored({ name: '.env', ...fields })
  const has = (one: StoredFile, status = 200): [number, unknown] => {
    answer(FILES, [200, [one, stored({ id: 'f2' })]])
    return [status, one]
  }
  answer(uploadOf('.env'), () => has(env({ secret: true }), 201))
  answer(SECRET, () => has(env({})))
  const user = await openFiles()
  await user.upload(input(), file('.env'))
  await screen.findByText(KEY)
  await user.click(button('Let agents read it', files()[0]!))
  await waitFor(() => expect(screen.queryByText(KEY)).toBeNull())

  answer(uploadOf('.env'), TAKEN)
  answer(uploadOf('.env', REPLACE), () => has(env({ secret: true, saved_at: later }), 201))
  await user.upload(input(), file('.env'))
  await screen.findByText(QUESTION)
  await user.click(button('Replace', uploads()[0]!))
  await screen.findByText(KEY)
  expect(screen.queryByText(STAYS)).toBeNull()
})

test('says so only right after the upload', async () => {
  accepts('.env', { secret: true })
  const user = await openFiles()
  await user.upload(input(), file('.env'))
  await screen.findByText(KEY)
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await screen.findByText('Secret')
  expect(screen.queryByText(KEY)).toBeNull()
})

test('a file that takes the place of a secret one is secret for that reason', async () => {
  answer(uploadOf('PRICES.csv'), TAKEN)
  const release = hold(uploadOf('PRICES.csv', REPLACE))
  const user = await openFiles()
  await user.upload(input(), file('PRICES.csv'))
  await screen.findByText(QUESTION)
  await user.click(button('Replace', uploads()[0]!))
  // Marked in another window, just before the server has all of the new one.
  answer(FILES, [200, [stored({ secret: true })]])
  streamSends({ type: 'file.changed', agent_id: '1' })
  await within(files()[0]!).findByText('Secret')
  const saved = stored({ name: 'PRICES.csv', secret: true, saved_at: later })
  answer(FILES, [200, [saved]])
  await release([201, saved])
  await waitFor(() => expect(files()[0]!.textContent).toMatch(/^PRICES\.csv Secret/))
  expect(screen.queryByText(KEY)).toBeNull()
})

// Uploads and other pages

test('goes on while the operator is on another page, and shows it afterwards', async () => {
  const releases = ['a.txt', 'b.txt'].map((name) => hold(uploadOf(name)))
  const user = await openFiles()
  await user.upload(input(), [file('a.txt'), file('b.txt')])
  expect(asksBeforeLeaving()).toBe(true)

  await user.click(screen.getByRole('link', { name: 'Settings' }))
  expect(asksBeforeLeaving()).toBe(true)
  await releases[0]!(WENT_WRONG)
  expect(received(uploadOf('b.txt'))).toHaveLength(1)
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await screen.findByText('Something went wrong.')
  expect(texts(uploads())[1]).toBe('b.txtUploading…')

  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await releases[1]!([201, stored({ id: 'b', name: 'b.txt' })])
  expect(asksBeforeLeaving()).toBe(false)
  await user.click(screen.getByRole('link', { name: 'Files' }))
  // The first one was seen.
  await screen.findByText('prices.csv')
  await uploaded('b.txt')
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await screen.findByText('prices.csv')
  expect(uploads()).toEqual([])
  expect(told()).toBe('')
})

test('the uploads of one agent are not on the page of another', async () => {
  answer('GET /api/agents', [200, [agent(), agent({ id: '2', name: 'writer' })]])
  answer('GET /api/agents/2/files', [200, []])
  const release = hold(uploadOf('a.txt'))
  const user = await openFiles()
  await user.upload(input(), file('a.txt'))

  await user.click(screen.getByRole('link', { name: /^writer/ }))
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await screen.findByText('There are no files yet.')
  expect(uploads()).toEqual([])
  // That page has nothing to wait for.
  answer('POST /api/agents/2/files?name=z.txt', [201, stored({ id: 'z', name: 'z.txt' })])
  await user.upload(input(), file('z.txt'))
  await uploaded('z.txt')
  await release([201, stored({ id: 'a', name: 'a.txt' })])
  await uploaded('z.txt')
})

test('goes on after a new login', async () => {
  answer(uploadOf('a.txt'), LOGGED_OUT)
  answer('POST /api/login', [204])
  const user = await openFiles()
  await user.upload(input(), [file('a.txt'), file('b.txt')])
  const password = await screen.findByLabelText('Password')
  expect(changes()).toHaveLength(1)
  expect(asksBeforeLeaving()).toBe(true)

  accepts('a.txt')
  accepts('b.txt')
  await user.type(password, 'secret{Enter}')
  await screen.findByRole('checkbox', { name: BOX })
  await uploaded('2 files')
})

test('goes on after a new login on whichever page the operator is', async () => {
  const release = hold(uploadOf('a.txt'))
  answer('POST /api/login', [204])
  const user = await openFiles()
  await user.upload(input(), [file('a.txt'), file('b.txt')])
  // The server has not taken the first one, so this counts for it, too, also without the
  // tick later.
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  await user.click(screen.getByRole('checkbox', { name: BOX }))
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await release(LOGGED_OUT)
  const password = await screen.findByLabelText('Password')
  accepts('a.txt', { secret: true }, '&secret=true')
  accepts('b.txt', { secret: true }, '&secret=true')
  await user.type(password, 'secret{Enter}')

  await waitFor(() => expect(received(uploadOf('b.txt', '&secret=true'))).toHaveLength(1))
  expect(window.location.pathname).toBe('/agents/1/settings')
  await waitFor(() => expect(asksBeforeLeaving()).toBe(false))
  await user.click(screen.getByRole('link', { name: 'Files' }))
  await uploaded('2 files')
})

test('a logout ends the uploads', async () => {
  const release = hold(uploadOf('a.txt'))
  answer('POST /api/logout', [204])
  const user = await openFiles()
  await user.upload(input(), [file('a.txt'), file('b.txt')])
  await user.click(screen.getByRole('button', { name: 'Log out' }))
  await screen.findByLabelText('Password')
  expect(asksBeforeLeaving()).toBe(false)
  await release([201, stored({ id: 'a', name: 'a.txt' })])
  expect(received(uploadOf('b.txt'))).toEqual([])
})

// An archived agent

test('the files of an archived agent can only be downloaded', async () => {
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  answer(FILES, [200, [stored(), stored({ id: 'f2', name: 'a.key', secret: true })]])
  await openFiles()
  screen.getByText(/^This agent is archived\. You can download its files\./)
  expect(screen.queryByRole('checkbox')).toBeNull()
  expect(within(screen.getByRole('main')).queryAllByRole('button')).toEqual([])
  expect(input()).toBeNull()
  for (const item of files()) within(item).getByRole('link', { name: 'Download' })
  // The browser does with them what it always does.
  expect(drop(file('a.txt'))).toBe(true)
  await act(async () => {})
  expect(changes()).toEqual([])
})

test('says what was not uploaded when the agent was archived meanwhile', async () => {
  const release = hold(uploadOf('a.txt'))
  const user = await openFiles()
  await user.upload(input(), file('a.txt'))
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  streamSends({ type: 'agent.changed', agent_id: '1' })
  await screen.findByText(/^This agent is archived\./)
  expect(screen.queryByRole('button', { name: 'Upload' })).toBeNull()

  const why = 'Restore this agent before changing its files.'
  await release([409, { code: 'archived', message: why }])
  expect(texts(uploads())).toEqual([`a.txt${why}`])
  expect(asksBeforeLeaving()).toBe(false)
})
