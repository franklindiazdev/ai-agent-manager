import { useQuery } from '@tanstack/react-query'
import { useLayoutEffect } from 'react'
import { Outlet, useLocation, useMatch, useParams } from 'react-router'
import { agentsQuery } from '../agents.ts'
import { BackToAgents, LoadProblem, Notice, Tabs } from '../components/ui.tsx'
import { ChatLinks } from './Chat.tsx'

/** One agent: its name and tabs. The tab inside gets the agent with `useAgent`. */
export function Agent() {
  const { id } = useParams()
  const { pathname } = useLocation()
  const inChat = useMatch('/agents/:id/chat/*') !== null
  const { data: agents, error, isPending, refetch } = useQuery(agentsQuery)
  const agent = agents?.find((agent) => agent.id === id)
  // Each tab begins at its top. A chat then goes to its end by itself, and must
  // not take this step for one of the operator. So it comes before.
  useLayoutEffect(() => window.scrollTo({ top: 0 }), [pathname])
  if (!agent) {
    return (
      <div className="column">
        <title>AI agent manager</title>
        <BackToAgents />
        {isPending && <p className="text-muted">Loading the agent…</p>}
        {error && (
          // A wide screen shows the same next to this, with the list.
          <div className="lg:hidden">
            <LoadProblem error={error} retry={() => void refetch()} />
          </div>
        )}
        {agents && !error && <p>There is no such agent.</p>}
      </div>
    )
  }
  return (
    <>
      <title>{`${agent.name} - AI agent manager`}</title>
      <div className="column">
        <BackToAgents />
        <h1 className="mb-2 text-2xl font-semibold wrap-anywhere lg:pr-10">{agent.name}</h1>
      </div>
      {/* In reach at the end of a long conversation too. */}
      <div className="sticky top-(--notice) z-10 bg-page">
        <div className="column flex flex-wrap">
          <div className="flex-1">
            <Tabs
              label={agent.name}
              tabs={[
                { to: `/agents/${agent.id}/chat`, text: 'Chat' },
                { to: `/agents/${agent.id}/notes`, text: 'Notes' },
                { to: `/agents/${agent.id}/files`, text: 'Files' },
                { to: `/agents/${agent.id}/settings`, text: 'Settings' },
              ]}
            />
          </div>
          {inChat && <ChatLinks agent={agent} />}
        </div>
      </div>
      <div className="space-y-6 pt-6">
        {agent.problem && (
          <div className="column">
            <Notice>
              <p className="wrap-anywhere">This agent cannot be read. {agent.problem}</p>
              {/* An earlier version of the app may have left it without a file. */}
              <p className="mt-2">
                Its conversations, notes and files are still here. To use it again, put a correct
                file at ~/.claude/agents/{agent.name}.md. Or archive it in the settings and create
                another agent.
              </p>
            </Notice>
          </div>
        )}
        <Outlet context={agent} />
      </div>
    </>
  )
}
