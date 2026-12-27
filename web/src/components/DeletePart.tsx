import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useId, useState } from 'react'
import { useNavigate } from 'react-router'
import { type Agent, agentsQuery } from '../agents.ts'
import { api, hasCode } from '../api.ts'
import { fetchAgain } from '../events.ts'
import { keep } from '../kept.ts'
import { useRequest } from '../request.ts'
import { sshQuery } from '../ssh.ts'
import { Button, ONE_AT_A_TIME, Question } from './ui.tsx'

/** The name of an agent, from its deletion until the start page has said so. */
export const DELETED = 'deleted'

/** The way to delete an archived agent for good. Afterwards, the start page says so. */
export function DeletePart({ agent }: { agent: Agent }) {
  const { id, name } = agent
  const client = useQueryClient()
  const navigate = useNavigate()
  const { data: ssh } = useQuery(sshQuery(id))
  const hintId = useId()
  /** What the operator has done here last. */
  const [last, setLast] = useState<'asked' | 'cancelled'>()
  const remove = useRequest(
    `delete/${id}`,
    async (withFile: boolean) => {
      try {
        await api<void>('DELETE', `/api/agents/${id}?file=${withFile}`)
      } catch (error) {
        // Then somebody else has deleted it.
        if (!hasCode(error, 'not_found')) throw error
      }
    },
    () => {
      // Not only if this is still here: the list can be without the agent before the answer
      // comes, and then its page only says that there is no such agent.
      if (window.location.pathname.startsWith(`/agents/${id}/`)) {
        keep(DELETED, name)
        navigate('/', { replace: true })
      }
      const { queryKey } = agentsQuery
      client.setQueryData(queryKey, (agents) => agents?.filter((one) => one.id !== id))
      fetchAgain(client, queryKey)
    },
  )
  const [withFile, setWithFile] = useState(remove.input ?? false)
  const asks = last === 'asked' || remove.busy || remove.error
  return (
    <section className="space-y-3 border-t border-line pt-6" {...ONE_AT_A_TIME}>
      <h2 className="text-lg font-semibold">Delete this agent</h2>
      {asks ? (
        <Question
          text={`Delete ${name}? Its notes, files, conversations, SSH key and installed programs go too. What it added to General stays. This cannot be undone.`}
          autoFocus={last === 'asked'}
          busy={remove.busy}
          error={remove.error}
          onDelete={() => remove.run(withFile)}
          onCancel={() => {
            setLast('cancelled')
            remove.reset()
          }}
        >
          {ssh?.public_key && <p>It has an SSH key. Also delete its public line on your servers.</p>}
          <div>
            <label className="flex min-h-11 items-center gap-2 wrap-anywhere">
              <input
                type="checkbox"
                aria-describedby={hintId}
                className="size-4 shrink-0 accent-accent"
                disabled={remove.busy}
                checked={withFile}
                onChange={(event) => setWithFile(event.target.checked)}
              />
              Also delete ~/.claude/agents/{name}.md
            </label>
            <div id={hintId} className="text-sm text-muted">
              {agent.changed_outside && <p>This file was changed outside the app.</p>}
              <p>
                If it stays, you can import the agent again, but not create a new one with this
                name.
              </p>
            </div>
          </div>
        </Question>
      ) : (
        <>
          <p>Everything that the app keeps about it goes. Its folders stay as they are.</p>
          <Button autoFocus={last === 'cancelled'} onClick={() => setLast('asked')}>
            Delete agent
          </Button>
        </>
      )}
    </section>
  )
}
