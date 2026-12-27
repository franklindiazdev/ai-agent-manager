import { screen, within } from '@testing-library/react'
import { afterEach, expect, test } from 'vitest'
import { choosePalette } from '../palette.ts'
import { agent, answer, open } from '../testing.tsx'

afterEach(() => choosePalette())

const shown = () => document.documentElement.dataset.palette
const choices = () => within(screen.getByRole('group', { name: 'Palette' })).getAllByRole('radio')
const choice = (name: RegExp) => screen.getByRole('radio', { name }) as HTMLInputElement

test('the gear leads from a page to the settings of the app', async () => {
  answer('GET /api/agents', [200, [agent()]])
  const user = open('/agents/1/notes')

  await user.click(await screen.findByRole('link', { name: 'App settings' }))

  screen.getByRole('heading', { level: 1, name: 'App settings' })
  expect(window.location.pathname).toBe('/settings')
  expect(document.title).toBe('App settings - AI agent manager')
  expect(screen.getByRole('link', { name: 'App settings' }).getAttribute('aria-current')).toBe(
    'page',
  )
})

test('offers the choice of the system first, and then every palette', async () => {
  open('/settings')
  await screen.findByRole('heading', { name: 'App settings' })

  const names = choices().map((radio) => radio.closest('label')?.textContent)
  expect(names).toEqual([
    'AutomaticFollows your system',
    'SageLight',
    'CloudLight',
    'LilacLight',
    'SandLight',
    'ForestDark',
    'MidnightDark',
    'GraphiteDark',
  ])
  expect(choice(/^Automatic/).checked).toBe(true)
  expect(shown()).toBeUndefined()
})

test('shows the app in a palette at once, and keeps it', async () => {
  const user = open('/settings')
  await screen.findByRole('heading', { name: 'App settings' })

  await user.click(choice(/^Midnight/))
  expect(shown()).toBe('midnight')
  expect(document.cookie).toContain('am_palette=midnight')
  expect(choices().filter((radio) => (radio as HTMLInputElement).checked)).toEqual([
    choice(/^Midnight/),
  ])

  // One group, so the arrow keys go through it.
  await user.keyboard('{ArrowLeft}')
  expect(shown()).toBe('forest')
  expect(document.activeElement).toBe(choice(/^Forest/))

  await user.click(choice(/^Automatic/))
  expect(shown()).toBeUndefined()
  expect(document.cookie).not.toContain('palette')
  expect(choice(/^Automatic/).checked).toBe(true)
})

test('has the palette of this browser chosen', async () => {
  choosePalette('sand')

  open('/settings')
  await screen.findByRole('heading', { name: 'App settings' })

  expect(choice(/^Sand/).checked).toBe(true)
  expect(choice(/^Automatic/).checked).toBe(false)
})

test('has the palette of this page chosen, also after another tab chose one', async () => {
  // Another tab did this. This page is still as it was.
  document.cookie = 'am_palette=midnight; Path=/'
  const user = open('/settings')
  await screen.findByRole('heading', { name: 'App settings' })

  expect(choice(/^Automatic/).checked).toBe(true)

  await user.click(choice(/^Midnight/))
  expect(shown()).toBe('midnight')
})

test('each preview is in its own palette', async () => {
  choosePalette('graphite')
  open('/settings')
  await screen.findByRole('heading', { name: 'App settings' })

  const previews = choices().map((radio) => {
    const parts = radio.closest('label')?.querySelectorAll('[data-palette]') ?? []
    return [...parts].map((part) => part.getAttribute('data-palette'))
  })
  expect(previews).toEqual([
    ['sage', 'forest'],
    ['sage'],
    ['cloud'],
    ['lilac'],
    ['sand'],
    ['forest'],
    ['midnight'],
    ['graphite'],
  ])
})
