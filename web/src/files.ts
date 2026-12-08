import { type QueryClient, queryOptions } from '@tanstack/react-query'
import type { System } from './access.ts'
import { api, hasCode } from './api.ts'
import { fetchAgain } from './events.ts'
import { type Section, sectionKey, sectionPath } from './section.ts'

/** What needs a program of this computer before agents can read it. */
export type DocumentKind = 'pdf' | 'word' | 'excel' | 'old-excel' | 'powerpoint' | 'epub'

export interface StoredFile {
  id: string
  name: string
  /** What the content is, whatever the name says. */
  kind: 'text' | 'image' | DocumentKind | 'other'
  size: number
  /** Agents see only its name. */
  secret: boolean
  /** Who saved it last. */
  author: 'agent' | 'operator'
  /** Null for the operator. */
  author_id: string | null
  author_name: string | null
  saved_at: string
  /** What became of a document when an agent read it. Null if none has. */
  converted: 'text' | 'cut' | 'empty' | 'failed' | null
  /** Why there is no text, if that failed. */
  problem: string | null
  /** The list has it, but its content is gone. */
  missing: boolean
}

/** The limits of the server. */
export const SIZE_LIMIT = 20 * 1024 * 1024
const NAME_LIMIT = 100
const NAME_BYTES = 255
/** The most of an image that an agent can see. */
const IMAGE_LIMIT = 10 * 1024 * 1024

/** The one that was saved last comes first. */
export const filesQuery = (section: Section) =>
  queryOptions({
    queryKey: ['files', sectionKey(section)],
    queryFn: () => fetchFiles(section),
  })

/** The list as the server has it now. */
export function fetchFiles(section: Section) {
  return api<StoredFile[]>('GET', `${sectionPath(section)}/files`)
}

/** Shows a change of the list that the server has made, and fetches it again. */
export function changeFiles(
  client: QueryClient,
  section: Section,
  change: (files: StoredFile[]) => StoredFile[],
) {
  const { queryKey } = filesQuery(section)
  client.setQueryData(queryKey, (files) => files && change(files))
  fetchAgain(client, queryKey)
}

/**
 * Sends a file, which gets the name that it has. It may take the place of the file with
 * this name only if `seen` is given, and is the `saved_at` that this one still has.
 */
export async function upload(
  section: Section,
  file: File,
  { secret, seen }: { secret: boolean; seen: string | undefined },
) {
  const query = new URLSearchParams({
    name: file.name,
    ...(secret && { secret: 'true' }),
    ...(seen && { replace: 'true', seen }),
  })
  try {
    return await api<StoredFile>('POST', `${sectionPath(section)}/files?${query}`, file)
  } catch (error) {
    // For the browser, both are the same failure.
    if (hasCode(error, 'no_answer') && !(await canBeRead(file))) {
      throw new Error('This file can no longer be read. It was changed or moved. Choose it again.')
    }
    throw error
  }
}

/** Marks a file as secret, or removes the mark. */
export function markFile(id: string, secret: boolean) {
  return api<StoredFile>('PUT', `/api/files/${id}/secret`, { secret })
}

async function canBeRead(file: File) {
  try {
    await file.slice(0, 1).arrayBuffer()
    return true
  } catch {
    return false
  }
}

/** Why agents cannot read a file that is not secret, for the operator. */
export function obstacle(file: StoredFile, system: System | undefined): string | null {
  switch (file.kind) {
    case 'text':
      return null
    case 'image':
      return file.size > IMAGE_LIMIT ? 'Agents can only see images of up to 10 MB.' : null
    case 'other': {
      const others = system?.commands === null ? ' Agents with Commands can use it.' : ''
      return `Agents cannot read this type of file.${others}`
    }
  }
  if (file.converted === 'failed') return file.problem
  if (file.converted === 'empty') {
    return 'Agents cannot read this document, because it has no text. It may be a scan.'
  }
  // Its text is kept, so that it needs no program any more.
  if (file.converted) return null
  // The programs run in the same sandbox as commands.
  if (system?.commands) return `Agents cannot read documents. ${system.commands}`
  const { kind } = file
  return system?.documents.find(({ kinds }) => kinds.includes(kind))?.problem ?? null
}

/** A name that is not in `taken`, for a file whose name is: `logo (2).png`. */
export function freeName(name: string, taken: string[]): string {
  const used = new Set([name, ...taken].map(nameKey))
  // The server knows a `.env` by the beginning `.env.`, so the number of such a name
  // comes last and after a dot.
  const hidden = name.startsWith('.')
  const ending = hidden ? '' : (/(\.tar)?\.[a-z0-9]{1,10}$/i.exec(name)?.[0] ?? '')
  const whole = name.slice(0, name.length - ending.length)
  // One with more digits is rather a year.
  const counted = hidden ? null : / \((\d{1,2})\)$/.exec(whole)
  const stem = counted ? whole.slice(0, counted.index) : whole
  for (let number = counted ? Number(counted[1]) + 1 : 2; ; number++) {
    const free = shortened(stem, hidden ? `.${number}` : ` (${number})${ending}`)
    if (!used.has(nameKey(free))) return free
  }
}

/** The form in which the server compares names. */
export function nameKey(name: string) {
  return name.normalize('NFC').toUpperCase().toLowerCase().normalize('NFC')
}

/** Both together, with as much of the first as a name can have. */
function shortened(stem: string, end: string) {
  const letters = Array.from(new Intl.Segmenter().segment(stem), ({ segment }) => segment)
  const joined = () => letters.join('') + end
  while (letters.length > 1 && !fits(joined())) letters.pop()
  return joined()
}

function fits(name: string) {
  return [...name].length <= NAME_LIMIT && new TextEncoder().encode(name).length <= NAME_BYTES
}
