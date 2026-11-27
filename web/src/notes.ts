import { type QueryClient, infiniteQueryOptions } from '@tanstack/react-query'
import { api, hasCode } from './api.ts'
import { fetchAgain } from './events.ts'
import { type Section, sectionKey, sectionPath } from './section.ts'

export interface Note {
  id: string
  author: 'agent' | 'operator'
  /** The agent that wrote it, also if it is archived now. Null for the operator. */
  author_id: string | null
  author_name: string | null
  body: string
  /** Outdated: it was true, but something has changed. Wrong: it never was. */
  mark: 'outdated' | 'wrong' | null
  marked_by: 'agent' | 'operator' | null
  /** Missing also for marks from before the app kept the time. */
  marked_at: string | null
  created_at: string
}

interface Listed extends Note {
  /** By this page, after the list was fetched. */
  deleted?: true
}

/** The most characters that the server accepts in a note. */
export const NOTE_LIMIT = 4000
const PAGE = 50

/** The most characters that say which note something is about. */
const BEGINNING = 80

/** The beginning of a note that is long, on one line, or nothing for a short one. */
export function beginningOf(body: string) {
  const letters = [...body.replace(/\s+/g, ' ').trim()]
  if (letters.length <= BEGINNING) return undefined
  // Whole words, if there are any.
  const space = letters.lastIndexOf(' ', BEGINNING)
  return `${letters.slice(0, space > 0 ? space : BEGINNING).join('')}…`
}

/** Newest first. */
export const notesQuery = (section: Section) =>
  infiniteQueryOptions({
    queryKey: ['notes', sectionKey(section)],
    queryFn: ({ pageParam }) => olderThan(section, pageParam),
    initialPageParam: [] as string[],
    getNextPageParam: (page) =>
      page.length > PAGE ? shown(page).map(({ id }) => id).reverse() : undefined,
    select: ({ pages }) => pages.flatMap(shown).filter((note) => !note.deleted),
  })

/** What the list has of a page. The rest only says that the server has more. */
function shown(page: Listed[]) {
  return page.slice(0, PAGE)
}

/**
 * The notes after those with the ids in `before`, the oldest of which comes
 * first. If it was deleted meanwhile, the one before it is at the same place.
 */
async function olderThan(section: Section, before: string[]) {
  const path = `${sectionPath(section)}/notes?limit=${PAGE + 1}`
  for (const id of before) {
    try {
      return await api<Listed[]>('GET', `${path}&before=${id}`)
    } catch (error) {
      if (!hasCode(error, 'not_found')) throw error
    }
  }
  return api<Listed[]>('GET', path)
}

/** Shows a change of a note that the server has made, and fetches the notes again. */
export function putNote(
  client: QueryClient,
  section: Section,
  id: string,
  change: Partial<Listed>,
) {
  const { queryKey } = notesQuery(section)
  client.setQueryData(queryKey, (data) => {
    if (!data) return data
    const changed = (note: Listed) => (note.id === id ? { ...note, ...change } : note)
    return { ...data, pages: data.pages.map((page) => page.map(changed)) }
  })
  fetchAgain(client, queryKey)
}
