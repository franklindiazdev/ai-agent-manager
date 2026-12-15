import { screen, waitFor } from '@testing-library/react'
import { expect, test } from 'vitest'
import {
  LOGGED_OUT,
  agent,
  answer,
  open,
  streamDrops,
  streamOpens,
  streamSends,
} from './testing.tsx'

const UPDATED = 'AI Agent Manager was updated. Reload this page.'

// One test in its own file, because a page knows its version until it is loaded
// again.
test('says that the app was updated, also after a new login', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const user = open('/agents/1/notes')
  await screen.findByRole('heading', { name: 'webmaster' })
  streamOpens()
  streamSends({ type: 'web.version', id: 'first' })
  // A restart without an update.
  streamDrops()
  streamOpens()
  streamSends({ type: 'web.version', id: 'first' })
  expect(screen.queryByText(UPDATED)).toBeNull()

  streamDrops()
  streamOpens()
  streamSends({ type: 'web.version', id: 'second' })
  expect(screen.getByText(UPDATED).getAttribute('role')).toBe('status')

  // It is still the old page after a new login.
  answer('GET /api/me', LOGGED_OUT)
  streamDrops()
  answer('POST /api/login', [204])
  answer('GET /api/me', [204])
  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  await screen.findByRole('heading', { name: 'webmaster' })
  streamOpens()
  streamSends({ type: 'web.version', id: 'second' })
  await waitFor(() => screen.getByText(UPDATED))
})
