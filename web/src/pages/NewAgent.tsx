import { useQuery, useQueryClient } from '@tanstack/react-query'
import { type RefObject, useRef, useState } from 'react'
import { Link, Outlet, useNavigate } from 'react-router'
import { refusedField, systemQuery } from '../access.ts'
import { type Agent, type Importable, agentsQuery, importableQuery, putAgent } from '../agents.ts'
import { api } from '../api.ts'
import { AccessFields, type AccessForm, toAccess } from '../components/AccessFields.tsx'
import { AgentFields, type FormFields, toFields } from '../components/AgentFields.tsx'
import {
  BackToAgents,
  Button,
  FIELD_LOOK,
  Field,
  LoadProblem,
  Problem,
  Tabs,
  buttonLook,
} from '../components/ui.tsx'
import { getKept, keep, useKept } from '../kept.ts'
import { useRequest } from '../request.ts'

interface NewFields extends FormFields {
  name: string
  /** What the operator has changed of `accessOf`. */
  access?: Partial<AccessForm> | undefined
}

/** Where the typed text is kept. */
const SENTENCE = 'typed/new/sentence'
const DRAFT = 'typed/new/draft'
const FORM = 'typed/new/form'

const EMPTY: NewFields = {
  name: '',
  description: '',
  model: null,
  otherModel: false,
  effort: null,
  body: '',
}

/**
 * What the new agent may use, which is nothing at first. The folder follows the name
 * until the operator types one.
 */
function accessOf({ name, access }: NewFields): AccessForm {
  return {
    general: false,
    commands: false,
    internet: 'none',
    sites: '',
    work_dir: `~/Agents/${name}`,
    folders: [],
    ...access,
  }
}

/** The three ways to get an agent, with a tab each. */
export function NewAgent() {
  return (
    <div className="column">
      <title>New agent - AI agent manager</title>
      <BackToAgents />
      <h1 className="mb-2 text-2xl font-semibold lg:pr-10">New agent</h1>
      <Tabs
        label="New agent"
        tabs={[
          { to: '/new', text: 'Describe it', end: true },
          { to: '/new/form', text: 'Fill in a form' },
          { to: '/new/import', text: 'Import' },
        ]}
      />
      <div className="pt-6">
        <Outlet />
      </div>
    </div>
  )
}

export function DescribeAgent() {
  const [sentence = '', keepSentence] = useKept<string>(SENTENCE)
  const [fields, keepFields] = useKept<NewFields>(DRAFT)
  const draft = useRequest(
    'draft',
    (sentence: string) =>
      api<Pick<NewFields, 'name' | 'description' | 'body'>>('POST', '/api/agents/draft', {
        sentence,
      }),
    ({ name, description, body }) => {
      // Claude does not write what the agent may use, so that stays.
      const access = getKept<NewFields>(DRAFT)?.access
      keepFields({ ...EMPTY, name, description, body, access })
      // It was about the last draft.
      create.reset()
    },
  )
  const create = useCreate(DRAFT, () => dropUnchanged(SENTENCE, sentence))
  return (
    <div className="space-y-10">
      {create.output && <Outcome agent={create.output} what="created" />}
      <form
        className="space-y-4"
        onSubmit={(event) => {
          event.preventDefault()
          draft.run(sentence.trim())
        }}
      >
        <Field
          label="What should this agent do?"
          hint="One sentence is enough. You can change the draft, and nothing is created before you accept it."
        >
          {(field) => (
            <textarea
              {...field}
              rows={3}
              className={`${FIELD_LOOK} field-sizing-content max-h-60`}
              value={sentence}
              onChange={(event) => keepSentence(event.target.value)}
            />
          )}
        </Field>
        <Problem error={draft.error} />
        <div className="flex flex-wrap items-center gap-3">
          <Button
            type="submit"
            look={fields ? 'secondary' : 'primary'}
            off={draft.busy || !sentence.trim()}
          >
            {fields ? 'Write a new draft' : 'Write a draft'}
          </Button>
          <p role="status" className="text-muted">
            {draft.busy
              ? 'Claude is writing a draft. This can take a minute.'
              : fields && 'A new draft replaces the one below.'}
          </p>
        </div>
      </form>
      {fields && (
        // The draft on its way replaces these fields, so nothing may be typed.
        <fieldset disabled={draft.busy} className="disabled:opacity-55">
          <CreateForm fields={fields} onChange={keepFields} create={create} />
        </fieldset>
      )}
    </div>
  )
}

export function FillInAgent() {
  const [fields = EMPTY, keepFields] = useKept<NewFields>(FORM)
  const create = useCreate(FORM)
  return (
    <div className="space-y-6">
      {create.output && <Outcome agent={create.output} what="created" />}
      <CreateForm fields={fields} onChange={keepFields} create={create} />
    </div>
  )
}

/** Creates an agent from the fields that are kept under `key`. */
function useCreate(key: string, onCreated?: () => void) {
  const client = useQueryClient()
  const navigate = useNavigate()
  const create = useRequest(
    `create/${key}`,
    (fields: NewFields) =>
      api<Agent>('POST', '/api/agents', {
        name: fields.name,
        ...toFields(fields),
        ...(fields.access && { access: toAccess(accessOf(fields)) }),
      }),
    (agent, fields, here) => {
      putAgent(client, agent)
      dropUnchanged(key, fields)
      onCreated?.()
      // Otherwise the page says so when the operator comes back.
      if (!here) return
      create.reset()
      navigate(`/agents/${agent.id}`)
    },
  )
  return create
}

/** Drops kept text that has been used, but not what was typed since. */
function dropUnchanged(key: string, used: unknown) {
  if (getKept(key) === used) keep(key)
}

/** Says that there is a new agent, for a page that does not go to it. */
function Outcome({
  agent,
  what,
  ref,
}: {
  agent: Agent | undefined
  what: 'created' | 'imported'
  ref?: RefObject<HTMLParagraphElement | null>
}) {
  return (
    <p ref={ref} role="status" tabIndex={-1}>
      {agent && (
        <>
          {agent.name} was {what}.{' '}
          <Link to={`/agents/${agent.id}`} className={buttonLook('plain')}>
            Open {agent.name}
          </Link>
        </>
      )}
    </p>
  )
}

function CreateForm({
  fields,
  onChange,
  create,
}: {
  fields: NewFields
  onChange: (fields: NewFields) => void
  create: ReturnType<typeof useCreate>
}) {
  const { data: system } = useQuery(systemQuery)
  // Only as the page opens. After that, the browser opens and closes it.
  const [open] = useState(fields.access !== undefined)
  return (
    <form
      className="space-y-6"
      onSubmit={(event) => {
        event.preventDefault()
        create.run(fields)
      }}
    >
      <Field
        label="Name"
        hint="2 to 40 lowercase letters, digits and hyphens, starting with a letter. The name cannot be changed later."
      >
        {(field) => (
          <input
            {...field}
            className={`${FIELD_LOOK} sm:w-80`}
            autoCapitalize="none"
            autoComplete="off"
            spellCheck={false}
            value={fields.name}
            onChange={(event) => onChange({ ...fields, name: event.target.value })}
          />
        )}
      </Field>
      <AgentFields value={fields} onChange={(change) => onChange({ ...fields, ...change })} />
      <details open={open} className="border-y border-line">
        <summary className="py-2.5 hover:text-accent-strong">
          <h2 className="inline text-lg font-semibold">What this agent may use</h2>
        </summary>
        <div className="pt-2 pb-6">
          <AccessFields
            value={accessOf(fields)}
            onChange={(change) => onChange({ ...fields, access: { ...fields.access, ...change } })}
            system={system}
            error={create.error}
          />
        </div>
      </details>
      <Problem error={refusedField(create.error) ? null : create.error} />
      <Button type="submit" look="primary" off={create.busy}>
        Create agent
      </Button>
    </form>
  )
}

export function ImportAgent() {
  const client = useQueryClient()
  const { data: files, error, refetch } = useQuery(importableQuery)
  const status = useRef<HTMLParagraphElement>(null)
  const start = useRequest(
    'import',
    (name: string) => api<Agent>('POST', '/api/agents/import', { name }),
    (agent) => {
      putAgent(client, agent)
      void client.invalidateQueries({ queryKey: agentsQuery.queryKey })
      // The button that had the focus is about to go.
      status.current?.focus()
    },
  )
  const importable = (name?: string) =>
    files?.some((file) => file.name === name && !file.reason) ?? false
  return (
    <div className="space-y-4">
      <p>
        These agent files are in ~/.claude/agents, and the app does not manage them yet. Importing a
        file does not change it.
      </p>
      <Outcome ref={status} agent={start.output} what="imported" />
      {start.error && !importable(start.input) && (
        // The file is gone since, and its row with it.
        <div className="space-y-2">
          <p>{start.input} could not be imported.</p>
          <Problem error={start.error} />
        </div>
      )}
      {error && <LoadProblem error={error} retry={() => void refetch()} />}
      {!files && !error && <p className="text-muted">Looking for agent files…</p>}
      {files?.length === 0 && <p className="text-muted">There are no files to import.</p>}
      <ul className="divide-y divide-line border-y border-line empty:hidden">
        {files?.map((file) => (
          <ImportRow
            key={file.file}
            file={file}
            busy={start.busy}
            error={file.name === start.input ? start.error : null}
            onImport={start.run}
          />
        ))}
      </ul>
    </div>
  )
}

function ImportRow({
  file: { file, name, description, reason },
  busy,
  error,
  onImport,
}: {
  file: Importable
  busy: boolean
  error: Error | null
  onImport: (name: string) => void
}) {
  return (
    <li className="flex flex-wrap items-center gap-x-6 gap-y-2 py-3">
      <div className="min-w-0 flex-1 basis-64">
        <p className="font-medium wrap-anywhere">{file}</p>
        <p className="line-clamp-2 text-sm wrap-anywhere text-muted">{description}</p>
        {reason && <p className="text-sm wrap-anywhere">Cannot be imported. {reason}</p>}
        {!reason && <Problem error={error} />}
      </div>
      {name !== null && !reason && (
        <Button off={busy} onClick={() => onImport(name)}>
          Import {name}
        </Button>
      )}
    </li>
  )
}
