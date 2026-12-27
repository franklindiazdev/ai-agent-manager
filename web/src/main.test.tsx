import { afterEach, expect, test, vi } from 'vitest'
import { choosePalette } from './palette.ts'

vi.mock('react-dom/client', () => ({ createRoot: () => ({ render: () => undefined }) }))

afterEach(() => choosePalette())

const shown = () => document.documentElement.dataset.palette

test('the app starts in the palette of the browser, and follows another tab', async () => {
  document.cookie = 'am_palette=lilac; Path=/'

  await import('./main.tsx')
  expect(shown()).toBe('lilac')

  // Another tab chooses one, and then this page is shown again.
  document.cookie = 'am_palette=midnight; Path=/'
  document.dispatchEvent(new Event('visibilitychange'))
  expect(shown()).toBe('midnight')

  // A newer version of the app has a palette that this one does not know. Its choice stays.
  document.cookie = 'am_palette=neon; Path=/'
  document.dispatchEvent(new Event('visibilitychange'))
  expect(shown()).toBeUndefined()
  expect(document.cookie).toContain('am_palette=neon')
})
