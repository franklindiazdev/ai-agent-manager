import { screen, waitFor } from '@testing-library/react'
import { expect, onTestFinished, test } from 'vitest'
import { agent, answer, open, streamOpens, streamSends } from './testing.tsx'

// In its own file, like the one in `updated.test.tsx`.
test('says that the app was updated while the page was left at the login', async () => {
  // As the server sends the page.
  const version = document.createElement('meta')
  version.name = 'web-version'
  version.content = 'first'
  document.head.append(version)
  onTestFinished(() => version.remove())
  answer('GET /api/agents', [200, [agent()]])
  answer('POST /api/login', [204])
  const user = open('/login')

  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  await screen.findByRole('link', { name: /webmaster/ })
  streamOpens()
  streamSends({ type: 'web.version', id: 'second' })

  await waitFor(() => screen.getByText('AI Agent Manager was updated. Reload this page.'))
  streamSends({ type: 'web.version', id: 'first' })
  expect(screen.queryByText('AI Agent Manager was updated. Reload this page.')).toBeNull()
})
