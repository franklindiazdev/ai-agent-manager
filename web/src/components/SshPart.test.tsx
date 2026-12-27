import { screen, waitFor, within } from '@testing-library/react'
import { expect, test } from 'vitest'
import type { Ssh } from '../ssh.ts'
import {
  access,
  agent,
  answer,
  asksBeforeLeaving,
  changes,
  hold,
  isBefore,
  open,
  received,
  ssh,
  unreadable,
} from '../testing.tsx'

const PATH = '/api/agents/1/ssh'
const LINE = 'ecdsa-sha2-nistp256 AAAAE2VjZHNh webmaster@ai-agent-manager'
const INTRO =
  'This agent can log in to servers that you list, with a key in the TPM of this computer. ' +
  'It can use the key but never read it.'
const PUT_LINE = 'Put this line in ~/.ssh/authorized_keys on each server.'
const COMPARE = 'Compare this with what your provider or the server itself says.'
const OFF = 'Commands are off, so this agent cannot use its key now.'

function server(fields: Partial<Ssh['servers'][number]> = {}): Ssh['servers'][number] {
  return {
    id: 's1',
    login: 'deploy@example.com',
    host_keys: [{ kind: 'ED25519', fingerprint: 'SHA256:abc' }],
    not_reached: null,
    ...fields,
  }
}

/** Has this for SSH, and what each change makes of it, as the server does. */
function has(fields: Partial<Ssh> = {}) {
  let now = ssh(fields)
  answer('GET /api/agents/1/ssh', () => [200, now])
  return (route: string, fields: Partial<Ssh>) =>
    answer(route, () => [200, (now = { ...now, ...fields })])
}

/** Commands are on, unless a test says otherwise. */
function show(shown = agent(), commands = true) {
  answer('GET /api/agents', [200, [shown]])
  answer('GET /api/agents/1/access', [200, access({ commands })])
  return open('/agents/1/settings')
}

async function findPart() {
  const heading = await screen.findByRole('heading', { name: 'SSH key' })
  return within(heading.closest('section')!)
}

const findLine = () => screen.findByRole<HTMLTextAreaElement>('textbox', { name: 'Public key' })
const field = () => screen.getByRole<HTMLInputElement>('textbox', { name: 'Server' })
const button = (name: string) => screen.getByRole('button', { name })
const rows = () => within(screen.getByRole('list', { name: 'Servers' })).getAllByRole('listitem')

test('makes a key', async () => {
  const becomes = has()
  becomes(`POST ${PATH}/key`, { public_key: LINE })
  const user = show()
  const part = await findPart()
  await part.findByText(INTRO)
  expect(part.queryByRole('textbox')).toBeNull()

  await user.click(await part.findByRole('button', { name: 'Make a key' }))

  const line = await findLine()
  expect(line.value).toBe(LINE)
  expect(line.readOnly).toBe(true)
  expect(document.activeElement).toBe(line)
  part.getByText(PUT_LINE)
  part.getByRole('button', { name: 'Copy' })
  expect(part.queryByRole('button', { name: 'Make a key' })).toBeNull()
  expect(changes()).toEqual([{ route: `POST ${PATH}/key`, body: undefined }])
})

/** The TPM can take a while, and the operator goes on meanwhile. */
test.each([
  ['stays in another field', () => screen.getByLabelText('Description'), false],
  ['comes to the line from this part', () => screen.getByRole('heading', { name: 'SSH key' }), true],
])('the focus %s when the key is made', async (_, place, comes) => {
  has()
  const respond = hold(`POST ${PATH}/key`)
  const user = show()
  await user.click(await screen.findByRole('button', { name: 'Make a key' }))
  await user.click(place())
  expect(document.activeElement).toBe(place())

  answer(`GET ${PATH}`, [200, ssh({ public_key: LINE })])
  await respond([200, ssh({ public_key: LINE })])

  const line = await findLine()
  expect(document.activeElement).toBe(comes ? line : place())
})

test('copies the line, and says so only after that', async () => {
  has({ public_key: LINE })
  const user = show()
  await user.click(await screen.findByRole('button', { name: 'Copy' }))
  await screen.findByText('Copied.')
  expect(await navigator.clipboard.readText()).toBe(LINE)
})

test('says that the line could not be copied', async () => {
  has({ public_key: LINE })
  const user = show()
  const copy = await screen.findByRole('button', { name: 'Copy' })
  navigator.clipboard.writeText = () => Promise.reject(new Error('denied'))
  await user.click(copy)
  await screen.findByText('Could not copy. Select the line and copy it yourself.')
  expect(screen.queryByText('Copied.')).toBeNull()
})

test('has no button to copy where the page cannot do it', async () => {
  has({ public_key: LINE })
  show()
  // As on a page without HTTPS that is not on this computer.
  Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true })
  expect((await findLine()).value).toBe(LINE)
  expect(screen.queryByRole('button', { name: 'Copy' })).toBeNull()
})

test('says why there is no key', async () => {
  const message = 'This computer has no TPM that the app can find.'
  has()
  answer(`POST ${PATH}/key`, [409, { code: 'no_tpm', message }])
  const user = show()

  await user.click(await screen.findByRole('button', { name: 'Make a key' }))

  const alert = await screen.findByRole('alert')
  expect(alert.textContent).toBe(message)
  expect(isBefore(alert, button('Make a key'))).toBe(true)
})

test('adds a server', async () => {
  has({ public_key: LINE })
  const respond = hold(`POST ${PATH}/servers`)
  const user = show()
  await findLine()
  const hint = document.getElementById(field().getAttribute('aria-describedby')!)!
  expect(hint.textContent).toBe('Such as deploy@example.com or deploy@example.com:2222')
  expect(screen.queryByText(COMPARE)).toBeNull()
  expect(button('Add').ariaDisabled).toBe('true')

  await user.type(field(), 'deploy@example.com')
  await user.click(button('Add'))

  screen.getByText('Looking up the server…')
  expect(button('Add').ariaDisabled).toBe('true')
  expect(received(`POST ${PATH}/servers`)).toEqual([{ server: 'deploy@example.com' }])
  const added = ssh({ public_key: LINE, servers: [server()] })
  answer(`GET ${PATH}`, [200, added])
  await respond([200, added])

  const compare = await screen.findByText(COMPARE)
  expect(isBefore(compare, screen.getByRole('list', { name: 'Servers' }))).toBe(true)
  expect(rows()).toHaveLength(1)
  expect(rows()[0]!.textContent).toContain('deploy@example.com')
  expect(rows()[0]!.textContent).toContain('ED25519 SHA256:abc')
  expect(field().value).toBe('')
  expect(screen.queryByText('Looking up the server…')).toBeNull()
})

test('keeps what was typed if the server is refused', async () => {
  const message = 'example.com did not answer.'
  has({ public_key: LINE })
  answer(`POST ${PATH}/servers`, [502, { code: 'no_host_key', message }])
  const user = show()
  await findLine()

  await user.type(field(), 'deploy@example.com{Enter}')

  expect((await screen.findByRole('alert')).textContent).toBe(message)
  expect(field().value).toBe('deploy@example.com')
})

test('can look up and remove each server', async () => {
  const other = server({ id: 's2', login: 'git@github.com' })
  const becomes = has({ public_key: LINE, servers: [server(), other] })
  const changed = server({ host_keys: [{ kind: 'ED25519', fingerprint: 'SHA256:new' }] })
  becomes(`POST ${PATH}/servers/s1/look-up`, { servers: [changed, other] })
  becomes(`DELETE ${PATH}/servers/s1`, { servers: [other] })
  const user = show()
  await findLine()
  button('Look up git@github.com again')
  button('Remove git@github.com')

  await user.click(button('Look up deploy@example.com again'))
  await screen.findByText('ED25519 SHA256:new')

  await user.click(button('Remove deploy@example.com'))

  await screen.findByRole('button', { name: 'Remove git@github.com' })
  expect(rows()).toHaveLength(1)
  // The row that had the focus is gone.
  expect(document.activeElement).toBe(rows()[0])
  expect(changes()).toEqual([
    { route: `POST ${PATH}/servers/s1/look-up`, body: undefined },
    { route: `DELETE ${PATH}/servers/s1`, body: undefined },
  ])
})

/** The keys are often the same, and then nothing else shows that it worked. */
test('says that a server was looked up, until the next action in its row', async () => {
  const other = server({ id: 's2', login: 'git@github.com' })
  const becomes = has({ public_key: LINE, servers: [server(), other] })
  becomes(`POST ${PATH}/servers/s1/look-up`, {})
  const user = show()
  await findLine()
  const said = () => rows().map((row) => within(row).getByRole('status').textContent)
  expect(said()).toEqual(['', ''])

  await user.click(button('Look up deploy@example.com again'))
  await within(rows()[0]!).findByText('Looked up.')
  expect(said()).toEqual(['Looked up.', ''])

  const respond = hold(`POST ${PATH}/servers/s1/look-up`)
  await user.click(button('Look up deploy@example.com again'))
  expect(said()).toEqual(['Looking up the server…', ''])
  await respond([502, { code: 'no_host_key', message: 'No answer.' }])
  expect(said()).toEqual(['', ''])

  becomes(`POST ${PATH}/servers/s1/look-up`, {})
  await user.click(button('Look up deploy@example.com again'))
  await within(rows()[0]!).findByText('Looked up.')
  hold(`DELETE ${PATH}/servers/s1`)
  await user.click(button('Remove deploy@example.com'))
  expect(said()).toEqual(['', ''])
})

test('says in its row why a server could not be looked up', async () => {
  const message = 'example.com did not answer.'
  has({ public_key: LINE, servers: [server()] })
  const respond = hold(`POST ${PATH}/servers/s1/look-up`)
  const user = show()
  await findLine()

  await user.click(button('Look up deploy@example.com again'))
  within(rows()[0]!).getByText('Looking up the server…')
  await respond([502, { code: 'no_host_key', message }])

  expect(within(rows()[0]!).getByRole('alert').textContent).toBe(message)
})

test('says what a server needs', async () => {
  const not_reached = "Not reachable: Internet doesn't include example.com:22."
  const other = server({ id: 's2', login: 'git@github.com' })
  has({ public_key: LINE, servers: [server({ not_reached }), other] })
  show()
  await findLine()
  within(rows()[0]!).getByText(not_reached)
  expect(rows()[1]!.textContent).not.toContain('Not reachable')
})

test('asks before the key is deleted', async () => {
  const question =
    'Delete the key? The agent can no longer log in with it, and the list of servers goes ' +
    'too. This cannot be undone.'
  const becomes = has({ public_key: LINE, servers: [server()] })
  becomes(`DELETE ${PATH}/key`, { public_key: null, servers: [] })
  const user = show()

  await user.click(await screen.findByRole('button', { name: 'Delete the key' }))
  screen.getByRole('group', { name: question })
  await user.click(button('Cancel'))
  expect(document.activeElement).toBe(button('Delete the key'))
  expect(changes()).toEqual([])

  await user.click(button('Delete the key'))
  await user.click(button('Delete'))

  await screen.findByRole('button', { name: 'Make a key' })
  expect(changes()).toEqual([{ route: `DELETE ${PATH}/key`, body: undefined }])
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'SSH key' }))
  expect(screen.queryByRole('list', { name: 'Servers' })).toBeNull()
})

test.each([
  ['an agent', agent()],
  ['an archived agent', agent({ state: 'archived' })],
])('drops an unsent server with the key of %s', async (_, shown) => {
  const becomes = has({ public_key: LINE })
  becomes(`DELETE ${PATH}/key`, { public_key: null, servers: [] })
  answer('POST /api/agents/1/archive', [200, shown])
  const user = show()
  await findLine()
  await user.type(field(), 'deploy@example')
  if (shown.state === 'archived') await user.click(button('Archive agent'))
  expect(asksBeforeLeaving()).toBe(true)

  await user.click(await screen.findByRole('button', { name: 'Delete the key' }))
  expect(asksBeforeLeaving()).toBe(true)
  await user.click(button('Delete'))

  await waitFor(() => expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull())
  // Its field is gone, so nobody could send or empty it any more.
  expect(asksBeforeLeaving()).toBe(false)
  expect(screen.queryByText('Your unsaved changes are kept until then.')).toBeNull()
})

test('says that commands are off', async () => {
  has({ public_key: LINE })
  show(agent(), false)
  await screen.findByText(OFF)
})

test('says nothing of commands that are on', async () => {
  has({ public_key: LINE })
  show()
  await findLine()
  await screen.findByRole('radio', { name: 'On', checked: true })
  expect(screen.queryByText(OFF)).toBeNull()
})

test.each([
  ['an archived agent', agent({ state: 'archived' })],
  ['an archived agent without a readable file', unreadable({ state: 'archived' })],
])('%s can only lose its key', async (_, archived) => {
  const becomes = has({ public_key: LINE, servers: [server()] })
  becomes(`DELETE ${PATH}/key`, { public_key: null, servers: [] })
  const user = show(archived, false)
  const part = await findPart()
  await part.findByRole('button', { name: 'Delete the key' })
  expect(part.getAllByRole('button').map((b) => b.ariaLabel ?? b.textContent)).toEqual([
    'Remove deploy@example.com',
    'Delete the key',
  ])
  expect(part.queryByRole('textbox', { name: 'Server' })).toBeNull()
  expect(part.queryByText(OFF)).toBeNull()

  await user.click(part.getByRole('button', { name: 'Delete the key' }))
  await user.click(part.getByRole('button', { name: 'Delete' }))

  await part.findByText('The key was deleted.')
  expect(part.queryByRole('button')).toBeNull()
  expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'SSH key' }))
})

test('is not there for an archived agent without a key', async () => {
  has()
  show(agent({ state: 'archived' }))
  await screen.findByRole('button', { name: 'Restore agent' })
  await screen.findByRole('radio', { name: 'On', checked: true })
  expect(screen.queryByRole('heading', { name: 'SSH key' })).toBeNull()
})

test('shows hidden characters', async () => {
  const login = 'a\u202eb@example.com'
  const host_keys = [{ kind: 'ED\u202e25519', fingerprint: 'SHA256:a\u202ebc' }]
  has({ public_key: LINE, servers: [server({ login, host_keys })] })
  show()
  await findLine()
  expect(rows()[0]!.textContent).toContain('a⟨U+202E⟩b@example.com')
  button('Remove a⟨U+202E⟩b@example.com')
  expect(rows()[0]!.textContent).toContain('ED⟨U+202E⟩25519 SHA256:a⟨U+202E⟩bc')
  expect(document.body.textContent).not.toContain('\u202e')
})

test('says why the key cannot be shown, and tries again', async () => {
  answer(`GET ${PATH}`, [500, { code: 'io', message: 'The database is locked.' }])
  const user = show()
  await screen.findByText('The database is locked.')
  has({ public_key: LINE })
  await user.click(button('Try again'))
  expect((await findLine()).value).toBe(LINE)
})
