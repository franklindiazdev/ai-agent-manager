import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useRef, useState } from 'react'
import { homeQuery } from '../access.ts'
import type { Agent } from '../agents.ts'
import { api } from '../api.ts'
import { fetchAgain } from '../events.ts'
import { useRequest } from '../request.ts'
import { Button, LoadProblem, ONE_AT_A_TIME, Question, sizeOf } from './ui.tsx'

/**
 * How much the agent has installed, and the way to remove it. For an archived agent
 * that has nothing, this is only there to say that it was removed.
 */
export function InstalledPart({ agent }: { agent: Agent }) {
  const client = useQueryClient()
  const { data: home, error, refetch } = useQuery(homeQuery(agent.id))
  /** What the operator has done here last. */
  const [last, setLast] = useState<'asked' | 'cancelled' | 'removed'>()
  const part = useRef<HTMLElement>(null)
  const heading = useRef<HTMLHeadingElement>(null)
  const remove = useRequest(
    `access/${agent.id}/empty`,
    () => api<void>('DELETE', `/api/agents/${agent.id}/home`),
    () => {
      // The question that had the focus is about to go.
      if (part.current?.contains(document.activeElement)) heading.current?.focus()
      setLast('removed')
      const { queryKey } = homeQuery(agent.id)
      client.setQueryData(queryKey, { bytes: 0 })
      fetchAgain(client, queryKey)
    },
  )
  if (agent.state === 'archived' && !error && !home?.bytes && last !== 'removed') return null
  const actions = () => {
    if (last === 'asked' || remove.busy || remove.error) {
      return (
        <Question
          text="Remove all programs that this agent installed, their settings, and the keys and logins that it keeps in its home, such as an SSH key? Its folders stay as they are. This cannot be undone."
          action="Remove"
          autoFocus={last === 'asked'}
          busy={remove.busy}
          error={remove.error}
          onDelete={() => remove.run(undefined)}
          onCancel={() => {
            setLast('cancelled')
            remove.reset()
          }}
        />
      )
    }
    return (
      home !== undefined &&
      home.bytes > 0 && (
        <>
          <p className="text-sm text-muted">
            Removing it also removes the keys and logins that the agent keeps in its home, such as
            an SSH key.
          </p>
          <Button autoFocus={last === 'cancelled'} onClick={() => setLast('asked')}>
            Remove what this agent installed
          </Button>
        </>
      )
    )
  }
  return (
    <section ref={part} className="space-y-3 border-t border-line pt-6" {...ONE_AT_A_TIME}>
      <h2 ref={heading} tabIndex={-1} className="text-lg font-semibold">
        Installed programs
      </h2>
      {error && <LoadProblem error={error} retry={() => void refetch()} />}
      {!home && !error && <p className="text-muted">Measuring what this agent installed…</p>}
      <p role="status">
        {home &&
          (home.bytes > 0
            ? `What this agent installed takes ${sizeOf(home.bytes)}.`
            : 'This agent has not installed anything.')}
      </p>
      {actions()}
    </section>
  )
}
