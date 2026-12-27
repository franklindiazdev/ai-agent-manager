import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { expect, onTestFinished, test } from 'vitest'
import type { Access, StoredAccess } from '../access.ts'
import type { AgentEdit, Held } from '../agents.ts'
import {
  access,
  agent,
  answer,
  asksBeforeLeaving,
  changes,
  hold,
  open,
  received,
  ssh,
  streamOpens,
  streamSends,
  unreadable,
} from '../testing.tsx'

const DELETE_AGENT = 'Delete agent'
const CHANGED = 'The file was changed outside the app. Compare the texts and save again.'

function held(fields: Partial<Held> = {}) {
  return {
    code: 'changed_outside',
    message: CHANGED,
    current: '---\nname: webmaster\n---\nWritten by hand.\n',
    hash: 'hash-2',
    role: {
      description: 'By hand',
      model: 'inherit',
      effort: 'xhigh',
      body: 'Written by hand.\n',
    },
    reason: null,
    ...fields,
  }
}

/** Holds an edit until it comes with the hash of the file as it is now. */
function changedOutside(answered = held()) {
  answer('PUT /api/agents/1', ({ seen_hash, ...fields }: AgentEdit) =>
    seen_hash === answered.hash
      ? [200, agent({ ...fields, role_hash: 'hash-3' })]
      : [409, answered],
  )
}

function texts(name: string) {
  return screen.getAllByRole('group', { name }).map((version) => version.textContent)
}

test('shows both versions when the file changed outside, and saves only after a choice', async () => {
  answer('GET /api/agents', [200, [agent()]])
  changedOutside()
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'Be brief.')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByRole('heading', { name: 'The file was changed outside the app' })
  expect(texts('My version')).toEqual([
    'Looks after the website',
    'Sonnet',
    'Default',
    'You look after the website.Be brief.',
  ])
  // As the form names them. It does not know this model.
  expect(texts("The file's version")).toEqual([
    'By hand',
    'inherit',
    'Extra high',
    'Written by hand.',
  ])
  const mine = {
    description: 'Looks after the website',
    model: 'sonnet',
    effort: null,
    body: 'You look after the website.\nBe brief.',
  }
  expect(received('PUT /api/agents/1')).toEqual([{ ...mine, seen_hash: 'hash-1' }])

  await user.click(screen.getByRole('button', { name: 'Keep my version' }))

  await screen.findByText('Saved.')
  expect(received('PUT /api/agents/1')[1]).toEqual({ ...mine, seen_hash: 'hash-2' })
  expect(changes()).toHaveLength(2)
  expect(screen.getByLabelText('Role')).toHaveProperty('value', mine.body)
})

test('takes the version of the file without an edit', async () => {
  answer('GET /api/agents', [200, [agent({ changed_outside: true })]])
  changedOutside()
  const user = open('/agents/1/settings')
  await screen.findByText(/changed outside the app/)
  screen.getByText(/The agent already answers with the version in the file\./)

  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await user.click(await screen.findByRole('button', { name: "Use the file's version" }))

  await screen.findByText('Saved.')
  expect(received('PUT /api/agents/1')[1]).toEqual({
    description: 'By hand',
    model: 'inherit',
    effort: 'xhigh',
    body: 'Written by hand.\n',
    seen_hash: 'hash-2',
  })
  expect(screen.getByLabelText('Role')).toHaveProperty('value', 'Written by hand.\n')
  expect(screen.queryByText(/changed outside the app/)).toBeNull()
})

test('shows the file and the reason when it is no longer an agent', async () => {
  answer('GET /api/agents', [200, [agent({ changed_outside: true })]])
  const reason = 'This file has no agent header (---).'
  const unreadable = held({ current: 'Only text.\n', role: null, reason })
  changedOutside(unreadable)
  const user = open('/agents/1/settings')

  await user.click(await screen.findByRole('button', { name: 'Save changes' }))

  await screen.findByText(reason, { exact: false })
  screen.getByText('Only text.')
  expect(screen.queryByRole('button', { name: "Use the file's version" })).toBeNull()

  // The server refuses to edit such a file, and the comparison stays.
  answer('PUT /api/agents/1', [422, { code: 'invalid_role', message: reason }])
  expect(screen.queryByRole('button', { name: 'Keep my version' })).toBeNull()
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  expect((await screen.findByRole('alert')).textContent).toBe(reason)
  screen.getByText('Only text.')
})

test('goes back from the comparison with the edits', async () => {
  answer('GET /api/agents', [200, [agent()]])
  changedOutside()
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'Be brief.')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await user.click(await screen.findByRole('button', { name: 'Back to editing' }))

  expect(screen.getByLabelText('Role')).toHaveProperty(
    'value',
    'You look after the website.\nBe brief.',
  )
  expect(changes()).toHaveLength(1)
})

test('keeps unsaved edits when agent.changed arrives', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const user = open('/agents/1/settings')
  const role = await screen.findByLabelText('Role')
  await user.type(role, 'Be brief.')
  streamOpens()

  const other = agent({ body: 'From another window.', role_hash: 'hash-2', model: 'opus' })
  answer('GET /api/agents', [200, [other, agent({ id: '2', name: 'sysadmin' })]])
  streamSends({ type: 'agent.changed', agent_id: '1' })
  await screen.findByRole('link', { name: /sysadmin/ })

  expect(role).toHaveProperty('value', 'You look after the website.\nBe brief.')
  // Saved with the hash that the edits started from, so that the server
  // notices the other change.
  answer('PUT /api/agents/1', [409, held()])
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await screen.findByRole('button', { name: 'Keep my version' })
  expect(received('PUT /api/agents/1')).toMatchObject([{ seen_hash: 'hash-1', model: 'sonnet' }])
})

test('follows agent.changed without edits', async () => {
  answer('GET /api/agents', [200, [agent()]])
  open('/agents/1/settings')
  const role = await screen.findByLabelText('Role')
  streamOpens()

  answer('GET /api/agents', [200, [agent({ body: 'From another window.' })]])
  streamSends({ type: 'agent.changed', agent_id: '1' })

  await waitFor(() => expect(role).toHaveProperty('value', 'From another window.'))
  expect(screen.getByRole('button', { name: 'Save changes' }).ariaDisabled).toBe('true')
})

test('keeps an effort it does not know and a description of several lines', async () => {
  const imported = agent({
    model: 'claude-opus-4-1',
    effort: 'turbo',
    description: 'One line.\nAnother line.',
  })
  answer('GET /api/agents', [200, [imported]])
  answer('PUT /api/agents/1', [200, imported])
  const user = open('/agents/1/settings')
  const effort = await screen.findByLabelText('Effort')
  expect(effort).toHaveProperty('value', 'turbo')
  await user.selectOptions(effort, 'Max')
  await user.selectOptions(effort, 'turbo')
  await user.type(screen.getByLabelText('Description'), ' More.')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByText('Saved.')
  expect(received('PUT /api/agents/1')).toEqual([
    {
      description: 'One line.\nAnother line. More.',
      model: 'claude-opus-4-1',
      effort: 'turbo',
      body: imported.body,
      seen_hash: 'hash-1',
    },
  ])
})

function shownModel() {
  return screen.getByLabelText<HTMLSelectElement>('Model').selectedOptions[0]?.text
}

function sentModels() {
  return (received('PUT /api/agents/1') as AgentEdit[]).map(({ model }) => model)
}

/** Saves edits as the server does, with a new hash each time. */
function savesEdits() {
  let version = 1
  answer('PUT /api/agents/1', ({ seen_hash: _, ...fields }: AgentEdit) => [
    200,
    agent({ ...fields, role_hash: `hash-${++version}` }),
  ])
}

test('opens with the name of a model that is not in the list', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  savesEdits()
  const user = open('/agents/1/settings')
  const name = await screen.findByLabelText('Model name')

  expect(name).toHaveProperty('value', 'claude-opus-4-1')
  expect(shownModel()).toBe('Other…')
  const list = screen.getByLabelText<HTMLSelectElement>('Model')
  expect([...list.options].map((option) => option.text)).toEqual([
    'Default',
    'Fable',
    'Opus',
    'Sonnet',
    'Haiku',
    'Other…',
  ])
  expect(document.activeElement).not.toBe(name)

  await user.type(screen.getByLabelText('Description'), '!')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await screen.findByText('Saved.')
  expect(sentModels()).toEqual(['claude-opus-4-1'])
  expect(shownModel()).toBe('Other…')
})

test('comes back to the saved name of a model', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  const user = open('/agents/1/settings')
  const list = await screen.findByLabelText('Model')
  const save = screen.getByRole('button', { name: 'Save changes' })

  await user.selectOptions(list, 'Opus')
  expect(screen.queryByLabelText('Model name')).toBeNull()
  expect(save.ariaDisabled).toBe('false')
  await user.selectOptions(list, 'Other…')

  const name = screen.getByLabelText('Model name')
  expect(name).toHaveProperty('value', 'claude-opus-4-1')
  expect(document.activeElement).toBe(name)
  // Nothing is left to save.
  expect(save.ariaDisabled).toBe('true')
  expect(asksBeforeLeaving()).toBe(false)
})

test('leaves the field open while the typed name is the saved one', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'opus' })]])
  savesEdits()
  const user = open('/agents/1/settings')
  await user.selectOptions(await screen.findByLabelText('Model'), 'Other…')
  const name = screen.getByLabelText('Model name')
  expect(name).toHaveProperty('value', '')

  await user.keyboard('opus')
  expect(document.activeElement).toBe(name)
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  await user.type(await screen.findByLabelText('Model name'), '-next')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByText('Saved.')
  expect(sentModels()).toEqual(['opus-next'])
  expect(screen.getByLabelText('Model name')).toHaveProperty('value', 'opus-next')
})

test('shows a typed name of the list as a choice once it is saved', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  savesEdits()
  const user = open('/agents/1/settings')
  const name = await screen.findByLabelText('Model name')

  await user.clear(name)
  await user.type(name, 'Haiku{Enter}')

  await screen.findByText('Saved.')
  expect(sentModels()).toEqual(['Haiku'])
  expect(shownModel()).toBe('Haiku')
  expect(screen.queryByLabelText('Model name')).toBeNull()
  // The field that had the focus is gone.
  expect(document.activeElement).toBe(screen.getByLabelText('Model'))
})

test.each([
  ['does not take the focus', false],
  ['keeps the focus at its place', true],
])('%s when a change from elsewhere closes the field for the name', async (_, wasThere) => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  const user = open('/agents/1/settings')
  const name = await screen.findByLabelText('Model name')
  if (wasThere) await user.click(name)
  streamOpens()

  answer('GET /api/agents', [200, [agent({ model: 'opus' })]])
  streamSends({ type: 'agent.changed', agent_id: '1' })

  await waitFor(() => expect(shownModel()).toBe('Opus'))
  expect(screen.queryByLabelText('Model name')).toBeNull()
  // With the focus on the list, the next arrow key changes the model.
  expect(document.activeElement).toBe(wasThere ? screen.getByLabelText('Model') : document.body)
})

test('knows a model that is written in another way, and leaves it so', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'Opus' })]])
  savesEdits()
  const user = open('/agents/1/settings')
  const list = await screen.findByLabelText('Model')
  expect(shownModel()).toBe('Opus')
  expect(screen.queryByLabelText('Model name')).toBeNull()

  await user.selectOptions(list, 'Haiku')
  await user.selectOptions(list, 'Opus')
  await user.type(screen.getByLabelText('Description'), '!')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByText('Saved.')
  expect(sentModels()).toEqual(['Opus'])
})

test('changes the spaces around the name of a model only with the name', async () => {
  // Such as from a file with `model: "claude-opus-4-1 "`.
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1 ' })]])
  savesEdits()
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Description'), '!')
  const save = screen.getByRole('button', { name: 'Save changes' })
  await user.click(save)
  await screen.findByText('Saved.')

  await user.type(screen.getByLabelText('Model name'), 'x ')
  expect(screen.getByLabelText('Model name')).toHaveProperty('value', 'claude-opus-4-1 x ')
  await user.click(save)

  await waitFor(() => expect(sentModels()).toEqual(['claude-opus-4-1 ', 'claude-opus-4-1 x']))
})

test('does not save without the name of the model', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  const user = open('/agents/1/settings')
  const name = await screen.findByLabelText('Model name')
  await user.clear(name)
  expect(shownModel()).toBe('Other…')

  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  screen.getByText('Enter the name of the model, or choose one from the list.')
  expect(document.activeElement).toBe(name)
  expect(changes()).toEqual([])

  await user.click(screen.getByRole('button', { name: 'Discard changes' }))
  expect(screen.getByLabelText('Model name')).toHaveProperty('value', 'claude-opus-4-1')
  expect(screen.queryByRole('alert')).toBeNull()
})

test('compares a typed name with the file, and keeps the field for more edits', async () => {
  answer('GET /api/agents', [200, [agent()]])
  changedOutside(held({ role: { ...agent(), model: 'claude-opus-9' } }))
  const user = open('/agents/1/settings')
  await user.selectOptions(await screen.findByLabelText('Model'), 'Other…')
  await user.keyboard(' sonnet ')
  const save = () => user.click(screen.getByRole('button', { name: 'Save changes' }))
  await save()
  await screen.findByRole('button', { name: 'Keep my version' })
  expect([...texts('My version'), ...texts("The file's version")]).toEqual([
    'Sonnet',
    'claude-opus-9',
  ])

  await user.click(screen.getByRole('button', { name: 'Back to editing' }))
  const name = screen.getByLabelText('Model name')
  expect(name).toHaveProperty('value', ' sonnet ')
  await user.type(name, '{Backspace}-next')
  await save()
  await user.click(await screen.findByRole('button', { name: "Use the file's version" }))

  await screen.findByText('Saved.')
  expect(sentModels()).toEqual(['sonnet', 'sonnet-next', 'claude-opus-9'])
  expect(screen.getByLabelText('Model name')).toHaveProperty('value', 'claude-opus-9')
})

test('does not save a name that was removed during the save as Default', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  const respond = hold('PUT /api/agents/1')
  const user = open('/agents/1/settings')
  const name = await screen.findByLabelText('Model name')
  await user.type(name, 'x')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await user.clear(name)

  const answered = held({ role: { ...agent(), model: 'claude-opus-9' } })
  await respond([409, answered])
  expect(texts('My version')).toEqual(['Other…, without a name'])
  changedOutside(answered)
  const keep = () => user.click(screen.getByRole('button', { name: 'Keep my version' }))
  await keep()

  screen.getByText('Enter the name of the model, or choose one from the list.')
  expect(document.activeElement).toBe(screen.getByLabelText('Model name'))
  expect(shownModel()).toBe('Other…')
  expect(sentModels()).toEqual(['claude-opus-4-1x'])

  await user.keyboard('claude-opus-5{Enter}')
  await screen.findByRole('button', { name: 'Keep my version' })
  expect(texts('My version')).toEqual(['claude-opus-5'])
  await keep()
  await screen.findByText('Saved.')
  expect(sentModels().slice(1)).toEqual(['claude-opus-5', 'claude-opus-5'])
})

test('does not save without a name over a file that cannot be read', async () => {
  answer('GET /api/agents', [200, [agent({ model: 'claude-opus-4-1' })]])
  const respond = hold('PUT /api/agents/1')
  const user = open('/agents/1/settings')
  const name = await screen.findByLabelText('Model name')
  await user.type(name, 'x')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await user.clear(name)
  await respond([409, held({ role: null, reason: 'It has no name.' })])

  await user.click(screen.getByRole('button', { name: 'Try again' }))

  screen.getByText('Enter the name of the model, or choose one from the list.')
  expect(sentModels()).toEqual(['claude-opus-4-1x'])
})

test('shows the model of an archived agent and does not edit it', async () => {
  answer('GET /api/agents', [200, [agent({ state: 'archived', model: 'claude-fable-9' })]])
  open('/agents/1/settings')

  const name = await screen.findByLabelText('Model name')

  expect(name).toHaveProperty('value', 'claude-fable-9')
  expect(name).toHaveProperty('readOnly', true)
  expect(shownModel()).toBe('Other…')
  expect(screen.getByLabelText('Model')).toHaveProperty('disabled', true)
  screen.getByText(/Fable is billed to usage credits/)
})

const UNKNOWN = /The app does not know this effort, so the agent uses the default of its model\./

test('says that an effort it does not know has no effect', async () => {
  answer('GET /api/agents', [200, [agent({ effort: 'turbo' })]])
  const user = open('/agents/1/settings')
  const effort = await screen.findByLabelText('Effort')
  screen.getByText(UNKNOWN)

  await user.selectOptions(effort, 'High')
  expect(screen.queryByText(UNKNOWN)).toBeNull()
  await user.selectOptions(effort, 'turbo')
  screen.getByText(UNKNOWN)
})

test('knows an effort that is written in another way, and leaves it so', async () => {
  answer('GET /api/agents', [200, [agent({ effort: 'High' })]])
  answer('PUT /api/agents/1', [200, agent({ effort: 'High', description: 'New' })])
  const user = open('/agents/1/settings')
  const effort = await screen.findByLabelText<HTMLSelectElement>('Effort')

  expect([...effort.options].filter((option) => /^high$/i.test(option.text))).toHaveLength(1)
  expect(effort.selectedOptions[0]?.text).toBe('High')
  expect(screen.queryByText(UNKNOWN)).toBeNull()
  await user.selectOptions(effort, 'Max')
  await user.selectOptions(effort, 'High')
  await user.type(screen.getByLabelText('Description'), '!')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByText('Saved.')
  expect(received('PUT /api/agents/1')).toMatchObject([{ effort: 'High' }])
})

test('changes only the effort, and says what an older Fable can cost', async () => {
  const saved = agent({ model: 'claude-fable-5-1', effort: 'high' })
  answer('GET /api/agents', [200, [saved]])
  answer('PUT /api/agents/1', [200, { ...saved, effort: null }])
  const user = open('/agents/1/settings')
  const effort = await screen.findByLabelText('Effort')
  expect(effort).toHaveProperty('value', 'high')
  screen.getByText(/Fable is billed to usage credits/)

  await user.selectOptions(effort, 'Default')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByText('Saved.')
  const { description, model, body } = saved
  expect(received('PUT /api/agents/1')).toEqual([
    { description, model, effort: null, body, seen_hash: 'hash-1' },
  ])
  expect(effort).toHaveProperty('value', '')
})

test('names the effort among what is the same in both versions', async () => {
  answer('GET /api/agents', [200, [agent({ changed_outside: true, effort: 'low' })]])
  const { description, model, body } = agent()
  changedOutside(held({ role: { description, model, effort: 'low', body } }))
  const user = open('/agents/1/settings')

  await user.click(await screen.findByRole('button', { name: 'Save changes' }))

  await screen.findByText(/^The description, the model, the effort and the role are the same/)
})

test('keeps the edits and shows the message when saving fails', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const message = 'Add a short description of what this agent does.'
  answer('PUT /api/agents/1', [422, { code: 'invalid_role', message }])
  const user = open('/agents/1/settings')
  await user.clear(await screen.findByLabelText('Description'))

  const save = screen.getByRole('button', { name: 'Save changes' })
  fireEvent.click(save)
  fireEvent.click(save)

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(screen.getByLabelText('Description')).toHaveProperty('value', '')
  expect(changes()).toHaveLength(1)
})

test('archives and restores, and does not edit an archived agent', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('POST /api/agents/1/archive', [200, agent({ state: 'archived' })])
  answer('POST /api/agents/1/restore', [200, agent()])
  const user = open('/agents/1/settings')
  await screen.findByText(
    'The agent stops here. Its file stays in ~/.claude/agents. After that, you can also delete it.',
  )
  expect(screen.queryByRole('button', { name: DELETE_AGENT })).toBeNull()

  await user.click(screen.getByRole('button', { name: 'Archive agent' }))

  const restore = await screen.findByRole('button', { name: 'Restore agent' })
  expect(screen.getByLabelText('Role')).toHaveProperty('readOnly', true)
  expect(screen.getByLabelText('Description')).toHaveProperty('readOnly', true)
  expect(screen.getByLabelText('Model')).toHaveProperty('disabled', true)
  expect(screen.getByLabelText('Effort')).toHaveProperty('disabled', true)
  expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()

  await user.click(restore)

  await screen.findByRole('button', { name: 'Archive agent' })
  expect(screen.getByLabelText('Role')).toHaveProperty('readOnly', false)
})

test('saves without a network, because the server is on this computer', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('PUT /api/agents/1', [200, agent({ body: 'New.' })])
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'New.')
  onTestFinished(() => void window.dispatchEvent(new Event('online')))
  window.dispatchEvent(new Event('offline'))

  await user.click(screen.getByRole('button', { name: 'Save changes' }))

  await screen.findByText('Saved.')
})

/** Saves an edit and looks at the notes before the answer arrives. */
async function saveAndLeave() {
  answer('GET /api/agents', [200, [agent()]])
  const respond = hold('PUT /api/agents/1')
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'Be brief.')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  const goBack = () => user.click(screen.getByRole('link', { name: 'Settings' }))
  return { user, respond, goBack }
}

test('says on return why saving failed', async () => {
  const { respond, goBack } = await saveAndLeave()

  await respond([422, { code: 'invalid_role', message: 'This agent file is too large.' }])
  expect(window.location.pathname).toBe('/agents/1/notes')
  await goBack()

  expect((await screen.findByRole('alert')).textContent).toBe('This agent file is too large.')
  expect(screen.getByLabelText('Role')).toHaveProperty(
    'value',
    'You look after the website.\nBe brief.',
  )
})

test('shows both versions on return when the file changed outside', async () => {
  const { respond, goBack } = await saveAndLeave()

  await respond([409, held()])
  await goBack()

  await screen.findByRole('button', { name: 'Keep my version' })
  expect(texts('My version').at(-1)).toBe('You look after the website.Be brief.')
  expect(changes()).toHaveLength(1)
})

test('keeps what was typed after a save, also after a look at another page', async () => {
  const { user, respond, goBack } = await saveAndLeave()
  await goBack()
  const role = await screen.findByLabelText('Role')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await user.type(role, ' And kind.')

  const [sent] = received('PUT /api/agents/1') as AgentEdit[]
  await respond([200, agent({ body: sent!.body, role_hash: 'hash-2' })])

  expect(received('PUT /api/agents/1')).toHaveLength(1)
  expect(role).toHaveProperty('value', 'You look after the website.\nBe brief. And kind.')
  // Based on the version that was just saved.
  answer('PUT /api/agents/1', [200, agent()])
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await waitFor(() => expect(received('PUT /api/agents/1')).toHaveLength(2))
  expect(received('PUT /api/agents/1')[1]).toMatchObject({ seen_hash: 'hash-2' })
})

test('keeps an edit that was taken back while it was saved', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const respond = hold('PUT /api/agents/1')
  const user = open('/agents/1/settings')
  const description = await screen.findByLabelText('Description')
  await user.type(description, '!')
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await user.type(description, '{Backspace}')

  await respond([200, agent({ description: 'Looks after the website!', role_hash: 'hash-2' })])

  expect(description).toHaveProperty('value', 'Looks after the website')
  expect(screen.queryByText('Saved.')).toBeNull()
  answer('PUT /api/agents/1', [200, agent({ role_hash: 'hash-3' })])
  await user.click(screen.getByRole('button', { name: 'Save changes' }))
  await screen.findByText('Saved.')
  expect(received('PUT /api/agents/1')[1]).toMatchObject({
    description: 'Looks after the website',
    seen_hash: 'hash-2',
  })
})

test('has no edits left if what was typed during a save changes nothing', async () => {
  answer('GET /api/agents', [200, [agent()]])
  let respond = hold('PUT /api/agents/1')
  const user = open('/agents/1/settings')
  const description = await screen.findByLabelText('Description')
  const save = screen.getByRole('button', { name: 'Save changes' })

  // It failed, so what is there is still the saved version.
  await user.type(description, '!')
  await user.click(save)
  await user.type(description, '{Backspace}')
  await respond([500, { code: 'io', message: 'A file or database operation failed.' }])
  screen.getByText('A file or database operation failed.')
  expect(save.ariaDisabled).toBe('true')
  expect(asksBeforeLeaving()).toBe(false)

  // It is saved, and typed once more.
  respond = hold('PUT /api/agents/1')
  await user.type(description, '!')
  await user.click(save)
  await user.type(description, '{Backspace}!')
  await respond([200, agent({ description: 'Looks after the website!', role_hash: 'hash-2' })])
  await screen.findByText('Saved.')
  expect(save.ariaDisabled).toBe('true')
  expect(asksBeforeLeaving()).toBe(false)
})

test('says on return why archiving failed', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const respond = hold('POST /api/agents/1/archive')
  const user = open('/agents/1/settings')
  await user.click(await screen.findByRole('button', { name: 'Archive agent' }))
  await user.click(screen.getByRole('link', { name: 'Notes' }))

  await respond([500, { code: 'io', message: 'A file or database operation failed.' }])
  await user.click(screen.getByRole('link', { name: 'Settings' }))

  expect((await screen.findByRole('alert')).textContent).toBe(
    'A file or database operation failed.',
  )
})

/** Looks through the stored folders again. */
const LOOK = 'POST /api/agents/1/access/check'

/** Stores what an agent may use, as the server does. The sites are cleaned up. */
function storesAccess(stored: StoredAccess = access()) {
  answer('GET /api/agents', [200, [agent()]])
  answer('GET /api/agents/1/access', () => [200, stored])
  answer('PUT /api/agents/1/access', (sent: Access) => {
    const sites = sent.sites.map((site) => site.replace(/^https:\/\/|\/.*$/g, '').toLowerCase())
    stored = { ...stored, ...sent, sites, work_dir_has_files: false }
    return [200, stored]
  })
  answer(LOOK, () => [200, stored])
  const changeUnseen = (fields: Partial<StoredAccess>) => {
    stored = { ...stored, ...fields }
  }
  return {
    /** Another window saves this. */
    changeElsewhere: (fields: Partial<StoredAccess>) => {
      changeUnseen(fields)
      streamSends({ type: 'agent.changed', agent_id: '1' })
    },
    /** The same, but the event does not arrive. */
    changeUnseen,
  }
}

async function findChoice(group: string, name: string) {
  const choices = await screen.findByRole('group', { name: group })
  return within(choices).getByRole<HTMLInputElement>('radio', { name })
}

const saveAccess = () => screen.getByRole('button', { name: 'Save' })
const sentAccess = () => received('PUT /api/agents/1/access') as Access[]

const INSTALLED = 'Installed programs'
const REMOVE = 'Remove what this agent installed'
const KEYS =
  'Removing it also removes the keys and logins that the agent keeps in its home, such as an SSH key.'

const NOTHING: Access = {
  general: false,
  commands: false,
  internet: 'none',
  sites: [],
  work_dir: '~/Agents/webmaster',
  folders: [],
}

test('saves what the agent may use on its own, and shows it as the server has it', async () => {
  storesAccess()
  const user = open('/agents/1/settings')
  const commands = await findChoice('Commands', 'On')
  screen.getByRole('heading', { name: 'What this agent may use' })
  expect(saveAccess().ariaDisabled).toBe('true')

  await user.click(commands)
  await user.click(await findChoice('Internet', 'Only these sites'))
  const sites = screen.getByLabelText('Sites')
  await user.type(sites, 'https://Example.com/path')
  await user.click(screen.getByRole('button', { name: 'Add a folder' }))
  await user.keyboard('~/Projects/shop')
  await user.click(saveAccess())

  await screen.findByText('Saved.')
  const sent: Access = {
    general: false,
    commands: true,
    internet: 'sites',
    sites: ['https://Example.com/path'],
    work_dir: '~/Agents/webmaster',
    folders: [{ path: '~/Projects/shop', change: false }],
  }
  // Not together with the role.
  expect(changes()).toEqual([{ route: 'PUT /api/agents/1/access', body: sent }])
  // The same field: the values from before the save did not come back in between.
  expect(sites).toHaveProperty('value', 'example.com')
  expect(document.contains(sites)).toBe(true)
  expect(commands.checked).toBe(true)
  expect(saveAccess().ariaDisabled).toBe('true')
  expect(asksBeforeLeaving()).toBe(false)
})

const findGeneral = () =>
  screen.findByRole<HTMLInputElement>('checkbox', { name: 'May add to General' })

test('saves whether the agent may add to General', async () => {
  // Also on a computer that cannot run commands.
  answer('GET /api/system', [200, { commands: 'Bubblewrap is missing.', browser: false }])
  storesAccess()
  const user = open('/agents/1/settings')
  await user.click(await findGeneral())
  // The button for it is far below.
  screen.getByText('Not saved yet.')
  await user.click(saveAccess())
  await screen.findByText('Saved.')
  expect(screen.queryByText('Not saved yet.')).toBeNull()
  expect((await findGeneral()).checked).toBe(true)
  expect(saveAccess().ariaDisabled).toBe('true')

  await user.click(await findGeneral())
  await user.click(saveAccess())

  await screen.findByText('Saved.')
  expect((await findGeneral()).checked).toBe(false)
  expect(sentAccess()).toEqual([{ ...NOTHING, general: true }, NOTHING])
})

test('says that another window has changed whether the agent may add to General', async () => {
  const server = storesAccess(access({ general: true }))
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))
  streamOpens()

  server.changeElsewhere({ general: false })

  await screen.findByText(ELSEWHERE)
  expect((await findGeneral()).checked).toBe(true)
  await user.click(screen.getByRole('button', { name: 'Use the stored values' }))
  expect((await findGeneral()).checked).toBe(false)
  expect(changes()).toEqual([])
})

test('a double click saves what the agent may use once', async () => {
  storesAccess()
  const respond = hold('PUT /api/agents/1/access')
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))

  await user.dblClick(saveAccess())
  fireEvent.click(saveAccess())
  await respond([200, access({ commands: true })])

  expect(sentAccess()).toHaveLength(1)
})

test('Enter in a field does not save, and begins a line only for the sites', async () => {
  storesAccess()
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Internet', 'Only these sites'))

  await user.type(screen.getByLabelText('Sites'), 'example.com{Enter}example.org')
  await user.type(screen.getByLabelText('Working folder'), '-new{Enter}')
  expect(changes()).toEqual([])
  await user.click(saveAccess())

  await screen.findByText('Saved.')
  expect(sentAccess()).toEqual([
    {
      ...NOTHING,
      internet: 'sites',
      sites: ['example.com', 'example.org'],
      work_dir: '~/Agents/webmaster-new',
    },
  ])
})

test('keeps what was not saved, and asks before it is lost', async () => {
  storesAccess()
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Working folder'), '-new')
  expect(asksBeforeLeaving()).toBe(true)

  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await user.click(screen.getByRole('link', { name: 'Settings' }))

  const folder = await screen.findByLabelText('Working folder')
  expect(folder).toHaveProperty('value', '~/Agents/webmaster-new')
  await user.click(screen.getByRole('button', { name: 'Discard changes' }))
  expect(folder).toHaveProperty('value', '~/Agents/webmaster')
  expect(asksBeforeLeaving()).toBe(false)
  expect(changes()).toEqual([])
})

test('has nothing to save after an edit that was taken back', async () => {
  storesAccess(access({ sites: ['example.com'], folders: [{ path: '~/a', change: false }] }))
  const user = open('/agents/1/settings')

  await user.click(await findChoice('Commands', 'On'))
  expect(saveAccess().ariaDisabled).toBe('false')
  await user.click(await findChoice('Commands', 'Off'))

  expect(saveAccess().ariaDisabled).toBe('true')
  expect(asksBeforeLeaving()).toBe(false)
})

const ELSEWHERE = /What this agent may use was changed somewhere else/

test('says that another window has changed what the agent may use', async () => {
  const server = storesAccess()
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Working folder'), '-new')
  streamOpens()
  expect(screen.queryByText(ELSEWHERE)).toBeNull()

  server.changeElsewhere({ internet: 'public' })

  await screen.findByText(ELSEWHERE)
  // What was typed is still there, and the other change is not mixed into it.
  const folder = screen.getByLabelText('Working folder')
  expect(folder).toHaveProperty('value', '~/Agents/webmaster-new')
  expect((await findChoice('Internet', 'None')).checked).toBe(true)

  await user.click(screen.getByRole('button', { name: 'Use the stored values' }))

  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  expect(folder).toHaveProperty('value', '~/Agents/webmaster')
  expect((await findChoice('Internet', 'All public sites')).checked).toBe(true)
  expect(changes()).toEqual([])
})

test('saves over the change of another window if the operator wants that', async () => {
  const server = storesAccess()
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Working folder'), '-new')
  streamOpens()
  server.changeElsewhere({ internet: 'public' })
  await screen.findByText(ELSEWHERE)

  await user.click(saveAccess())

  await screen.findByText('Saved.')
  expect(sentAccess()).toEqual([{ ...NOTHING, work_dir: '~/Agents/webmaster-new' }])
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
})

test('keeps a choice that is no longer what is stored', async () => {
  const server = storesAccess()
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))
  streamOpens()
  server.changeElsewhere({ commands: true, internet: 'public' })
  await screen.findByText(ELSEWHERE)

  // As it was stored when the edits began, but not any more.
  await user.click(await findChoice('Commands', 'Off'))

  expect((await findChoice('Commands', 'Off')).checked).toBe(true)
  expect((await findChoice('Internet', 'None')).checked).toBe(true)
  screen.getByText(ELSEWHERE)
  await user.click(saveAccess())
  await screen.findByText('Saved.')
  expect(sentAccess()).toEqual([NOTHING])
})

test('has nothing to save after another window has made the same change', async () => {
  const server = storesAccess()
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))
  streamOpens()

  server.changeElsewhere({ commands: true })

  await waitFor(() => expect(saveAccess().ariaDisabled).toBe('true'))
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  expect((await findChoice('Commands', 'On')).checked).toBe(true)
  expect(asksBeforeLeaving()).toBe(false)

  // The edits do not come back with the next change.
  server.changeElsewhere({ commands: false })
  await waitFor(async () => expect((await findChoice('Commands', 'Off')).checked).toBe(true))
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
})

test('has nothing to save when only the answer to its save was lost', async () => {
  const server = storesAccess()
  answer('PUT /api/agents/1/access', () => Promise.reject(new Error('connection lost')))
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))
  streamOpens()
  await user.click(saveAccess())
  await screen.findByText(/The server does not answer/)

  server.changeElsewhere({ commands: true })

  await waitFor(() => expect(saveAccess().ariaDisabled).toBe('true'))
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  expect(screen.queryByRole('alert')).toBeNull()
})

const LOST: [string, () => Promise<[number, unknown]>][] = [
  ['is lost', () => Promise.reject(new Error('connection lost'))],
  // Such as after a change that was made, and then something else failed.
  ['is an error', () => Promise.resolve([500, { code: 'io', message: 'The disk is full.' }])],
]

/** Saves On and chooses Off before the answer, which then tells nothing. */
async function saveOnAndChooseOff(fail: () => Promise<[number, unknown]>) {
  let end = () => {}
  const ended = new Promise<void>((resolve) => (end = resolve))
  answer('PUT /api/agents/1/access', () => ended.then(fail))
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))
  await user.click(saveAccess())
  await user.click(await findChoice('Commands', 'Off'))
  const fetched = hold('GET /api/agents/1/access')
  await act(async () => end())
  // As far as this page knows, Off is what is stored. But it cannot know.
  screen.getByRole('alert')
  expect(saveAccess().ariaDisabled).toBe('false')
  expect(asksBeforeLeaving()).toBe(true)
  return { user, fetched }
}

test.each(LOST)('keeps a choice when the answer to the save before it %s', async (_, fail) => {
  storesAccess()
  const { user, fetched } = await saveOnAndChooseOff(fail)

  // It had been stored.
  await fetched([200, access({ commands: true })])

  await screen.findByText(ELSEWHERE)
  expect((await findChoice('Commands', 'Off')).checked).toBe(true)
  screen.getByRole('alert')
  storesAccess(access({ commands: true }))
  await user.click(saveAccess())
  await screen.findByText('Saved.')
  expect(sentAccess().map(({ commands }) => commands)).toEqual([true, false])
})

test.each(LOST)('has nothing to save when the answer %s and nothing was stored', async (_, fail) => {
  storesAccess()
  const { fetched } = await saveOnAndChooseOff(fail)

  await fetched([200, access()])

  await waitFor(() => expect(saveAccess().ariaDisabled).toBe('true'))
  expect(screen.queryByRole('alert')).toBeNull()
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  expect(asksBeforeLeaving()).toBe(false)
})

test('keeps a choice after a lost answer also through a look at another page', async () => {
  storesAccess()
  const { user, fetched } = await saveOnAndChooseOff(LOST[0]![1])
  await user.click(screen.getByRole('link', { name: 'Notes' }))
  await user.click(screen.getByRole('link', { name: 'Settings' }))
  expect((await findChoice('Commands', 'Off')).checked).toBe(true)
  expect(saveAccess().ariaDisabled).toBe('false')
  // Nor through another change and back.
  await user.click(await findChoice('Internet', 'All public sites'))
  await user.click(await findChoice('Internet', 'None'))
  expect(saveAccess().ariaDisabled).toBe('false')

  await fetched([200, access({ commands: true })])

  await screen.findByText(ELSEWHERE)
  expect((await findChoice('Commands', 'Off')).checked).toBe(true)
})

test('follows another window without edits, and also when only the files are new', async () => {
  const server = storesAccess()
  const user = open('/agents/1/settings')
  await findChoice('Commands', 'On')
  streamOpens()

  server.changeElsewhere({ commands: true, work_dir_has_files: true })

  await waitFor(async () => expect((await findChoice('Commands', 'On')).checked).toBe(true))
  screen.getByText('This folder already has files.')

  // It is about the stored folder, and not about the one that is typed.
  await user.type(screen.getByLabelText('Working folder'), '-new')
  expect(screen.queryByText('This folder already has files.')).toBeNull()
  const before = received('GET /api/agents/1/access').length
  server.changeElsewhere({ work_dir_has_files: false })
  await waitFor(() =>
    expect(received('GET /api/agents/1/access').length).toBeGreaterThan(before),
  )
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
})

test('does not take its own save for a change from another window', async () => {
  const server = storesAccess()
  const respond = hold('PUT /api/agents/1/access')
  const user = open('/agents/1/settings')
  const folder = await screen.findByLabelText('Working folder')
  await user.type(folder, '-new')
  streamOpens()
  await user.click(saveAccess())

  // The event comes before the answer, and more is typed in between.
  const saved = { work_dir: '~/Agents/webmaster-new' }
  const before = received('GET /api/agents/1/access').length
  server.changeElsewhere(saved)
  await waitFor(() =>
    expect(received('GET /api/agents/1/access').length).toBeGreaterThan(before),
  )
  await user.type(folder, 'er')
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  await respond([200, access(saved)])

  expect(folder).toHaveProperty('value', '~/Agents/webmaster-newer')
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  expect(screen.queryByText('Saved.')).toBeNull()
  expect(saveAccess().ariaDisabled).toBe('false')
})

test('says that it saved if what was typed during the save changes nothing', async () => {
  storesAccess()
  const respond = hold('PUT /api/agents/1/access')
  const user = open('/agents/1/settings')
  const folder = await screen.findByLabelText('Working folder')
  await user.type(folder, 'x')
  await user.click(saveAccess())
  await user.type(folder, '{Backspace}x')

  const saved = access({ work_dir: '~/Agents/webmasterx' })
  answer('GET /api/agents/1/access', [200, saved])
  await respond([200, saved])

  await screen.findByText('Saved.')
  expect(saveAccess().ariaDisabled).toBe('true')
  expect(asksBeforeLeaving()).toBe(false)
})

test('says at the field what the server refused, and keeps the edits', async () => {
  storesAccess()
  const message = 'This is your home folder. Give a folder in it.'
  const invalid = { code: 'invalid_access', message, field: 'work_dir' }
  answer('PUT /api/agents/1/access', [422, invalid])
  const user = open('/agents/1/settings')
  const folder = await screen.findByLabelText('Working folder')
  await user.clear(folder)
  await user.type(folder, '~')
  await user.click(saveAccess())

  // Only there.
  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(document.activeElement).toBe(folder)
  expect(folder).toHaveProperty('value', '~')

  await user.type(folder, '/Projects/shop')
  storesAccess()
  await user.click(saveAccess())
  await screen.findByText('Saved.')
  expect(screen.queryByRole('alert')).toBeNull()
  expect(sentAccess().at(-1)).toMatchObject({ work_dir: '~/Projects/shop' })
})

test('drops an error together with the value that was refused', async () => {
  storesAccess()
  const message = 'This is your home folder. Give a folder in it.'
  const invalid = { code: 'invalid_access', message, field: 'work_dir' }
  answer('PUT /api/agents/1/access', [422, invalid])
  const user = open('/agents/1/settings')
  const folder = await screen.findByLabelText('Working folder')
  const typeAgain = async (path: string) => {
    await user.clear(folder)
    await user.type(folder, path)
  }
  const isFine = () => {
    expect(screen.queryByRole('alert')).toBeNull()
    expect(folder.ariaInvalid).toBe('false')
    expect(saveAccess().ariaDisabled).toBe('true')
    expect(asksBeforeLeaving()).toBe(false)
  }
  await typeAgain('~')
  await user.click(saveAccess())
  await screen.findByRole('alert')

  await user.type(folder, '/Projects')
  expect(screen.queryByRole('alert')).toBeNull()
  await typeAgain('~/Agents/webmaster')
  isFine()

  // The same if the stored value is there again before the answer.
  const respond = hold('PUT /api/agents/1/access')
  await typeAgain('~')
  await user.click(saveAccess())
  await typeAgain('~/Agents/webmaster')
  await respond([422, invalid])
  isFine()
})

test('says on return what the server refused, without taking the focus', async () => {
  storesAccess()
  const respond = hold('PUT /api/agents/1/access')
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Working folder'), '-new')
  await user.click(saveAccess())
  await user.click(screen.getByRole('link', { name: 'Notes' }))

  const message = 'This folder is inside the data folder of the app.'
  await respond([422, { code: 'invalid_access', message, field: 'work_dir' }])
  await user.click(screen.getByRole('link', { name: 'Settings' }))

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  const folder = screen.getByLabelText('Working folder')
  expect(folder).toHaveProperty('value', '~/Agents/webmaster-new')
  expect(document.activeElement).not.toBe(folder)
})

test('says why commands were refused, which is not about a field', async () => {
  storesAccess()
  const message = 'Commands do not work on this computer: Bubblewrap is missing.'
  answer('PUT /api/agents/1/access', [409, { code: 'no_commands', message }])
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))

  await user.click(saveAccess())

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect((await findChoice('Commands', 'On')).checked).toBe(true)
})

test('lets commands be turned on as soon as they work', async () => {
  storesAccess()
  const reason = 'Commands do not work on this computer: systemd gave no answer.'
  answer('GET /api/system', [200, { commands: reason, browser: false }])
  open('/agents/1/settings')
  await screen.findByText(reason)
  streamOpens()
  // The connection fetches everything again, which is not what this is about.
  await waitFor(() => expect(received('GET /api/system')).toHaveLength(2))
  expect((await findChoice('Commands', 'On')).disabled).toBe(true)

  answer('GET /api/system', [200, { commands: null, browser: false }])
  streamSends({ type: 'system.changed' })

  await waitFor(() => expect(screen.queryByText(reason)).toBeNull())
  expect((await findChoice('Commands', 'On')).disabled).toBe(false)
})

const CHECK = { name: 'Check folders again' }
const checkAgain = () => screen.getByRole('button', CHECK)
const FIRST = 'Save or discard your changes first.'

/** What a screen reader says about an element after its name. */
function descriptionOf(element: HTMLElement) {
  const ids = element.getAttribute('aria-describedby')?.split(' ') ?? []
  return ids.map((id) => document.getElementById(id)!.textContent).join(' ')
}

test('checks the stored folders again, and says when that is done', async () => {
  const stored: Access = {
    general: false,
    commands: true,
    internet: 'sites',
    sites: ['example.com', 'example.org:22'],
    work_dir: '~/Projects/shop',
    folders: [{ path: '~/Projects/site', change: true }],
  }
  storesAccess(access(stored))
  const respond = hold(LOOK)
  const user = open('/agents/1/settings')
  await findChoice('Commands', 'On')
  expect(descriptionOf(checkAgain())).toBe(
    'Press this after you add, move or replace a Git repository in one of these folders, or if ' +
      'the working folder is missing. Then the agent can use the folder again, and cannot change ' +
      'the .git of the repository. This also counts for a repository that the agent made itself: ' +
      'it cannot commit there any more.',
  )

  await user.click(checkAgain())
  await user.click(checkAgain())

  const status = screen.getByText('Checking…')
  expect(status.role).toBe('status')
  expect(checkAgain().ariaDisabled).toBe('true')
  await respond([200, access(stored)])
  // In the same place, so that a screen reader says it.
  expect(status.textContent).toBe('Checked.')
  expect(checkAgain().ariaDisabled).toBe('false')
  expect(screen.queryByText('Saved.')).toBeNull()
  // Once, and without values: the server takes those that it has.
  expect(changes()).toEqual([{ route: LOOK, body: undefined }])
})

test('offers to check folders only if commands are on as stored', async () => {
  storesAccess()
  const user = open('/agents/1/settings')
  const isThere = () => screen.queryByRole('button', CHECK) !== null
  await user.click(await findChoice('Commands', 'On'))
  // The save looks through them itself.
  expect(isThere()).toBe(false)
  expect(screen.queryByText(/^Press this after you add/)).toBeNull()

  await user.click(saveAccess())
  await screen.findByText('Saved.')
  expect(isThere()).toBe(true)

  await user.click(await findChoice('Commands', 'Off'))
  expect(isThere()).toBe(true)
  await user.click(saveAccess())
  await waitFor(() => expect(isThere()).toBe(false))
})

test('does not check folders while there is something to save', async () => {
  storesAccess(access({ commands: true }))
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Working folder'), '-new')
  expect(checkAgain().ariaDisabled).toBe('true')
  expect(descriptionOf(checkAgain())).toContain(FIRST)
  await user.click(checkAgain())
  expect(changes()).toEqual([])

  // Nor while it is being saved. A normal save does not accept what was moved.
  const respond = hold('PUT /api/agents/1/access')
  await user.click(saveAccess())
  await user.click(checkAgain())
  expect(screen.queryByText('Checking…')).toBeNull()
  const saved = access({ commands: true, work_dir: '~/Agents/webmaster-new' })
  answer('GET /api/agents/1/access', [200, saved])
  await respond([200, saved])

  await screen.findByText('Saved.')
  expect(screen.queryByText('Checked.')).toBeNull()
  expect(sentAccess()).toEqual([
    { ...NOTHING, commands: true, work_dir: '~/Agents/webmaster-new' },
  ])
  expect(checkAgain().ariaDisabled).toBe('false')
  expect(descriptionOf(checkAgain())).not.toContain(FIRST)
})

test('a check from a page that is out of date turns nothing on', async () => {
  const server = storesAccess(access({ commands: true, internet: 'public' }))
  const user = open('/agents/1/settings')
  expect((await findChoice('Internet', 'All public sites')).checked).toBe(true)
  server.changeUnseen({ internet: 'none' })

  await user.click(checkAgain())

  await screen.findByText('Checked.')
  expect(changes()).toEqual([{ route: LOOK, body: undefined }])
  expect((await findChoice('Internet', 'None')).checked).toBe(true)
})

test('says if a check shows that somebody has changed what was typed on', async () => {
  const server = storesAccess(access({ commands: true, internet: 'public' }))
  const respond = hold(LOOK)
  const user = open('/agents/1/settings')
  const folder = await screen.findByLabelText('Working folder')
  await user.click(checkAgain())
  await user.type(folder, '-new')

  server.changeUnseen({ internet: 'none' })
  await respond([200, access({ commands: true })])

  await screen.findByText(ELSEWHERE)
  expect(folder).toHaveProperty('value', '~/Agents/webmaster-new')
})

test('does not save while folders are checked, and keeps what was typed meanwhile', async () => {
  storesAccess(access({ commands: true }))
  const respond = hold(LOOK)
  const user = open('/agents/1/settings')
  const folder = await screen.findByLabelText('Working folder')
  await user.click(checkAgain())

  await user.type(folder, '-new')
  expect(saveAccess().ariaDisabled).toBe('true')
  await user.click(saveAccess())
  expect(changes()).toEqual([{ route: LOOK, body: undefined }])
  await respond([200, access({ commands: true })])

  screen.getByText('Checked.')
  expect(folder).toHaveProperty('value', '~/Agents/webmaster-new')
  expect(screen.queryByText(ELSEWHERE)).toBeNull()
  expect(saveAccess().ariaDisabled).toBe('false')
})

test('says at the field what is wrong with folders that were checked again', async () => {
  storesAccess(access({ commands: true, folders: [{ path: '~/Projects/site', change: true }] }))
  const message = '"~/Projects/site" does not exist.'
  answer(LOOK, [422, { code: 'invalid_access', message, field: 'folders' }])
  const user = open('/agents/1/settings')
  await screen.findByLabelText('Folder 1')

  await user.click(checkAgain())

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(document.activeElement).toBe(screen.getByRole('group', { name: 'More folders' }))
  expect(screen.queryByText('Checked.')).toBeNull()
  expect(screen.queryByText('Checking…')).toBeNull()

  // It stays as long as the folder that was refused is there.
  const isSaid = () => screen.queryByRole('alert')?.textContent === message
  await user.click(screen.getByRole('button', { name: 'Add a folder' }))
  expect(isSaid()).toBe(true)
  await user.click(screen.getByRole('button', { name: 'Remove folder 2' }))
  expect(isSaid()).toBe(true)
  await user.click(await findChoice('Internet', 'All public sites'))
  await user.click(await findChoice('Internet', 'None'))
  expect(isSaid()).toBe(true)
  await user.click(screen.getByRole('button', { name: 'Add a folder' }))
  await user.keyboard('~/Projects/shop')
  expect(document.activeElement).toBe(screen.getByLabelText('Folder 2'))
  await user.click(screen.getByRole('button', { name: 'Discard changes' }))
  expect(isSaid()).toBe(true)

  await user.type(screen.getByLabelText('Folder 1'), '-2')
  expect(screen.queryByRole('alert')).toBeNull()
})

const MISSING = '"~/Agents/webmaster" does not exist. Press "Check folders again".'
const GONE = '"~/Prices" does not exist. Put it back.'
const NOT_ALL = 'Not all folders can be used. The reason is next to the folder.'
const WITH_PRICES = {
  commands: true,
  folders: [
    { path: '~/Projects', change: true },
    { path: '~/Prices', change: false },
  ],
}

test('says next to each stored folder why it cannot be used, until that is over', async () => {
  const folder_problems = { '~/Agents/webmaster': MISSING, '~/Prices': GONE }
  const server = storesAccess(access({ ...WITH_PRICES, folder_problems }))
  const user = open('/agents/1/settings')

  const folder = await screen.findByLabelText('Working folder')
  expect(descriptionOf(folder)).toContain(MISSING)
  expect(descriptionOf(screen.getByLabelText('Folder 2'))).toContain(GONE)
  expect(descriptionOf(screen.getByLabelText('Folder 1'))).not.toContain('does not exist')
  // The operator has just come to the page, and nothing happened there.
  expect(screen.queryByRole('alert')).toBeNull()
  expect(document.activeElement).toBe(document.body)

  // The button made the working folder. The other one is still gone.
  server.changeUnseen({ folder_problems: { '~/Prices': GONE } })
  await user.click(checkAgain())
  const status = await screen.findByText(NOT_ALL)
  expect(status.role).toBe('status')
  expect(screen.queryByText('Checked.')).toBeNull()
  expect(screen.queryByText(MISSING)).toBeNull()
  screen.getByText(GONE)

  server.changeUnseen({ folder_problems: {} })
  await user.click(checkAgain())
  await screen.findByText('Checked.')
  expect(screen.queryByText(NOT_ALL)).toBeNull()
  expect(screen.queryByText(GONE)).toBeNull()
})

test('says after a save that not all folders can be used', async () => {
  const server = storesAccess(access({ ...WITH_PRICES, commands: false }))
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))
  server.changeUnseen({ folder_problems: { '~/Prices': GONE } })

  await user.click(saveAccess())

  await screen.findByText(`Saved. ${NOT_ALL}`)
  screen.getByText(GONE)
})

test('says once what the check has refused, if that is what was known', async () => {
  storesAccess(access({ ...WITH_PRICES, folder_problems: { '~/Projects': GONE } }))
  answer(LOOK, [422, { code: 'invalid_access', message: GONE, field: 'folders' }])
  const user = open('/agents/1/settings')
  await screen.findByText(GONE)

  await user.click(checkAgain())

  await screen.findByRole('alert')
  expect(screen.getAllByText(GONE)).toHaveLength(1)
})

test('says nothing about the folders of an archived agent, which uses none', async () => {
  storesAccess(access({ ...WITH_PRICES, folder_problems: { '~/Prices': GONE } }))
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  open('/agents/1/settings')

  await screen.findByLabelText('Folder 2')

  expect(screen.queryByText(GONE)).toBeNull()
})

test('says what is wrong with a checked folder until the next check or save', async () => {
  storesAccess(access({ commands: true }))
  const invalid = { code: 'invalid_access', message: 'It does not exist.', field: 'work_dir' }
  const refuse = async () => {
    answer(LOOK, [422, invalid])
    await user.click(checkAgain())
    expect((await screen.findByRole('alert')).textContent).toBe(invalid.message)
  }
  const user = open('/agents/1/settings')
  await findChoice('Commands', 'On')

  await refuse()
  answer(LOOK, [200, access({ commands: true })])
  await user.click(checkAgain())
  await screen.findByText('Checked.')
  expect(screen.queryByRole('alert')).toBeNull()

  await refuse()
  await user.click(await findChoice('Internet', 'All public sites'))
  await user.click(saveAccess())
  await screen.findByText('Saved.')
  expect(screen.queryByRole('alert')).toBeNull()
})

test('shows what an archived agent may use, without a form', async () => {
  const folders = [{ path: '~/Projects/shop', change: true }]
  storesAccess(access({ general: true, commands: true, folders }))
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  answer('GET /api/agents/1/home', [200, { bytes: 512 }])
  open('/agents/1/settings')

  expect(await findGeneral()).toMatchObject({ checked: true, disabled: true })

  const on = await findChoice('Commands', 'On')
  expect(on).toMatchObject({ checked: true, disabled: true })
  expect(screen.getByLabelText('Folder 1')).toMatchObject({
    value: '~/Projects/shop',
    readOnly: true,
  })
  await screen.findByText('What this agent installed takes 512 bytes.')
  const buttons = within(screen.getByRole('main')).getAllByRole('button')
  expect(buttons.map((button) => button.textContent)).toEqual([
    'Restore agent',
    REMOVE,
    DELETE_AGENT,
  ])
})

test('says that unsaved changes of what an agent may use outlive its archiving', async () => {
  storesAccess()
  answer('POST /api/agents/1/archive', [200, agent({ state: 'archived' })])
  const user = open('/agents/1/settings')
  await user.click(await findChoice('Commands', 'On'))

  await user.click(screen.getByRole('button', { name: 'Archive agent' }))

  await screen.findByText('Your unsaved changes are kept until then.')
  // The stored values, and not the unsaved ones.
  expect((await findChoice('Commands', 'Off')).checked).toBe(true)
})

test('says that an unsent server for SSH outlives the archiving, if there is a key', async () => {
  const kept = 'Your unsaved changes are kept until then.'
  answer('GET /api/agents', [200, [agent()]])
  answer('GET /api/agents/1/ssh', [200, ssh({ public_key: 'ecdsa-sha2-nistp256 AAAA' })])
  answer('POST /api/agents/1/archive', [200, agent({ state: 'archived' })])
  answer('POST /api/agents/1/restore', [200, agent()])
  const user = open('/agents/1/settings')
  const field = () => screen.findByRole('textbox', { name: 'Server' })
  const archive = async () => {
    await user.click(screen.getByRole('button', { name: 'Archive agent' }))
    return screen.findByRole('button', { name: 'Restore agent' })
  }
  // The browser would not ask because of spaces either.
  await user.type(await field(), ' ')
  let restore = await archive()
  expect(screen.queryByText(kept)).toBeNull()

  await user.click(restore)
  await user.type(await field(), 'deploy@example')
  restore = await archive()
  await screen.findByText(kept)

  await user.click(restore)
  expect(await field()).toHaveProperty('value', ' deploy@example')

  // Somebody deletes the key elsewhere.
  answer('GET /api/agents/1/ssh', [200, ssh()])
  streamOpens()
  await screen.findByRole('button', { name: 'Make a key' })
  await archive()
  expect(screen.queryByText(kept)).toBeNull()
})

test('says why what an agent may use is not there, and tries again', async () => {
  storesAccess()
  answer('GET /api/agents/1/access', [500, { code: 'io', message: 'The database is locked.' }])
  const user = open('/agents/1/settings')
  await screen.findByText('The database is locked.')

  answer('GET /api/agents/1/access', [200, access({ commands: true })])
  await user.click(screen.getByRole('button', { name: 'Try again' }))

  expect((await findChoice('Commands', 'On')).checked).toBe(true)
})


test('removes what the agent installed, but only after a question', async () => {
  storesAccess()
  let bytes = 1_234_567_890
  answer('GET /api/agents/1/home', () => [200, { bytes }])
  answer('DELETE /api/agents/1/home', () => {
    bytes = 0
    return [204]
  })
  const user = open('/agents/1/settings')
  const remove = await screen.findByRole('button', { name: REMOVE })
  screen.getByText('What this agent installed takes 1.2 GB.')
  screen.getByText(KEYS)

  await user.click(remove)
  const question = screen.getByRole('group', {
    name:
      'Remove all programs that this agent installed, their settings, and the keys and logins ' +
      'that it keeps in its home, such as an SSH key? Its folders stay as they are. This cannot ' +
      'be undone.',
  })
  // Not a button of it, which a second Enter would press.
  expect(document.activeElement?.textContent).toMatch(/^Remove all programs that this agent/)
  await user.click(within(question).getByRole('button', { name: 'Cancel' }))
  expect(document.activeElement).toBe(screen.getByRole('button', { name: REMOVE }))
  expect(changes()).toEqual([])

  await user.click(screen.getByRole('button', { name: REMOVE }))
  // The second click of a double click, which lands on what is there by then.
  fireEvent.click(screen.getByRole('button', { name: 'Remove' }), { detail: 2 })
  expect(changes()).toEqual([])
  await user.click(screen.getByRole('button', { name: 'Remove' }))

  await screen.findByText('This agent has not installed anything.')
  expect(changes()).toEqual([{ route: 'DELETE /api/agents/1/home', body: undefined }])
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: INSTALLED }))
  expect(screen.queryByRole('button', { name: REMOVE })).toBeNull()
  expect(screen.queryByText(KEYS)).toBeNull()
})

test.each([
  ['an archived agent', agent({ state: 'archived' })],
  // It cannot be used again, and still takes the space.
  ['an archived agent without a readable file', unreadable({ state: 'archived' })],
])('removes what %s installed, and says so until the operator leaves', async (_, archived) => {
  let bytes = 1_234_567_890
  answer('GET /api/agents', [200, [archived]])
  answer('GET /api/agents/1/home', () => [200, { bytes }])
  answer('DELETE /api/agents/1/home', () => {
    bytes = 0
    return [204]
  })
  const user = open('/agents/1/settings')

  await user.click(await screen.findByRole('button', { name: REMOVE }))
  screen.getByRole('group', { name: /^Remove all programs that this agent/ })
  expect(changes()).toEqual([])
  await user.click(screen.getByRole('button', { name: 'Remove' }))

  await screen.findByText('This agent has not installed anything.')
  expect(changes()).toEqual([{ route: 'DELETE /api/agents/1/home', body: undefined }])
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: INSTALLED }))
  expect(screen.queryByRole('button', { name: REMOVE })).toBeNull()

  const tabs = within(screen.getByRole('navigation', { name: 'webmaster' }))
  await user.click(tabs.getByRole('link', { name: 'Notes' }))
  await user.click(tabs.getByRole('link', { name: 'Settings' }))
  await screen.findByRole('button', { name: 'Restore agent' })
  expect(screen.queryByRole('heading', { name: INSTALLED })).toBeNull()
})

test('has nothing about the programs of an archived agent that installed none', async () => {
  const respond = hold('GET /api/agents/1/home')
  answer('GET /api/agents', [200, [agent({ state: 'archived' })]])
  open('/agents/1/settings')
  await findChoice('Commands', 'Off')
  expect(screen.queryByRole('heading', { name: INSTALLED })).toBeNull()

  await respond([200, { bytes: 0 }])

  expect(screen.queryByRole('heading', { name: INSTALLED })).toBeNull()
})

test('says why what the agent installed could not be removed', async () => {
  storesAccess()
  answer('GET /api/agents/1/home', [200, { bytes: 4096 }])
  const message = 'A command of this agent is running. Stop it first.'
  answer('DELETE /api/agents/1/home', [409, { code: 'busy', message }])
  const user = open('/agents/1/settings')
  await user.click(await screen.findByRole('button', { name: REMOVE }))

  await user.click(screen.getByRole('button', { name: 'Remove' }))

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  screen.getByText('What this agent installed takes 4.1 kB.')
})

/** The page of an archived agent, with the question whether to delete it. */
async function asksToDelete(archived = agent({ state: 'archived' })) {
  let agents = [archived, agent({ id: '2', name: 'helper' })]
  answer('GET /api/agents', () => [200, agents])
  const user = open('/agents/1/settings')
  await user.click(await screen.findByRole('button', { name: DELETE_AGENT }))
  const question = screen.getByRole('group', { name: /^Delete webmaster\?/ })
  return {
    user,
    question: within(question),
    /** The server has deleted it. */
    goes: () => {
      agents = agents.slice(1)
    },
  }
}

const WITH_FILE = 'Also delete ~/.claude/agents/webmaster.md'
const ON_SERVERS = /delete its public line on your servers/

test.each([
  ['an archived agent', agent({ state: 'archived' })],
  ['an archived agent without a readable file', unreadable({ state: 'archived' })],
])('deletes %s after a question, and goes to the start page', async (_, archived) => {
  const { user, question, goes } = await asksToDelete(archived)
  answer('DELETE /api/agents/1?file=false', () => {
    goes()
    return [204]
  })
  question.getByText(
    'Delete webmaster? Its notes, files, conversations, SSH key and installed programs go too. What it added to General stays. This cannot be undone.',
  )
  expect(question.getByRole('checkbox', { name: WITH_FILE })).toHaveProperty('checked', false)
  expect(question.queryByText(ON_SERVERS)).toBeNull()
  expect(changes()).toEqual([])

  await user.click(question.getByRole('button', { name: 'Delete' }))

  const said = await screen.findByText('webmaster was deleted.')
  expect(document.activeElement).toBe(said)
  expect(window.location.pathname).toBe('/')
  expect(changes()).toEqual([{ route: 'DELETE /api/agents/1?file=false', body: undefined }])
  screen.getByRole('link', { name: /^helper/ })
  expect(screen.queryByRole('link', { name: /^webmaster/ })).toBeNull()

  await user.click(screen.getByRole('link', { name: /^helper/ }))
  expect(screen.queryByText('webmaster was deleted.')).toBeNull()

  act(() => window.history.back())
  await waitFor(() => expect(window.location.pathname).toBe('/'))
  await screen.findByText('Choose an agent from the list, or create a new one.')
  expect(screen.queryByText('webmaster was deleted.')).toBeNull()
})

test('deletes the file of an agent only if the operator wants it', async () => {
  const { user, question, goes } = await asksToDelete(
    agent({ state: 'archived', changed_outside: true }),
  )
  answer('DELETE /api/agents/1?file=true', () => {
    goes()
    return [204]
  })
  question.getByText('This file was changed outside the app.')

  await user.click(question.getByRole('checkbox', { name: WITH_FILE }))
  await user.click(question.getByRole('button', { name: 'Delete' }))

  await screen.findByText('webmaster was deleted.')
})

test('reminds of the public line of an agent with an SSH key', async () => {
  answer('GET /api/agents/1/ssh', [200, ssh({ public_key: 'ecdsa-sha2-nistp256 AAAA' })])

  const { question } = await asksToDelete()

  await question.findByText(ON_SERVERS)
  expect(question.queryByText('This file was changed outside the app.')).toBeNull()
})

test('does not delete an agent without a yes', async () => {
  const { user, question } = await asksToDelete()

  await user.click(question.getByRole('button', { name: 'Cancel' }))

  expect(document.activeElement).toBe(screen.getByRole('button', { name: DELETE_AGENT }))
  expect(changes()).toEqual([])
})

test('says why an agent was not deleted, and tries again with the same choice', async () => {
  const { user, question, goes } = await asksToDelete()
  const message = 'This agent is still stopping. Try again in a moment.'
  const answers: [number, unknown?][] = [[409, { code: 'busy', message }], [204]]
  answer('DELETE /api/agents/1?file=true', () => {
    const next = answers.shift()!
    if (next[0] === 204) goes()
    return next
  })
  await user.click(question.getByRole('checkbox', { name: WITH_FILE }))
  await user.click(question.getByRole('button', { name: 'Delete' }))
  expect((await screen.findByRole('alert')).textContent).toBe(message)

  // Also after a look at another page.
  const tabs = within(screen.getByRole('navigation', { name: 'webmaster' }))
  await user.click(tabs.getByRole('link', { name: 'Notes' }))
  await user.click(tabs.getByRole('link', { name: 'Settings' }))
  await user.click(await screen.findByRole('button', { name: DELETE_AGENT }))
  await user.click(screen.getByRole('checkbox', { name: WITH_FILE }))
  await user.click(screen.getByRole('button', { name: 'Delete' }))

  await screen.findByText('webmaster was deleted.')
})

test('takes an agent that somebody else has deleted for deleted', async () => {
  const { user, question, goes } = await asksToDelete()
  answer('DELETE /api/agents/1?file=false', () => {
    goes()
    return [404, { code: 'not_found', message: 'There is no such agent.' }]
  })

  await user.click(question.getByRole('button', { name: 'Delete' }))

  await screen.findByText('webmaster was deleted.')
})

test('goes to the start page also if the list is without the agent before the answer', async () => {
  const { user, question, goes } = await asksToDelete()
  const respond = hold('DELETE /api/agents/1?file=false')
  await user.click(question.getByRole('button', { name: 'Delete' }))
  goes()
  streamSends({ type: 'agent.changed', agent_id: '1' })
  await screen.findByText('There is no such agent.')

  await respond([204])

  await screen.findByText('webmaster was deleted.')
  expect(window.location.pathname).toBe('/')
})

test('drops what was typed for an agent that is deleted elsewhere', async () => {
  let agents = [agent(), agent({ id: '2', name: 'helper' })]
  answer('GET /api/agents', () => [200, agents])
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'Be brief.')
  await user.click(screen.getByRole('link', { name: /^helper/ }))
  expect(asksBeforeLeaving()).toBe(true)

  agents = agents.slice(1)
  streamSends({ type: 'agent.changed', agent_id: '1' })

  await waitFor(() => expect(asksBeforeLeaving()).toBe(false))
})
