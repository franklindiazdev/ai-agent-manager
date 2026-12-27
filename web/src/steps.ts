/** What an agent did during a reply: its commands, pages and searches. */
import { keepPreviousData, queryOptions } from '@tanstack/react-query'
import { api } from './api.ts'

export interface Step {
  id: string
  kind: 'command' | 'page' | 'search'
  /** The length of the reply before the step. */
  place: number
  /** The first line of the input. It ends with `…` if there is more. */
  title: string
  state: 'waiting' | 'running' | 'done' | 'failed' | 'refused' | 'stopped'
  exit_code: number | null
  /** Why a step was refused, or has ended in another way than by itself. */
  reason: string | null
  created_at: string
  /** When it began to run. Null while it waits, and if it never ran. */
  started_at: string | null
  duration_ms: number | null
  /** Why each folder that a command had to do without could not be used. No failure. */
  folders_left_out: string[]
}

/** All that is stored of a step. */
export interface StepDetail extends Step {
  input: string
  output: string
  /**
   * How many characters are missing in the middle of the output. There, it has a line
   * that says so, but a program can print the same line.
   */
  characters_left_out: number | null
  /** The sites that it reached, and those that were refused with the reason. */
  visits: { target: string; refused: string | null }[]
  /**
   * Each use of the SSH key, and each refusal with the reason. Without a login if it
   * was not for one in the list.
   */
  ssh: { login: string | null; refused: string | null }[]
}

/** The most sites that the server keeps for a step. */
export const MOST_VISITS = 50

/** The most uses of the SSH key that the server keeps for a step. */
export const MOST_SSH_USES = 20

export function hasEnded({ state }: Step) {
  return state !== 'waiting' && state !== 'running'
}

/** Has another key once the step has ended, and is then fetched again. */
export const stepQuery = (step: Step) =>
  queryOptions({
    queryKey: ['steps', step.id, hasEnded(step)],
    queryFn: () => api<StepDetail>('GET', `/api/steps/${step.id}`),
    placeholderData: keepPreviousData,
  })

/**
 * The steps of a reply: those that were fetched, with what has changed since.
 * A change can also be older than what was fetched, if later ones were lost in a
 * break of the connection. Steps that are the same stay the same objects.
 */
export function withChanges(stored: Step[], changes: Step[]): Step[] {
  const steps = stored.map((step) => {
    const change = changes.find(({ id }) => id === step.id)
    return change && isLater(change, step) ? change : step
  })
  return [...steps, ...changes.filter(({ id }) => !stored.some((step) => step.id === id))]
}

const PHASE = { waiting: 0, running: 1, done: 2, failed: 2, refused: 2, stopped: 2 }

/** A place is only corrected towards the end, when there is more text before it. */
function isLater(one: Step, other: Step) {
  const phases = PHASE[one.state] - PHASE[other.state]
  return phases > 0 || (phases === 0 && one.place > other.place)
}

/** The text of a reply and the groups of its steps, in the order of the page. */
export function pieces(body: string, steps: Step[]): (string | Step[])[] {
  const all: (string | Step[])[] = []
  let at = 0
  let group: Step[] | undefined
  for (const step of steps.toSorted((a, b) => a.place - b.place)) {
    // Empty also if the text at this place has not arrived yet.
    const text = body.slice(at, step.place)
    if (text) all.push(text)
    if (text || !group) all.push((group = []))
    group.push(step)
    at = step.place
  }
  const rest = body.slice(at)
  if (rest) all.push(rest)
  return all
}

/**
 * Control characters but tabs and line breaks, and those that cannot be seen, turn
 * text around or begin a line in another way. One that is there several times in a
 * row is one match.
 */
const HIDDEN = /([^\P{Cc}\t\n]|[\p{Cf}\u2028\u2029])\1*/gu
/**
 * Also every space but the usual one, and all that is drawn as nothing. Only what
 * chooses the look of an emoji is left out, because many emoji have it.
 */
const HIDDEN_OR_ODD =
  /([^\P{Cc}\t\n]|[\p{Cf}\u2028\u2029]|(?! )\p{Zs}|(?![\ufe00-\ufe0f])\p{Default_Ignorable_Code_Point})\1*/gu

/**
 * A text from an agent or a site in which nothing is left out and nothing is
 * hidden, so that a command looks like what ran. Show it as text, not as HTML.
 */
export function visible(text: string): string {
  return withNames(text, HIDDEN_OR_ODD)
}

/**
 * The same for a name, which can also begin or end with spaces that nobody would see.
 * Those inside need `whitespace-pre-wrap`.
 */
export function visibleName(name: string): string {
  return withNames(visible(name), /(?:^|(?= +$))( )\1*/g)
}

/** Sequences of a terminal for colours, and for the cursor and what it erases. */
const SEQUENCES = /\x1b(\[[0-?]*[ -/]*[@-~]|[78])/g

/**
 * The same for an output, without what only a terminal needs, and with odd spaces as
 * they are, which are usual there. Never use this for a command: a sequence can have
 * a `;` and a `>` in it, and such a space is part of a word.
 */
export function visibleOutput(text: string): string {
  return withNames(text.replace(SEQUENCES, '').replace(/\r\n?/g, '\n'), HIDDEN)
}

function withNames(text: string, characters: RegExp) {
  return text.replace(characters, (run, character: string) => {
    const name = character.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')
    const times = run.length / character.length
    return times > 1 ? `⟨U+${name} × ${times}⟩` : `⟨U+${name}⟩`
  })
}

/** A time in milliseconds, in words. Only whole seconds that are over count. */
export function duration(ms: number): string {
  const seconds = Math.floor(ms / 1000)
  if (seconds < 1) return '< 1 s'
  if (seconds < 60) return `${seconds} s`
  return `${Math.floor(seconds / 60)} min ${seconds % 60} s`
}
