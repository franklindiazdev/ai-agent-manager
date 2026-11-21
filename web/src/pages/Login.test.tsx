import { act, screen, waitFor } from '@testing-library/react'
import { expect, test } from 'vitest'
import {
  LOGGED_OUT,
  agent,
  answer,
  hold,
  open,
  received,
  streamDrops,
  streamOpens,
  streams,
} from '../testing.tsx'

test('goes to login on 401 and returns to the page after', async () => {
  answer('GET /api/agents', LOGGED_OUT)
  answer('POST /api/login', () => {
    answer('GET /api/agents', [200, [agent()]])
    return [204]
  })
  const user = open('/agents/1/settings')

  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')

  expect(await screen.findByLabelText('Role')).toHaveProperty(
    'value',
    'You look after the website.\n',
  )
  expect(window.location.pathname).toBe('/agents/1/settings')
  expect(received('POST /api/login')).toEqual([{ password: 'correct horse' }])
})

test('shows why a login failed and keeps the password', async () => {
  const user = open('/login')
  const password = await screen.findByLabelText('Password')
  answer('POST /api/login', [401, { code: 'wrong_password', message: 'Wrong password.' }])

  await user.type(password, 'almost{Enter}')

  expect((await screen.findByRole('alert')).textContent).toBe('Wrong password.')
  expect(password).toHaveProperty('value', 'almost')

  const message = 'Too many failed attempts. Wait 30 seconds and try again.'
  answer('POST /api/login', [429, { code: 'too_many_attempts', message }])
  await user.click(screen.getByRole('button', { name: 'Log in' }))

  await waitFor(() => expect(screen.getByRole('alert').textContent).toBe(message))
  expect(window.location.pathname).toBe('/login')
})

test('goes home after a login that nothing asked for', async () => {
  answer('POST /api/login', [204])
  answer('GET /api/agents', [200, [agent()]])
  const user = open('/login')

  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')

  await screen.findByRole('link', { name: /webmaster/ })
  expect(window.location.pathname).toBe('/')
})

test('logging out forgets the page and its event stream', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('POST /api/logout', [204])
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'Half a thought')

  await user.click(screen.getByRole('button', { name: 'Log out' }))

  await screen.findByLabelText('Password')
  expect(streams().live).toBe(0)
  answer('POST /api/login', [204])
  answer('GET /api/agents', [200, [agent({ body: 'New.' })]])
  await user.type(screen.getByLabelText('Password'), 'correct horse{Enter}')
  await user.click(await screen.findByRole('link', { name: /webmaster/ }))
  await user.click(await screen.findByRole('link', { name: 'Settings' }))
  expect(await screen.findByLabelText('Role')).toHaveProperty('value', 'New.')
})

test('a login that ends late does not leave another page', async () => {
  const respond = hold('POST /api/login')
  const user = open('/login')
  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  act(() => {
    window.history.pushState(null, '', '/new')
    window.dispatchEvent(new PopStateEvent('popstate'))
  })
  await screen.findByRole('heading', { name: 'New agent' })

  await respond([204])

  expect(window.location.pathname).toBe('/new')
})

test('a logout is complete when the event stream tells first', async () => {
  answer('GET /api/agents', [200, [agent()]])
  answer('POST /api/login', [204])
  const respond = hold('POST /api/logout')
  const user = open('/agents/1/settings')
  await user.type(await screen.findByLabelText('Role'), 'Half a thought')
  streamOpens()
  await user.click(screen.getByRole('button', { name: 'Log out' }))
  answer('GET /api/me', LOGGED_OUT)
  streamDrops()

  await user.type(await screen.findByLabelText('Password'), 'correct horse{Enter}')
  await user.click(await screen.findByRole('link', { name: /webmaster/ }))
  await user.click(await screen.findByRole('link', { name: 'Settings' }))
  await respond([204])

  expect(window.location.pathname).toBe('/agents/1/settings')
  expect(await screen.findByLabelText('Role')).toHaveProperty('value', agent().body)
})
