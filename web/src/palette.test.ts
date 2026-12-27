import { readFileSync } from 'node:fs'
import { afterEach, expect, test } from 'vitest'
import { PALETTES, applyPalette, choosePalette, chosenPalette } from './palette.ts'

afterEach(() => choosePalette())

const shown = () => document.documentElement.dataset.palette

test('a chosen palette is shown at once and kept in a cookie', () => {
  expect([chosenPalette(), shown()]).toEqual([undefined, undefined])

  choosePalette('midnight')
  expect([chosenPalette(), shown()]).toEqual(['midnight', 'midnight'])
  expect(document.cookie).toContain('am_palette=midnight')

  choosePalette('sand')
  expect([chosenPalette(), shown()]).toEqual(['sand', 'sand'])

  choosePalette()
  expect([chosenPalette(), shown()]).toEqual([undefined, undefined])
  expect(document.cookie).not.toContain('palette')
})

test('the page starts in the palette of the cookie', () => {
  document.cookie = 'other=1; Path=/'
  document.cookie = 'am_palette=lilac; Path=/'
  applyPalette()
  expect(shown()).toBe('lilac')
  document.cookie = 'other=; Path=/; Max-Age=0'
})

test('a name that this version does not have counts as none', () => {
  // The server has put it into the page.
  document.documentElement.dataset.palette = 'neon'
  document.cookie = 'am_palette=neon; Path=/'

  applyPalette()

  expect([chosenPalette(), shown()]).toEqual([undefined, undefined])
  expect(document.cookie).not.toContain('palette')
})

const NAMES = [
  'page',
  'panel',
  'ink',
  'muted',
  'line',
  'control',
  'accent',
  'accent-strong',
  'accent-soft',
  'on-accent',
  'problem',
] as const
type Colours = Record<(typeof NAMES)[number], string>

const css = readFileSync('src/index.css', 'utf8')

/** The colours of the only block whose selector has this text. */
function coloursOf(selector: string): Colours {
  const blocks = [...css.matchAll(/([^{}]+)\{([^{}]*--page:[^{}]*)\}/g)]
  const found = blocks.filter(([, selectors]) => selectors?.includes(selector))
  expect(found.map(([, selectors]) => selectors?.trim())).toHaveLength(1)
  const pairs = [...(found[0]?.[2] ?? '').matchAll(/--([a-z-]+):\s*(#[0-9a-f]{6});/g)]
  expect(pairs.map(([, name]) => name)).toEqual(NAMES)
  return Object.fromEntries(pairs.map(([, name, colour]) => [name, colour])) as Colours
}

/** How bright a colour is, as WCAG 2 counts it. */
function luminance(colour: string) {
  const [red = 0, green = 0, blue = 0] = [1, 3, 5].map((at) => {
    const part = parseInt(colour.slice(at, at + 2), 16) / 255
    return part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue
}

function contrast(one: string, other: string) {
  const [dark = 0, light = 0] = [luminance(one), luminance(other)].sort((a, b) => a - b)
  return (light + 0.05) / (dark + 0.05)
}

test.each(PALETTES)('$name has all colours, and what is written in them can be read', (palette) => {
  const selector = `[data-palette='${palette.id}']`
  const colours = coloursOf(selector)
  const scheme = new RegExp(`\\[data-palette='${palette.id}'\\] \\{\\s+color-scheme: (\\w+);`)
  expect(css.match(scheme)?.[1]).toBe(palette.dark ? 'dark' : 'light')

  const least: [keyof Colours, keyof Colours, number][] = [
    ['ink', 'page', 7],
    ['ink', 'panel', 7],
    ['ink', 'accent-soft', 7],
    ['muted', 'page', 4.5],
    ['muted', 'panel', 4.5],
    ['muted', 'accent-soft', 4.5],
    ['accent', 'page', 4.5],
    ['accent', 'panel', 4.5],
    ['accent', 'accent-soft', 4.5],
    ['accent-strong', 'page', 4.5],
    ['accent-strong', 'accent-soft', 4.5],
    ['on-accent', 'accent', 4.5],
    ['on-accent', 'accent-strong', 4.5],
    ['problem', 'page', 4.5],
    ['problem', 'panel', 4.5],
    // The border of a field.
    ['control', 'page', 3],
    ['control', 'panel', 3],
  ]
  const tooLow = least.filter(([text, ground, ratio]) => {
    return contrast(colours[text], colours[ground]) < ratio
  })
  expect(tooLow).toEqual([])
})

test('the server takes the name of every palette', () => {
  // `in_palette` in `api.rs` has this rule. Another name would show in other colours first.
  expect(PALETTES.filter(({ id }) => !/^[a-z]{1,20}$/.test(id))).toEqual([])
})

test('without a choice, the system chooses between Sage and Forest', () => {
  // `:where` has no weight. So a named palette wins wherever its block is in the file.
  expect(css).toContain(":where(:root),\n[data-palette='sage'] {")
  expect(coloursOf(':where(:root),')).toEqual(coloursOf("[data-palette='sage']"))
  expect(coloursOf(':root:not([data-palette])')).toEqual(coloursOf("[data-palette='forest']"))
  expect(css).toContain('@media (prefers-color-scheme: dark) {\n  :root:not([data-palette]) {')
})
