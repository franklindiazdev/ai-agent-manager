import {
  type ComponentProps,
  type RefObject,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from 'react'
import { flushSync } from 'react-dom'
import type { RoleFields } from '../agents.ts'
import { FIELD_LOOK, Field, Notice } from './ui.tsx'

type Choices = [value: string, text: string][]

export const MODELS: Choices = [
  ['', 'Default'],
  ['fable', 'Fable'],
  ['opus', 'Opus'],
  ['sonnet', 'Sonnet'],
  ['haiku', 'Haiku'],
]

export const EFFORTS: Choices = [
  ['', 'Default'],
  ['low', 'Low'],
  ['medium', 'Medium'],
  ['high', 'High'],
  ['xhigh', 'Extra high'],
  ['max', 'Max'],
]

/** Like Claude Code, without a look at the case. */
function find(known: Choices, value: string | null) {
  return known.find(([choice]) => choice === (value ?? '').toLowerCase())
}

/** What the form calls a value. One that it does not know stays as it is. */
export function nameOf(known: Choices, value: string | null) {
  return find(known, value)?.[1] ?? value ?? ''
}

/** The choice of the list of models that opens a field for the name. */
const OTHER = 'other'

const MODEL_CHOICES: Choices = [...MODELS, [OTHER, 'Other…']]

/** What the form holds. */
export interface FormFields extends RoleFields {
  /**
   * The operator types the model, which is then the text as typed. Not worked out
   * from the text: on the way to another name, it can be one of the list.
   */
  otherModel: boolean
}

/** The form as it opens with these fields. */
export function toForm(fields: RoleFields): FormFields {
  return { ...fields, otherModel: isOther(fields.model) }
}

/** Whether the operator has chosen Other…, but given no name. */
export function lacksModel({ model, otherModel }: FormFields) {
  return otherModel && !model?.trim()
}

/**
 * What to send. Only a name that was typed loses the spaces around it. A form that
 * lacks the model would become one with Default, so it must not be sent.
 */
export function toFields(form: FormFields, saved?: RoleFields): RoleFields {
  const { description, model, effort, body, otherModel } = form
  const typed = otherModel && model !== saved?.model
  return { description, model: typed ? model?.trim() || null : model, effort, body }
}

function isOther(model: string | null) {
  return !find(MODELS, model)
}

interface Props {
  value: FormFields
  onChange: (change: Partial<FormFields>) => void
  /** The agent as saved. Its file can have any model and effort. */
  saved?: RoleFields
  readOnly?: boolean
}

/** The part of the form that a new agent and an existing one have in common. */
export function AgentFields({ value, onChange, saved, readOnly = false }: Props) {
  return (
    <>
      <Field label="Description" hint="What this agent does, in one sentence.">
        {(field) => (
          // Not an input, which would remove the line breaks of imported files.
          <textarea
            {...field}
            rows={2}
            className={`${FIELD_LOOK} field-sizing-content max-h-60`}
            value={value.description}
            readOnly={readOnly}
            onChange={(event) => onChange({ description: event.target.value })}
          />
        )}
      </Field>
      <Model value={value} onChange={onChange} saved={saved?.model ?? null} readOnly={readOnly} />
      <Field
        label="Effort"
        hint="More effort gives more thorough replies, which take longer and use more of your limits."
      >
        {(field) => (
          <>
            <Choice
              field={field}
              known={EFFORTS}
              value={value.effort}
              saved={saved?.effort ?? null}
              onChange={(effort) => onChange({ effort })}
              readOnly={readOnly}
            />
            <p role="status" className="text-sm not-empty:mt-1">
              {!find(EFFORTS, value.effort) &&
                'The app does not know this effort, so the agent uses the default of its model.'}
            </p>
          </>
        )}
      </Field>
      <Field label="Role" hint="Who this agent is, how it works, and what it must not do.">
        {(field) => (
          <textarea
            {...field}
            rows={12}
            className={`${FIELD_LOOK} field-sizing-content max-h-[70dvh] min-h-72`}
            value={value.body}
            readOnly={readOnly}
            onChange={(event) => onChange({ body: event.target.value })}
          />
        )}
      </Field>
    </>
  )
}

function Model({
  value: { model, otherModel },
  onChange,
  saved,
  readOnly,
}: {
  value: FormFields
  onChange: Props['onChange']
  saved: string | null
  readOnly: boolean
}) {
  const list = useRef<HTMLSelectElement>(null)
  const name = useRef<HTMLInputElement>(null)
  const choose = (choice: string | null) => {
    if (choice !== OTHER) {
      onChange({ otherModel: false, model: choice })
      return
    }
    // At once, so that the field for the name is there and can get the focus.
    flushSync(() => onChange({ otherModel: true, model: isOther(saved) ? saved : '' }))
    name.current?.focus()
  }
  return (
    <div>
      <Field label="Model">
        {(field) => (
          <Choice
            field={{ ...field, ref: list }}
            known={MODEL_CHOICES}
            value={otherModel ? OTHER : model}
            saved={isOther(saved) ? null : saved}
            onChange={choose}
            readOnly={readOnly}
          />
        )}
      </Field>
      {otherModel && (
        <ModelName
          ref={name}
          onClose={() => list.current?.focus()}
          value={model ?? ''}
          onChange={(model) => onChange({ model })}
          readOnly={readOnly}
        />
      )}
      <div role="status" className="not-empty:mt-2">
        {/* Also a full name, such as claude-fable-5-1. */}
        {model?.toLowerCase().includes('fable') && (
          <Notice>
            Depending on your plan, Fable is billed to usage credits. Claude Code does not ask
            before it does so.
          </Notice>
        )}
      </div>
    </div>
  )
}

/** The field that Other… opens. The form cannot be sent while it is empty. */
function ModelName({
  ref,
  onClose,
  value,
  onChange,
  readOnly,
}: {
  ref: RefObject<HTMLInputElement | null>
  /** Called if the field has the focus when it goes. */
  onClose: () => void
  value: string
  onChange: (name: string) => void
  readOnly: boolean
}) {
  const reasonId = useId()
  const [refused, setRefused] = useState(false)
  const missing = refused && !value.trim()
  // Enter saves the form. A name of the list then closes the field.
  useLayoutEffect(() => {
    const here = ref.current
    return () => {
      if (document.activeElement === here) onClose()
    }
  }, [])
  return (
    <div className="mt-4">
      <Field
        label="Model name"
        hint="A name that Claude Code knows, such as claude-opus-5-5. A wrong name shows an error in the chat."
      >
        {(field) => (
          <>
            <input
              {...field}
              ref={ref}
              className={`${FIELD_LOOK} sm:w-80`}
              autoCapitalize="none"
              autoComplete="off"
              spellCheck={false}
              value={value}
              readOnly={readOnly}
              onChange={(event) => onChange(event.target.value)}
              // Not only spaces.
              required
              pattern="[\s\S]*\S[\s\S]*"
              // In the place of the browser's own message, which has its language.
              onInvalid={(event) => {
                event.preventDefault()
                event.currentTarget.focus()
                setRefused(true)
              }}
              aria-invalid={missing}
              aria-describedby={[field['aria-describedby'], missing && reasonId]
                .filter(Boolean)
                .join(' ')}
            />
            {missing && (
              <p id={reasonId} role="alert" className="mt-1 text-sm text-problem">
                Enter the name of the model, or choose one from the list.
              </p>
            )}
          </>
        )}
      </Field>
    </div>
  )
}

/** A list of the known values and, if they are others, the present and the saved one. */
function Choice({
  field,
  known,
  value,
  saved,
  onChange,
  readOnly,
}: {
  field: ComponentProps<'select'>
  known: Choices
  value: string | null
  saved: string | null
  onChange: (value: string | null) => void
  readOnly: boolean
}) {
  const present = [...new Set([value, saved])].filter((other) => other !== null)
  // A known value keeps the spelling that it has in the file.
  const choices = known.map(([choice, text]): Choices[number] => [
    present.find((other) => other.toLowerCase() === choice) ?? choice,
    text,
  ])
  for (const other of present) if (!find(known, other)) choices.push([other, other])
  return (
    <select
      {...field}
      className={`${FIELD_LOOK} sm:w-64`}
      value={value ?? ''}
      disabled={readOnly}
      onChange={(event) => onChange(event.target.value || null)}
    >
      {choices.map(([value, text]) => (
        <option key={value} value={value}>
          {text}
        </option>
      ))}
    </select>
  )
}
