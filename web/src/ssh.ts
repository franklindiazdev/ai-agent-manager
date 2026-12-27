/** The key with which an agent logs in over SSH, and the servers where it may use it. */
import { queryOptions } from '@tanstack/react-query'
import { api } from './api.ts'

export interface Ssh {
  /** The line for `authorized_keys`. Null without a key. */
  public_key: string | null
  servers: {
    id: string
    login: string
    host_keys: { kind: string; fingerprint: string }[]
    /** Why commands do not get there with the present setting of Internet. */
    not_reached: string | null
  }[]
}

/** Below `agents`, because the Internet setting of an agent changes what is reached. */
export const sshQuery = (agentId: string) =>
  queryOptions({
    queryKey: ['agents', agentId, 'ssh'],
    queryFn: () => api<Ssh>('GET', `/api/agents/${agentId}/ssh`),
  })
