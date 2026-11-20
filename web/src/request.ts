import { useEffect } from 'react'
import { ApiError } from './api.ts'
import { getKept, keep, useKept } from './kept.ts'

/** A request that is running, or how it ended. */
interface State<In, Out> {
  input: In
  busy: boolean
  error: Error | null
  output?: Out
}

/** How many components on the page show the request with this key. */
const shown = new Map<string, number>()

/**
 * A request that a button or a form sends. Its state belongs to `name` and not
 * to the page, so that the operator can leave and come back: the request is
 * still running then, or its result or failure is there. It is forgotten when
 * the operator leaves after seeing it.
 *
 * - `run` does nothing while the request is running.
 * - `done` is called after a success, also if the page is gone. Only if `here`
 *   is true may it change what the operator sees, for example by going to
 *   another page. It is the function from the moment of the click: read what
 *   may have changed since with `getKept`.
 * - After a logout, a running request is dropped, and `done` is not called.
 */
export function useRequest<In, Out>(
  name: string,
  send: (input: In) => Promise<Out>,
  done: (output: Out, input: In, here: boolean) => void,
) {
  const key = `request/${name}`
  const [state] = useKept<State<In, Out>>(key)

  useEffect(() => {
    shown.set(key, (shown.get(key) ?? 0) + 1)
    return () => {
      shown.set(key, (shown.get(key) ?? 0) - 1)
      const seen = getKept<State<In, Out>>(key)
      if (!seen || seen.busy) return
      // Not at once: in development, React takes a page away and puts it back.
      queueMicrotask(() => {
        if (!isShown(key) && getKept(key) === seen) keep(key)
      })
    }
  }, [key])

  const run = async (input: In) => {
    if (getKept<State<In, Out>>(key)?.busy) return
    const running: State<In, Out> = { input, busy: true, error: null }
    keep(key, running)
    const ended = await send(input).then(
      (output): State<In, Out> => ({ input, busy: false, error: null, output }),
      (error: Error): State<In, Out> => ({ input, busy: false, error }),
    )
    // A logout has dropped it, and a new one may be running since.
    if (getKept(key) !== running) return
    const { error } = ended
    if (error) {
      // The login page has already said this one.
      keep(key, error instanceof ApiError && error.code === 'unauthorized' ? undefined : ended)
      return
    }
    keep(key, ended)
    done(ended.output as Out, input, isShown(key))
  }

  return {
    run: (input: In) => void run(input),
    /** Forgets how the last request ended. */
    reset: () => {
      if (!getKept<State<In, Out>>(key)?.busy) keep(key)
    },
    busy: state?.busy ?? false,
    error: state?.error ?? null,
    input: state?.input,
    output: state?.output,
  }
}

function isShown(key: string) {
  return (shown.get(key) ?? 0) > 0
}
