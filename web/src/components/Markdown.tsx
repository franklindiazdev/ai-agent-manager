import type { Root } from 'hast'
import { type Components, toJsxRuntime } from 'hast-util-to-jsx-runtime'
import { type ReactNode, createContext, memo, useContext } from 'react'
import { Fragment, jsx, jsxs } from 'react/jsx-runtime'
import { useFormatted } from '../formatted.ts'
import { Fallback } from './Fallback.tsx'

/** So many characters fill several windows. */
const LONG = 20_000
/**
 * The browser arranges this only near the window, and guesses its height before.
 * A million lines that nobody sees would need gigabytes.
 */
const LONG_LOOK =
  'whitespace-pre-wrap [content-visibility:auto] [contain-intrinsic-height:auto_5000px]'

/**
 * Formatted text from an agent, which is not trusted. HTML appears as text, and
 * nothing is loaded: an image becomes a link. Until it is formatted, and if that
 * is too much, the text is shown as it was written.
 */
export function Markdown({ text }: { text: string }) {
  const pieces = useFormatted(text)
  const look = text.length > LONG ? LONG_LOOK : 'whitespace-pre-wrap'
  const plain = <p className={look}>{text.trimEnd()}</p>
  return (
    <div className="formatted">
      {pieces ? (
        <Fallback instead={plain}>
          {pieces.map((tree, index) => (
            <Piece key={index} tree={tree} />
          ))}
        </Fallback>
      ) : (
        plain
      )}
    </div>
  )
}

const Piece = memo(function Piece({ tree }: { tree: Root }) {
  return toJsxRuntime(tree, { Fragment, jsx, jsxs, components: COMPONENTS })
})

/** The only addresses that are links. `//` keeps them from being relative. */
const ADDRESS = /^(https?:\/\/|mailto:)/i

function allowed(address: unknown) {
  return typeof address === 'string' && ADDRESS.test(address) ? address : undefined
}

const InLink = createContext(false)

function AgentLink({ href, children }: { href: string | undefined; children: ReactNode }) {
  // An image can be inside a link, and a link in a link is not possible.
  const inLink = useContext(InLink)
  if (!href || inLink) return children
  return (
    <a href={href} target="_blank" rel="noreferrer">
      <InLink value={true}>{children}</InLink>
    </a>
  )
}

// Only `a` and `img` can have an address, and none of them keeps its own.
const COMPONENTS: Components = {
  a: ({ href, children }) => <AgentLink href={allowed(href)}>{children}</AgentLink>,
  img: ({ src, alt }) => <AgentLink href={allowed(src)}>{alt || allowed(src)}</AgentLink>,
  table: ({ children }) => (
    <div className="overflow-x-auto">
      <table>{children}</table>
    </div>
  ),
  // The page has its own headings above these.
  h1: 'h3',
  h2: 'h4',
  h3: 'h5',
  h4: 'h6',
  h5: 'h6',
}
