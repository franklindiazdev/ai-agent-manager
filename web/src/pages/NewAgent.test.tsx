import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import type { UserEvent } from '@testing-library/user-event'
import { expect, test } from 'vitest'
import {
  LOGGED_OUT,
  agent,
  answer,
  asksBeforeLeaving,
  changes,
  hold,
  open,
  received,
} from '../testing.tsx'

const SENTENCE = 'Keep my website healthy'
const DRAFT = {
  name: 'webmaster',
  description: 'Looks after the website',
  body: 'You look after the website.\n',
}

test('creates nothing until the draft is accepted', async () => {
  answer('POST /api/agents/draft', [200, DRAFT])
  answer('POST /api/agents', () => {
    answer('GET /api/agents', [200, [agent()]])
    return [201, agent()]
  })
  const user = open('/new')

  await user.type(await screen.findByLabelText('What should this agent do?'), SENTENCE)
  await user.click(screen.getByRole('button', { name: 'Write a draft' }))

  const name = await screen.findByLabelText('Name')
  expect(name).toHaveProperty('value', 'webmaster')
  expect(screen.getByLabelText('Description')).toHaveProperty('value', DRAFT.description)
  expect(screen.getByLabelText('Role')).toHaveProperty('value', DRAFT.body)
  expect(received('POST /api/agents/draft')).toEqual([{ sentence: SENTENCE }])
  expect(received('POST /api/agents')).toEqual([])

  await user.clear(name)
  await user.type(name, 'site')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(window.location.pathname).toBe('/agents/1/chat'))
  expect(received('POST /api/agents')).toEqual([
    { ...DRAFT, name: 'site', model: null, effort: null },
  ])
})

test('keeps the typed sentence when drafting fails', async () => {
  const message = 'Claude did not answer.'
  answer('POST /api/agents/draft', [502, { code: 'draft_failed', message }])
  const user = open('/new')
  const sentence = await screen.findByLabelText('What should this agent do?')

  await user.type(sentence, SENTENCE)
  await user.click(screen.getByRole('button', { name: 'Write a draft' }))

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(sentence).toHaveProperty('value', SENTENCE)
  expect(screen.queryByRole('button', { name: 'Create agent' })).toBeNull()
})

test('lists files that cannot be imported with the reason', async () => {
  const reason = 'This file has no agent header (---).'
  answer('GET /api/agents/importable', [
    200,
    [
      { file: 'helper.md', name: 'helper', description: 'Helps', reason: null },
      { file: 'readme.md', name: null, description: null, reason },
    ],
  ])
  open('/new/import')

  const rows = await screen.findAllByRole('listitem')

  const [helper, readme] = rows.filter((row) => row.textContent?.includes('.md'))
  expect(readme?.textContent).toContain('readme.md')
  expect(readme?.textContent).toContain(reason)
  expect(within(readme!).queryByRole('button')).toBeNull()
  within(helper!).getByRole('button', { name: 'Import helper' })
})

test('imports a file and stays, for the next one', async () => {
  const helper = { file: 'helper.md', name: 'helper', description: 'Helps', reason: null }
  answer('GET /api/agents/importable', [200, [helper]])
  answer('POST /api/agents/import', () => {
    answer('GET /api/agents/importable', [200, []])
    return [201, agent({ id: '7', name: 'helper' })]
  })
  open('/new/import')
  const button = await screen.findByRole('button', { name: 'Import helper' })

  fireEvent.click(button)
  fireEvent.click(button)

  const done = await screen.findByRole('link', { name: 'Open helper' })
  expect(document.activeElement?.textContent).toContain('helper was imported.')
  expect(done.getAttribute('href')).toBe('/agents/7')
  await waitFor(() => expect(screen.queryByRole('button', { name: 'Import helper' })).toBeNull())
  expect(received('POST /api/agents/import')).toEqual([{ name: 'helper' }])
})

test('two quick clicks create one agent', async () => {
  let respond = () => {}
  const waiting = new Promise<void>((resolve) => (respond = resolve))
  answer('POST /api/agents', async () => {
    await waiting
    return [201, agent()]
  })
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.type(screen.getByLabelText('Description'), 'Looks after the website')
  await user.selectOptions(screen.getByLabelText('Model'), 'haiku')
  await user.type(screen.getByLabelText('Role'), 'You help.')
  const button = screen.getByRole('button', { name: 'Create agent' })

  fireEvent.click(button)
  fireEvent.click(button)
  await user.click(button)
  await user.type(screen.getByLabelText('Name'), '{Enter}')
  respond()

  await waitFor(() => expect(window.location.pathname).toBe('/agents/1/chat'))
  expect(changes()).toEqual([
    {
      route: 'POST /api/agents',
      body: {
        name: 'webmaster',
        description: 'Looks after the website',
        model: 'haiku',
        effort: null,
        body: 'You help.',
      },
    },
  ])
})

const COST = /^Depending on your plan, Fable is billed to usage credits\. Claude Code does not/

test('creates an agent with Fable and an effort, and says what Fable can cost', async () => {
  answer('POST /api/agents', [201, agent()])
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.type(screen.getByLabelText('Description'), 'Looks after the website')
  const model = screen.getByLabelText('Model')
  const effort = screen.getByLabelText('Effort')
  const choices = (list: HTMLElement) =>
    within(list)
      .getAllByRole('option')
      .map((choice) => choice.textContent)
  expect(choices(model)).toEqual(['Default', 'Fable', 'Opus', 'Sonnet', 'Haiku', 'Other…'])
  expect(choices(effort)).toEqual(['Default', 'Low', 'Medium', 'High', 'Extra high', 'Max'])
  screen.getByText(/^More effort gives more thorough replies/)
  expect(screen.queryByText(COST)).toBeNull()

  await user.selectOptions(model, 'Fable')
  screen.getByText(COST)
  await user.selectOptions(model, 'Haiku')
  expect(screen.queryByText(COST)).toBeNull()
  await user.selectOptions(model, 'Fable')
  await user.selectOptions(effort, 'Extra high')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(window.location.pathname).toBe('/agents/1/chat'))
  expect(received('POST /api/agents')).toEqual([
    {
      name: 'webmaster',
      description: 'Looks after the website',
      model: 'fable',
      effort: 'xhigh',
      body: '',
    },
  ])
})

/** Opens the form, names the agent and chooses Other…, which opens the field `name`. */
async function openWithOther() {
  answer('POST /api/agents', [201, agent()])
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  expect(screen.queryByLabelText('Model name')).toBeNull()
  await user.selectOptions(screen.getByLabelText('Model'), 'Other…')
  return { user, name: screen.getByLabelText('Model name') }
}

function sentModels() {
  return (received('POST /api/agents') as { model: string | null }[]).map(({ model }) => model)
}

test('creates an agent with any other model', async () => {
  const { user, name } = await openWithOther()

  expect(document.activeElement).toBe(name)
  expect(name).toHaveProperty('value', '')
  screen.getByText(
    'A name that Claude Code knows, such as claude-opus-5-5. A wrong name shows an error in the chat.',
  )
  await user.keyboard('  claude-opus-5-5 ')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(window.location.pathname).toBe('/agents/1/chat'))
  expect(received('POST /api/agents')).toEqual([
    { name: 'webmaster', description: '', model: 'claude-opus-5-5', effort: null, body: '' },
  ])
})

test('says at the field that the name of the model is missing', async () => {
  const { user, name } = await openWithOther()
  expect(screen.queryByRole('alert')).toBeNull()

  for (const text of ['', '   ']) {
    if (text) await user.type(name, text)
    await user.click(screen.getByRole('button', { name: 'Create agent' }))

    const reason = screen.getByRole('alert')
    expect(reason.textContent).toBe('Enter the name of the model, or choose one from the list.')
    expect(name.getAttribute('aria-describedby')?.split(' ')).toContain(reason.id)
    expect(name.getAttribute('aria-invalid')).toBe('true')
    expect(document.activeElement).toBe(name)
  }
  await user.type(screen.getByLabelText('Name'), '{Enter}')
  expect(document.activeElement).toBe(name)
  expect(changes()).toEqual([])

  await user.type(name, 'x')
  expect(screen.queryByRole('alert')).toBeNull()
  await user.type(name, '{Enter}')
  await waitFor(() => expect(sentModels()).toEqual(['x']))
})

test('goes on with a typed name that begins like one of the list', async () => {
  const { user, name } = await openWithOther()

  await user.keyboard('opus-next')
  expect(document.activeElement).toBe(name)
  expect(name).toHaveProperty('value', 'opus-next')
  await user.keyboard('{Backspace>5/}')
  expect(name).toHaveProperty('value', 'opus')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(sentModels()).toEqual(['opus']))
})

test('closes the field with a choice of the list, and opens it empty again', async () => {
  const { user } = await openWithOther()
  await user.keyboard('OPUS')
  const model = screen.getByLabelText('Model')

  await user.selectOptions(model, 'Haiku')
  expect(screen.queryByLabelText('Model name')).toBeNull()
  await user.selectOptions(model, 'Other…')
  expect(screen.getByLabelText('Model name')).toHaveProperty('value', '')
  await user.keyboard('OPUS')
  await user.selectOptions(model, 'Opus')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(sentModels()).toEqual(['opus']))
})

test('says what a typed Fable can cost', async () => {
  const { user, name } = await openWithOther()

  await user.keyboard('claude-Fabl')
  expect(screen.queryByText(COST)).toBeNull()
  await user.keyboard('e-9')
  screen.getByText(COST)
  await user.clear(name)
  expect(screen.queryByText(COST)).toBeNull()
})

test('keeps the typed name of a model, and asks before it is lost', async () => {
  const user = open('/new/form')
  await user.selectOptions(await screen.findByLabelText('Model'), 'Other…')
  const lookElsewhere = async () => {
    await user.click(screen.getByRole('link', { name: 'Import' }))
    await user.click(screen.getByRole('link', { name: 'Fill in a form' }))
    return screen.findByLabelText('Model name')
  }

  // Nothing is typed yet, and the field is still there without taking the focus.
  expect(asksBeforeLeaving()).toBe(false)
  let name = await lookElsewhere()
  expect(document.activeElement).not.toBe(name)

  await user.type(name, 'opus')
  expect(asksBeforeLeaving()).toBe(true)
  name = await lookElsewhere()
  expect(name).toHaveProperty('value', 'opus')

  answer('POST /api/agents', LOGGED_OUT)
  answer('POST /api/login', [204])
  await user.type(name, '-next{Enter}')
  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  expect(await screen.findByLabelText('Model name')).toHaveProperty('value', 'opus-next')
})

test('keeps the form when creating fails, also through a new login', async () => {
  const message = 'An agent with this name already exists.'
  answer('POST /api/agents', [409, { code: 'name_taken', message }])
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.type(screen.getByLabelText('Role'), 'You help.')

  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(screen.getByLabelText('Role')).toHaveProperty('value', 'You help.')

  answer('POST /api/agents', LOGGED_OUT)
  answer('POST /api/login', [204])
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')

  expect(await screen.findByLabelText('Name')).toHaveProperty('value', 'webmaster')
  expect(screen.getByLabelText('Role')).toHaveProperty('value', 'You help.')
})

async function askForDraft(user: UserEvent) {
  await user.type(await screen.findByLabelText('What should this agent do?'), SENTENCE)
  await user.click(screen.getByRole('button', { name: 'Write a draft' }))
}

test('still writes the draft after a look at another page, and only one', async () => {
  const respond = hold('POST /api/agents/draft')
  const user = open('/new')
  await askForDraft(user)

  await user.click(screen.getByRole('link', { name: 'Import' }))
  await user.click(screen.getByRole('link', { name: 'Describe it' }))

  await screen.findByText(/Claude is writing a draft/)
  await user.click(screen.getByRole('button', { name: 'Write a draft' }))
  expect(received('POST /api/agents/draft')).toHaveLength(1)
  await respond([200, DRAFT])
  expect(await screen.findByLabelText('Name')).toHaveProperty('value', 'webmaster')
  expect(screen.queryByText(/Claude is writing a draft/)).toBeNull()
})

test('a new draft never replaces what was typed after it was asked for', async () => {
  answer('POST /api/agents/draft', [200, DRAFT])
  const user = open('/new')
  await askForDraft(user)
  await screen.findByLabelText('Role')
  const respond = hold('POST /api/agents/draft')
  await user.click(screen.getByRole('button', { name: 'Write a new draft' }))

  await user.click(screen.getByRole('link', { name: 'Import' }))
  await user.click(screen.getByRole('link', { name: 'Describe it' }))
  const role = await screen.findByLabelText('Role')
  await user.type(role, 'MY LONG EDIT')

  expect(role.matches(':disabled')).toBe(true)
  expect(role).toHaveProperty('value', DRAFT.body)
  await respond([200, { ...DRAFT, body: 'Second body' }])
  expect(role).toHaveProperty('value', 'Second body')
  expect(role.matches(':disabled')).toBe(false)
})

test('has the draft that arrived while the operator was elsewhere', async () => {
  const respond = hold('POST /api/agents/draft')
  const user = open('/new')
  await askForDraft(user)
  await user.click(screen.getByRole('link', { name: 'Import' }))

  await respond([200, DRAFT])
  expect(window.location.pathname).toBe('/new/import')
  await user.click(screen.getByRole('link', { name: 'Describe it' }))

  expect(await screen.findByLabelText('Role')).toHaveProperty('value', DRAFT.body)
})

test('says why a draft failed while the operator was elsewhere', async () => {
  const respond = hold('POST /api/agents/draft')
  const user = open('/new')
  await askForDraft(user)
  await user.click(screen.getByRole('link', { name: 'Import' }))

  await respond([502, { code: 'draft_failed', message: 'Claude did not answer.' }])
  await user.click(screen.getByRole('link', { name: 'Describe it' }))

  expect((await screen.findByRole('alert')).textContent).toBe('Claude did not answer.')
  expect(screen.getByLabelText('What should this agent do?')).toHaveProperty('value', SENTENCE)

  // Once seen, it does not come back.
  await user.click(screen.getByRole('link', { name: 'Import' }))
  await user.click(screen.getByRole('link', { name: 'Describe it' }))
  await screen.findByLabelText('What should this agent do?')
  expect(screen.queryByRole('alert')).toBeNull()
})

test('a logout drops a running draft', async () => {
  answer('POST /api/logout', [204])
  answer('POST /api/login', [204])
  const respond = hold('POST /api/agents/draft')
  const user = open('/new')
  await askForDraft(user)

  await user.click(screen.getByRole('button', { name: 'Log out' }))
  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  await user.click(await screen.findByRole('link', { name: 'New agent' }))
  const sentence = await screen.findByLabelText('What should this agent do?')
  expect(screen.queryByText(/Claude is writing a draft/)).toBeNull()
  await respond([200, DRAFT])

  expect(sentence).toHaveProperty('value', '')
  expect(screen.queryByLabelText('Role')).toBeNull()
})

test('stays where the operator went while an agent was created', async () => {
  const sysadmin = agent({ id: '2', name: 'sysadmin' })
  answer('GET /api/agents', [200, [sysadmin]])
  const respond = hold('POST /api/agents')
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  await user.click(await screen.findByRole('link', { name: /sysadmin/ }))
  await screen.findByRole('heading', { name: 'sysadmin' })

  answer('GET /api/agents', [200, [sysadmin, agent()]])
  await respond([201, agent()])

  await screen.findByRole('link', { name: /webmaster/ })
  expect(window.location.pathname).toBe('/agents/2/chat')
  await user.click(screen.getByRole('link', { name: 'New agent' }))
  await user.click(screen.getByRole('link', { name: 'Fill in a form' }))
  await screen.findByRole('link', { name: 'Open webmaster' })
  expect(screen.getByLabelText('Name')).toHaveProperty('value', '')
})

test('does not create an agent twice after a look at another page', async () => {
  const respond = hold('POST /api/agents')
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  await user.click(screen.getByRole('link', { name: 'Import' }))
  await user.click(screen.getByRole('link', { name: 'Fill in a form' }))

  await user.click(await screen.findByRole('button', { name: 'Create agent' }))
  const message = 'An agent with this name already exists.'
  await respond([409, { code: 'name_taken', message }])

  expect(received('POST /api/agents')).toHaveLength(1)
  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(screen.getByLabelText('Name')).toHaveProperty('value', 'webmaster')
})

test('keeps what was typed while an agent was created', async () => {
  const respond = hold('POST /api/agents')
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  await user.type(screen.getByLabelText('Role'), 'One more thought.')

  await respond([201, agent()])

  await waitFor(() => expect(window.location.pathname).toBe('/agents/1/chat'))
  await user.click(screen.getByRole('link', { name: 'New agent' }))
  await user.click(screen.getByRole('link', { name: 'Fill in a form' }))
  expect(await screen.findByLabelText('Role')).toHaveProperty('value', 'One more thought.')
})

test('says in the row of the file why an import failed', async () => {
  const [first, second] = ['helper', 'writer'].map((name) => ({
    file: `${name}.md`,
    name,
    description: 'Helps',
    reason: null,
  }))
  answer('GET /api/agents/importable', [200, [first, second]])
  const message = 'An agent with this name already exists.'
  answer('POST /api/agents/import', [409, { code: 'name_taken', message }])
  const user = open('/new/import')

  await user.click(await screen.findByRole('button', { name: 'Import writer' }))

  const alert = await screen.findByRole('alert')
  expect(alert.textContent).toBe(message)
  expect(alert.closest('li')?.textContent).toContain('writer.md')
})

test('says how an import ended while the operator was elsewhere', async () => {
  const helper = { file: 'helper.md', name: 'helper', description: 'Helps', reason: null }
  answer('GET /api/agents/importable', [200, [helper]])
  const respond = hold('POST /api/agents/import')
  const user = open('/new/import')
  await user.click(await screen.findByRole('button', { name: 'Import helper' }))
  await user.click(screen.getByRole('link', { name: 'Describe it' }))

  // The file is gone, and so is its row.
  answer('GET /api/agents/importable', [200, []])
  await respond([404, { code: 'not_found', message: 'There is no such agent.' }])
  await user.click(screen.getByRole('link', { name: 'Import' }))

  await screen.findByText('There are no files to import.')
  expect(screen.getByRole('alert').textContent).toBe('There is no such agent.')
  screen.getByText('helper could not be imported.')

  answer('GET /api/agents/importable', [200, [helper]])
  await user.click(screen.getByRole('link', { name: 'Describe it' }))
  await user.click(screen.getByRole('link', { name: 'Import' }))
  const respondAgain = hold('POST /api/agents/import')
  await user.click(await screen.findByRole('button', { name: 'Import helper' }))
  await user.click(screen.getByRole('link', { name: 'Describe it' }))
  await respondAgain([201, agent({ id: '7', name: 'helper' })])
  await user.click(screen.getByRole('link', { name: 'Import' }))

  await screen.findByRole('link', { name: 'Open helper' })
})

test('does not ask for a login again after it', async () => {
  answer('POST /api/login', [204])
  const respond = hold('POST /api/agents')
  const user = open('/new/form')
  await user.type(await screen.findByLabelText('Name'), 'webmaster')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  await user.click(screen.getByRole('link', { name: 'Import' }))

  await respond(LOGGED_OUT)
  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  await user.click(await screen.findByRole('link', { name: 'Fill in a form' }))

  expect(await screen.findByLabelText('Name')).toHaveProperty('value', 'webmaster')
  expect(screen.queryByRole('alert')).toBeNull()
})

const MAY_USE = 'What this agent may use'

/** Opens the form, and the part of it that is closed at first. */
async function openAccess() {
  answer('POST /api/agents', [201, agent()])
  const user = open('/new/form')
  const name = await screen.findByLabelText('Name')
  const part = screen.getByRole('heading', { name: MAY_USE }).closest('details')!
  expect(part.open).toBe(false)
  await user.click(screen.getByText(MAY_USE))
  expect(part.open).toBe(true)
  const choose = (group: string, choice: string) =>
    user.click(
      within(screen.getByRole('group', { name: group })).getByRole('radio', { name: choice }),
    )
  return { user, name, part, choose }
}

function sentAccess() {
  return (received('POST /api/agents') as { access?: unknown }[]).map(({ access }) => access)
}

test('creates an agent with what it may use, in a folder with its name', async () => {
  const { user, name, choose } = await openAccess()
  const folder = screen.getByLabelText('Working folder')
  // There is no folder yet that somebody could have moved.
  expect(screen.queryByRole('button', { name: 'Check folders again' })).toBeNull()

  await user.type(name, 'shop')
  expect(folder).toHaveProperty('value', '~/Agents/shop')
  await choose('Commands', 'On')
  await choose('Internet', 'Only these sites')
  await user.type(screen.getByLabelText('Sites'), 'example.com{Enter}example.org')
  expect(changes()).toEqual([])
  await user.type(name, '-watcher')
  expect(folder).toHaveProperty('value', '~/Agents/shop-watcher')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(window.location.pathname).toBe('/agents/1/chat'))
  expect(sentAccess()).toEqual([
    {
      general: false,
      commands: true,
      internet: 'sites',
      sites: ['example.com', 'example.org'],
      work_dir: '~/Agents/shop-watcher',
      folders: [],
    },
  ])
})

test('creates an agent that may add to General, and nothing else', async () => {
  // It does not need commands.
  answer('GET /api/system', [200, { commands: 'Bubblewrap is missing.', browser: false }])
  const { user, name } = await openAccess()
  await screen.findByText('Bubblewrap is missing.')
  await user.type(name, 'shop')
  await user.click(screen.getByRole('checkbox', { name: 'May add to General' }))
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() =>
    expect(sentAccess()).toEqual([
      {
        general: true,
        commands: false,
        internet: 'none',
        sites: [],
        work_dir: '~/Agents/shop',
        folders: [],
      },
    ]),
  )
})

test('leaves the folder alone once the operator has typed one', async () => {
  const { user, name } = await openAccess()
  await user.type(name, 'shop')
  const folder = screen.getByLabelText('Working folder')
  await user.clear(folder)
  // Not back to the proposal while the operator goes on.
  expect(folder).toHaveProperty('value', '')
  await user.type(folder, '~/Projects/shop')

  await user.type(name, '-watcher')
  expect(folder).toHaveProperty('value', '~/Projects/shop')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() => expect(sentAccess()).toMatchObject([{ work_dir: '~/Projects/shop' }]))
})

test('says in the closed part what the server refused about it', async () => {
  const { user, name, part, choose } = await openAccess()
  const message = 'This is your home folder. Give a folder in it.'
  const invalid = { code: 'invalid_access', message, field: 'work_dir' }
  answer('POST /api/agents', [422, invalid])
  await user.type(name, 'shop')
  await choose('Commands', 'On')
  await user.click(screen.getByText(MAY_USE))
  expect(part.open).toBe(false)

  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(part.open).toBe(true)
  expect(document.activeElement).toBe(screen.getByLabelText('Working folder'))
})

test('has what the agent may use open after a look at another page', async () => {
  const { user, choose } = await openAccess()
  await choose('Internet', 'All public sites')

  await user.click(screen.getByRole('link', { name: 'Import' }))
  await user.click(screen.getByRole('link', { name: 'Fill in a form' }))

  const heading = await screen.findByRole('heading', { name: MAY_USE })
  expect(heading.closest('details')?.open).toBe(true)
  expect(screen.getByRole('radio', { name: 'All public sites' })).toHaveProperty('checked', true)
})

test('says for a new agent why commands cannot be turned on', async () => {
  answer('GET /api/system', [200, { commands: 'Bubblewrap is missing.', browser: false }])
  await openAccess()

  await screen.findByText('Bubblewrap is missing.')
  expect(screen.getByRole('radio', { name: 'On' })).toHaveProperty('disabled', true)
})

test('gives a draft of Claude what the operator chose', async () => {
  answer('POST /api/agents/draft', [200, DRAFT])
  answer('POST /api/agents', [201, agent()])
  const user = open('/new')
  await askForDraft(user)
  await user.click(await screen.findByText(MAY_USE))
  expect(screen.getByLabelText('Working folder')).toHaveProperty('value', '~/Agents/webmaster')

  await user.click(screen.getByRole('radio', { name: 'On' }))
  await user.click(screen.getByRole('button', { name: 'Create agent' }))

  await waitFor(() =>
    expect(sentAccess()).toMatchObject([{ commands: true, work_dir: '~/Agents/webmaster' }]),
  )
})

test('a new draft leaves what the operator chose, and drops the error of the last one', async () => {
  answer('POST /api/agents/draft', [200, DRAFT])
  const message = 'This folder is inside the data folder of the app.'
  answer('POST /api/agents', [422, { code: 'invalid_access', message, field: 'work_dir' }])
  const user = open('/new')
  await askForDraft(user)
  await user.click(await screen.findByText(MAY_USE))
  await user.click(screen.getByRole('radio', { name: 'On' }))
  await user.click(screen.getByRole('radio', { name: 'Only these sites' }))
  await user.type(screen.getByLabelText('Sites'), 'example.com')
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  expect((await screen.findByRole('alert')).textContent).toBe(message)

  answer('POST /api/agents/draft', [200, { ...DRAFT, name: 'shop' }])
  await user.click(screen.getByRole('button', { name: 'Write a new draft' }))

  await waitFor(() => expect(screen.getByLabelText('Name')).toHaveProperty('value', 'shop'))
  expect(screen.queryByRole('alert')).toBeNull()
  answer('POST /api/agents', [201, agent()])
  await user.click(screen.getByRole('button', { name: 'Create agent' }))
  await waitFor(() => expect(sentAccess()).toHaveLength(2))
  expect(sentAccess()[1]).toEqual({
    general: false,
    commands: true,
    internet: 'sites',
    sites: ['example.com'],
    // Nobody has typed a folder, so it still follows the name.
    work_dir: '~/Agents/shop',
    folders: [],
  })
})
