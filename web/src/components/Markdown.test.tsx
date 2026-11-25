import { act, render, screen, within } from '@testing-library/react'
import { expect, test, vi } from 'vitest'
import { Markdown } from './Markdown.tsx'

/** Shows a text and waits until it is formatted. */
async function show(text: string) {
  const { container } = render(<Markdown text={text} />)
  await act(async () => {})
  return container
}

test('formats text, tables and lists', async () => {
  const page = await show('# Report\n\nAll **good**.\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |')
  // Below the headings of the page itself.
  expect(screen.getByRole('heading', { name: 'Report' }).tagName).toBe('H3')
  expect(page.querySelector('strong')?.textContent).toBe('good')
  expect(screen.getAllByRole('listitem')).toHaveLength(2)
  expect(within(screen.getByRole('table')).getAllByRole('cell')).toHaveLength(2)
})

test('does not run HTML from an agent', async () => {
  const attack =
    'Look: <img src=x onerror="document.title = 1"> and <script>document.title = 2</script>\n\n' +
    '<script>document.title = 3</script>\n\n<iframe src="https://evil.example"></iframe>'
  const page = await show(attack)
  expect(page.textContent).toContain('<img src=x onerror="document.title = 1">')
  expect(page.textContent).toContain('<script>document.title = 3</script>')
  expect(page.textContent).toContain('<iframe src="https://evil.example"></iframe>')
  expect(page.querySelector('img, script, iframe')).toBeNull()
})

test('does not load images from an agent', async () => {
  const page = await show('![x](https://evil.example/a.png) ![](https://evil.example/b.png)')
  expect(page.querySelector('img')).toBeNull()
  expect(screen.getByRole('link', { name: 'x' })).toHaveProperty(
    'href',
    'https://evil.example/a.png',
  )
  screen.getByRole('link', { name: 'https://evil.example/b.png' })
})

test('shows an image inside a link as the text of that link', async () => {
  const page = await show('[![Status](https://evil.example/a.png)](https://example.com/)')
  expect(page.querySelector('img')).toBeNull()
  expect(page.querySelectorAll('a')).toHaveLength(1)
  expect(screen.getByRole('link', { name: 'Status' })).toHaveProperty('href', 'https://example.com/')
})

test('opens agent links in a new tab with rel=noreferrer', async () => {
  await show('[site](https://example.com) http://example.org [mail](mailto:a@example.com)')
  const links = screen.getAllByRole('link')
  expect(links).toHaveLength(3)
  for (const link of links) {
    expect(link).toHaveProperty('target', '_blank')
    expect(link).toHaveProperty('rel', 'noreferrer')
  }
})

test.each([
  'javascript:alert(1)',
  'JaVaScRiPt:alert(1)',
  'java&#10;script:alert(1)',
  'data:text/html,x',
  'file:///etc/passwd',
  '/api/logout',
  '//evil.example',
  'https:/api/logout',
  'settings',
  '#top',
])('shows only the text of a link to %s', async (address) => {
  const page = await show(`[text](<${address}>) ![image](<${address}>)`)
  expect(page.textContent).toContain('text image')
  expect(page.querySelector('a, img')).toBeNull()
})

test('shows a footnote without links that lead nowhere', async () => {
  const page = await show('It is up.[^1]\n\n[^1]: Checked at noon.')
  expect(page.textContent).toContain('Checked at noon.')
  expect(page.textContent).not.toContain('↩')
  expect(page.querySelector('a')).toBeNull()
})

test('shows a text that is too much as it was written, without links', async () => {
  const text = `${'> '.repeat(150)}https://example.com [site](https://example.com)\n  *a* <b>`
  const page = await show(text)
  expect(page.querySelector('.formatted *:not(.whitespace-pre-wrap)')).toBeNull()
  expect(page.textContent).toBe(text)
})

// Without this, ten messages of a million characters need several GB for lines
// that nobody sees. Only a browser can show that; here it is only not forgotten.
test('lets the browser skip a long plain text that is out of view', async () => {
  const skipped = '[content-visibility:auto]'
  const deep = '> '.repeat(150)
  const plain = async (length: number) =>
    (await show(`${deep}${'x'.repeat(length)}`)).querySelector('.formatted > .whitespace-pre-wrap')!
  expect((await plain(30_000)).className).toContain(skipped)
  expect((await plain(3000)).className).not.toContain(skipped)
})

// Drawing that takes long is followed by pauses, in which nothing is drawn.
test.each([
  ['fast', 1],
  ['slow', 50],
])('has the same at the end, whether a text has grown or not: %s drawing', async (_, takes) => {
  vi.useFakeTimers()
  // By the clock of the page. How busy this computer is does not matter.
  let now = 0
  vi.spyOn(performance, 'now').mockImplementation(() => (now += takes))
  const text = `# Begin\n\n${'Some **words** of a reply. '.repeat(100)}\n\n- one\n- two\n\n`.repeat(4)
  const { container, rerender } = render(<Markdown text="" />)
  for (let length = 0; length < text.length; length += 499) {
    rerender(<Markdown text={text.slice(0, length)} />)
    await act(async () => {})
  }
  rerender(<Markdown text={text} />)
  await act(async () => {})
  // Now there is a pause, or everything has been drawn.
  expect(vi.getTimerCount()).toBe(takes < 16 ? 0 : 1)
  await act(() => vi.runAllTimersAsync())
  expect(container.querySelectorAll('h3')).toHaveLength(4)
  expect(container.innerHTML).toBe((await show(text)).innerHTML)
})
