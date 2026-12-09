import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  type ReactNode,
  type RefObject,
  useEffect,
  useEffectEvent,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from 'react'
import { type System, systemQuery } from '../access.ts'
import { api, hasCode } from '../api.ts'
import { fetchAgain, useEvents } from '../events.ts'
import { type StoredFile, changeFiles, filesQuery, markFile, obstacle } from '../files.ts'
import { useRequest } from '../request.ts'
import { type Section, isOfSection } from '../section.ts'
import { visibleName } from '../steps.ts'
import {
  type Answer,
  type Chosen,
  type Upload,
  hasRow,
  isRunning,
  useUploads,
} from '../uploads.ts'
import { Fallback } from './Fallback.tsx'
import {
  Button,
  LoadProblem,
  ONE_AT_A_TIME,
  Problem,
  Question,
  Time,
  buttonLook,
  sizeOf,
  useRow,
} from './ui.tsx'

/** The files of a section, and the way to add some. */
export function FilesPart({
  section,
  readOnly = false,
}: {
  section: Section
  readOnly?: boolean
}) {
  const client = useQueryClient()
  const query = filesQuery(section)
  const { data: files, error, refetch } = useQuery(query)
  const { data: system } = useQuery(systemQuery)
  const { uploads, secret, setSecret, add, answer } = useUploads(section, files)
  const rows = uploads.filter((upload) => hasRow(upload, files))

  useEvents((event) => {
    if (event.type === 'file.changed' && isOfSection(section, event.agent_id)) {
      fetchAgain(client, query.queryKey)
    }
  })

  return (
    <div className="space-y-8" {...ONE_AT_A_TIME}>
      {/* What was not uploaded when the agent was archived still says why. */}
      {(!readOnly || rows.length > 0) && (
        <section className="space-y-3">
          <h2 tabIndex={-1} className="sr-only">
            Upload
          </h2>
          {!readOnly && (
            <Chooser section={section} secret={secret} onSecret={setSecret} onChoose={add} />
          )}
          <p role="status" className="sr-only">
            {summary(uploads)}
          </p>
          <ul
            aria-label="Uploads"
            className="divide-y divide-line border-y border-line empty:hidden"
          >
            {rows.map((upload) => (
              <UploadRow
                key={upload.id}
                upload={upload}
                onAnswer={(given) => answer(upload, given)}
              />
            ))}
          </ul>
        </section>
      )}
      <section className="space-y-4">
        <h2 tabIndex={-1} className="sr-only">
          Files
        </h2>
        {!files && !error && <p className="text-muted">Loading the files…</p>}
        {files?.length === 0 && <p className="text-muted">There are no files yet.</p>}
        <ul aria-label="Files" className="divide-y divide-line border-y border-line empty:hidden">
          {files?.map((file) => (
            <Fallback
              key={file.id}
              instead={
                <li tabIndex={-1} className="py-3 wrap-anywhere">
                  <Name of={file} />
                </li>
              }
            >
              <Row
                file={file}
                section={section}
                system={system}
                isKey={uploads.some(({ isKey, storedId }) => isKey && storedId === file.id)}
                readOnly={readOnly}
              />
            </Fallback>
          ))}
        </ul>
        {error && <LoadProblem error={error} retry={() => void refetch()} />}
      </section>
    </div>
  )
}

/**
 * A name of a file can say anything. Its direction does not reach what is around it, and
 * two names that are not the same do not look so because of spaces.
 */
function Name({ of: { name }, id }: { of: { name: string }; id?: string }) {
  return (
    <bdi id={id} className="font-medium wrap-anywhere whitespace-pre-wrap">
      {visibleName(name)}
    </bdi>
  )
}

/** What a file is called, and whether it is secret. */
function Title({ of, id, secret }: { of: { name: string }; id: string; secret: boolean }) {
  return (
    <p>
      <Name of={of} id={id} />
      {secret && (
        <>
          {' '}
          <span className="ml-1 rounded-sm border border-control px-1.5 text-sm">Secret</span>
        </>
      )}
    </p>
  )
}

function Added({ by: { author, author_name, saved_at } }: { by: StoredFile }) {
  return (
    <>
      added by {author === 'operator' ? 'you' : author_name}, <Time at={saved_at} />
    </>
  )
}

/** The button for uploads. Files can also be dropped anywhere on the page. */
function Chooser({
  section,
  secret,
  onSecret,
  onChoose,
}: {
  section: Section
  secret: boolean
  onSecret: (secret: boolean) => void
  onChoose: (chosen: Chosen[]) => void
}) {
  const input = useRef<HTMLInputElement>(null)
  const hintId = useId()
  const dragging = useDrop(onChoose)
  return (
    <div>
      {/* First, because an upload begins as soon as files are chosen. */}
      <label className="flex min-h-11 items-center gap-2">
        <input
          type="checkbox"
          className="size-4 shrink-0 accent-accent"
          checked={secret}
          onChange={(event) => onSecret(event.target.checked)}
        />
        Secret: agents only see its name
      </label>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <Button look="primary" aria-describedby={hintId} onClick={() => input.current?.click()}>
          Upload
        </Button>
        <p className="text-sm text-muted">You can also drop files on this page.</p>
      </div>
      <input
        ref={input}
        type="file"
        multiple
        hidden
        onChange={({ target }) => {
          const chosen = [...(target.files ?? [])].map((file) => ({ name: file.name, file }))
          // So that the same file can be chosen again.
          target.value = ''
          onChoose(chosen)
        }}
      />
      <p id={hintId} className="mt-2 text-sm wrap-anywhere text-muted">
        {section === 'general'
          ? 'Every agent can read these files, and what they read is sent to Claude. '
          : `${section.agent.name} can read these files, and what it reads is sent to Claude. `}
        Mark keys and passwords as secret.
        {section !== 'general' &&
          ' It can also change and delete the files here, so do not keep your only copy here.'}
      </p>
      {dragging && (
        <div className="pointer-events-none fixed inset-2 z-30 flex items-center justify-center rounded-md border-2 border-dashed border-accent">
          <p className="rounded-md bg-accent px-4 py-2 font-medium text-on-accent">
            {/* The box can be out of view. */}
            Drop files to upload them{secret && ' as secret'}
          </p>
        </div>
      )}
    </div>
  )
}

/**
 * Takes files that are dropped anywhere on the page. Without this, the browser would
 * open one in its place. Returns whether some are being held over it.
 */
function useDrop(onDrop: (chosen: Chosen[]) => void) {
  const [dragging, setDragging] = useState(false)
  const dropped = useEffectEvent(onDrop)
  useEffect(() => {
    const hasFiles = ({ dataTransfer }: DragEvent) => dataTransfer?.types.includes('Files')
    const over = (event: DragEvent) => {
      if (!hasFiles(event)) return
      event.preventDefault()
      setDragging(true)
    }
    const leave = ({ relatedTarget }: DragEvent) => {
      // Otherwise they are over another part of the page.
      if (!relatedTarget) setDragging(false)
    }
    const drop = (event: DragEvent) => {
      if (!hasFiles(event)) return
      event.preventDefault()
      setDragging(false)
      dropped(chosenFrom(event.dataTransfer!))
    }
    window.addEventListener('dragover', over)
    window.addEventListener('dragleave', leave)
    window.addEventListener('drop', drop)
    return () => {
      window.removeEventListener('dragover', over)
      window.removeEventListener('dragleave', leave)
      window.removeEventListener('drop', drop)
    }
  }, [])
  return dragging
}

/** Read it at once. After the event, it is empty. */
function chosenFrom({ items }: DataTransfer): Chosen[] {
  return [...items].flatMap((item) => {
    const entry = item.webkitGetAsEntry()
    if (entry?.isDirectory) return { name: entry.name }
    const file = item.getAsFile()
    return file ? { name: file.name, file } : []
  })
}

/** What a screen reader is told when something has changed. */
function summary(uploads: Upload[]) {
  const say = (what: string, about: Upload[]) => {
    const [first] = about
    if (!first) return []
    return `${what}: ${about.length === 1 ? visibleName(first.name) : `${about.length} files`}.`
  }
  const done = uploads.filter(({ state }) => state === 'done')
  const running = uploads.filter(isRunning)
  return [
    // With those that are done, so that it is told once and not after each file.
    running.length > 0 ? say('Uploading', [...running, ...done]) : say('Uploaded', done),
    say('Not uploaded', uploads.filter(({ state }) => state === 'failed')),
    say('Needs an answer', uploads.filter(({ state }) => state === 'taken')),
    say('Looks like a key, so agents cannot read it', uploads.filter(({ isKey }) => isKey)),
  ]
    .flat()
    .join(' ')
}

const STATES = {
  waiting: 'Waiting',
  sending: 'Uploading…',
  taken: null,
  done: 'Uploaded',
  failed: null,
}

function UploadRow({
  upload,
  onAnswer,
}: {
  upload: Upload
  onAnswer: (answer: Answer) => void
}) {
  const { state, secret, marked, old, changed, error } = upload
  const row = useRow()
  const id = useId()
  const answers = (answer: Answer, text: string) => (
    <Button
      onClick={() => {
        // The buttons are about to go. A row that goes, too, passes it on.
        row.current?.focus()
        onAnswer(answer)
      }}
    >
      {text}
    </Button>
  )
  return (
    <li ref={row} tabIndex={-1} className="space-y-2 py-2">
      <div className="flex flex-wrap items-baseline justify-between gap-x-4">
        <Title of={upload} id={id} secret={secret} />
        <span className="text-sm text-muted">
          {STATES[state]}
          {state === 'sending' && marked && ', then marked as secret'}
        </span>
      </div>
      <Problem error={error ?? null} />
      {state === 'taken' && old && (
        <div role="group" aria-labelledby={`${id} ${id}-question`} className="space-y-3">
          <div id={`${id}-question`}>
            <p>
              There is already a file with this name.
              {changed && ' It was changed since you were asked.'}
            </p>
            <p className="text-sm wrap-anywhere text-muted">
              It was <Added by={old} />.
              {old.secret && ' It is secret, and the new one will be, too.'}
            </p>
          </div>
          <div className="flex flex-wrap gap-x-5 gap-y-2">
            {answers('replace', 'Replace')}
            {answers('keep both', 'Keep both')}
            {answers('skip', 'Skip')}
          </div>
        </div>
      )}
    </li>
  )
}

function Row({
  file,
  section,
  system,
  isKey,
  readOnly,
}: {
  file: StoredFile
  section: Section
  system: System | undefined
  /** Whether it was just uploaded, and looks like a key. */
  isKey: boolean
  readOnly: boolean
}) {
  const client = useQueryClient()
  const { id, size, secret, saved_at, missing } = file
  const nameId = useId()
  /** The version that the question is about. Another one was not asked about. */
  const [asking, setAsking] = useState<string>()
  /** What gets the focus when it appears, because the button that has it goes. */
  const [next, setNext] = useState<'question' | 'delete'>()

  const mark = useRequest(
    `files/secret/${id}`,
    (secret: boolean) => markFile(id, secret),
    (marked) =>
      changeFiles(client, section, (files) => files.map((one) => (one.id === id ? marked : one))),
  )
  const remove = useRequest(
    `files/delete/${id}`,
    async (_version: string) => {
      try {
        await api<void>('DELETE', `/api/files/${id}`)
      } catch (error) {
        // Then somebody else has deleted it.
        if (!hasCode(error, 'not_found')) throw error
      }
    },
    () => changeFiles(client, section, (files) => files.filter((one) => one.id !== id)),
  )
  const row = useRow()
  /** What the operator has done here last with the mark of this version. */
  const marked = mark.output?.saved_at === saved_at ? mark.output : undefined

  const actions = () => {
    const error = remove.input === saved_at ? remove.error : null
    if (asking === saved_at || remove.busy || error) {
      return (
        <KeepsFocus row={row}>
          <Question
            text="Delete this file? This cannot be undone."
            about={nameId}
            autoFocus={next === 'question'}
            busy={remove.busy}
            error={error}
            onDelete={() => remove.run(saved_at)}
            onCancel={() => {
              setNext('delete')
              setAsking(undefined)
              remove.reset()
            }}
          />
        </KeepsFocus>
      )
    }
    return (
      <>
        <Problem error={mark.error} />
        <div className="flex flex-wrap gap-x-5">
          {!missing && (
            // With `download`, a failure does not take the page away.
            <a
              href={`/api/files/${id}/content`}
              download
              aria-describedby={nameId}
              className={buttonLook('quiet')}
            >
              Download
            </a>
          )}
          {!readOnly && (
            <>
              <Button
                look="quiet"
                aria-describedby={nameId}
                off={mark.busy}
                onClick={() => mark.run(!secret)}
              >
                {secret ? 'Let agents read it' : 'Mark as secret'}
              </Button>
              <Button
                look="quiet"
                aria-describedby={nameId}
                autoFocus={next === 'delete'}
                off={mark.busy}
                onClick={() => {
                  setNext('question')
                  setAsking(saved_at)
                }}
              >
                Delete
              </Button>
            </>
          )}
        </div>
      </>
    )
  }

  return (
    <li ref={row} tabIndex={-1} className="space-y-1 py-3">
      <Title of={file} id={nameId} secret={secret} />
      <p className="text-sm wrap-anywhere text-muted">
        {sizeOf(size)}, <Added by={file} />
      </p>
      {/* The operator's own mark needs no reason. */}
      {secret && isKey && !marked && (
        <Remark>This looks like a key, so agents cannot read it.</Remark>
      )}
      {missing && <Remark>The content of this file is missing.</Remark>}
      {!secret && !missing && <Remark>{obstacle(file, system)}</Remark>}
      {!readOnly && (
        <div role="status">
          {secret && marked?.secret && (
            <Remark>What agents have read before stays in their conversations.</Remark>
          )}
        </div>
      )}
      {actions()}
    </li>
  )
}

/** For what can go by itself. If it has the focus then, that goes to the row around it. */
function KeepsFocus({
  row,
  children,
}: {
  row: RefObject<HTMLElement | null>
  children: ReactNode
}) {
  const here = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    const element = here.current!
    return () => {
      if (element.contains(document.activeElement)) row.current?.focus({ preventScroll: true })
    }
  }, [])
  return <div ref={here}>{children}</div>
}

/** What the operator should know about a file. */
function Remark({ children }: { children: ReactNode }) {
  return children && <p className="text-sm wrap-anywhere">{children}</p>
}
