import type { Element, ElementContent, Root } from 'hast'
import type { Definition, FootnoteDefinition, Root as Markdown, Nodes, Paragraph } from 'mdast'
import remarkGfm from 'remark-gfm'
import remarkParse from 'remark-parse'
import remarkRehype from 'remark-rehype'
import { unified } from 'unified'

/**
 * Makes a tree of elements from a text of an agent. This runs in a worker, away
 * from the page: with some texts it takes minutes, and nobody can say with which.
 */

export interface Question {
  /** Where the text is on the page. */
  place: number
  text: string
}

export interface Answer {
  /** So many pieces are as they were in the last answer for this place. */
  same: number
  /** The pieces after them. */
  pieces: Root[]
  /** The number of elements in all pieces. */
  elements: number
}

/**
 * The most elements inside each other. With about 1,800, the page crashes in
 * Chrome, and no error tells of it. Nobody can read a text with a hundred.
 */
export const MOST_LEVELS = 100

/**
 * What the page draws in less than a second. The cost is that of its elements,
 * however deep they are. The characters are those of texts and addresses: many
 * links can have a copy of the same long address.
 */
export const MOST_ELEMENTS = 50_000
export const MOST_CHARACTERS = 2_000_000
/** Only the cost of a table grows faster than its elements, if it is wider. */
export const MOST_COLUMNS = 500

interface Piece {
  source: string
  tree: Root
  elements: number
  characters: number
}

/** Answers one question after the other. The answer is `null` for too much. */
export function newFormatter() {
  let place: number | undefined
  let pieces: Piece[] = []
  return (question: Question): Answer | null => {
    if (question.place !== place) pieces = []
    place = question.place
    const sources = piecesOf(question.text)
    const change = sources.findIndex((source, index) => source !== pieces[index]?.source)
    const same = change < 0 ? sources.length : change
    pieces = pieces.slice(0, same)
    let elements = 0
    let characters = 0
    for (const [index, source] of sources.entries()) {
      const piece = pieces[index] ?? format(source)
      if (!piece) return null
      pieces[index] = piece
      elements += piece.elements
      characters += piece.characters
      // Now, because all pieces together can need more memory than there is.
      if (elements > MOST_ELEMENTS || characters > MOST_CHARACTERS) return null
    }
    return { same, elements, pieces: pieces.slice(same).map(({ tree }) => tree) }
  }
}

const formatter = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkRehype, { allowDangerousHtml: true })

/**
 * Whether a tree would be out of proportion to its text, which can then need all
 * memory. Each row of a table is filled up to the columns of the first, and each
 * link to a definition has a copy of the address. Nothing else grows like this.
 */
function growsTooMuch(tree: Markdown) {
  let cells = 0
  let characters = 0
  const definitions = new Map<string, number>()
  const links: string[] = []
  // More nodes are added on the way. A function that calls itself would fail.
  const nodes: Nodes[] = [tree]
  for (const node of nodes) {
    if (node.type === 'table') {
      const columns = node.align?.length ?? 0
      if (columns > MOST_COLUMNS) return true
      cells += columns * node.children.length
    } else if (node.type === 'definition') {
      // There can be several with one name. The longest is the safe choice.
      const longest = Math.max(definitions.get(node.identifier) ?? 0, node.url.length)
      definitions.set(node.identifier, longest)
    } else if (node.type === 'linkReference' || node.type === 'imageReference') {
      links.push(node.identifier)
    }
    if ('children' in node) for (const child of node.children) nodes.push(child)
  }
  for (const link of links) characters += definitions.get(link) ?? 0
  return cells > MOST_ELEMENTS || characters > MOST_CHARACTERS
}

/** The same for a definition and for what refers to it, or nothing for other nodes. */
function nameOf(node: Nodes) {
  switch (node.type) {
    case 'definition':
    case 'linkReference':
    case 'imageReference':
      return `link ${node.identifier}`
    case 'footnoteDefinition':
    case 'footnoteReference':
      return `footnote ${node.identifier}`
  }
}

function isDefinition(node: Nodes): node is Definition | FootnoteDefinition {
  return node.type === 'definition' || node.type === 'footnoteDefinition'
}

/**
 * Puts what nothing refers to into the text, as it was written. Otherwise it would
 * be gone. The reference can be in another text of the same reply, if the agent has
 * done something between the two.
 */
function showUnused(tree: Markdown, source: string) {
  // Of several with one name, the first in the text counts.
  const first = new Map<string, Nodes>()
  const rest: Nodes[] = [tree]
  for (let node = rest.pop(); node; node = rest.pop()) {
    if (isDefinition(node) && !first.has(nameOf(node)!)) first.set(nameOf(node)!, node)
    if (!('children' in node)) continue
    for (let last = node.children.length - 1; last >= 0; last--) rest.push(node.children[last]!)
  }
  if (first.size === 0) return

  // A footnote is only on the page if something refers to it that is there itself.
  const used = new Set<Nodes>()
  const there: Nodes[] = [tree]
  for (const node of there) {
    const target = isDefinition(node) ? undefined : first.get(nameOf(node) ?? '')
    if (target && !used.has(target)) {
      used.add(target)
      there.push(target)
    }
    if (!('children' in node)) continue
    for (const child of node.children) if (child.type !== 'footnoteDefinition') there.push(child)
  }

  // The parser does not count this mark at the beginning.
  const counted = source.replace(/^\ufeff/, '')
  const isUnused = (node: Nodes) => isDefinition(node) && !used.has(node)
  for (const node of there) {
    if (!('children' in node) || !node.children.some(isUnused)) continue
    const children: Nodes[] = node.children
    node.children = children.flatMap((child) =>
      isUnused(child) ? [asWritten(child, counted), child] : [child],
    ) as typeof node.children
  }
}

function asWritten({ position }: Nodes, source: string): Paragraph {
  const value = source.slice(position!.start.offset, position!.end.offset)
  return {
    type: 'paragraph',
    data: { hProperties: { className: ['whitespace-pre-wrap'] } },
    // HTML becomes text with all its spaces. Those of a text would be trimmed.
    children: [{ type: 'html', value }],
  }
}

/** One piece, or nothing if it is too deep or too large. HTML in it becomes text. */
function format(source: string): Piece | undefined {
  const tree: Root = { type: 'root', children: [] }
  try {
    const parsed = formatter.parse(source)
    if (growsTooMuch(parsed)) return
    showUnused(parsed, source)
    tree.children = formatter.runSync(parsed).children
  } catch {
    // It calls itself for each level, and can do that some thousand times.
    return
  }
  const piece = { source, tree, elements: 0, characters: 0 }
  // Not a function that calls itself, which would fail in the same way.
  let level: (Root | Element)[] = [tree]
  for (let depth = 1; level.length > 0; depth++) {
    if (depth > MOST_LEVELS + 1) return
    const below: Element[] = []
    for (const parent of level) {
      const kept: ElementContent[] = []
      for (const node of parent.children) {
        if (node.type === 'element') {
          const { tagName, properties, children } = node
          // The way back from a footnote, which is no link here.
          if ('dataFootnoteBackref' in properties) continue
          const element: Element = { type: 'element', tagName, properties, children }
          kept.push(element)
          below.push(element)
          piece.elements++
          for (const value of Object.values(properties)) piece.characters += String(value).length
        } else if ('value' in node) {
          kept.push({ type: 'text', value: node.value })
          piece.characters += node.value.length
        }
      }
      parent.children = kept
    }
    level = below
  }
  return piece
}

/** A piece is at least this long, because each has a cost of its own. */
const PIECE_LENGTH = 2000

/**
 * What can have an effect beyond a blank line, wherever it stands: a definition
 * of a link or a footnote, and the kinds of HTML that go on until they are closed.
 */
const FAR_REACHING =
  /^[ \t>*+\-\d.)]*(\[[^\]\n]+\]:|<(script|pre|style|textarea|!--|\?|!\[CDATA\[|![a-z]))/im
/** A line that can belong to a list above it, although there is a blank line. */
const GOES_ON = /^(\s|[-+*](\s|$)|\d{1,9}[.)](\s|$))/
const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/

/**
 * Cuts a text into pieces that look the same alone as in the whole. While a long
 * reply grows, only its last piece is then formatted and drawn again.
 */
export function piecesOf(text: string): string[] {
  if (text.length < PIECE_LENGTH || FAR_REACHING.test(text)) return [text]
  const pieces: string[] = []
  let start = 0
  let fence: string | undefined
  let afterBlank = false
  for (let at = 0; at < text.length; ) {
    const end = text.indexOf('\n', at) + 1 || text.length
    const line = text.slice(at, end).trimEnd()
    if (!fence && afterBlank && at - start >= PIECE_LENGTH && !GOES_ON.test(line) && line) {
      pieces.push(text.slice(start, at))
      start = at
    }
    const [, marks, rest = ''] = FENCE.exec(line) ?? []
    if (marks && !fence) {
      // A line with more of them is code inside a sentence.
      if (marks.startsWith('~') || !rest.includes('`')) fence = marks
    } else if (marks && fence && marks.startsWith(fence) && !rest) fence = undefined
    afterBlank = line === ''
    at = end
  }
  pieces.push(text.slice(start))
  return pieces
}
