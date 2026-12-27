import { useSyncExternalStore } from 'react'

/** The palettes of `index.css`, in the order in which the operator sees them. */
export const PALETTES = [
  { id: 'sage', name: 'Sage', dark: false },
  { id: 'cloud', name: 'Cloud', dark: false },
  { id: 'lilac', name: 'Lilac', dark: false },
  { id: 'sand', name: 'Sand', dark: false },
  { id: 'forest', name: 'Forest', dark: true },
  { id: 'midnight', name: 'Midnight', dark: true },
  { id: 'graphite', name: 'Graphite', dark: true },
] as const

export type PaletteId = (typeof PALETTES)[number]['id']

/**
 * The server reads it too, and sends the page in this palette. Browsers share cookies
 * between the programs of one computer, so its name begins like the one of the login.
 */
const COOKIE = 'am_palette'
/** No browser keeps a cookie for longer. */
const KEPT_SECONDS = 400 * 24 * 60 * 60

const listeners = new Set<() => void>()

/** The palette that was chosen in this browser. None if the system chooses. */
export function chosenPalette(): PaletteId | undefined {
  const pairs = document.cookie.split(';').map((pair) => pair.trim().split('='))
  const name = pairs.find(([key]) => key === COOKIE)?.[1]
  return PALETTES.find(({ id }) => id === name)?.id
}

/** Shows the app in a palette from now on. Without one, the system chooses again. */
export function choosePalette(id?: PaletteId) {
  const age = id ? KEPT_SECONDS : 0
  document.cookie = `${COOKIE}=${id ?? ''}; Path=/; Max-Age=${age}; SameSite=Lax`
  show(id)
}

function show(id?: PaletteId) {
  if (id) document.documentElement.dataset.palette = id
  else delete document.documentElement.dataset.palette
  for (const listener of [...listeners]) listener()
}

/**
 * Shows the page in the palette of the browser. The cookie is kept from now again, so it
 * lasts as long as the app is used. A name that this version does not have counts as none.
 */
export function applyPalette() {
  choosePalette(chosenPalette())
}

/**
 * For the start of the app. Another tab may choose a palette while this one is not seen,
 * so the page takes the choice again each time it is shown. Then it only reads the cookie:
 * that tab may have a newer version of the app, with a palette that this one does not know.
 */
export function followPalette() {
  applyPalette()
  document.addEventListener('visibilitychange', () => show(chosenPalette()))
}

/**
 * The palette that this page shows, and the function that chooses another one. It is not
 * read from the cookie, which another tab may have changed since.
 */
export function usePalette(): [PaletteId | undefined, (id?: PaletteId) => void] {
  return [useSyncExternalStore(subscribe, shownPalette), choosePalette]
}

function shownPalette(): PaletteId | undefined {
  const name = document.documentElement.dataset.palette
  return PALETTES.find(({ id }) => id === name)?.id
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
