import { type QueryClient, useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { hasCode } from './api.ts'
import {
  SIZE_LIMIT,
  type StoredFile,
  changeFiles,
  fetchFiles,
  filesQuery,
  freeName,
  markFile,
  nameKey,
  upload,
} from './files.ts'
import { getKept, keep, keptUnder, useKept } from './kept.ts'
import { type Section, sectionKey } from './section.ts'

/** What the operator has chosen or dropped. A folder has no file. */
export interface Chosen {
  name: string
  file?: File
}

export interface Upload extends Chosen {
  id: number
  section: Section
  /** Whether it is sent as secret. When it is done, whether the server has made it so. */
  secret: boolean
  /** The operator wants it to be secret, but it is already on its way as not secret. */
  marked?: boolean
  /** While its name is taken, it waits for an answer of the operator. */
  state: 'waiting' | 'sending' | 'taken' | 'done' | 'failed'
  /** The file that has its name, as it was when the page asked about it, but with its mark now. */
  old?: StoredFile
  /** The operator has said that it may take the place of that one. */
  replace?: boolean
  /** That was refused, because another version was there by then. */
  changed?: boolean
  /** It was sent again, because no file seemed to have its name any more. */
  again?: boolean
  /** Why it failed or, if it is done, why it is not secret. */
  error?: Error
  /** The file that the server has made of it. */
  storedId?: string
  /** The server has made it secret by itself, because it looks like a key. */
  isKey?: boolean
}

export type Answer = 'replace' | 'keep both' | 'skip'

let lastId = 0

/**
 * The files that the operator uploads to a section. They are sent one after the other,
 * also while the operator is on another page. Those that have ended are forgotten when
 * the operator leaves after seeing them, or begins with new ones. `files` is the list
 * of the section.
 */
export function useUploads(section: Section, files: StoredFile[] | undefined) {
  const client = useQueryClient()
  const key = uploadsKey(section)
  const [uploads = []] = useKept<Upload[]>(key)
  const [secret = false, keepSecret] = useKept<boolean>(boxKey(section))
  const shown = useRef<string>(undefined)

  useEffect(() => {
    shown.current = key
    return () => {
      shown.current = undefined
      const seen = current(section).filter(hasEnded)
      // Not at once: in development, React takes a page away and puts it back.
      queueMicrotask(() => {
        if (shown.current === key) return
        change(section, (all) => all.filter((one) => !seen.includes(one)))
      })
    }
  }, [key])

  // The server would give the mark of an old file to the new one, but only as long as it
  // still has the old one.
  useEffect(() => {
    change(section, (all) => all.map((one) => followMark(one, files)))
  }, [key, files])

  /** Ticks the box Secret, also for what is not sent yet, or takes the tick away. */
  const setSecret = (secret: boolean) => {
    keepSecret(secret)
    if (secret) change(section, (all) => all.map(asSecret))
  }

  const add = (chosen: Chosen[]) => {
    const added = chosen.map((one): Upload => {
      const error = refusal(one)
      const upload = { ...one, id: ++lastId, section, secret }
      return error ? { ...upload, state: 'failed', error } : { ...upload, state: 'waiting' }
    })
    change(section, (all) => {
      const before = all.some(isRunning) ? all : all.filter((one) => !hasEnded(one))
      return [...before, ...added]
    })
    void sendNext(client, section)
  }

  /** What becomes of a file whose name is taken. */
  const answer = (one: Upload, answer: Answer) => {
    // Also beside the old one: it is a new version of something secret.
    const secret = one.secret || one.old!.secret
    if (answer === 'skip') {
      change(section, (all) => all.filter(({ id }) => id !== one.id))
    } else if (answer === 'replace') {
      put({ ...one, state: 'waiting', replace: true, secret })
    } else {
      const taken = client.getQueryData(filesQuery(section).queryKey) ?? []
      const name = freeName(one.name, taken.map((file) => file.name))
      put({ ...one, state: 'waiting', name, file: new File([one.file!], name), secret })
    }
    void sendNext(client, section)
  }

  return { uploads, secret, setSecret, add, answer }
}

/** Goes on with what has been waiting since the login was lost. */
export function resumeUploads(client: QueryClient) {
  for (const key of keptUnder(UPLOADS)) {
    const [first] = getKept<Upload[]>(UPLOADS + key) ?? []
    if (first) void sendNext(client, first.section)
  }
}

/** Sends the first one that waits, unless another one is being sent, and then the next. */
async function sendNext(client: QueryClient, section: Section): Promise<void> {
  const next = current(section).find(({ state }) => state === 'waiting')
  if (!next || current(section).some(({ state }) => state === 'sending')) return
  put({ ...next, state: 'sending' })
  try {
    put(await send(client, next))
  } catch (error) {
    if (hasCode(error, 'unauthorized')) {
      // The login page has said this. After the login, `resumeUploads` goes on.
      put(unsent(next))
      return
    }
    put({ ...next, state: 'failed', error: withNextStep(error as Error) })
  }
  return sendNext(client, section)
}

/** Says what the operator can do. The error stays, also when the app is back. */
function withNextStep(error: Error) {
  if (hasCode(error, 'no_answer')) {
    const why = 'The server did not answer. Check that ai-agent-manager is running.'
    return new Error(`${why} Choose it again.`)
  }
  // Only its name can be.
  if (hasCode(error, 'invalid_file')) {
    return new Error(`${error.message} Rename it and upload it again.`)
  }
  return error
}

/** Sends one. Returns what has become of it, unless it failed. */
async function send(client: QueryClient, one: Upload): Promise<Upload> {
  const { section, name, file, old, replace } = one
  try {
    const seen = replace ? old?.saved_at : undefined
    const stored = await upload(section, file!, { secret: one.secret, seen })
    changeFiles(client, section, (all) => [stored, ...all.filter(({ id }) => id !== stored.id)])
    const { id, secret } = stored
    const kept = asKept(one)
    // What takes the place of a secret file is secret, whatever it is.
    const isKey = secret && !one.secret && !(replace && kept?.old?.secret)
    const done: Upload = { ...one, state: 'done', secret, storedId: id, isKey }
    return kept?.marked && !secret ? await markStored(client, done, id) : done
  } catch (error) {
    if (!hasCode(error, 'name_taken')) throw error
    // The list on the page can be behind.
    const files = await fetchFiles(section)
    changeFiles(client, section, () => files)
    const old = named(name, files)
    if (old) {
      return unsent({ ...one, state: 'taken', old, replace: false, changed: replace, again: false })
    }
    // It is gone. If that happens twice, the server finds a name that the page does not.
    if (one.again) throw error
    return unsent({ ...one, state: 'waiting', again: true })
  }
}

/** Marks one that the server has stored as not secret. */
async function markStored(client: QueryClient, done: Upload, id: string): Promise<Upload> {
  try {
    const stored = await markFile(id, true)
    changeFiles(client, done.section, (all) => all.map((one) => (one.id === id ? stored : one)))
    return { ...done, secret: true }
  } catch (error) {
    // Then somebody has deleted it.
    if (hasCode(error, 'not_found')) return done
    const what = 'Agents can read this file, because it could not be marked as secret.'
    return { ...done, error: new Error(`${what} Press Mark as secret.`) }
  }
}

/** One that the server has not taken. It may have been marked since it was sent. */
function unsent(one: Upload): Upload {
  return { ...one, secret: one.secret || asKept(one)?.marked === true }
}

/** One that is to be secret. If it is on its way, it gets the mark afterwards. */
function asSecret(one: Upload): Upload {
  if (one.secret || hasEnded(one)) return one
  return one.state === 'sending' ? { ...one, marked: true } : { ...one, secret: true }
}

/**
 * Gives the file that an upload was asked about the mark that it has in the list. That can
 * be a newer version, which the operator was not asked about, so the rest stays. After
 * the answer, the new file gets a mark, too.
 */
function followMark(one: Upload, files: StoredFile[] = []): Upload {
  const { old, state } = one
  const now = files.find(({ id }) => id === old?.id)
  if (!old || !now) return one
  const next = { ...one, old: { ...old, secret: now.secret } }
  return state !== 'taken' && now.secret ? asSecret(next) : next
}

function named(name: string, files: StoredFile[] = []) {
  return files.find((file) => nameKey(file.name) === nameKey(name))
}

/** Why something is not even sent. */
function refusal({ file }: Chosen) {
  if (!file) return new Error('This is a folder. Upload its files, or an archive of it.')
  // The server says the same, but only after it has got all of it.
  return file.size > SIZE_LIMIT ? new Error('A file can have at most 20 MB.') : undefined
}

/**
 * Whether the page needs a row for it. The list has what has ended well, unless it could
 * not be loaded. What should be secret there and is not still needs the operator.
 */
export function hasRow({ state, error, storedId }: Upload, files: StoredFile[] | undefined) {
  if (state !== 'done' || !files) return true
  return error !== undefined && files.some(({ id, secret }) => id === storedId && !secret)
}

/** Whether it goes on without the operator. */
export function isRunning({ state }: Upload) {
  return state === 'waiting' || state === 'sending'
}

function hasEnded({ state }: Upload) {
  return state === 'done' || state === 'failed'
}

/** How the keys of all lists begin. */
const UPLOADS = 'uploads/'

function uploadsKey(section: Section) {
  return UPLOADS + sectionKey(section)
}

/** Whether the box Secret is ticked. */
function boxKey(section: Section) {
  return `files/${sectionKey(section)}/secret`
}

function current(section: Section) {
  return getKept<Upload[]>(uploadsKey(section)) ?? []
}

/** One that is being sent, with what has become of it since. */
function asKept({ section, id }: Upload) {
  return current(section).find((one) => one.id === id)
}

/** Changes one of them. After a logout it is not there any more, and stays away. */
function put(upload: Upload) {
  change(upload.section, (all) => all.map((one) => (one.id === upload.id ? upload : one)))
}

function change(section: Section, to: (all: Upload[]) => Upload[]) {
  const key = uploadsKey(section)
  const all = to(current(section))
  keep(key, all.length > 0 ? all : undefined)
  // A reload would end them.
  keep(`unfinished/${key}`, all.every(hasEnded) ? undefined : true)
}
