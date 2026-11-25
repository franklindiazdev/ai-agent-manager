import { useEffect, useRef, useState } from 'react'
import { flushSync } from 'react-dom'

/** The share of the time that drawing may take: one part in this many. */
const DRAWING_SHARE = 5
/** Drawing that is faster than this, in milliseconds, needs no pauses. */
const FAST = 16

/**
 * A value that is drawn as soon as it is given, or after a pause if drawing the
 * last one took long. So the page still answers while a very long text grows.
 */
export function usePaced<T>(): [T | undefined, (value: T) => void] {
  const [drawn, setDrawn] = useState<T>()
  const latest = useRef<T>(undefined)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const pauseEnds = useRef(0)

  const draw = () => {
    timer.current = undefined
    const start = performance.now()
    flushSync(() => setDrawn(latest.current))
    // Asking for this makes the browser arrange the page now, which is part of it.
    void document.documentElement.scrollHeight
    const took = performance.now() - start
    pauseEnds.current = took < FAST ? 0 : start + took * DRAWING_SHARE
  }
  useEffect(
    () => () => {
      clearTimeout(timer.current)
      timer.current = undefined
    },
    [],
  )
  return [
    drawn,
    (value) => {
      latest.current = value
      if (timer.current !== undefined) return
      const pause = pauseEnds.current - performance.now()
      if (pause > 0) timer.current = setTimeout(draw, pause)
      else draw()
    },
  ]
}
