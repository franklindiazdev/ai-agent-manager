import { useEffect, useRef } from 'react'
import type { Held, RoleFields } from '../agents.ts'
import { EFFORTS, MODELS, nameOf } from './AgentFields.tsx'
import { Button, Notice, Problem } from './ui.tsx'

interface Props {
  mine: RoleFields
  /** What the form says about the model of `mine`. */
  myModel: string
  held: Held
  busy: boolean
  error: Error | null
  /** Saves these fields over the file that `held` shows. */
  onChoose: (fields: RoleFields) => void
  onBack: () => void
}

/** Compares the operator's version with a file that was changed elsewhere. */
export function RoleConflict({
  mine,
  myModel,
  held,
  busy,
  error,
  onChoose,
  onBack,
}: Props) {
  // The form it replaces had the focus.
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => heading.current?.focus(), [])
  const { role } = held
  return (
    <section className="mx-auto max-w-6xl space-y-6">
      <h2 ref={heading} tabIndex={-1} className="text-lg font-semibold">
        The file was changed outside the app
      </h2>
      {role ? (
        <Comparison mine={mine} myModel={myModel} role={role} current={held.current} />
      ) : (
        <>
          <Notice>
            <p>The file cannot be read as this agent. {held.reason}</p>
            <p>Correct the file first. Until then, the app cannot save your version.</p>
          </Notice>
          <Version title="The file" lines={linesOf(held.current)} />
        </>
      )}
      <Problem error={error} />
      <div className="flex flex-wrap gap-3">
        <Button look="primary" off={busy} onClick={() => onChoose(mine)}>
          {/* Without the fields of the file, there is nothing to choose yet. */}
          {role ? 'Keep my version' : 'Try again'}
        </Button>
        {role && (
          <Button look="primary" off={busy} onClick={() => onChoose(role)}>
            Use the file's version
          </Button>
        )}
        <Button look="plain" off={busy} onClick={onBack}>
          Back to editing
        </Button>
      </div>
    </section>
  )
}

function Comparison({
  mine,
  myModel,
  role,
  current,
}: Pick<Props, 'mine' | 'myModel'> & {
  role: RoleFields
  current: string
}) {
  const fields = [
    { name: 'Description', mine: mine.description, file: role.description },
    { name: 'Model', mine: myModel, file: nameOf(MODELS, role.model) },
    { name: 'Effort', mine: nameOf(EFFORTS, mine.effort), file: nameOf(EFFORTS, role.effort) },
    { name: 'Role', mine: mine.body, file: role.body },
  ].map(({ name, mine, file }) => ({ name, mine: linesOf(mine), file: linesOf(file) }))
  const different = fields.filter(({ mine, file }) => mine.join('\n') !== file.join('\n'))
  const same = fields.filter((field) => !different.includes(field)).map((field) => field.name)
  return (
    <>
      <p>
        Nothing has been saved. Choose the version to keep. Other settings in the file, such as its
        tools, stay as they are in the file.
      </p>
      {different.map(({ name, mine, file }) => (
        <section key={name} className="space-y-2">
          <h3 className="font-semibold">{name}</h3>
          <div className="grid gap-4 lg:grid-cols-2">
            <Version title="My version" lines={mine} other={file} />
            <Version title="The file's version" lines={file} other={mine} />
          </div>
        </section>
      ))}
      {different.length > 0 ? (
        same.length > 0 && <p className="text-muted">The same in both: {same.join(', ')}.</p>
      ) : (
        <p>
          The description, the model, the effort and the role are the same in both. The file was
          changed somewhere else, for example in its other settings.
        </p>
      )}
      <details>
        <summary className="py-2.5 text-accent">Show the whole file</summary>
        <Version title="The file" lines={linesOf(current)} />
      </details>
    </>
  )
}

/** A text, with a mark on the part that `other` does not have like this. */
function Version({ title, lines, other }: { title: string; lines: string[]; other?: string[] }) {
  const [start, end] = other ? changedPart(lines, other) : [0, 0]
  return (
    <figure className="min-w-0">
      <figcaption className="mb-1 text-sm text-muted">{title}</figcaption>
      <div
        role="group"
        aria-label={title}
        tabIndex={0}
        className="max-h-96 overflow-y-auto rounded-md border border-line bg-panel py-2"
      >
        {lines.map((line, index) => {
          const changed = index >= start && index < end
          return (
            <div
              key={index}
              className={`min-h-6 border-l-4 px-3 wrap-anywhere whitespace-pre-wrap ${
                changed ? 'border-accent bg-accent-soft' : 'border-transparent'
              }`}
            >
              {line}
            </div>
          )
        })}
      </div>
    </figure>
  )
}

/** Windows line endings are no difference: the server keeps those of the file. */
function linesOf(text: string) {
  return text.replace(/\r?\n$/, '').split(/\r?\n/)
}

/** The lines from the first to the last one that is different in `other`. */
function changedPart(lines: string[], other: string[]): [start: number, end: number] {
  const shorter = Math.min(lines.length, other.length)
  let start = 0
  while (start < shorter && lines[start] === other[start]) start++
  let same = 0
  while (same < shorter - start && lines.at(-1 - same) === other.at(-1 - same)) same++
  return [start, lines.length - same]
}
