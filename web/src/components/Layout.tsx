import { useQuery, useQueryClient } from '@tanstack/react-query'
import { type CSSProperties, useEffect, useEffectEvent, useRef, useState } from 'react'
import { Outlet, useLocation, useNavigate } from 'react-router'
import { systemQuery } from '../access.ts'
import { type Agent, agentsQuery } from '../agents.ts'
import { api, onLoggedOut } from '../api.ts'
import { fetchAgain, useEvents, useLost, useOutdated } from '../events.ts'
import { forgetAgent, forgetKept, getKept, keep } from '../kept.ts'
import { useRequest } from '../request.ts'
import { resumeUploads } from '../uploads.ts'
import { AgentList } from './AgentList.tsx'
import { DELETED } from './DeletePart.tsx'
import { Button, Problem } from './ui.tsx'

/**
 * The frame of every page behind the login: the agents on the left, and the
 * page on the right. On a phone, the agents are the page at `/`.
 */
export function Layout() {
  const navigate = useNavigate()
  const { pathname } = useLocation()
  const client = useQueryClient()
  const atHome = pathname === '/'
  const notice = useNotice()
  useForgetDeleted()

  useEvents((event) => {
    if (event.type === 'agent.changed') fetchAgain(client, agentsQuery.queryKey)
    if (event.type === 'system.changed') fetchAgain(client, systemQuery.queryKey)
  })

  const leave = () => {
    navigate('/login')
    client.clear()
    forgetKept()
  }
  const logOut = useRequest('logout', () => api<void>('POST', '/api/logout'), leave)

  const onLoginGone = useEffectEvent(() => {
    // Another request can notice a logout before its own answer arrives.
    if (logOut.busy) leave()
    else navigate('/login', { replace: true, state: { from: pathname } })
  })
  useEffect(() => onLoggedOut(() => onLoginGone()), [])
  // This frame is there again after each login.
  useEffect(() => resumeUploads(client), [])

  return (
    // What stays in view leaves this height free at the top. It is enough for two
    // lines.
    <div style={{ '--notice': notice ? '2.75rem' : '0rem' } as CSSProperties}>
      {/* Always there, because a screen reader only tells what changes. */}
      <p
        role="status"
        className="sticky top-0 z-20 flex h-(--notice) items-center overflow-hidden bg-accent-soft px-4 text-sm font-medium not-empty:border-b not-empty:border-accent md:px-10"
      >
        {notice}
      </p>
      <div className="md:flex">
        <aside
          className={`${atHome ? 'flex' : 'hidden'} min-h-[calc(100dvh-var(--notice))] flex-col justify-between gap-8 p-4 md:sticky md:top-(--notice) md:flex md:h-[calc(100dvh-var(--notice))] md:w-72 md:shrink-0 md:overflow-y-auto md:border-r md:border-line`}
        >
          <div className="space-y-4">
            {atHome && <Deleted />}
            <AgentList />
          </div>
          <div className="space-y-2">
            <Problem error={logOut.error} />
            <Button look="plain" off={logOut.busy} onClick={() => logOut.run(undefined)}>
              Log out
            </Button>
          </div>
        </aside>
        <main
          className={`${atHome ? 'hidden md:block' : ''} min-w-0 flex-1 px-4 pt-2 pb-12 md:px-10 md:pt-8`}
        >
          <Outlet />
        </main>
      </div>
    </div>
  )
}

/** Drops what was typed for agents that are deleted, here or in another tab. */
function useForgetDeleted() {
  const { data: agents } = useQuery(agentsQuery)
  const before = useRef<Agent[]>([])
  useEffect(() => {
    if (!agents) return
    for (const { id } of before.current) {
      if (!agents.some((agent) => agent.id === id)) forgetAgent(id)
    }
    before.current = agents
  }, [agents])
}

/** After an agent was deleted. The button that had the focus was on its page. */
function Deleted() {
  const [name] = useState(() => getKept<string>(DELETED))
  const said = useRef<HTMLParagraphElement>(null)
  useEffect(() => {
    said.current?.focus()
    // Only once, and not again after a way back.
    keep(DELETED)
  }, [])
  if (!name) return null
  return (
    <p ref={said} tabIndex={-1} className="font-medium wrap-anywhere">
      {name} was deleted.
    </p>
  )
}

/** What the operator should know on every page. */
function useNotice() {
  const lost = useLost()
  const outdated = useOutdated()
  if (lost) return 'No connection to AI Agent Manager. Trying again…'
  return outdated ? 'AI Agent Manager was updated. Reload this page.' : ''
}

/** The right side at `/`, which a phone does not show. */
export function Home() {
  return (
    <>
      <title>Agents - AI agent manager</title>
      <p className="text-muted">Choose an agent from the list, or create a new one.</p>
    </>
  )
}
