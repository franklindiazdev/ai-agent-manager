import { type QueryClient, queryOptions } from '@tanstack/react-query'
import { useOutletContext } from 'react-router'
import { api } from './api.ts'

/** What the operator writes about an agent. */
export interface RoleFields {
  description: string
  /** Without a model, Claude Code chooses. */
  model: string | null
  /** Without an effort, the model has its own default. */
  effort: string | null
  body: string
}

export interface Agent extends RoleFields {
  id: string
  name: string
  state: 'active' | 'archived'
  role_hash: string
  changed_outside: boolean
  /** Why the server cannot read this agent. Then the fields above are empty. */
  problem: string | null
}

/** A change of an agent, with the hash of the file that it is based on. */
export interface AgentEdit extends RoleFields {
  seen_hash: string
}

/** The answer `changed_outside`: the file as it is now. */
export interface Held {
  current: string
  hash: string
  /** Null if the file cannot be read as this agent. Then there is a reason. */
  role: RoleFields | null
  reason: string | null
}

export interface Importable {
  file: string
  name: string | null
  description: string | null
  reason: string | null
}

export const agentsQuery = queryOptions({
  queryKey: ['agents'],
  queryFn: () => api<Agent[]>('GET', '/api/agents'),
})

/** Below `agents`, so that it is fetched again together with them. */
export const importableQuery = queryOptions({
  queryKey: ['agents', 'importable'],
  queryFn: () => api<Importable[]>('GET', '/api/agents/importable'),
})

/** Shows an agent that the server has just sent, without waiting for the list. */
export function putAgent(client: QueryClient, agent: Agent) {
  client.setQueryData(agentsQuery.queryKey, (agents = []) =>
    [...agents.filter((other) => other.id !== agent.id), agent].sort((a, b) =>
      a.name < b.name ? -1 : 1,
    ),
  )
}

/** The agent of the page, for the tabs inside `pages/Agent.tsx`. */
export function useAgent(): Agent {
  return useOutletContext<Agent>()
}
