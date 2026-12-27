import { useQuery, useQueryClient } from '@tanstack/react-query'
import { type CSSProperties, useEffect, useEffectEvent, useRef, useState } from 'react'
import { NavLink, Outlet, useLocation, useNavigate } from 'react-router'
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
 * page on the right. On a narrow screen, the agents are the page at `/`.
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
    <div
      className="relative"
      style={{ '--notice': notice ? '2.75rem' : '0rem' } as CSSProperties}
    >
      {/* Always there, because a screen reader only tells what changes. */}
      <p
        role="status"
        className="sticky top-0 z-20 flex h-(--notice) items-center overflow-hidden bg-accent-soft px-4 text-sm font-medium not-empty:border-b not-empty:border-accent md:px-10"
      >
        {notice}
      </p>
      <AppSettingsLink atHome={atHome} />
      <div className="lg:flex">
        {/* Next to the page only on a wide screen. Otherwise it is the page at `/`. */}
        <aside
          className={`${atHome ? 'flex' : 'hidden'} min-h-[calc(100dvh-var(--notice))] flex-col justify-between gap-8 p-4 lg:sticky lg:top-(--notice) lg:flex lg:h-[calc(100dvh-var(--notice))] lg:w-72 lg:shrink-0 lg:overflow-y-auto lg:border-r lg:border-line 2xl:w-80`}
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
          className={`${atHome ? 'hidden lg:block' : ''} min-w-0 flex-1 px-4 pt-2 pb-12 md:px-10 md:pt-8`}
        >
          <Outlet />
        </main>
      </div>
    </div>
  )
}

/**
 * At the upper right of every page, in the row of what is first there: the button for a new
 * agent, the way back to the agents, or the heading.
 */
function AppSettingsLink({ atHome }: { atHome: boolean }) {
  const place = atHome
    ? 'top-[calc(var(--notice)+1rem)] right-4 lg:top-[calc(var(--notice)+1.625rem)] lg:right-7'
    : 'top-[calc(var(--notice)+0.5rem)] right-2 md:top-[calc(var(--notice)+2rem)] md:right-7 lg:top-[calc(var(--notice)+1.625rem)]'
  return (
    <NavLink
      to="/settings"
      aria-label="App settings"
      title="App settings"
      className={`absolute z-10 grid size-11 place-items-center rounded-md text-muted hover:bg-accent-soft hover:text-ink aria-[current=page]:text-accent ${place}`}
    >
      <svg
        aria-hidden
        viewBox="0 0 24 24"
        className="size-6"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinejoin="round"
      >
        <path d="M10.38 4.98L10.66 2.49L13.34 2.49L13.62 4.98A7.2 7.2 0 0 1 15.82 5.89L17.78 4.33L19.67 6.22L18.11 8.18A7.2 7.2 0 0 1 19.02 10.38L21.51 10.66L21.51 13.34L19.02 13.62A7.2 7.2 0 0 1 18.11 15.82L19.67 17.78L17.78 19.67L15.82 18.11A7.2 7.2 0 0 1 13.62 19.02L13.34 21.51L10.66 21.51L10.38 19.02A7.2 7.2 0 0 1 8.18 18.11L6.22 19.67L4.33 17.78L5.89 15.82A7.2 7.2 0 0 1 4.98 13.62L2.49 13.34L2.49 10.66L4.98 10.38A7.2 7.2 0 0 1 5.89 8.18L4.33 6.22L6.22 4.33L8.18 5.89A7.2 7.2 0 0 1 10.38 4.98Z" />
        <circle cx="12" cy="12" r="2.8" />
      </svg>
    </NavLink>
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
    <p ref={said} tabIndex={-1} className="font-medium wrap-anywhere max-lg:pr-13">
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

/** The right side at `/`, which a narrow screen does not show. */
export function Home() {
  return (
    <>
      <title>Agents - AI agent manager</title>
      <p className="column text-muted lg:pr-10">
        Choose an agent from the list, or create a new one.
      </p>
    </>
  )
}
