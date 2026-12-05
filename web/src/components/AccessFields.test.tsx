import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState } from 'react'
import { expect, test } from 'vitest'
import { ApiError } from '../api.ts'
import { access, isBefore } from '../testing.tsx'
import {
  AccessFields,
  type AccessFieldsProps,
  type AccessForm,
  toAccess,
  toAccessForm,
} from './AccessFields.tsx'

/** What the form has now. */
let form: AccessForm

type Given = Partial<Omit<AccessFieldsProps, 'value' | 'onChange'>>

function Form({ start, ...given }: Given & { start: AccessForm }) {
  const [value, setValue] = useState(start)
  form = value
  return (
    <AccessFields
      value={value}
      onChange={(change) => setValue((value) => ({ ...value, ...change }))}
      {...given}
    />
  )
}

function show(fields: Partial<AccessForm> = {}, given: Given = {}) {
  const start = { ...toAccessForm(access()), ...fields }
  const { rerender } = render(<Form start={start} {...given} />)
  return {
    user: userEvent.setup(),
    /** Gives the fields something else, and leaves what they have. */
    give: (given: Given) => rerender(<Form start={start} {...given} />),
  }
}

function choice(group: string, name: string) {
  return within(screen.getByRole('group', { name: group })).getByRole<HTMLInputElement>('radio', {
    name,
  })
}

/** What a screen reader says about an element after its name. */
function descriptionOf(element: HTMLElement) {
  const ids = element.getAttribute('aria-describedby')?.split(' ') ?? []
  const texts = ids.map((id) => {
    const text = document.getElementById(id)!
    // Paragraphs are apart from each other.
    return [...text.children].map((child) => child.textContent).join(' ') || text.textContent
  })
  return texts.join(' ')
}

function refused(field: string, message: string) {
  return new ApiError(422, 'invalid_access', message, { code: 'invalid_access', message, field })
}

const PLAN =
  'Runs programs in a closed space on this computer. It sees the folders below and the files ' +
  'of this agent and of General, but no secret ones. It sees nothing else of yours. Uses more ' +
  'of your plan, because each command is one more request to Claude.'
const RISK =
  'A page with a hidden instruction can bring an agent to send out what it knows: its notes ' +
  'and files, everything in General, your conversations with it, the files in its folders and ' +
  'what it installed, such as its keys. It never gets secret files.'
const LIST = 'A list makes this harder, not impossible. Search needs All public sites.'

const REACHES =
  'Every agent reads what this agent writes there. If a page or a file fools this one, it can ' +
  'reach the others that way.'

test('first asks whether the agent may add to General, and says what that means', async () => {
  // It needs nothing that this computer could lack.
  const { user } = show({}, { system: { commands: 'Bubblewrap is missing.', browser: false, documents: [] } })
  const general = screen.getByRole<HTMLInputElement>('checkbox', { name: 'May add to General' })
  expect(general.checked).toBe(false)
  expect(descriptionOf(general)).toBe(REACHES)
  const commands = screen.getByRole('group', { name: 'Commands' })
  expect(isBefore(general, commands)).toBe(true)

  await user.tab()
  expect(document.activeElement).toBe(general)
  await user.keyboard(' ')
  expect(general.checked).toBe(true)
  expect(toAccess(form)).toMatchObject({ general: true, commands: false })

  await user.click(general)
  expect(toAccess(form).general).toBe(false)
})

test('turns commands on and off, and says what they do', async () => {
  const { user } = show({}, { system: { commands: null, browser: true, documents: [] } })
  expect(choice('Commands', 'Off').checked).toBe(true)
  expect(descriptionOf(screen.getByRole('group', { name: 'Commands' }))).toBe(PLAN)

  await user.click(choice('Commands', 'On'))
  expect(choice('Commands', 'On').checked).toBe(true)
  expect(form.commands).toBe(true)

  await user.click(choice('Commands', 'Off'))
  expect(form.commands).toBe(false)
})

test('says why commands cannot be turned on', async () => {
  const reason = 'Bubblewrap is missing. Install the package bubblewrap.'
  const { user } = show({}, { system: { commands: reason, browser: false, documents: [] } })

  expect(choice('Commands', 'On').disabled).toBe(true)
  expect(descriptionOf(screen.getByRole('group', { name: 'Commands' }))).toContain(reason)
  await user.click(choice('Commands', 'On'))
  expect(form.commands).toBe(false)
})

test('can still turn commands off when they no longer work', async () => {
  const { user } = show(
    { commands: true },
    { system: { commands: 'Bubblewrap is missing.', browser: false, documents: [] } },
  )
  expect(choice('Commands', 'On').checked).toBe(true)

  await user.click(choice('Commands', 'Off'))

  expect(form.commands).toBe(false)
})

test('has a working folder, and says what happens there', async () => {
  const { user, give } = show({ commands: true })
  const folder = screen.getByLabelText('Working folder')
  expect(folder).toHaveProperty('value', '~/Agents/webmaster')
  expect(descriptionOf(folder)).toBe(
    'The agent reads, changes and deletes files here. The app cannot undo that.',
  )
  expect(screen.queryByText('This folder already has files.')).toBeNull()

  give({ hasFiles: true })
  screen.getByText('This folder already has files.')

  await user.clear(folder)
  await user.type(folder, '~/Projects/shop')
  expect(form.work_dir).toBe('~/Projects/shop')
})

test('asks for sites only if the internet is limited to them, and says what that means', async () => {
  const { user } = show()
  const internet = screen.getByRole('group', { name: 'Internet' })
  expect(choice('Internet', 'None').checked).toBe(true)
  expect(screen.queryByLabelText('Sites')).toBeNull()
  expect(descriptionOf(internet)).toBe('')

  await user.click(choice('Internet', 'Only these sites'))
  await user.type(screen.getByLabelText('Sites'), 'example.com, docs.example.org')
  expect(form).toMatchObject({ internet: 'sites', sites: 'example.com, docs.example.org' })
  expect(descriptionOf(internet)).toBe(`${RISK} ${LIST}`)

  await user.click(choice('Internet', 'All public sites'))
  expect(form.internet).toBe('public')
  expect(screen.queryByLabelText('Sites')).toBeNull()
  expect(descriptionOf(internet)).toBe(RISK)

  // A look at another choice does not lose the list.
  await user.click(choice('Internet', 'Only these sites'))
  expect(screen.getByLabelText('Sites')).toHaveProperty('value', 'example.com, docs.example.org')
})

test('sends sites that are separated by commas or lines', () => {
  const start = toAccessForm(access({ sites: ['example.com', 'example.org:22'] }))
  expect(start.sites).toBe('example.com, example.org:22')

  const sites = ' https://Example.com/path,docs.example.org\n\n example.net:22 ,\n'
  expect(toAccess({ ...start, sites }).sites).toEqual([
    'https://Example.com/path',
    'docs.example.org',
    'example.net:22',
  ])
})

test('adds, changes and removes folders', async () => {
  const { user } = show({ commands: true })
  const group = screen.getByRole('group', { name: 'More folders' })
  expect(descriptionOf(group)).toBe(
    'Changes are made at once in the real folder. Give only folders that are in Git or have a ' +
      'copy elsewhere. In a Git repository, the agent changes files and you commit. Files that ' +
      'the agent changed can run with your rights when you build, open or commit something ' +
      'there. Look at the changes before you do.',
  )

  const add = screen.getByRole('button', { name: 'Add a folder' })
  await user.click(add)
  expect(document.activeElement).toBe(screen.getByLabelText('Folder 1'))
  await user.keyboard('~/Projects/shop')
  await user.selectOptions(screen.getByLabelText('Use of folder 1'), 'Read and change')
  await user.click(add)
  expect(document.activeElement).toBe(screen.getByLabelText('Folder 2'))
  await user.keyboard('~/Documents/prices')
  const [shop, prices] = [
    { path: '~/Projects/shop', change: true },
    // Without a choice, the agent can only read.
    { path: '~/Documents/prices', change: false },
  ]
  expect(form.folders).toEqual([shop, prices])

  await user.selectOptions(screen.getByLabelText('Use of folder 1'), 'Read')
  expect(form.folders).toEqual([{ ...shop, change: false }, prices])
  await user.click(screen.getByRole('button', { name: 'Remove folder 1' }))
  expect(form.folders).toEqual([prices])
})

test('shows a long path on several lines, but keeps it in one', async () => {
  const { user } = show({ folders: [{ path: '~/a', change: false }] })
  for (const label of ['Working folder', 'Folder 1']) {
    const path = screen.getByLabelText<HTMLTextAreaElement>(label)
    // An input would cut it.
    expect(path.tagName).toBe('TEXTAREA')
    await user.clear(path)
    await user.type(path, '~/b{Enter}/c')
    await user.paste('\n/d\n')
    expect(path.value).toBe('~/b/c/d')
  }
  expect(form).toMatchObject({ work_dir: '~/b/c/d', folders: [{ path: '~/b/c/d' }] })
})

test('leaves out a folder without a path', () => {
  const folders = [
    { path: ' ', change: true },
    { path: ' ~/Projects/shop ', change: true },
  ]
  expect(toAccess({ ...toAccessForm(access()), folders }).folders).toEqual([
    { path: '~/Projects/shop', change: true },
  ])
})

const THREE = ['~/a', '~/b', '~/c'].map((path) => ({ path, change: false }))

test('a double click adds or removes one folder', async () => {
  const { user } = show({ folders: THREE })

  await user.dblClick(screen.getByRole('button', { name: 'Remove folder 2' }))
  expect(form.folders.map(({ path }) => path)).toEqual(['~/a', '~/c'])

  await user.dblClick(screen.getByRole('button', { name: 'Add a folder' }))
  expect(form.folders.map(({ path }) => path)).toEqual(['~/a', '~/c', ''])
})

test('keeps the focus at the place of a folder that is removed', async () => {
  const { user } = show({ folders: THREE })
  const remove = (row: number) =>
    user.click(screen.getByRole('button', { name: `Remove folder ${row}` }))
  const rows = () => screen.getAllByRole('listitem')

  await remove(2)
  expect(document.activeElement).toBe(rows()[1])
  await remove(2)
  expect(document.activeElement).toBe(rows()[0])
  await remove(1)
  expect(form.folders).toEqual([])
  expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Add a folder' }))
})

test('says that folders do nothing without commands', async () => {
  const { user } = show({ folders: [{ path: '~/a', change: true }] })
  const reason = 'Folders are used only with Commands.'
  const places = () => [
    screen.getByLabelText('Working folder'),
    screen.getByRole('group', { name: 'More folders' }),
  ]
  for (const place of places()) expect(descriptionOf(place)).toContain(reason)
  screen.getByLabelText('Folder 1')

  await user.click(choice('Commands', 'On'))

  for (const place of places()) expect(descriptionOf(place)).not.toContain(reason)
})

test.each([
  ['sites', 'home is not a site. Write a name such as example.com.', () => screen.getByLabelText('Sites')],
  ['work_dir', 'This is your home folder.', () => screen.getByLabelText('Working folder')],
  ['folders', '"~/a" is a link.', () => screen.getByRole('group', { name: 'More folders' })],
])('shows an error at the field %s, which gets the focus', (field, message, find) => {
  const { give } = show({ internet: 'sites', folders: [{ path: '~/a', change: false }] })

  give({ error: refused(field, message) })

  expect(screen.getByRole('alert').textContent).toBe(message)
  expect(document.activeElement).toBe(find())
  expect(descriptionOf(find())).toContain(message)
})

test('says why a stored folder cannot be used as long as it is that one', async () => {
  const problems = { '~/Agents/webmaster': 'It is gone.', '~/a': 'It is a link.' }
  const folders = [
    { path: '~/b', change: false },
    { path: '~/a', change: false },
  ]
  const { user, give } = show({ commands: true, folders }, { problems })
  const fields = ['Working folder', 'Folder 2']
  const [work_dir, second] = fields.map((name) => screen.getByLabelText(name))
  expect(descriptionOf(work_dir!)).toContain('It is gone.')
  expect(descriptionOf(second!)).toBe('It is a link.')

  // What was refused now is newer.
  give({ problems, error: refused('work_dir', 'It cannot be created.') })
  expect(descriptionOf(work_dir!)).toContain('It cannot be created.')
  expect(screen.queryByText('It is gone.')).toBeNull()

  // The rows move, and each reason with its own.
  await user.click(screen.getByRole('button', { name: 'Remove folder 1' }))
  expect(descriptionOf(screen.getByLabelText('Folder 1'))).toBe('It is a link.')
  give({ problems })
  await user.type(work_dir!, '-new')
  await user.type(screen.getByLabelText('Folder 1'), 'b')
  expect(screen.queryByText('It is gone.')).toBeNull()
  expect(screen.queryByText('It is a link.')).toBeNull()
})

// Every object of JavaScript has these, too.
test.each(['constructor', 'toString', '__proto__'])(
  'takes %s for a folder like any other',
  async (name) => {
    const { user } = show({ commands: true, work_dir: '', folders: [{ path: '', change: false }] })

    for (const field of ['Working folder', 'Folder 1']) {
      const input = screen.getByLabelText(field)
      const before = descriptionOf(input)
      await user.type(input, name)
      expect(input).toHaveProperty('value', name)
      expect(descriptionOf(input)).toBe(before)
    }
  },
)

test('makes hidden characters visible in an error at a field', () => {
  const { give } = show()

  give({ error: refused('folders', 'The link is in "~/a\u202eb\u3164c".') })

  expect(screen.getByRole('alert').textContent).toBe('The link is in "~/a⟨U+202E⟩b⟨U+3164⟩c".')
})

test('shows a refused site also when the sites are not in use', () => {
  const { give } = show({ sites: 'home' })
  expect(screen.queryByLabelText('Sites')).toBeNull()

  give({ error: refused('sites', 'home is not a site.') })

  expect(document.activeElement).toBe(screen.getByLabelText('Sites'))
})

test('leaves an error that is not about a field to the form around it', () => {
  const { give } = show()

  give({ error: new ApiError(500, 'io', 'A file or database operation failed.') })

  expect(screen.queryByRole('alert')).toBeNull()
  expect(document.activeElement).toBe(document.body)
})

test('does not take the focus for an error from before', () => {
  show({}, { error: refused('work_dir', 'This is your home folder.') })

  screen.getByText('This is your home folder.')
  expect(document.activeElement).toBe(document.body)
})

test('says next to each setting that it is not saved yet, as long as that is so', async () => {
  const folders = [{ path: '~/shop', change: false }]
  const { user, give } = show({ folders }, { saved: toAccessForm(access({ folders })) })
  const UNSAVED = 'Not saved yet.'
  const general = screen.getByRole('checkbox', { name: 'May add to General' })
  const commands = screen.getByRole('group', { name: 'Commands' })
  const work = screen.getByLabelText('Working folder')
  const internet = screen.getByRole('group', { name: 'Internet' })
  const more = screen.getByRole('group', { name: 'More folders' })
  const all = [general, commands, work, internet, more]
  /** Those of which a screen reader says so. */
  const unsaved = () => all.filter((one) => descriptionOf(one).includes(UNSAVED))
  expect(screen.queryByText(UNSAVED)).toBeNull()
  expect(unsaved()).toEqual([])

  await user.click(general)
  expect(unsaved()).toEqual([general])
  // Said at once, too.
  expect(screen.getByText(UNSAVED).closest('[role=status]')).not.toBeNull()
  await user.click(choice('Commands', 'On'))
  await user.type(work, '-new')
  await user.click(choice('Internet', 'Only these sites'))
  await user.selectOptions(screen.getByLabelText('Use of folder 1'), 'change')
  expect(unsaved()).toEqual(all)
  expect(screen.getAllByText(UNSAVED)).toHaveLength(5)

  await user.click(general)
  await user.click(choice('Internet', 'None'))
  expect(unsaved()).toEqual([commands, work, more])
  give({ saved: form })
  expect(unsaved()).toEqual([])
  expect(screen.queryByText(UNSAVED)).toBeNull()
})

test('says at Internet that the sites are not saved yet, also if they are out of view', async () => {
  const saved = toAccessForm(access({ internet: 'sites', sites: ['a.com'] }))
  const { user } = show(saved, { saved })
  await user.type(screen.getByLabelText('Sites'), ', b.com')
  within(screen.getByRole('group', { name: 'Internet' })).getByText('Not saved yet.')
  // A folder without a path is not sent, so there is nothing to save.
  await user.click(screen.getByRole('button', { name: 'Add a folder' }))
  expect(screen.getAllByText('Not saved yet.')).toHaveLength(1)
})

test('shows the values without a way to change them', () => {
  const folders = [{ path: '~/Projects/shop', change: true }]
  show(
    { general: true, commands: true, internet: 'sites', sites: 'example.com', folders },
    { readOnly: true },
  )

  const general = screen.getByRole('checkbox', { name: 'May add to General' })
  expect(general).toMatchObject({ checked: true, disabled: true })

  for (const radio of screen.getAllByRole('radio')) expect(radio).toHaveProperty('disabled', true)
  expect(choice('Commands', 'On').checked).toBe(true)
  for (const label of ['Working folder', 'Sites', 'Folder 1']) {
    expect(screen.getByLabelText(label)).toHaveProperty('readOnly', true)
  }
  expect(screen.getByLabelText('Use of folder 1')).toHaveProperty('disabled', true)
  expect(screen.queryByRole('button')).toBeNull()
})
