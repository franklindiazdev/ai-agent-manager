import { expect, test } from 'vitest'
import { freeName } from './files.ts'

const bytes = (text: string) => new TextEncoder().encode(text).length

test.each([
  ['logo.png', [], 'logo (2).png'],
  ['logo.png', ['logo.png', 'logo (2).png', 'logo (3).png'], 'logo (4).png'],
  ['LICENSE', [], 'LICENSE (2)'],
  ['a.tar.gz', [], 'a (2).tar.gz'],
  ['report.v2.pdf', [], 'report.v2 (2).pdf'],
  // It goes on with the number that is there.
  ['a (2).png', [], 'a (3).png'],
  // But this one is a year.
  ['Budget (2026).xlsx', [], 'Budget (2026) (2).xlsx'],
  // No ending, but a sentence.
  ['For Mr. Smith and others', [], 'For Mr. Smith and others (2)'],
  // The server compares names without upper and lower case, and without the two ways to
  // write an accent.
  ['logo.png', ['LOGO (2).PNG'], 'logo (3).png'],
  ['Año.pdf', ['An\u0303o (2).pdf'], 'Año (3).pdf'],
])('%s becomes free, with %j taken', (name, taken, free) => {
  expect(freeName(name, taken)).toBe(free)
})

test('a .env can still be known by its name', () => {
  // The server marks what begins with `.env.` as secret, whatever is in it.
  expect(freeName('.env', ['.env'])).toBe('.env.2')
  expect(freeName('.env', ['.env', '.env.2'])).toBe('.env.3')
  expect(freeName('.env.local', [])).toBe('.env.local.2')
})

test('a long name gets shorter, and stays within the limits of the server', () => {
  expect(freeName(`${'a'.repeat(96)}.png`, [])).toBe(`${'a'.repeat(92)} (2).png`)
  expect(freeName('a'.repeat(100), [])).toBe(`${'a'.repeat(96)} (2)`)
  expect(freeName(`.${'a'.repeat(99)}`, [])).toBe(`.${'a'.repeat(97)}.2`)

  // 62 characters of 4 bytes and the ending.
  const emoji = freeName(`${'🍎'.repeat(62)}.png`, [])
  expect(emoji).toBe(`${'🍎'.repeat(61)} (2).png`)
  expect(bytes(emoji)).toBeLessThanOrEqual(255)
  // No half of a sign that is made of several.
  expect(freeName(`${'a'.repeat(90)}👩‍🚀.png`, [])).toBe(`${'a'.repeat(90)} (2).png`)
})

test('a shortened name can be taken, too', () => {
  const name = `${'a'.repeat(96)}.png`
  expect(freeName(name, [name, `${'a'.repeat(92)} (2).png`])).toBe(`${'a'.repeat(92)} (3).png`)
})
