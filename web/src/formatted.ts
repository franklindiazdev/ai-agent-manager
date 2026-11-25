import type { Root } from 'hast'
import { useEffect, useRef } from 'react'
import type { Answer, Question } from './format.ts'
import { usePaced } from './paced.ts'

/** How long the worker may take for a text, in milliseconds. */
export const LIMIT = 1000
/** An answer can be there while the page is busy. This is the time to take it. */
const GRACE = 100
/**
 * How long there is no new worker after one that took too long. Chrome lets that
 * one compute for two more seconds. With several of them at once, the memory of
 * the page is not enough, and Chrome ends the page.
 */
export const REST = 2500
/** The most elements of all texts together. The page has no memory for many more. */
export const MOST_ON_PAGE = 200_000

/** Where a text is on the page. */
interface Place {
  id: number
  /** The text as it is now. It can grow. */
  text: string
  /** The last answer for it. */
  pieces: Root[]
  elements: number
  show: (drawn: Root[] | 'plain') => void
  /** Too much for the formatter or for the page. This is for good. */
  plain: boolean
}

let lastId = 0
const places = new Set<Place>()
/** Those whose text has changed. The newest is the last and has its turn first. */
let waiting: Place[] = []

/** One for the whole page, while there is something to format on it. */
let worker: Worker | undefined
let ready = false
let working: { place: Place; text: string } | undefined
/** The one that had its turn last. */
let latest: Place | undefined
let timer: ReturnType<typeof setTimeout> | undefined
let resting = false

/**
 * A text of an agent as elements, or nothing as long as it has to be shown as it
 * was written. While it grows, this is how it was a moment ago.
 */
export function useFormatted(text: string): Root[] | undefined {
  const [drawn, draw] = usePaced<Root[] | 'plain'>()
  const place = useRef<Place>(undefined)
  useEffect(() => {
    const here: Place = {
      id: ++lastId,
      text: '',
      pieces: [],
      elements: 0,
      show: draw,
      plain: false,
    }
    place.current = here
    places.add(here)
    return () => leave(here)
  }, [])
  useEffect(() => {
    if (place.current) ask(place.current, text)
  }, [text])
  return drawn === 'plain' ? undefined : drawn
}

function ask(place: Place, text: string) {
  if (place.plain) return
  place.text = text
  waiting = [...waiting.filter((other) => other !== place), place]
  next()
}

function leave(place: Place) {
  places.delete(place)
  waiting = waiting.filter((other) => other !== place)
  stopIfUnused()
}

function next() {
  if (working || resting || waiting.length === 0) return
  if (!worker) start()
  if (!worker || !ready) return
  // The same one again only if no other waits: a reply can grow all the time.
  const place = waiting.findLast((place) => place !== latest) ?? waiting[0]!
  waiting = waiting.filter((other) => other !== place)
  latest = place
  working = { place, text: place.text }
  worker.postMessage({ place: place.id, text: place.text } satisfies Question)
  timer = setTimeout(() => (timer = setTimeout(giveUp, GRACE)), LIMIT)
}

function start() {
  try {
    worker = new Worker(new URL('./format.worker.ts', import.meta.url), { type: 'module' })
  } catch {
    // All texts stay as they were written.
    return
  }
  worker.onerror = giveUp
  worker.onmessage = ({ data }: MessageEvent<Answer | 'ready' | null>) => {
    if (data === 'ready') {
      ready = true
      next()
    } else take(data)
  }
}

/** One that is at work may finish. If it was ended, the next would have to wait. */
function stopIfUnused() {
  if (places.size === 0 && !working) stop()
}

function stop() {
  clearTimeout(timer)
  if (worker) {
    worker.onerror = worker.onmessage = null
    worker.terminate()
  }
  worker = working = latest = undefined
  ready = false
}

function take(answer: Answer | null) {
  const { place, text } = working!
  clearTimeout(timer)
  working = undefined
  if (answer && hasRoom(place, answer.elements)) {
    place.elements = answer.elements
    place.pieces = [...place.pieces.slice(0, answer.same), ...answer.pieces]
    // It may have left the page, or have been replaced by another text.
    if (places.has(place) && place.text.startsWith(text)) place.show(place.pieces)
  } else leavePlain(place)
  stopIfUnused()
  next()
}

/** A text took too long, or the worker cannot be loaded and all stay plain. */
function giveUp() {
  const affected = working ? [working.place] : waiting
  stop()
  affected.forEach(leavePlain)
  resting = true
  setTimeout(() => {
    resting = false
    next()
  }, REST)
}

function hasRoom(place: Place, elements: number) {
  for (const other of places) if (other !== place) elements += other.elements
  return elements <= MOST_ON_PAGE
}

function leavePlain(place: Place) {
  place.plain = true
  place.pieces = []
  place.elements = 0
  waiting = waiting.filter((other) => other !== place)
  if (places.has(place)) place.show('plain')
}
