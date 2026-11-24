import { fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, test, vi } from 'vitest'
import { Composer } from './Composer.tsx'

function show(busy = false) {
  const onSend = vi.fn<(text: string) => void>()
  const onStop = vi.fn<() => void>()
  const page = render(<Composer onSend={onSend} busy={busy} onStop={onStop} />)
  const redraw = (busy: boolean) =>
    page.rerender(<Composer onSend={onSend} busy={busy} onStop={onStop} />)
  return { user: userEvent.setup(), field: screen.getByLabelText('Message'), onSend, onStop, redraw }
}

test('Enter sends and Shift+Enter adds a line', async () => {
  const { user, field, onSend } = show()
  await user.type(field, 'one{Shift>}{Enter}{/Shift}two')
  expect(onSend).not.toHaveBeenCalled()
  await user.keyboard('{Enter}')
  expect(onSend.mock.calls).toEqual([['one\ntwo']])
  expect(field).toHaveProperty('value', '')
})

test('Enter that ends the composition of a character does not send', () => {
  const { field, onSend } = show()
  fireEvent.change(field, { target: { value: 'に' } })
  fireEvent.keyDown(field, { key: 'Enter', isComposing: true })
  expect(onSend).not.toHaveBeenCalled()
  fireEvent.keyDown(field, { key: 'Enter' })
  expect(onSend).toHaveBeenCalledOnce()
})

test('Send is Stop while a reply is written, and Enter does neither', async () => {
  const { user, field, onSend, onStop, redraw } = show(true)
  await user.type(field, 'next{Enter}')
  expect(screen.queryByRole('button', { name: 'Send' })).toBeNull()
  expect(field).toHaveProperty('value', 'next')
  await user.click(screen.getByRole('button', { name: 'Stop' }))
  expect(onStop).toHaveBeenCalledOnce()
  expect(onSend).not.toHaveBeenCalled()

  redraw(false)
  await user.click(screen.getByRole('button', { name: 'Send' }))
  expect(onSend.mock.calls).toEqual([['next']])
})

test('the second click of a double click on Send does not stop the reply', async () => {
  const { user, field, onSend, onStop, redraw } = show()
  onSend.mockImplementation(() => redraw(true))
  await user.type(field, 'Go')
  await user.dblClick(screen.getByRole('button', { name: 'Send' }))
  expect(onSend).toHaveBeenCalledOnce()
  expect(onStop).not.toHaveBeenCalled()
  await user.click(screen.getByRole('button', { name: 'Stop' }))
  expect(onStop).toHaveBeenCalledOnce()
})

test('does not send a text without words', async () => {
  const { user, field, onSend } = show()
  await user.type(field, '  {Shift>}{Enter}{/Shift} {Enter}')
  await user.click(screen.getByRole('button', { name: 'Send' }))
  expect(onSend).not.toHaveBeenCalled()
})

test('says that a text is too long, and counts characters as the server does', async () => {
  const { user, field, onSend } = show()
  // Each of these is one character for the server and two for JavaScript.
  fireEvent.change(field, { target: { value: '👍'.repeat(20_000) } })
  expect(screen.queryByText(/too long/)).toBeNull()
  fireEvent.change(field, { target: { value: '👍'.repeat(20_001) } })
  screen.getByText('This message is too long: 20,001 characters. The limit is 20,000.')
  await user.type(field, '{Enter}')
  await user.click(screen.getByRole('button', { name: 'Send' }))
  expect(onSend).not.toHaveBeenCalled()
})
