import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useId, useRef, useState } from 'react'
import { accessQuery } from '../access.ts'
import type { Agent } from '../agents.ts'
import { api } from '../api.ts'
import { fetchAgain } from '../events.ts'
import { dropSent, keep, useKept } from '../kept.ts'
import { useRequest } from '../request.ts'
import { type Ssh, sshQuery } from '../ssh.ts'
import { visible } from '../steps.ts'
import {
  Button,
  FIELD_LOOK,
  Field,
  LoadProblem,
  ONE_AT_A_TIME,
  Problem,
  Question,
  useRow,
} from './ui.tsx'

const LOOKING = 'Looking up the server…'

/**
 * The key with which the agent logs in over SSH, and where it may use it. An archived
 * agent can only lose them, and without a key this is not there for it.
 */
export function SshPart({ agent }: { agent: Agent }) {
  const archived = agent.state === 'archived'
  const { data: ssh, error, refetch } = useQuery(sshQuery(agent.id))
  const { data: access } = useQuery({ ...accessQuery(agent.id), enabled: !archived })
  /** What the operator has done here last. */
  const [last, setLast] = useState<'made' | 'asked' | 'cancelled' | 'deleted'>()
  const part = useRef<HTMLElement>(null)
  const heading = useRef<HTMLHeadingElement>(null)
  const remove = useSshRequest(
    agent,
    'delete',
    () => api<Ssh>('DELETE', `/api/agents/${agent.id}/ssh/key`),
    () => {
      // Its field goes with the key, and the browser would ask before each reload.
      keep(keyOfTypedServer(agent))
      // The question that had the focus is about to go.
      if (part.current?.contains(document.activeElement)) heading.current?.focus()
      setLast('deleted')
    },
  )
  /** Whether the operator has not gone on to something else on the page. */
  const isHere = () => {
    const { activeElement } = document
    return activeElement === document.body || !!part.current?.contains(activeElement)
  }
  if (archived && !error && !ssh?.public_key && last !== 'deleted') return null

  const deletion = () => {
    if (last === 'asked' || remove.busy || remove.error) {
      return (
        <Question
          text="Delete the key? The agent can no longer log in with it, and the list of servers goes too. This cannot be undone."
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
      <Button autoFocus={last === 'cancelled'} onClick={() => setLast('asked')}>
        Delete the key
      </Button>
    )
  }
  return (
    <section ref={part} className="space-y-3 border-t border-line pt-6" {...ONE_AT_A_TIME}>
      <h2 ref={heading} tabIndex={-1} className="text-lg font-semibold">
        SSH key
      </h2>
      {error && <LoadProblem error={error} retry={() => void refetch()} />}
      {!ssh && !error && <p className="text-muted">Loading the SSH key…</p>}
      {ssh && !archived && (
        <>
          <p>
            This agent can log in to servers that you list, with a key in the TPM of this
            computer. It can use the key but never read it.
          </p>
          {ssh.public_key && access?.commands === false && (
            <p className="font-medium">Commands are off, so this agent cannot use its key now.</p>
          )}
        </>
      )}
      {ssh &&
        (ssh.public_key ? (
          <>
            <PublicKey
              agent={agent}
              line={ssh.public_key}
              takesFocus={() => last === 'made' && isHere()}
            />
            <Servers agent={agent} servers={ssh.servers} />
            {deletion()}
          </>
        ) : archived ? (
          <p role="status">The key was deleted.</p>
        ) : (
          <MakeKey agent={agent} onMake={() => setLast('made')} />
        ))}
    </section>
  )
}

/** A change of what the agent has for SSH. The server answers with all of it. */
function useSshRequest<In>(
  agent: Agent,
  name: string,
  send: (input: In) => Promise<Ssh>,
  done?: (input: In) => void,
) {
  const client = useQueryClient()
  return useRequest(`ssh/${agent.id}/${name}`, send, (answer, input) => {
    done?.(input)
    const { queryKey } = sshQuery(agent.id)
    client.setQueryData(queryKey, answer)
    fetchAgain(client, queryKey)
  })
}

function MakeKey({ agent, onMake }: { agent: Agent; onMake: () => void }) {
  const make = useSshRequest(agent, 'make', () =>
    api<Ssh>('POST', `/api/agents/${agent.id}/ssh/key`),
  )
  return (
    <>
      <Problem error={make.error} />
      <Button
        off={make.busy}
        onClick={() => {
          onMake()
          make.run(undefined)
        }}
      >
        Make a key
      </Button>
    </>
  )
}

/** The line that a server needs. */
function PublicKey({
  agent,
  line,
  takesFocus,
}: {
  agent: Agent
  line: string
  /** After the key was made here, when the button that had the focus is gone. */
  takesFocus: () => boolean
}) {
  const hintId = useId()
  const field = useRef<HTMLTextAreaElement>(null)
  // Not before the button is gone: only then it shows where the focus is.
  useEffect(() => {
    if (takesFocus()) field.current?.focus()
  }, [])
  const archived = agent.state === 'archived'
  const [copied, setCopied] = useState<boolean>()
  // Missing on a page without HTTPS that is not on this computer.
  const { clipboard } = navigator
  return (
    <div className="space-y-2">
      <textarea
        aria-label="Public key"
        aria-describedby={archived ? undefined : hintId}
        readOnly
        ref={field}
        rows={2}
        className={`${FIELD_LOOK} field-sizing-content font-mono text-sm break-all`}
        value={line}
      />
      {!archived && (
        <>
          <p id={hintId} className="text-sm text-muted">
            Put this line in ~/.ssh/authorized_keys on each server.
          </p>
          <div className="flex flex-wrap items-center gap-3">
            {clipboard && (
              <Button
                onClick={() =>
                  void clipboard.writeText(line).then(
                    () => setCopied(true),
                    () => setCopied(false),
                  )
                }
              >
                Copy
              </Button>
            )}
            <p role="status" className="text-sm">
              {copied === true && 'Copied.'}
              {copied === false && 'Could not copy. Select the line and copy it yourself.'}
            </p>
          </div>
        </>
      )}
    </div>
  )
}

function Servers({ agent, servers }: { agent: Agent; servers: Ssh['servers'] }) {
  const archived = agent.state === 'archived'
  return (
    <div className="space-y-3">
      {servers.length > 0 && (
        <>
          <h3 className="font-medium">Servers</h3>
          {!archived && (
            <p className="text-sm text-muted">
              Compare this with what your provider or the server itself says.
            </p>
          )}
          <ul aria-label="Servers" className="divide-y divide-line border-y border-line">
            {servers.map((server) => (
              <Row key={server.id} agent={agent} server={server} />
            ))}
          </ul>
        </>
      )}
      {!archived && <NewServer agent={agent} />}
    </div>
  )
}

function Row({ agent, server }: { agent: Agent; server: Ssh['servers'][number] }) {
  const { id, host_keys, not_reached } = server
  const login = visible(server.login)
  const path = `/api/agents/${agent.id}/ssh/servers/${id}`
  const lookUp = useSshRequest(agent, `servers/${id}/look-up`, () =>
    api<Ssh>('POST', `${path}/look-up`),
  )
  const remove = useSshRequest(agent, `servers/${id}/remove`, () => api<Ssh>('DELETE', path))
  const row = useRow()
  return (
    <li ref={row} tabIndex={-1} className="space-y-1 py-3">
      <p className="font-medium wrap-anywhere">{login}</p>
      {host_keys.map(({ kind, fingerprint }) => (
        <p key={fingerprint} className="font-mono text-sm wrap-anywhere text-muted">
          {visible(kind)} {visible(fingerprint)}
        </p>
      ))}
      {not_reached && <p className="text-sm wrap-anywhere text-problem">{visible(not_reached)}</p>}
      <p role="status" className="text-sm">
        {lookUp.busy ? LOOKING : lookUp.output && 'Looked up.'}
      </p>
      <Problem error={lookUp.error ?? remove.error} />
      <div className="flex flex-wrap gap-x-5">
        {agent.state !== 'archived' && (
          <Button
            look="quiet"
            aria-label={`Look up ${login} again`}
            off={lookUp.busy || remove.busy}
            onClick={() => {
              remove.reset()
              lookUp.run(undefined)
            }}
          >
            Look up again
          </Button>
        )}
        <Button
          look="quiet"
          aria-label={`Remove ${login}`}
          off={remove.busy}
          onClick={() => {
            lookUp.reset()
            remove.run(undefined)
          }}
        >
          Remove
        </Button>
      </div>
    </li>
  )
}

/** What the operator has typed for a new server and not sent yet. */
export function keyOfTypedServer(agent: Agent) {
  return `typed/ssh/${agent.id}`
}

function NewServer({ agent }: { agent: Agent }) {
  const textKey = keyOfTypedServer(agent)
  const [text = '', keepText] = useKept<string>(textKey)
  const add = useSshRequest(
    agent,
    'add',
    (server: string) => api<Ssh>('POST', `/api/agents/${agent.id}/ssh/servers`, { server }),
    (sent) => dropSent(textKey, sent),
  )
  return (
    <form
      className="space-y-3"
      onSubmit={(event) => {
        event.preventDefault()
        if (text.trim()) add.run(text)
      }}
    >
      <Field label="Server" hint="Such as deploy@example.com or deploy@example.com:2222">
        {(field) => (
          <input
            {...field}
            type="text"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            className={FIELD_LOOK}
            value={text}
            onChange={(event) => keepText(event.target.value)}
          />
        )}
      </Field>
      <p role="status" className="text-sm">
        {add.busy && LOOKING}
      </p>
      <Problem error={add.error} />
      <Button type="submit" off={add.busy || !text.trim()}>
        Add
      </Button>
    </form>
  )
}
