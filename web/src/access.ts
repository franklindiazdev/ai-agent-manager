import { queryOptions } from '@tanstack/react-query'
import { ApiError, api } from './api.ts'
import type { DocumentKind } from './files.ts'

/** A folder that an agent has besides its working folder. */
export interface Folder {
  path: string
  /** Whether the agent may change it, and not only read it. */
  change: boolean
}

/** What the operator allows an agent to use. Its role file says nothing about it. */
export interface Access {
  /** Whether it may write in General. Reading there needs no permission. */
  general: boolean
  commands: boolean
  internet: 'none' | 'sites' | 'public'
  /** Such as `example.com` or `example.com:22`. */
  sites: string[]
  work_dir: string
  folders: Folder[]
}

/** As the server has it. */
export interface StoredAccess extends Access {
  work_dir_has_files: boolean
  /**
   * Why folders cannot be used now, by their path. Empty without commands, because only
   * they use folders.
   */
  folder_problems: Record<string, string>
}

export interface System {
  /** Why commands do not work on this computer. Null if they do. */
  commands: string | null
  browser: boolean
  /** The programs that are missing to read documents, and how to install them. */
  documents: { kinds: DocumentKind[]; problem: string }[]
}

/** Below `agents`, so that it is fetched again together with them. */
export const accessQuery = (agentId: string) =>
  queryOptions({
    queryKey: ['agents', agentId, 'access'],
    queryFn: () => api<StoredAccess>('GET', `/api/agents/${agentId}/access`),
    // Each answer is an object of its own, also if nothing has changed. By this, the
    // form knows whether the values were fetched again since some moment.
    structuralSharing: false,
  })

/**
 * The size of what an agent has installed. Not below `agents`: the server measures
 * it each time, and a change of an agent says nothing about it.
 */
export const homeQuery = (agentId: string) =>
  queryOptions({
    queryKey: ['home', agentId],
    queryFn: () => api<{ bytes: number }>('GET', `/api/agents/${agentId}/home`),
  })

export const systemQuery = queryOptions({
  queryKey: ['system'],
  queryFn: () => api<System>('GET', '/api/system'),
})

const FIELDS = ['sites', 'work_dir', 'folders'] as const
export type AccessField = (typeof FIELDS)[number]

/** The field that the server refused, if the error is about one. */
export function refusedField(error: Error | null): AccessField | undefined {
  if (!(error instanceof ApiError) || error.code !== 'invalid_access') return undefined
  const { field } = error.data as { field?: string }
  return FIELDS.find((known) => known === field)
}
