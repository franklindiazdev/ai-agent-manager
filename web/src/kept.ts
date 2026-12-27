import { useSyncExternalStore } from 'react'

/**
 * What must outlive a page: text that the operator has typed and not sent yet,
 * the requests of `request.ts`, the uploads of `uploads.ts`, which steps of a chat
 * are open, and the name of an agent that was just deleted. It is still there after
 * a new login or a look at another page, and gone after a logout or a reload.
 *
 * Text of the operator has a key that begins with `typed/`, and nothing else
 * has. While there is some, or anything under a key that begins with `unfinished/`,
 * the browser asks before it reloads or closes the page.
 */
const kept = new Map<string, unknown>()
const listeners = new Set<() => void>()

/** The value under `key`, and a function to change it or, without one, drop it. */
export function useKept<T>(key: string): [T | undefined, (value?: T) => void] {
  const value = useSyncExternalStore(subscribe, () => getKept<T>(key))
  return [value, (next) => keep(key, next)]
}

/** The value as it is now, for code that runs later than the page was drawn. */
export function getKept<T>(key: string): T | undefined {
  return kept.get(key) as T | undefined
}

export function keep(key: string, value?: unknown) {
  if (value === undefined) kept.delete(key)
  else kept.set(key, value)
  notify()
}

/** What follows `start` in the keys that begin with it. */
export function keptUnder(start: string) {
  const keys = [...kept.keys()].filter((key) => key.startsWith(start))
  return keys.map((key) => key.slice(start.length))
}

/**
 * Drops a text that the server has accepted, but not what was typed since. What
 * was typed behind it stays alone, and any other text stays as it is.
 */
export function dropSent(key: string, sent: string) {
  const now = getKept<string>(key) ?? ''
  const rest = now.slice(sent.length)
  if (now.startsWith(sent) && /^(\s|$)/.test(rest)) keep(key, rest.trimStart() || undefined)
}

/**
 * Drops all that belongs to an agent that is gone, because no page shows it any more. Not
 * its requests: they end by themselves, and one of them may have deleted it.
 */
export function forgetAgent(id: string) {
  for (const key of [...kept.keys()]) {
    const parts = key.split('/')
    if (parts[0] !== 'request' && parts.includes(id)) kept.delete(key)
  }
  notify()
}

export function forgetKept() {
  kept.clear()
  notify()
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}

function notify() {
  for (const listener of [...listeners]) listener()
  const unfinished = [...kept].some(
    ([key, value]) =>
      key.startsWith('unfinished/') || (key.startsWith('typed/') && hasWords(value)),
  )
  // Only as long as it is needed: a browser does not keep a page with this for
  // its button to go back.
  if (unfinished) window.addEventListener('beforeunload', askFirst)
  else window.removeEventListener('beforeunload', askFirst)
}

/** Whether there is something in a text, or in a field of a form. */
function hasWords(value: unknown): boolean {
  if (typeof value === 'string') return value.trim() !== ''
  return typeof value === 'object' && value !== null && Object.values(value).some(hasWords)
}

function askFirst(event: BeforeUnloadEvent) {
  event.preventDefault()
}
