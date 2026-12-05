import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useId, useLayoutEffect } from 'react'
import {
  type AccessField,
  type StoredAccess,
  accessQuery,
  refusedField,
  systemQuery,
} from '../access.ts'
import type { Agent } from '../agents.ts'
import { ApiError, api } from '../api.ts'
import { fetchAgain } from '../events.ts'
import { getKept, useKept } from '../kept.ts'
import { useRequest } from '../request.ts'
import { AccessFields, type AccessForm, toAccess, toAccessForm } from './AccessFields.tsx'
import { Button, LoadProblem, Notice, Problem } from './ui.tsx'

const HEADING = 'access-heading'
const NOT_ALL = 'Not all folders can be used. The reason is next to the folder.'

/** What the agent may use. Not part of its file, so it is saved on its own. */
export function AccessPart({ agent }: { agent: Agent }) {
  const { data: stored, error, refetch } = useQuery(accessQuery(agent.id))
  return (
    <section className="space-y-6 border-t border-line pt-6">
      <h2 id={HEADING} className="text-lg font-semibold">
        What this agent may use
      </h2>
      {error && <LoadProblem error={error} retry={() => void refetch()} />}
      {!stored && !error && <p className="text-muted">Loading what this agent may use…</p>}
      {stored &&
        (agent.state === 'archived' ? (
          <AccessFields
            value={toAccessForm(stored)}
            onChange={() => {}}
            hasFiles={stored.work_dir_has_files}
            readOnly
          />
        ) : (
          <AccessEditor agent={agent} loaded={stored} />
        ))}
    </section>
  )
}

/** What the operator has changed of what an agent may use, and not saved yet. */
export interface AccessEdits {
  form: AccessForm
  /** What was stored when the changes began. */
  seen: AccessForm
  /**
   * What the page had when a save ended without an answer. It may have been stored
   * or not, so these values say nothing until others are fetched.
   */
  outdated?: StoredAccess | undefined
}

/** A save, or a check of what the server has. The page can be out of date for that. */
type Sent = AccessForm | 'check'

function AccessEditor({ agent, loaded }: { agent: Agent; loaded: StoredAccess }) {
  const client = useQueryClient()
  // The part around this hears of a save a moment later than the edits are dropped.
  // With its values, the form would show those from before the save in between.
  const { data: stored = loaded } = useQuery({ ...accessQuery(agent.id), enabled: false })
  // Until this is known, the server refuses what does not work.
  const { data: system } = useQuery(systemQuery)
  const editsKey = keyOfAccessEdits(agent)
  const [edits, keepEdits] = useKept<AccessEdits>(editsKey)
  const now = toAccessForm(stored)
  const { form, seen } = edits ?? { form: now, seen: now }
  const { queryKey } = accessQuery(agent.id)

  // One request for both buttons, so that they never run at the same time.
  const save = useRequest(
    `access/${agent.id}/save`,
    async (sent: Sent) => {
      const path = `/api/agents/${agent.id}/access`
      try {
        return sent === 'check'
          ? await api<StoredAccess>('POST', `${path}/check`)
          : await api<StoredAccess>('PUT', path, toAccess(sent))
      } catch (error) {
        const typed = getKept<AccessEdits>(editsKey)
        if (typed && !isRefusal(error)) {
          keepEdits({ ...typed, outdated: client.getQueryData(queryKey) })
        }
        fetchAgain(client, queryKey)
        throw error
      }
    },
    (answer, sent) => {
      client.setQueryData(queryKey, answer)
      fetchAgain(client, queryKey)
      // It stores nothing of the form. What was typed meanwhile is as before.
      if (sent === 'check') return
      const typed = getKept<AccessEdits>(editsKey)
      // Without what was typed since, the form shows what the server has made of it.
      keepEdits(
        typed && typed.form !== sent
          ? { form: typed.form, seen: toAccessForm(answer) }
          : undefined,
      )
    },
  )
  const checking = save.input === 'check'
  // The reasons can be far above the button.
  const notAll = Object.keys(stored.folder_problems).length > 0 ? NOT_ALL : undefined
  const checked = save.output && (notAll ?? 'Checked.')
  const dropEdits = () => {
    keepEdits()
    // What a check has found is still there.
    if (!checking) save.reset()
  }
  // While its own changes are being saved, they can come back from the server first.
  const unsaved = edits !== undefined && !save.busy
  // Compared with what is stored now, and not with `seen`: a choice that was stored
  // when the edits began can be a change again.
  const isAsStored = isSameAccess(form, now)
  const nothingLeft = unsaved && isAsStored && edits.outdated !== stored
  const changedElsewhere = unsaved && !isAsStored && !isSameAccess(seen, now)

  // An error goes with what it is about: the value at its field, or the whole save.
  const field = refusedField(save.error)
  const refused = save.input === 'check' ? seen : save.input
  const isGone = field !== undefined && refused !== undefined && !stillHas(form, refused, field)
  const isSettled = save.error !== null && (isGone || (nothingLeft && !checking))
  const error = isSettled ? null : save.error

  // Here and not where the form changes: another window can store the same.
  useLayoutEffect(() => {
    if (nothingLeft) keepEdits()
    if (isSettled) save.reset()
  }, [nothingLeft, isSettled])

  return (
    <form
      aria-labelledby={HEADING}
      className="space-y-6"
      onSubmit={(event) => {
        event.preventDefault()
        save.run(form)
      }}
    >
      <AccessFields
        value={form}
        saved={now}
        onChange={(change) => keepEdits({ ...edits, form: { ...form, ...change }, seen })}
        system={system}
        hasFiles={stored.work_dir_has_files && form.work_dir === stored.work_dir}
        problems={stored.folder_problems}
        error={error}
      />
      {/* The save that turns commands on looks through the folders itself. */}
      {stored.commands && (
        <CheckFolders
          off={save.busy || edits !== undefined}
          unsaved={unsaved}
          state={checking ? (save.busy ? 'Checking…' : checked) : undefined}
          onCheck={() => save.run('check')}
        />
      )}
      <div role="status">
        {changedElsewhere && (
          <Notice>
            <p>
              What this agent may use was changed somewhere else, such as in another window. Above
              are your changes, which are not saved. If you save them, they replace what is stored
              now.
            </p>
            <Button look="plain" onClick={dropEdits}>
              Use the stored values
            </Button>
          </Notice>
        )}
      </div>
      <Problem error={field ? null : error} />
      <div className="flex flex-wrap items-center gap-3">
        <Button type="submit" look="primary" off={save.busy || !edits}>
          Save
        </Button>
        {edits && !changedElsewhere && (
          <Button look="plain" off={save.busy} onClick={dropEdits}>
            Discard changes
          </Button>
        )}
        <p role="status" className="text-muted">
          {save.output && !checking && !edits && ['Saved.', notAll].filter(Boolean).join(' ')}
        </p>
      </div>
    </form>
  )
}

/** Accepts the Git repositories that are in the stored folders now. */
function CheckFolders({
  off,
  unsaved,
  state,
  onCheck,
}: {
  off: boolean
  unsaved: boolean
  /** What became of the last check, in words. */
  state: string | undefined
  onCheck: () => void
}) {
  const hintId = useId()
  return (
    <div>
      <div className="flex flex-wrap items-center gap-x-3">
        <Button aria-describedby={hintId} off={off} onClick={onCheck}>
          Check folders again
        </Button>
        <p role="status" className="text-sm">
          {state}
        </p>
      </div>
      <div id={hintId} className="mt-2 space-y-1 text-sm text-muted">
        {unsaved && <p>Save or discard your changes first.</p>}
        <p>
          Press this after you add, move or replace a Git repository in one of these folders, or if
          the working folder is missing. Then the agent can use the folder again, and cannot change
          the .git of the repository. This also counts for a repository that the agent made itself:
          it cannot commit there any more.
        </p>
      </div>
    </div>
  )
}

export function keyOfAccessEdits(agent: Agent) {
  return `typed/access/${agent.id}`
}

/** Whether it is certain that nothing was stored. */
function isRefusal(error: unknown) {
  return error instanceof ApiError && error.status >= 400 && error.status < 500
}

/** Whether a form still has what was refused at this field. */
function stillHas(form: AccessForm, refused: AccessForm, field: AccessField) {
  if (field !== 'folders') return form[field] === refused[field]
  // A folder that is added comes last, and does not change those before it.
  const { folders } = toAccess(form)
  return toAccess(refused).folders.every(({ path, change }, index) => {
    const folder = folders[index]
    return path === folder?.path && change === folder.change
  })
}

function isSameAccess(a: AccessForm, b: AccessForm) {
  return (
    a.general === b.general &&
    a.commands === b.commands &&
    a.internet === b.internet &&
    a.sites === b.sites &&
    a.work_dir === b.work_dir &&
    a.folders.length === b.folders.length &&
    a.folders.every(({ path, change }, index) => {
      const other = b.folders[index]
      return path === other?.path && change === other.change
    })
  )
}
