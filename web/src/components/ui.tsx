import {
  type ComponentProps,
  type DOMAttributes,
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
} from 'react'
import { Link, NavLink } from 'react-router'

const LOOKS = {
  primary: 'px-4 bg-accent text-on-accent hover:bg-accent-strong',
  secondary: 'px-4 border border-control bg-panel text-ink hover:bg-accent-soft',
  plain: 'text-accent underline underline-offset-4 hover:text-accent-strong',
  /** For what every item of a long list has. */
  quiet: 'min-w-11 text-sm text-muted underline-offset-4 hover:text-ink hover:underline',
}

/** The classes of a button, for links that look like one. */
export function buttonLook(look: keyof typeof LOOKS) {
  return `inline-flex min-h-11 items-center justify-center rounded-md font-medium ${LOOKS[look]}`
}

interface ButtonProps extends Omit<ComponentProps<'button'>, 'className' | 'disabled'> {
  look?: keyof typeof LOOKS
  /** Clicks do nothing. Unlike with `disabled`, the button keeps the focus. */
  off?: boolean
}

export function Button({
  look = 'secondary',
  off = false,
  type = 'button',
  onClick,
  ...props
}: ButtonProps) {
  return (
    <button
      {...props}
      type={type}
      aria-disabled={off}
      onClick={off ? (event) => event.preventDefault() : onClick}
      className={`${buttonLook(look)} aria-disabled:opacity-55`}
    />
  )
}

/**
 * For an element with controls that can take the place of one that was just used:
 * nothing in it hears the second click of a double click, or Enter while it is held
 * down. In a text, Enter still adds lines.
 */
export const ONE_AT_A_TIME: DOMAttributes<HTMLElement> = {
  onClickCapture: (event) => {
    if (event.detail <= 1) return
    event.preventDefault()
    event.stopPropagation()
  },
  onKeyDownCapture: (event) => {
    if (!event.repeat || event.key !== 'Enter') return
    if (!(event.target instanceof HTMLTextAreaElement)) event.preventDefault()
  },
}

/** For what takes the place of a button until it is answered. */
export interface AnswerProps {
  autoFocus: boolean
  busy: boolean
  error: Error | null
  onCancel: () => void
}

/**
 * Asks before something is deleted. Its buttons need `ONE_AT_A_TIME` around them. If the
 * text does not say what it is about, `about` is the id of an element that does.
 */
export function Question({
  text,
  about,
  action = 'Delete',
  onDelete,
  autoFocus,
  busy,
  error,
  onCancel,
  children,
}: AnswerProps & {
  text: string
  about?: string
  action?: string
  onDelete: () => void
  /** What else there is to decide, before the buttons. */
  children?: ReactNode
}) {
  const id = useId()
  const question = useRef<HTMLParagraphElement>(null)
  // Not on a button: a second Enter would answer the question.
  useEffect(() => {
    if (autoFocus) question.current?.focus()
  }, [])
  return (
    <div role="group" aria-labelledby={about ? `${about} ${id}` : id} className="space-y-3">
      <p id={id} ref={question} tabIndex={-1} className="font-medium">
        {text}
      </p>
      {children}
      <Problem error={error} />
      <div className="flex flex-wrap gap-x-5 gap-y-2">
        <Button off={busy} onClick={onDelete}>
          {action}
        </Button>
        <Button look="plain" off={busy} onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </div>
  )
}

/**
 * For a row of a list. When it goes, whoever deletes it, the focus stays at this
 * place: at the next row, or at the heading of the section after the last one.
 */
export function useRow() {
  const row = useRef<HTMLLIElement>(null)
  useLayoutEffect(() => {
    const here = row.current!
    return () => {
      if (here.contains(document.activeElement)) focusNear(here)
    }
  }, [])
  return row
}

/** Puts the focus on what takes the place of `row`, which is about to go. */
function focusNear(row: HTMLElement) {
  const near =
    row.nextElementSibling ??
    row.previousElementSibling ??
    row.closest('section')?.querySelector('h2')
  if (near instanceof HTMLElement) near.focus({ preventScroll: true })
}

/** The classes of every text field and list of choices. */
export const FIELD_LOOK =
  'block w-full min-h-11 rounded-md border border-control bg-panel px-3 py-2 text-base text-ink ' +
  '[&[readonly]]:bg-page disabled:bg-page disabled:opacity-100'

/** A label and a hint. Give the field inside the properties it receives. */
export function Field({
  label,
  hint,
  children,
}: {
  label: string
  hint?: string
  children: (field: { id: string; 'aria-describedby': string | undefined }) => ReactNode
}) {
  const id = useId()
  const hintId = `${id}-hint`
  return (
    <div>
      <label htmlFor={id} className="mb-1 block font-medium">
        {label}
      </label>
      {children({ id, 'aria-describedby': hint ? hintId : undefined })}
      {hint && (
        <p id={hintId} className="mt-1 text-sm text-muted">
          {hint}
        </p>
      )}
    </div>
  )
}

/** Why a request failed, in the words of the server. */
export function Problem({ error }: { error: Error | null }) {
  if (!error) return null
  return (
    <p
      role="alert"
      className="border-l-4 border-problem bg-panel px-3 py-2 wrap-anywhere text-problem"
    >
      {error.message}
    </p>
  )
}

/** Why something could not be loaded, with another try. */
export function LoadProblem({ error, retry }: { error: Error; retry: () => void }) {
  return (
    <div className="space-y-2">
      <Problem error={error} />
      <Button onClick={retry}>Try again</Button>
    </div>
  )
}

/** Something the operator should know before going on. */
export function Notice({ children }: { children: ReactNode }) {
  return <div className="border-l-4 border-accent bg-accent-soft px-4 py-3">{children}</div>
}

/** The way back to the list of agents, which has a page of its own on a narrow screen. */
export function BackToAgents() {
  return (
    <Link to="/" className={`${buttonLook('plain')} lg:hidden`}>
      All agents
    </Link>
  )
}

/** Links between the parts of a page. */
export function Tabs({
  label,
  tabs,
}: {
  label: string
  tabs: { to: string; text: string; end?: boolean }[]
}) {
  return (
    <nav aria-label={label} className="flex gap-1 border-b border-line">
      {tabs.map(({ to, text, end }) => (
        <NavLink
          key={to}
          to={to}
          end={end ?? false}
          className="-mb-px flex min-h-11 items-center border-b-2 border-transparent px-1 text-muted min-[360px]:px-2 hover:text-ink sm:px-3 aria-[current=page]:border-accent aria-[current=page]:font-medium aria-[current=page]:text-ink"
        >
          {text}
        </NavLink>
      ))}
    </nav>
  )
}

const TIME = new Intl.DateTimeFormat('en-GB', { dateStyle: 'medium', timeStyle: 'short' })

/** A time of the server, in the time zone of the browser. */
export function Time({ at }: { at: string }) {
  return <time dateTime={at}>{TIME.format(new Date(at))}</time>
}

/** Counts as the server does. In JavaScript, some characters have the length 2. */
export function isTooLong(text: string, limit: number) {
  return text.length > limit && [...text].length > limit
}

/** Says that a text is too long, before the server refuses it. */
export function TooLong({ what, text, limit }: { what: string; text: string; limit: number }) {
  return (
    <p role="status" className="text-sm text-problem not-empty:mt-2">
      {isTooLong(text, limit) &&
        `This ${what} is too long: ${count([...text].length)} characters. The limit is ${count(limit)}.`}
    </p>
  )
}

export function count(characters: number) {
  return characters.toLocaleString('en')
}

const UNITS = ['byte', 'kilobyte', 'megabyte', 'gigabyte']

/** Such as `1.2 MB`. */
export function sizeOf(bytes: number) {
  let unit = 0
  while (bytes >= 1000 && unit < UNITS.length - 1) {
    bytes /= 1000
    unit++
  }
  return bytes.toLocaleString('en', {
    style: 'unit',
    unit: UNITS[unit]!,
    unitDisplay: unit === 0 ? 'long' : 'short',
    maximumFractionDigits: 1,
  })
}
