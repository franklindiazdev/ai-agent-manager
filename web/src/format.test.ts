import type { Root, RootContent } from 'hast'
import remarkGfm from 'remark-gfm'
import remarkParse from 'remark-parse'
import remarkRehype from 'remark-rehype'
import { unified } from 'unified'
import { expect, test, vi } from 'vitest'
import {
  MOST_CHARACTERS,
  MOST_COLUMNS,
  MOST_ELEMENTS,
  newFormatter,
  piecesOf,
} from './format.ts'

const PARAGRAPH = `${'Some words of a reply. '.repeat(100)}\n\n`

function format(text: string) {
  return newFormatter()({ place: 1, text })
}

/** Everything in a tree, one after the other. */
function nodesOf(tree: Root) {
  const nodes = [...tree.children]
  for (const node of nodes) if (node.type === 'element') nodes.push(...node.children)
  return nodes
}

const tagsOf = (text: string) =>
  format(text)?.pieces.flatMap(nodesOf).flatMap((node) => 'tagName' in node ? node.tagName : [])

test('makes a tree that has only what the page draws, with HTML as text', () => {
  expect(format('**a** <b>\n\n<script>c</script>')).toEqual({
    same: 0,
    elements: 2,
    pieces: [
      {
        type: 'root',
        children: [
          {
            type: 'element',
            tagName: 'p',
            properties: {},
            children: [
              {
                type: 'element',
                tagName: 'strong',
                properties: {},
                children: [{ type: 'text', value: 'a' }],
              },
              { type: 'text', value: ' ' },
              { type: 'text', value: '<b>' },
            ],
          },
          { type: 'text', value: '\n' },
          { type: 'text', value: '<script>c</script>' },
        ],
      },
    ],
  })
})

test('keeps a footnote without the way back from it', () => {
  const tree = JSON.stringify(format('It is up.[^1]\n\n[^1]: Checked at noon.'))
  expect(tree).toContain('Checked at noon.')
  expect(tree).not.toContain('↩')
})

/** All that can be read, without the elements. */
function readable(text: string) {
  const read = (nodes: RootContent[]): string =>
    nodes
      .map((node) => ('children' in node ? read(node.children) : 'value' in node ? node.value : ''))
      .join('')
  return format(text)!.pieces.map((tree) => read(tree.children)).join('')
}

// The text before a step of the agent is formatted without the text behind it. The
// reference can be in one of them, and what it refers to in the other.
test.each([
  '[^1]: Without **tax**.',
  '[1]: https://shop-a.example "Shop A"',
  '[1]: <https://shop-a.example>\n[2]: https://shop-b.example',
  '> - [1]: https://shop-a.example',
  '[^1]: One\n\n    two\n\n    - three',
  '[^1]: See [^2] and [this][s].\n\n[^2]: See [^1].\n\n[s]: https://shop-a.example',
  '\ufeff[1]: https://shop-a.example',
])('shows what nothing refers to as it was written: %j', (definitions) => {
  const text = readable(`Before.\n\n${definitions}\n\nBehind.`)
  for (const line of definitions.split('\n')) {
    expect(text).toContain(line.replace(/^\ufeff|^> - /, ''))
  }
  expect(text).toMatch(/^Before\.[^]*Behind\.$/)
  // Also as the first thing in a text, where the parser leaves a mark out.
  expect(readable(`${definitions}\n\nBehind.`)).toContain(definitions.split('\n')[0]!.slice(-9))
})

test('keeps the lines of what nothing refers to', () => {
  const [paragraph] = format('[^1]: One\n\n    two')!.pieces[0]!.children
  expect(paragraph).toMatchObject({
    tagName: 'p',
    properties: { className: ['whitespace-pre-wrap'] },
    children: [{ type: 'text', value: '[^1]: One\n\n    two' }],
  })
})

test('shows what is referred to only where it belongs', () => {
  const text = 'It is 129 €.[^1] See [a][s] and ![b][i].\n\n[^1]: Without tax.[^2]\n[^2]: Or fee.'
  const shown = readable(`${text}\n\n[s]: https://a.example\n[i]: https://b.example`)
  expect(shown.split('Without tax.')).toHaveLength(2)
  expect(shown.split('Or fee.')).toHaveLength(2)
  expect(shown).not.toMatch(/\[|https/)
})

test('shows a second definition of the same name, which has no effect', () => {
  const shown = readable('See [a].\n\n> [a]: https://a.example\n\n[a]: https://b.example')
  expect(shown).not.toContain('https://a.example')
  expect(shown).toContain('[a]: https://b.example')
})

/** Counts how often elements are made, whatever becomes of them. */
function countMade() {
  return vi.spyOn(Object.getPrototypeOf(unified()), 'runSync')
}

/** Texts with elements inside each other. */
const DEEP: Record<string, (levels: number) => string> = {
  quotes: (levels) => `${'>'.repeat(levels)} x`,
  lists: (levels) => `${'- '.repeat(levels)}x`,
  'numbered lists': (levels) => `${'1. '.repeat(levels)}x`,
  'quotes and lists': (levels) => `${'> - 1. '.repeat(levels / 3)}x`,
  emphasis: (levels) => `${'*a **b '.repeat(levels / 2)}${'b** a* '.repeat(levels / 2)}x`,
  'emphasis in a link': (levels) =>
    `[${'*a '.repeat(levels)}${'a* '.repeat(levels)}](https://example.com)`,
  'quotes in a footnote': (levels) => `x[^1]\n\n[^1]: ${'> '.repeat(levels)}x`,
}

// Chrome gives up on a page with some 1,800 of them, and formatting fails only
// with more. A third of that shows the same in much less time.
test.each(Object.keys(DEEP).flatMap((kind) => [150, 600].map((n) => [kind, n] as const)))(
  'has no answer for %s if there are %i inside each other',
  (kind, levels) => {
    expect(format(DEEP[kind]!(levels))).toBeNull()
  },
)

test('formats quotes and lists inside each other up to a point', () => {
  expect(tagsOf(DEEP.quotes!(90))!.filter((tag) => tag === 'blockquote')).toHaveLength(90)
  expect(tagsOf(DEEP.lists!(45))!.filter((tag) => tag === 'ul')).toHaveLength(45)
})

test('has no answer if a long address appears in very many links', () => {
  const links = (count: number) =>
    `${'[a]\n\n'.repeat(count)}[a]: <http://a.b/${'x'.repeat(100_000)}>`
  expect(tagsOf(links(10))!.filter((tag) => tag === 'a')).toHaveLength(10)
  expect(format(links(MOST_CHARACTERS / 100_000))).toBeNull()
})

/** A table with these rows below its first. */
const table = (columns: number, rows: string) =>
  `${'|a'.repeat(columns)}|\n${'|-'.repeat(columns)}|\n${rows}`

test('has no answer for more elements than the page can draw', () => {
  // The cells of a table take the least time.
  const almost = `${table(400, '|\n'.repeat(120))}\n`
  const rest = MOST_ELEMENTS - tagsOf(almost)!.length
  expect(tagsOf(almost + '***\n'.repeat(rest))).toHaveLength(MOST_ELEMENTS)
  expect(format(almost + '***\n'.repeat(rest + 1))).toBeNull()
})

test('formats a table of 12 columns and 200 rows', () => {
  const tags = tagsOf(table(12, `${'| some words '.repeat(12)}|\n`.repeat(200)))
  expect(tags!.filter((tag) => tag === 'td')).toHaveLength(12 * 200)
})

// Each row is filled up to the columns of the first. With more rows, the memory of a page
// is not enough for the cells.
test.each([
  [1000, 10],
  [MOST_COLUMNS, 200],
])('does not make the cells of a table of %i columns and %i empty rows', (columns, rows) => {
  const made = countMade()
  expect(format(table(columns, '|\n'.repeat(rows)))).toBeNull()
  expect(made).not.toHaveBeenCalled()
})

test('has no answer for a table with more columns than the page can draw', () => {
  expect(tagsOf(table(MOST_COLUMNS, ''))!.filter((tag) => tag === 'th')).toHaveLength(MOST_COLUMNS)
  expect(format(table(MOST_COLUMNS + 1, ''))).toBeNull()
})

test('has no answer for many tables that are too much together', () => {
  const rows = Math.floor(MOST_ELEMENTS / 400 / 4)
  const tables = (count: number) => `${table(400, '|\n'.repeat(rows))}\n`.repeat(count)
  expect(tagsOf(tables(3))!.filter((tag) => tag === 'table')).toHaveLength(3)
  expect(format(tables(4))).toBeNull()
  // With many of these, the memory would not be enough for all. So it makes no more than
  // the first that is too much, and none if a definition makes them one piece.
  const large = `${table(450, '|\n'.repeat(105))}\n`
  const made = countMade()
  expect(format(large)).not.toBeNull()
  expect(made).toHaveBeenCalledTimes(1)
  expect(format(large.repeat(5))).toBeNull()
  expect(made).toHaveBeenCalledTimes(3)
  expect(format(`[a]: b\n\n${large.repeat(2)}`)).toBeNull()
  expect(made).toHaveBeenCalledTimes(3)
})

test('does not make a copy of a long address for each of very many links', () => {
  // Each copy is made with this, because of the space. With copies the answer would be the
  // same, but a longer address could take minutes or all memory.
  const copies = vi.spyOn(globalThis, 'encodeURIComponent')
  const address = `<http://a.b/${'x'.repeat(5000)} x>`
  const many = MOST_CHARACTERS / 5000
  for (const link of ['[a] ', '![a] ']) {
    expect(format(`${link.repeat(many)}\n\n[a]: ${address}`)).toBeNull()
  }
  // The first definition counts, also if it is further down in the tree.
  for (const quote of ['', '> ']) {
    expect(format(`${quote}[a]: ${address}\n\n[a]: b\n\n${'[a] '.repeat(many)}`)).toBeNull()
  }
  expect(copies).not.toHaveBeenCalled()
  // So this is the right place to look.
  expect(format(`[a]\n\n[a]: ${address}`)).not.toBeNull()
  expect(copies).toHaveBeenCalledOnce()
})

test('counts only the addresses that are used', () => {
  const links = '[a] '.repeat(1000)
  const long = 'x'.repeat(MOST_CHARACTERS / 100)
  expect(format(`${links}[b]\n\n[a]: c\n[b]: ${long}`)).not.toBeNull()
})

test('formats a normal reply of 100,000 characters', () => {
  const section = `## Part\n\n${PARAGRAPH}- one\n- two\n\n\`\`\`\ncode\n\`\`\`\n\n|a|\n|-|\n|b|\n\n`
  const count = Math.ceil(100_000 / section.length)
  const tags = tagsOf(section.repeat(count))
  expect(tags!.filter((tag) => tag === 'table')).toHaveLength(count)
})

test('formats only the end of a long text again while it grows', () => {
  const answerTo = newFormatter()
  const long = PARAGRAPH.repeat(10)
  const { pieces, elements } = answerTo({ place: 1, text: long })!
  expect(pieces.length).toBeGreaterThan(5)
  const more = answerTo({ place: 1, text: `${long}And **more**` })!
  expect(more.same).toBe(pieces.length)
  expect(more.pieces).toEqual(format('And **more**')!.pieces)
  // Those of the whole text.
  expect(more.elements).toBe(elements + 2)
  // The page does not have the pieces of this text at another place.
  expect(answerTo({ place: 2, text: long })).toEqual({ same: 0, elements, pieces })
})

const HARD_TO_CUT = [
  `${PARAGRAPH}1. one\n\n2. two\n\n   still two\n\n- other\n\n- list\n\nEnd.\n`,
  `${PARAGRAPH}\`\`\`js\n${'const a = 1\n\n'.repeat(300)}# no heading\n\n- no list\n\`\`\`\n\n${PARAGRAPH}`,
  `${PARAGRAPH}~~~~\n${PARAGRAPH}\n~~~\n\nstill code\n\n~~~~\n\nEnd.\n`,
  `- item\n\n  \`\`\`\n  ${PARAGRAPH}  code\n  \`\`\`\n\n  more\n\n${PARAGRAPH}${PARAGRAPH}`,
  `${PARAGRAPH}See [the site][s] and this.[^1]\n\n${PARAGRAPH}[s]: https://example.com\n\n[^1]: Note\n`,
  `${PARAGRAPH}See [the site][s].\n\n${PARAGRAPH}> - [s]: https://example.com\n`,
  `${PARAGRAPH}<pre>\n${PARAGRAPH}*x*\n\n</pre>\n\n${PARAGRAPH}`,
  `${PARAGRAPH}    code\n\n    code\n\n${PARAGRAPH}***\n\n**bold** start\n\n${PARAGRAPH}> quote\n\n> quote\n`,
  `${PARAGRAPH}| a | b |\n|---|---|\n${'| 1 | 2 |\n'.repeat(300)}\n${PARAGRAPH}`,
  PARAGRAPH.repeat(5).replaceAll('\n', '\r\n'),
]

const whole = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkRehype, { allowDangerousHtml: true })

/** What can be seen of some nodes. There are line ends between elements, too. */
function seen(nodes: RootContent[]): unknown[] {
  return nodes.flatMap<unknown>((node) => {
    if ('value' in node) return node.value.trim() ? [node.value] : []
    if (node.type !== 'element' || 'dataFootnoteBackref' in node.properties) return []
    return [[node.tagName, node.properties, seen(node.children)]]
  })
}

test('cuts a long text only where this changes nothing', () => {
  for (const text of HARD_TO_CUT) {
    // At other lengths too, because a reply grows.
    for (let length = text.length; length > 0; length -= 997) {
      const begun = text.slice(0, length)
      const uncut = whole.runSync(whole.parse(begun)).children
      expect(format(begun)!.pieces.flatMap(({ children }) => seen(children))).toEqual(seen(uncut))
    }
  }
})

test('cuts a long text into short pieces', () => {
  const text = `${PARAGRAPH}\`\`\`\ncode\n\ncode\n\`\`\`\n\n`.repeat(40)
  const longest = Math.max(...piecesOf(text).map((piece) => piece.length))
  expect(longest).toBeLessThan(6000)
})
