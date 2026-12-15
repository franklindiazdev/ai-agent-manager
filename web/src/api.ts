/** An error answer of the server. Its status is 0 if there was no answer. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    /** The whole answer, for the codes that carry more than a message. */
    readonly data?: unknown,
  ) {
    super(message)
  }
}

export function hasCode(error: unknown, code: string) {
  return error instanceof ApiError && error.code === code
}

const loggedOut = new Set<() => void>()

/** Calls `handler` when a request shows that the login is gone. */
export function onLoggedOut(handler: () => void): () => void {
  loggedOut.add(handler)
  return () => void loggedOut.delete(handler)
}

/**
 * Sends a request, and throws an `ApiError` for anything but success. A file is sent
 * as it is, and everything else as JSON.
 */
export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const isFile = body instanceof Blob
  let response: Response
  let text: string
  try {
    response = await fetch(path, {
      method,
      ...(body !== undefined && {
        headers: { 'content-type': isFile ? 'application/octet-stream' : 'application/json' },
        body: isFile ? body : JSON.stringify(body),
      }),
    })
    text = await response.text()
  } catch {
    throw new ApiError(
      0,
      'no_answer',
      'The server does not answer. Check that ai-agent-manager is running.',
    )
  }

  const data = parse(text)
  if (response.ok && data !== NOT_JSON) return data as T

  // A wrong password is also a 401, but there is no login to lose yet.
  if (response.status === 401 && path !== '/api/login') {
    for (const handler of [...loggedOut]) handler()
  }
  const { code = 'unknown', message = `The server sent an unexpected answer (${response.status}).` } =
    (data ?? {}) as { code?: string; message?: string }
  throw new ApiError(response.status, code, message, data)
}

const NOT_JSON = {}

function parse(text: string): unknown {
  if (text === '') return undefined
  try {
    return JSON.parse(text)
  } catch {
    return NOT_JSON
  }
}
