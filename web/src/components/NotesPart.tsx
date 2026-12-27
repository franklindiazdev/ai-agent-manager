import { useInfiniteQuery, useQueryClient } from '@tanstack/react-query'
import { useId, useState } from 'react'
import { api, hasCode } from '../api.ts'
import { fetchAgain, useEvents } from '../events.ts'
import { dropSent, useKept } from '../kept.ts'
import { NOTE_LIMIT, type Note, beginningOf, notesQuery, putNote } from '../notes.ts'
import { useRequest } from '../request.ts'
import { type Section, isOfSection, sectionKey, sectionPath } from '../section.ts'
import { Fallback } from './Fallback.tsx'
import { Markdown } from './Markdown.tsx'
import {
  type AnswerProps,
  Button,
  FIELD_LOOK,
  Field,
  LoadProblem,
  ONE_AT_A_TIME,
  Problem,
  Question,
  Time,
  TooLong,
  isTooLong,
  useRow,
} from './ui.tsx'

/** The notes of a section, and a form for a new one. */
export function NotesPart({
  section,
  readOnly = false,
}: {
  section: Section
  readOnly?: boolean
}) {
  const client = useQueryClient()
  const query = notesQuery(section)
  const {
    data: notes,
    error,
    refetch,
    hasNextPage,
    isFetchingNextPage,
    fetchNextPage,
  } = useInfiniteQuery(query)

  useEvents((event) => {
    if (event.type === 'note.changed' && isOfSection(section, event.agent_id)) {
      fetchAgain(client, query.queryKey)
    }
  })

  return (
    <div className="space-y-8" {...ONE_AT_A_TIME}>
      {!readOnly && <NewNote key={sectionKey(section)} section={section} />}
      <section className="space-y-4">
        <h2 tabIndex={-1} className="sr-only">
          Notes
        </h2>
        {!notes && !error && <p className="text-muted">Loading the notes…</p>}
        {notes?.length === 0 && <p className="text-muted">There are no notes yet.</p>}
        <ul aria-label="Notes" className="divide-y divide-line border-y border-line empty:hidden">
          {notes?.map((note) => (
            <Fallback
              key={note.id}
              instead={
                <li tabIndex={-1} className="py-4 wrap-anywhere whitespace-pre-wrap">
                  {note.body}
                </li>
              }
            >
              <Row note={note} section={section} readOnly={readOnly} />
            </Fallback>
          ))}
        </ul>
        {error && <LoadProblem error={error} retry={() => void refetch()} />}
        {hasNextPage && (
          <Button off={isFetchingNextPage} onClick={() => void fetchNextPage()}>
            Show older notes
          </Button>
        )}
      </section>
    </div>
  )
}

function NewNote({ section }: { section: Section }) {
  const client = useQueryClient()
  const key = sectionKey(section)
  const textKey = `typed/notes/${key}`
  const [text = '', keepText] = useKept<string>(textKey)
  const add = useRequest(
    `notes/${key}/add`,
    (body: string) => api<Note>('POST', `${sectionPath(section)}/notes`, { body }),
    (_, body) => {
      dropSent(textKey, body)
      fetchAgain(client, notesQuery(section).queryKey)
    },
  )
  const reader = section === 'general' ? 'Every agent' : section.agent.name
  return (
    <form
      className="space-y-3"
      onSubmit={(event) => {
        event.preventDefault()
        add.run(text)
      }}
    >
      <Field label="New note" hint={`${reader} can read it.`}>
        {(field) => (
          <textarea
            {...field}
            rows={2}
            className={`${FIELD_LOOK} field-sizing-content max-h-60`}
            value={text}
            onChange={(event) => keepText(event.target.value)}
          />
        )}
      </Field>
      <TooLong what="note" text={text} limit={NOTE_LIMIT} />
      <Problem error={add.error} />
      <Button
        type="submit"
        look="primary"
        off={add.busy || !text.trim() || isTooLong(text, NOTE_LIMIT)}
      >
        Add note
      </Button>
    </form>
  )
}

type Change = { mark: Note['mark']; now?: string }

function Row({
  note,
  section,
  readOnly,
}: {
  note: Note
  section: Section
  readOnly: boolean
}) {
  const client = useQueryClient()
  const { id, author, author_name, body, mark, marked_by, marked_at, created_at } = note
  // In its own section, an agent also marks what the operator wrote. In General, it
  // marks only its own notes.
  const markingAgent = section === 'general' ? author_name : section.agent.name
  /** For a screen reader, which would otherwise read all of a long note at each button. */
  const beginning = beginningOf(body)
  const aboutId = useId()

  /** How it is now. There is a form for it from the click until it is marked. */
  const [now, keepNow] = useKept<string>(
    `typed/notes/${sectionKey(section)}/now/${id}`,
  )
  const [asking, setAsking] = useState(false)
  /** What gets the focus when it appears, because the button that has it goes. */
  const [next, setNext] = useState<'now' | 'outdated' | 'toggle' | 'question' | 'delete'>()

  const change = useRequest(
    `notes/mark/${id}`,
    (change: Change) => api<Note>('POST', `/api/notes/${id}/mark`, change),
    (marked) => {
      keepNow()
      putNote(client, section, id, marked)
    },
  )
  const remove = useRequest(
    `notes/delete/${id}`,
    async () => {
      try {
        await api<void>('DELETE', `/api/notes/${id}`)
      } catch (error) {
        // Then somebody else has deleted it.
        if (!hasCode(error, 'not_found')) throw error
      }
    },
    () => {
      keepNow()
      putNote(client, section, id, { deleted: true })
    },
  )

  const row = useRow()

  const actions = () => {
    if (now !== undefined) {
      return (
        <Outdate
          about={aboutId}
          now={now}
          onNow={keepNow}
          autoFocus={next === 'now'}
          busy={change.busy}
          error={change.error}
          onMark={() => {
            setNext('toggle')
            change.run({ mark: 'outdated', ...(now.trim() && { now }) })
          }}
          onCancel={() => {
            setNext('outdated')
            keepNow()
            change.reset()
          }}
        />
      )
    }
    if (asking || remove.busy || remove.error) {
      return (
        <Question
          text="Delete this note? This cannot be undone."
          about={aboutId}
          autoFocus={next === 'question'}
          busy={remove.busy}
          error={remove.error}
          onDelete={() => remove.run(undefined)}
          onCancel={() => {
            setNext('delete')
            setAsking(false)
            remove.reset()
          }}
        />
      )
    }
    return (
      <>
        <Problem error={change.error} />
        <div className="flex flex-wrap gap-x-5">
          {!mark && (
            <Button
              look="quiet"
              aria-describedby={aboutId}
              autoFocus={next === 'outdated'}
              off={change.busy}
              onClick={() => {
                setNext('now')
                keepNow('')
                change.reset()
              }}
            >
              Mark as outdated
            </Button>
          )}
          {/* One button, so that it keeps the focus. */}
          <Button
            key="toggle"
            look="quiet"
            aria-describedby={aboutId}
            autoFocus={next === 'toggle'}
            off={change.busy}
            onClick={() => change.run({ mark: mark ? null : 'wrong' })}
          >
            {mark ? 'Remove the mark' : 'Mark as wrong'}
          </Button>
          <Button
            key="delete"
            look="quiet"
            aria-describedby={aboutId}
            autoFocus={next === 'delete'}
            off={change.busy}
            onClick={() => {
              setNext('question')
              setAsking(true)
            }}
          >
            Delete
          </Button>
        </div>
      </>
    )
  }

  const Body = mark === 'wrong' ? 'del' : 'div'
  return (
    <li ref={row} tabIndex={-1} className="space-y-2 py-4">
      <p className="text-sm wrap-anywhere text-muted">
        <span className="font-medium text-ink">{author === 'operator' ? 'You' : author_name}</span>{' '}
        <Time at={created_at} />
        {mark === 'wrong' && (
          <span className="ml-3 font-medium text-problem">Marked as wrong</span>
        )}
        {mark === 'outdated' && (
          <span className="ml-3 font-medium text-ink">
            Outdated since {marked_at && <Time at={marked_at} />}, marked by{' '}
            {marked_by === 'operator' ? 'you' : markingAgent}
          </span>
        )}
      </p>
      <Body id={beginning ? undefined : aboutId} className={mark ? 'block text-muted' : undefined}>
        <Markdown text={body} />
      </Body>
      {beginning && (
        <p id={aboutId} hidden>
          {beginning}
        </p>
      )}
      {!readOnly && actions()}
    </li>
  )
}

/** Marks a note as outdated. What the operator writes here becomes a new note. */
function Outdate({
  about,
  now,
  onNow,
  onMark,
  autoFocus,
  busy,
  error,
  onCancel,
}: AnswerProps & {
  /** The id of what says which note it is. */
  about: string
  now: string
  onNow: (now: string) => void
  onMark: () => void
}) {
  return (
    <form
      className="space-y-3"
      onSubmit={(event) => {
        event.preventDefault()
        onMark()
      }}
    >
      <Field label="How is it now? (optional)" hint="This becomes a new note.">
        {(field) => (
          <textarea
            {...field}
            rows={2}
            autoFocus={autoFocus}
            readOnly={busy}
            className={`${FIELD_LOOK} field-sizing-content max-h-60`}
            value={now}
            onChange={(event) => onNow(event.target.value)}
          />
        )}
      </Field>
      <TooLong what="note" text={now} limit={NOTE_LIMIT} />
      <Problem error={error} />
      <div className="flex flex-wrap gap-x-5 gap-y-2">
        <Button
          type="submit"
          look="primary"
          aria-describedby={about}
          off={busy || isTooLong(now, NOTE_LIMIT)}
        >
          Mark as outdated
        </Button>
        <Button look="plain" off={busy} onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  )
}
