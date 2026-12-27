import { useQuery } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { Link, NavLink } from 'react-router'
import { type Agent, agentsQuery } from '../agents.ts'
import { LoadProblem, buttonLook } from './ui.tsx'

/** Every agent, with the archived ones in a closed group, and what they share. */
export function AgentList() {
  const { data: agents, error, refetch } = useQuery(agentsQuery)
  const active = agents?.filter((agent) => agent.state === 'active') ?? []
  const archived = agents?.filter((agent) => agent.state === 'archived') ?? []
  return (
    <div className="space-y-4">
      <nav aria-label="Agents" className="space-y-4">
        {/* On a narrow screen, the link to the settings of the app is at its right end. */}
        <div className="flex items-center justify-between gap-4 max-lg:pr-13">
          <h2 className="text-lg font-semibold">Agents</h2>
          <Link to="/new" className={buttonLook('secondary')}>
            New agent
          </Link>
        </div>
        {error && <LoadProblem error={error} retry={() => void refetch()} />}
        {!agents && !error && <p className="text-muted">Loading agents…</p>}
        {agents && active.length === 0 && <p className="text-muted">There are no agents yet.</p>}
        <Links agents={active} />
        {archived.length > 0 && (
          <details>
            <summary className="py-2.5 text-muted hover:text-ink">
              Archived ({archived.length})
            </summary>
            <Links agents={archived} />
          </details>
        )}
      </nav>
      <nav aria-label="For all agents" className="-mx-3 border-t border-line pt-4">
        <Entry to="/general" name="General">
          <span className="block text-sm text-muted">Notes and files for all agents</span>
        </Entry>
      </nav>
    </div>
  )
}

function Links({ agents }: { agents: Agent[] }) {
  return (
    <ul className="-mx-3 space-y-1">
      {agents.map((agent) => (
        <li key={agent.id}>
          <Entry to={`/agents/${agent.id}`} name={agent.name}>
            {agent.problem ? (
              <span className="text-sm text-problem">Cannot be read</span>
            ) : (
              <span className="line-clamp-2 text-sm wrap-anywhere text-muted">
                {agent.description}
              </span>
            )}
          </Entry>
        </li>
      ))}
    </ul>
  )
}

function Entry({ to, name, children }: { to: string; name: string; children: ReactNode }) {
  return (
    <NavLink
      to={to}
      className="block min-h-11 rounded-md px-3 py-2 hover:bg-accent-soft aria-[current=page]:bg-accent-soft"
    >
      <span className="block font-medium wrap-anywhere">{name}</span> {children}
    </NavLink>
  )
}
