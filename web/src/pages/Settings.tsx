import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useRef } from 'react'
import { flushSync } from 'react-dom'
import {
  type Agent,
  type AgentEdit,
  type Held,
  putAgent,
  useAgent,
} from '../agents.ts'
import { ApiError, api } from '../api.ts'
import { type AccessEdits, AccessPart, keyOfAccessEdits } from '../components/AccessPart.tsx'
import {
  AgentFields,
  type FormFields,
  MODELS,
  lacksModel,
  nameOf,
  toFields,
  toForm,
} from '../components/AgentFields.tsx'
import { DeletePart } from '../components/DeletePart.tsx'
import { InstalledPart } from '../components/InstalledPart.tsx'
import { RoleConflict } from '../components/RoleConflict.tsx'
import { SshPart, keyOfTypedServer } from '../components/SshPart.tsx'
import { Button, Notice, Problem } from '../components/ui.tsx'
import { getKept, useKept } from '../kept.ts'
import { useRequest } from '../request.ts'
import { sshQuery } from '../ssh.ts'

/** What the operator has changed in the form and not saved yet. */
type Edits = FormFields & Pick<AgentEdit, 'seen_hash'>

export function Settings() {
  const agent = useAgent()
  if (agent.state === 'archived') return <Archived key={agent.id} agent={agent} />
  // Without a form, whose empty fields would look like the agent.
  if (agent.problem) {
    return (
      <div className="column">
        <Archive key={agent.id} agent={agent} />
      </div>
    )
  }
  return <Editor key={agent.id} agent={agent} />
}

function Editor({ agent }: { agent: Agent }) {
  const client = useQueryClient()
  // The edits, with the hash of the version they started from. If the agent is
  // changed elsewhere meanwhile, the server notices this by the hash.
  const editsKey = keyOfEdits(agent)
  const [edits, keepEdits] = useKept<Edits>(editsKey)
  const [held, keepHeld] = useKept<Held>(`settings/${agent.id}/held`)
  const form = edits ?? editsOf(agent)
  const mine = toFields(form, agent)

  const save = useRequest(
    `settings/${agent.id}/save`,
    async (edit: AgentEdit) => {
      try {
        return await api<Agent>('PUT', `/api/agents/${agent.id}`, edit)
      } catch (error) {
        if (error instanceof ApiError && error.code === 'changed_outside') return error.data as Held
        keepUnsaved(getKept(editsKey), agent)
        throw error
      }
    },
    (answer) => {
      if ('current' in answer) {
        keepHeld(answer)
        return
      }
      putAgent(client, answer)
      keepHeld()
      // `edits` are the ones from the click, which are saved now.
      keepUnsaved(typedSince(getKept(editsKey), edits, answer.role_hash), answer)
    },
  )
  const keepUnsaved = (edits: Edits | undefined, saved: Agent) =>
    keepEdits(edits && isSaved(edits, saved) ? undefined : edits)
  const saved = save.output && !('current' in save.output) && !edits

  const formElement = useRef<HTMLFormElement>(null)
  const goBack = () => {
    keepHeld()
    save.reset()
  }
  if (held) {
    return (
      <RoleConflict
        mine={mine}
        myModel={lacksModel(form) ? 'Other…, without a name' : nameOf(MODELS, mine.model)}
        held={held}
        busy={save.busy}
        error={save.error}
        onChoose={(fields) => {
          // The name may have been removed while the form was being saved.
          if (fields === mine && lacksModel(form)) {
            // At once, so that the field is there and can say what is missing.
            flushSync(goBack)
            formElement.current?.reportValidity()
            return
          }
          const { description, model, effort, body } = fields
          save.run({ description, model, effort, body, seen_hash: held.hash })
        }}
        onBack={goBack}
      />
    )
  }
  return (
    <div className="column space-y-12">
      <form
        ref={formElement}
        className="space-y-6"
        onSubmit={(event) => {
          event.preventDefault()
          save.run({ ...mine, seen_hash: form.seen_hash })
        }}
      >
        {agent.changed_outside && (
          <Notice>
            The file of this agent was changed outside the app. The agent already answers with the
            version in the file. Below is the version that the app saved last. Save it to compare
            the two versions and choose one.
          </Notice>
        )}
        <AgentFields
          value={form}
          onChange={(change) => {
            const next = { ...form, ...change }
            // What is being saved is about to replace the version of `agent`.
            if (save.busy) keepEdits(next)
            else keepUnsaved(next, agent)
          }}
          saved={agent}
        />
        <Problem error={save.error} />
        <div className="flex flex-wrap items-center gap-3">
          <Button
            type="submit"
            look="primary"
            off={save.busy || (!edits && !agent.changed_outside)}
          >
            Save changes
          </Button>
          {edits && (
            <Button
              look="plain"
              off={save.busy}
              onClick={() => {
                keepEdits()
                save.reset()
              }}
            >
              Discard changes
            </Button>
          )}
          <p role="status" className="text-muted">
            {saved && 'Saved.'}
          </p>
        </div>
      </form>
      <AccessPart agent={agent} />
      <SshPart agent={agent} />
      <InstalledPart agent={agent} />
      <div className="border-t border-line pt-6">
        <Archive agent={agent} />
      </div>
    </div>
  )
}

function Archive({ agent }: { agent: Agent }) {
  return (
    <section className="space-y-3">
      <h2 className="text-lg font-semibold">Archive this agent</h2>
      <p>
        The agent stops here. Its file stays in ~/.claude/agents. After that, you can also delete
        it.
      </p>
      <StateButton agent={agent} action="archive">
        Archive agent
      </StateButton>
    </section>
  )
}

function editsOf(agent: Agent): Edits {
  const { description, model, effort, body, role_hash } = agent
  return { ...toForm({ description, model, effort, body }), seen_hash: role_hash }
}

function keyOfEdits(agent: Agent) {
  return `typed/settings/${agent.id}`
}

/** Whether there is nothing to save, such as after an edit that was taken back. */
function isSaved(edits: Edits, agent: Agent) {
  const saved = editsOf(agent)
  return (
    edits.description === saved.description &&
    edits.model === saved.model &&
    // Otherwise the field for the name would close as soon as it has the saved one.
    edits.otherModel === saved.otherModel &&
    edits.effort === saved.effort &&
    edits.body === saved.body
  )
}

/** The edits that came after those in `sent`, now based on the saved version. */
function typedSince(
  now: Edits | undefined,
  sent: Edits | undefined,
  seen_hash: string,
): Edits | undefined {
  return now && now !== sent ? { ...now, seen_hash } : undefined
}

function Archived({ agent }: { agent: Agent }) {
  const [edits] = useKept<Edits>(keyOfEdits(agent))
  const [accessEdits] = useKept<AccessEdits>(keyOfAccessEdits(agent))
  const [server = ''] = useKept<string>(keyOfTypedServer(agent))
  const { data: ssh } = useQuery(sshQuery(agent.id))
  // Without a key, there is no field for the server after a restore either.
  const unsaved = edits || accessEdits || (server.trim() && ssh?.public_key)
  return (
    <div className="column space-y-6">
      <Notice>
        <p>This agent is archived. Restore it to use or edit it.</p>
        {unsaved && <p>Your unsaved changes are kept until then.</p>}
      </Notice>
      <StateButton agent={agent} action="restore">
        Restore agent
      </StateButton>
      {!agent.problem && (
        <>
          <AgentFields value={toForm(agent)} onChange={() => {}} readOnly />
          <AccessPart agent={agent} />
        </>
      )}
      {/* Also without a readable file: the key can still be deleted. */}
      <SshPart agent={agent} />
      {/* Also without a readable file: it still takes the space. */}
      <InstalledPart agent={agent} />
      <DeletePart agent={agent} />
    </div>
  )
}

function StateButton({
  agent,
  action,
  children,
}: {
  agent: Agent
  action: 'archive' | 'restore'
  children: string
}) {
  const client = useQueryClient()
  const change = useRequest(
    `settings/${agent.id}/${action}`,
    () => api<Agent>('POST', `/api/agents/${agent.id}/${action}`),
    (changed) => putAgent(client, changed),
  )
  return (
    <>
      <Problem error={change.error} />
      <Button off={change.busy} onClick={() => change.run(undefined)}>
        {children}
      </Button>
    </>
  )
}
