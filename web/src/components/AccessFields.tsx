import {
  type ComponentProps,
  type ReactNode,
  type RefObject,
  useEffect,
  useId,
  useRef,
} from 'react'
import { flushSync } from 'react-dom'
import { type Access, type Folder, type System, refusedField } from '../access.ts'
import { visible } from '../steps.ts'
import { Button, FIELD_LOOK, Field, ONE_AT_A_TIME } from './ui.tsx'

/** What the form holds. The sites are the text as typed. */
export interface AccessForm extends Omit<Access, 'sites'> {
  sites: string
}

/** The form as it opens with these values. */
export function toAccessForm({
  general,
  commands,
  internet,
  sites,
  work_dir,
  folders,
}: Access): AccessForm {
  return { general, commands, internet, sites: sites.join(', '), work_dir, folders }
}

/** What to send. A folder that was added and got no path is left out. */
export function toAccess({ sites, work_dir, folders, ...form }: AccessForm): Access {
  return {
    ...form,
    sites: sites
      .split(/[,\n]/)
      .map((site) => site.trim())
      .filter(Boolean),
    work_dir: work_dir.trim(),
    folders: folders
      .map(({ path, change }) => ({ path: path.trim(), change }))
      .filter(({ path }) => path),
  }
}

export interface AccessFieldsProps {
  value: AccessForm
  onChange: (change: Partial<AccessForm>) => void
  /** What is stored, to say what is not saved yet. Missing for a new agent. */
  saved?: AccessForm
  /** Missing as long as it is not known. The server refuses what does not work. */
  system?: System | undefined
  /** Whether the working folder has files already. */
  hasFiles?: boolean
  /** Why stored folders cannot be used, by their path. */
  problems?: Record<string, string>
  /** Why the server refused the form. Shown here only if it is about a field. */
  error?: Error | null
  readOnly?: boolean
}

/** Tells whether a save would change one of these. What `toAccess` leaves out does not count. */
function compare(form: AccessForm, saved: AccessForm | undefined) {
  if (!saved) return () => false
  const [now, then] = [toAccess(form), toAccess(saved)]
  return (...fields: (keyof Access)[]) =>
    fields.some((field) => JSON.stringify(now[field]) !== JSON.stringify(then[field]))
}

const UNUSED = 'Folders are used only with Commands.'

/** What an agent may use, for a new agent and an existing one. */
export function AccessFields({
  value,
  onChange,
  saved,
  system,
  hasFiles = false,
  problems = {},
  error = null,
  readOnly = false,
}: AccessFieldsProps) {
  const { general, commands, internet, sites, work_dir, folders } = value
  const differs = compare(value, saved)
  const refused = refusedField(error)
  const problemAt = (field: typeof refused) => (refused === field ? error?.message : undefined)
  const places = {
    sites: useRef<HTMLTextAreaElement>(null),
    work_dir: useRef<HTMLTextAreaElement>(null),
    folders: useRef<HTMLFieldSetElement>(null),
  }
  // Not for an error that was there before these fields: the operator has just
  // come to the page then.
  const known = useRef(error)
  useEffect(() => {
    if (error === known.current) return
    known.current = error
    const place = refused && places[refused].current
    if (!place) return
    // For a new agent, these fields can be closed.
    const around = place.closest('details')
    if (around) around.open = true
    place.focus()
  }, [error])

  return (
    <div className="space-y-6">
      <MayAddToGeneral
        value={general}
        unsaved={differs('general')}
        onChange={(general) => onChange({ general })}
        readOnly={readOnly}
      />
      <Choice
        label="Commands"
        choices={[
          { value: 'off', text: 'Off' },
          { value: 'on', text: 'On', off: Boolean(system?.commands) },
        ]}
        value={commands ? 'on' : 'off'}
        unsaved={differs('commands')}
        onChange={(choice) => onChange({ commands: choice === 'on' })}
        readOnly={readOnly}
        hint={
          <>
            {system?.commands && <p className="wrap-anywhere text-ink">{system.commands}</p>}
            <p>
              Runs programs in a closed space on this computer. It sees the folders below and the
              files of this agent and of General, but no secret ones. It sees nothing else of
              yours. Uses more of your plan, because each command is one more request to Claude.
            </p>
          </>
        }
      />
      <WorkingFolder
        ref={places.work_dir}
        value={work_dir}
        unsaved={differs('work_dir')}
        onChange={(work_dir) => onChange({ work_dir })}
        hasFiles={hasFiles}
        unused={!commands}
        known={knownAt(problems, work_dir)}
        problem={problemAt('work_dir')}
        readOnly={readOnly}
      />
      <Choice
        label="Internet"
        choices={[
          { value: 'none', text: 'None' },
          { value: 'sites', text: 'Only these sites' },
          { value: 'public', text: 'All public sites' },
        ]}
        value={internet}
        // The sites can be out of view.
        unsaved={differs('internet', 'sites')}
        onChange={(internet) => onChange({ internet })}
        readOnly={readOnly}
        hint={
          <>
            {internet !== 'none' && (
              <p>
                A page with a hidden instruction can bring an agent to send out what it knows: its
                notes and files, everything in General, your conversations with it, the files in
                its folders and what it installed, such as its keys. It never gets secret files.
              </p>
            )}
            {internet === 'sites' && (
              <p>A list makes this harder, not impossible. Search needs All public sites.</p>
            )}
          </>
        }
      >
        {/* The server checks them also when they are not in use. */}
        {(internet === 'sites' || refused === 'sites') && (
          <Sites
            ref={places.sites}
            value={sites}
            onChange={(sites) => onChange({ sites })}
            problem={problemAt('sites')}
            readOnly={readOnly}
          />
        )}
      </Choice>
      <Folders
        ref={places.folders}
        value={folders}
        unsaved={differs('folders')}
        onChange={(folders) => onChange({ folders })}
        unused={!commands}
        known={problems}
        problem={problemAt('folders')}
        readOnly={readOnly}
      />
    </div>
  )
}

/** Says next to a setting that it does not count yet. The button that saves it can be far away. */
function Unsaved({ id, when }: { id: string; when: boolean }) {
  return (
    <p id={id} role="status" className="self-center text-sm font-medium">
      {when && 'Not saved yet.'}
    </p>
  )
}

function MayAddToGeneral({
  value,
  unsaved,
  onChange,
  readOnly,
}: {
  value: boolean
  unsaved: boolean
  onChange: (value: boolean) => void
  readOnly: boolean
}) {
  const id = useId()
  const hintId = `${id}-hint`
  return (
    <div>
      <div className="flex flex-wrap gap-x-6">
        <label className="flex min-h-11 items-center gap-2 font-medium has-disabled:text-muted">
          <input
            type="checkbox"
            className="size-4 shrink-0 accent-accent"
            aria-describedby={idsOf(unsaved && id, hintId)}
            checked={value}
            disabled={readOnly}
            onChange={(event) => onChange(event.target.checked)}
          />
          May add to General
        </label>
        <Unsaved id={id} when={unsaved} />
      </div>
      <p id={hintId} className="text-sm text-muted">
        Every agent reads what this agent writes there. If a page or a file fools this one, it can
        reach the others that way.
      </p>
    </div>
  )
}

/** A group of choices, of which one holds. */
function Choice<T extends string>({
  label,
  choices,
  value,
  unsaved,
  onChange,
  readOnly,
  hint,
  children,
}: {
  label: string
  choices: { value: T; text: string; off?: boolean }[]
  value: T
  unsaved: boolean
  onChange: (value: T) => void
  readOnly: boolean
  hint: ReactNode
  children?: ReactNode
}) {
  const id = useId()
  const hintId = `${id}-hint`
  const unsavedId = `${id}-unsaved`
  return (
    <fieldset aria-describedby={idsOf(unsaved && unsavedId, hintId)} className="min-w-0">
      <legend className="font-medium">{label}</legend>
      <div className="flex flex-wrap gap-x-6">
        {choices.map(({ value: choice, text, off = false }) => (
          <label
            key={choice}
            className="flex min-h-11 items-center gap-2 has-disabled:text-muted"
          >
            <input
              type="radio"
              name={id}
              className="size-4 shrink-0 accent-accent"
              checked={choice === value}
              disabled={readOnly || off}
              onChange={() => onChange(choice)}
            />
            {text}
          </label>
        ))}
        <Unsaved id={unsavedId} when={unsaved} />
      </div>
      {children}
      {/* A choice can change what there is to know. */}
      <div id={hintId} role="status" className="space-y-1 text-sm text-muted">
        {hint}
      </div>
    </fieldset>
  )
}

function WorkingFolder({
  ref,
  value,
  unsaved,
  onChange,
  hasFiles,
  unused,
  known,
  problem,
  readOnly,
}: FieldProps<HTMLTextAreaElement, string> & {
  unsaved: boolean
  hasFiles: boolean
  unused: boolean
  known: string | undefined
}) {
  const id = useId()
  const unsavedId = `${id}-unsaved`
  const why = problem ?? known
  return (
    <Field
      label="Working folder"
      hint={`The agent reads, changes and deletes files here. The app cannot undo that.${
        unused ? ` ${UNUSED}` : ''
      }`}
    >
      {(field) => (
        <>
          <PathInput
            {...field}
            ref={ref}
            value={value}
            readOnly={readOnly}
            onChange={onChange}
            aria-invalid={problem !== undefined}
            aria-describedby={idsOf(unsaved && unsavedId, field['aria-describedby'], why && id)}
          />
          <FieldProblem id={id} text={problem} />
          {problem === undefined && <KnownProblem id={id} text={known} />}
          <Unsaved id={unsavedId} when={unsaved} />
          <p role="status" className="text-sm not-empty:mt-1">
            {hasFiles && 'This folder already has files.'}
          </p>
        </>
      )}
    </Field>
  )
}

function Sites({
  ref,
  value,
  onChange,
  problem,
  readOnly,
}: FieldProps<HTMLTextAreaElement, string>) {
  const id = useId()
  return (
    <div className="mb-3">
      <Field
        label="Sites"
        hint="Separate them with commas or lines. A site includes everything below it, such as www.example.com for example.com. Write another port with it, such as example.com:22."
      >
        {(field) => (
          <>
            <textarea
              {...field}
              ref={ref}
              rows={2}
              className={`${FIELD_LOOK} field-sizing-content max-h-60`}
              {...AS_TYPED}
              value={value}
              readOnly={readOnly}
              onChange={(event) => onChange(event.target.value)}
              aria-invalid={problem !== undefined}
              aria-describedby={idsOf(field['aria-describedby'], problem && id)}
            />
            <FieldProblem id={id} text={problem} />
          </>
        )}
      </Field>
    </div>
  )
}

/** The folders besides the working folder, with a row each. */
function Folders({
  ref,
  value,
  unsaved,
  onChange,
  unused,
  known,
  problem,
  readOnly,
}: FieldProps<HTMLFieldSetElement, Folder[]> & {
  unsaved: boolean
  unused: boolean
  known: Record<string, string>
}) {
  const id = useId()
  const hintId = `${id}-hint`
  const unsavedId = `${id}-unsaved`
  const rows = useRef<HTMLUListElement>(null)
  const add = useRef<HTMLButtonElement>(null)

  const change = (index: number, change: Partial<Folder>) =>
    onChange(value.map((folder, at) => (at === index ? { ...folder, ...change } : folder)))
  // Both at once, so that the row that gets the focus is there.
  const addOne = () => {
    flushSync(() => onChange([...value, { path: '', change: false }]))
    rows.current?.lastElementChild?.querySelector('textarea')?.focus()
  }
  const remove = (index: number) => {
    flushSync(() => onChange(value.filter((_, at) => at !== index)))
    const left = rows.current?.querySelectorAll('li')
    const near = left?.[index] ?? left?.[index - 1] ?? add.current
    near?.focus({ preventScroll: true })
  }
  return (
    <fieldset
      ref={ref}
      tabIndex={-1}
      aria-describedby={idsOf(unsaved && unsavedId, hintId, problem && id)}
      // Not behind the tabs when it gets the focus.
      className="min-w-0 scroll-mt-[calc(4rem+var(--notice,0rem))]"
      {...ONE_AT_A_TIME}
    >
      <legend className="mb-1 font-medium">More folders</legend>
      <FieldProblem id={id} text={problem} />
      <ul ref={rows} className="divide-y divide-line empty:hidden">
        {value.map(({ path, change: mayChange }, index) => {
          // Above the folders, there can be the same one already.
          const ownProblem = knownAt(known, path)
          const own = ownProblem === problem ? undefined : ownProblem
          const ownId = `${id}-${index}`
          return (
            <li
              key={index}
              tabIndex={-1}
              className="flex flex-wrap items-center gap-x-4 gap-y-2 py-3 first:pt-1"
            >
              <div className="min-w-0 flex-1 basis-64">
                <PathInput
                  aria-label={`Folder ${index + 1}`}
                  value={path}
                  readOnly={readOnly}
                  onChange={(path) => change(index, { path })}
                  aria-describedby={own && ownId}
                />
              </div>
              <div className="w-48">
                <select
                  aria-label={`Use of folder ${index + 1}`}
                  className={FIELD_LOOK}
                  value={mayChange ? 'change' : 'read'}
                  disabled={readOnly}
                  onChange={(event) => change(index, { change: event.target.value === 'change' })}
                >
                  <option value="read">Read</option>
                  <option value="change">Read and change</option>
                </select>
              </div>
              {!readOnly && (
                <Button
                  look="plain"
                  aria-label={`Remove folder ${index + 1}`}
                  onClick={() => remove(index)}
                >
                  Remove
                </Button>
              )}
              <KnownProblem id={ownId} text={own} />
            </li>
          )
        })}
      </ul>
      {readOnly && value.length === 0 && <p>None.</p>}
      <div className="flex flex-wrap gap-x-6">
        {!readOnly && (
          <Button ref={add} onClick={addOne}>
            Add a folder
          </Button>
        )}
        <Unsaved id={unsavedId} when={unsaved} />
      </div>
      <div id={hintId} className="mt-2 space-y-1 text-sm text-muted">
        {unused && <p>{UNUSED}</p>}
        <p>
          Changes are made at once in the real folder. Give only folders that are in Git or have a
          copy elsewhere. In a Git repository, the agent changes files and you commit.
        </p>
        <p>
          Files that the agent changed can run with your rights when you build, open or commit
          something there. Look at the changes before you do.
        </p>
      </div>
    </fieldset>
  )
}

interface FieldProps<E extends HTMLElement, T> {
  /** The element that gets the focus when the server refuses this field. */
  ref: RefObject<E | null>
  value: T
  onChange: (value: T) => void
  /** Why the server refused it. */
  problem: string | undefined
  readOnly: boolean
}

/** For text that no keyboard of a phone should correct. */
const AS_TYPED = { autoCapitalize: 'none', autoComplete: 'off', spellCheck: false }

/**
 * A path, on as many lines as it needs: the operator should see all of what an agent
 * gets. It is still one line of text, so Enter does nothing.
 */
function PathInput({
  onChange,
  ...props
}: Omit<ComponentProps<'textarea'>, 'onChange'> & { onChange: (path: string) => void }) {
  return (
    <textarea
      {...props}
      {...AS_TYPED}
      rows={1}
      className={`${FIELD_LOOK} field-sizing-content resize-none`}
      onKeyDown={(event) => {
        if (event.key === 'Enter') event.preventDefault()
      }}
      // A path that is pasted can bring the end of its line.
      onChange={(event) => onChange(event.target.value.replace(/[\r\n]+/g, ''))}
    />
  )
}

/** For `aria-describedby`, with those that are there now. */
function idsOf(...ids: (string | false | undefined)[]) {
  return ids.filter(Boolean).join(' ')
}

interface ProblemProps {
  id: string
  text: string | undefined
}

const PROBLEM_LOOK = 'text-sm wrap-anywhere text-problem'

function FieldProblem({ id, text }: ProblemProps) {
  if (text === undefined) return null
  return (
    <p id={id} role="alert" className={`mt-1 mb-2 ${PROBLEM_LOOK}`}>
      {visible(text)}
    </p>
  )
}

/** Only an own entry. Every object finds names such as `constructor`, too. */
function knownAt(problems: Record<string, string>, path: string) {
  return Object.hasOwn(problems, path) ? problems[path] : undefined
}

/** One that was there before. A screen reader says it at the field, and not by itself. */
function KnownProblem({ id, text }: ProblemProps) {
  if (text === undefined) return null
  return (
    <p id={id} className={`mt-1 w-full ${PROBLEM_LOOK}`}>
      {visible(text)}
    </p>
  )
}
