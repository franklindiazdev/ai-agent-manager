import { type QueryClient, type QueryKey, useQueryClient } from '@tanstack/react-query'
import { useEffect, useEffectEvent, useSyncExternalStore } from 'react'
import { api } from './api.ts'
import type { Step } from './steps.ts'

export type AppEvent =
  /** The first of each connection: which web interface the server has. */
  | { type: 'web.version'; id: string }
  /** What this computer can do for agents. */
  | { type: 'system.changed' }
  | { type: 'agent.changed' | 'conversation.changed'; agent_id: string }
  /** In the section of this agent. Null is General. */
  | { type: 'note.changed' | 'file.changed'; agent_id: string | null }
  | {
      type: 'chat.delta'
      conversation_id: string
      message_id: string
      /** The length of the reply before this part. */
      offset: number
      text: string
    }
  /** For each change of a step, from its beginning to its end. */
  | { type: 'chat.step'; conversation_id: string; message_id: string; step: Step }
  | { type: 'chat.ended'; conversation_id: string; message_id: string }

interface Listener {
  on: (event: AppEvent) => void
  client: QueryClient
}

/** How long to wait before a new stream when the browser has given up. */
const RETRY_MS = 3000
/** A break is not mentioned before. A restart of the server is shorter. */
const PATIENCE_MS = 5000

const listeners = new Set<Listener>()
let stream: EventSource | undefined
let retry: ReturnType<typeof setTimeout> | undefined

/** What the page can say about the connection. */
let lost = false
let outdated = false
/** Runs from the beginning of a break until it is mentioned. */
let patience: ReturnType<typeof setTimeout> | undefined
/** The web interface of this page. */
let own: string | undefined
const watchers = new Set<() => void>()

/** Whether there has been no connection to the server for some time. */
export function useLost(): boolean {
  return useSyncExternalStore(watch, () => lost)
}

/** Whether the server has been updated since, and this page has not. */
export function useOutdated(): boolean {
  return useSyncExternalStore(watch, () => outdated)
}

function watch(watcher: () => void) {
  watchers.add(watcher)
  return () => void watchers.delete(watcher)
}

function setLost(now: boolean) {
  clearTimeout(patience)
  patience = undefined
  lost = now
  for (const watcher of [...watchers]) watcher()
}

/** Each try that fails calls this, but the time runs from the first one. */
function beginBreak() {
  if (!lost) patience ??= setTimeout(() => setLost(true), PATIENCE_MS)
}

function compareVersion(id: string) {
  // The server writes it into the page. During development it does not, and the
  // first one that it names has to do.
  own ??= document.querySelector<HTMLMetaElement>('meta[name=web-version]')?.content ?? id
  outdated = id !== own
  for (const watcher of [...watchers]) watcher()
}

/**
 * Calls `on` for every live event while the component is on the page. All
 * components share one connection. When it is back after a break, everything is
 * fetched again, because events may be lost.
 */
export function useEvents(on: (event: AppEvent) => void): void {
  const client = useQueryClient()
  const latest = useEffectEvent(on)
  useEffect(() => {
    const listener: Listener = { on: (event) => latest(event), client }
    listeners.add(listener)
    if (listeners.size === 1) connect()
    return () => {
      listeners.delete(listener)
      if (listeners.size === 0) disconnect()
    }
  }, [client])
}

/**
 * Fetches again what the page shows, or only the queries under `key`. Call it
 * for an event that says that something has changed.
 */
export function fetchAgain(client: QueryClient, key: QueryKey = []) {
  const queries = { queryKey: key }
  // A first fetch that is still running would be kept, and its answer can be
  // older than the change.
  void client.cancelQueries(queries)
  void client.invalidateQueries(queries)
}

// A browser keeps a page that the operator has left, for its button to go back,
// and its connection too. It allows only a few to one server, so that the next
// pages would wait for theirs.
window.addEventListener('pagehide', disconnect)
window.addEventListener('pageshow', ({ persisted }) => {
  if (persisted && listeners.size > 0) connect()
})

function connect() {
  const source = new EventSource('/api/events')
  stream = source
  beginBreak()
  // Also the first time: something may have changed since the page was loaded.
  source.onopen = () => {
    setLost(false)
    const clients = new Set([...listeners].map((listener) => listener.client))
    for (const client of clients) fetchAgain(client)
  }
  source.onmessage = ({ data }) => {
    const event = JSON.parse(data) as AppEvent
    if (event.type === 'web.version') compareVersion(event.id)
    for (const listener of [...listeners]) listener.on(event)
  }
  source.onerror = () => {
    beginBreak()
    // The browser does not tell why the stream ended. If the login is gone,
    // this request finds out, and the page goes to the login.
    api('GET', '/api/me').catch(() => {})
    // It tries again by itself after a lost connection, but not after an error
    // answer.
    if (source.readyState === EventSource.CLOSED) retry = setTimeout(connect, RETRY_MS)
  }
}

function disconnect() {
  clearTimeout(retry)
  setLost(false)
  stream?.close()
  stream = undefined
}
