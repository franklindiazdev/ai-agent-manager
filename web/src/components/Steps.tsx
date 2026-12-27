import { useQuery } from '@tanstack/react-query'
import { memo, useEffect, useId, useState } from 'react'
import { useLost } from '../events.ts'
import { useKept } from '../kept.ts'
import {
  MOST_SSH_USES,
  MOST_VISITS,
  type Step,
  type StepDetail,
  duration,
  hasEnded,
  stepQuery,
  visible,
  visibleOutput,
} from '../steps.ts'
import { Fallback } from './Fallback.tsx'
import { LoadProblem, count } from './ui.tsx'

const WORDS = {
  command: {
    did: 'Ran',
    input: 'Command',
    output: 'Output',
    waiting:
      'The commands of an agent run one after the other. This one starts when those before it ' +
      'have ended and its folders are checked.',
    running: 'The output is shown when the command has ended.',
  },
  page: {
    did: 'Read',
    input: 'Address',
    output: 'Text',
    waiting:
      'At most 4 pages of a reply are read at the same time. This one starts when there is a ' +
      'place for it.',
    running: 'The text is shown when the page has been read.',
  },
  search: {
    did: 'Searched',
    input: 'Search',
    output: 'Results',
    waiting: 'This search has not started yet.',
    running: 'The results are shown when the search has ended.',
  },
}

/** Keeps what gets the focus from being behind the tabs or the composer. */
const IN_VIEW = 'scroll-mt-[calc(4rem+var(--notice,0rem))] scroll-mb-48'

/**
 * What an agent did at one place of a reply, with a line for each step. The text of
 * an agent can look like such a line, but it cannot have this frame with its mark.
 */
export function Steps({ steps }: { steps: Step[] }) {
  return (
    <div className="relative -mx-2 mt-4 rounded-md border border-line px-2 pt-1.5 text-sm md:mx-0">
      <Mark />
      <ol aria-label="What the agent did">
        {steps.map((step) => (
          <Fallback
            key={step.id}
            instead={<li className="py-2 pl-5 text-problem">This step cannot be shown.</li>}
          >
            <Line step={step} />
          </Fallback>
        ))}
      </ol>
    </div>
  )
}

/** A window with a prompt, on the upper edge of the frame. */
function Mark() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 24 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      className="absolute -top-2 left-3 h-4 w-6 bg-page text-accent"
    >
      <rect x="3.75" y="1.75" width="16.5" height="12.5" rx="2" />
      <path d="m7.5 5.5 2.5 2.5-2.5 2.5M12.5 10.5h4" />
    </svg>
  )
}

/** Drawn again only if its step has changed, and not for each part of the text. */
const Line = memo(function Line({ step }: { step: Step }) {
  // Not in this component: with its place, a step can get into another list.
  const [open, keepOpen] = useKept<true>(`chat/open-step/${step.id}`)
  const { kind, state, reason, folders_left_out } = step
  // The site is what counts, and a phone has little room.
  const title = kind === 'page' ? step.title.replace(/^https:\/\//, '') : step.title
  return (
    <li>
      <button
        type="button"
        aria-expanded={open ?? false}
        onClick={() => keepOpen(open ? undefined : true)}
        className={`flex min-h-11 w-full items-center gap-2 rounded-md text-left hover:bg-accent-soft md:min-h-8 ${IN_VIEW}`}
      >
        <span aria-hidden="true" className="w-3 shrink-0 text-muted">
          {open ? '▾' : '▸'}
        </span>
        <span className="w-16 shrink-0 text-muted">{WORDS[kind].did}</span>
        <code className="min-w-0 flex-1 overflow-hidden whitespace-pre text-ellipsis">
          {visible(title)}
        </code>
        <Took step={step} />
        <Outcome step={step} />
      </button>
      {state === 'refused' && reason && (
        <p className="pb-2 pl-5 wrap-anywhere text-problem">{visible(reason)}</p>
      )}
      {folders_left_out.length > 0 && <LeftOut folders={folders_left_out} open={open ?? false} />}
      {open && <Detail step={step} />}
    </li>
  )
})

/**
 * Why a command had to do without some folders. It ran all the same, so this does not look
 * like a problem of the step. Every command of a reply can have it, so it is one line
 * until the step is open, and ends with `…` if there is more.
 */
function LeftOut({ folders, open }: { folders: string[]; open: boolean }) {
  const reasons = folders.map(visible)
  if (!open) {
    const what = reasons.length > 1 ? `${reasons.length} folders` : 'Folder'
    return <p className="truncate pb-2 pl-5">{`${what} left out: ${reasons.join(' ')}`}</p>
  }
  return reasons.map((reason, index) => (
    <p key={index} className="pb-2 pl-5 wrap-anywhere">
      {`Folder left out: ${reason}`}
    </p>
  ))
}

/** How long a step took, or has been running. */
function Took({ step: { state, created_at, started_at, duration_ms } }: { step: Step }) {
  return (
    <span className="shrink-0 text-muted tabular-nums">
      {state === 'running' ? (
        <Clock since={Date.parse(started_at ?? created_at)} />
      ) : (
        duration_ms !== null && duration(duration_ms)
      )}
    </span>
  )
}

/** Counts the seconds, as long as there would be news of the end. */
function Clock({ since }: { since: number }) {
  const [now, setNow] = useState(Date.now)
  const lost = useLost()
  useEffect(() => {
    if (lost) return
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [lost])
  // The clock of the server can be another one, and be ahead.
  return duration(Math.max(0, now - since))
}

/** One word for how a step is. A page or a search that went well needs none. */
function Outcome({ step: { kind, state, exit_code } }: { step: Step }) {
  const wrong = state === 'failed' || state === 'refused'
  return (
    <span
      className={`shrink-0 text-right not-md:empty:hidden md:min-w-20 ${wrong ? 'text-problem' : 'text-muted'}`}
    >
      {state === 'done' && kind === 'command' && 'OK'}
      {state === 'failed' && (exit_code === null ? 'failed' : `failed (${exit_code})`)}
      {(state === 'waiting' || state === 'refused' || state === 'stopped') && state}
    </span>
  )
}

/** What is below the line of an open step. */
function Detail({ step }: { step: Step }) {
  const { data, error, refetch } = useQuery(stepQuery(step))
  return (
    <div className="mb-2 ml-1.5 space-y-3 border-l-2 border-line py-1 pl-3">
      {data ? (
        <Content detail={data} step={step} />
      ) : error ? (
        <LoadProblem error={error} retry={() => void refetch()} />
      ) : (
        <p className="text-muted">Loading…</p>
      )}
    </div>
  )
}

/** `step` can be newer than `detail`, which is only fetched again after its end. */
function Content({ detail, step }: { detail: StepDetail; step: Step }) {
  const { kind, state, input, output, characters_left_out, visits, ssh } = detail
  const words = WORDS[kind]
  const reason = step.state === 'refused' ? null : step.reason
  return (
    <>
      <Block label={words.input} text={visible(input)} />
      {output && (
        <Block
          label={words.output}
          note={
            !!characters_left_out &&
            `${count(characters_left_out)} characters were left out in the middle of the ${words.output.toLowerCase()}.`
          }
          text={visibleOutput(output)}
        />
      )}
      {(step.state === 'waiting' || step.state === 'running') && (
        <p className="text-muted">{words[step.state]}</p>
      )}
      {!output && hasEnded(detail) && state !== 'refused' && (
        <p className="text-muted">No {words.output.toLowerCase()}.</p>
      )}
      {reason && <p className="wrap-anywhere text-problem">{visible(reason)}</p>}
      {visits.length > 0 && (
        <div>
          <p className="text-muted">Sites</p>
          <ul aria-label="Sites" tabIndex={0} className={`max-h-[24lh] overflow-y-auto ${IN_VIEW}`}>
            {visits.map(({ target, refused }, index) => (
              <li key={index} className="wrap-anywhere">
                <code>{visible(target)}</code>
                {refused && <span className="text-problem"> refused: {visible(refused)}</span>}
              </li>
            ))}
          </ul>
          {visits.length >= MOST_VISITS && (
            <p className="mt-1 text-muted">There may be more. Only {MOST_VISITS} are kept.</p>
          )}
        </div>
      )}
      {ssh.length > 0 && (
        <div>
          <p className="text-muted">SSH</p>
          <ul aria-label="SSH" tabIndex={0} className={`max-h-[24lh] overflow-y-auto ${IN_VIEW}`}>
            {ssh.map(({ login, refused }, index) => (
              <li key={index} className="wrap-anywhere">
                {login && <code>{visible(login)}</code>}
                {refused && (
                  <span className="text-problem">
                    {login && ' '}refused: {visible(refused)}
                  </span>
                )}
              </li>
            ))}
          </ul>
          {ssh.length >= MOST_SSH_USES && (
            <p className="mt-1 text-muted">There may be more. Only {MOST_SSH_USES} are kept.</p>
          )}
        </div>
      )}
    </>
  )
}

/**
 * A text of any length. It has at most 24 lines on the page, and scrolls. What the app
 * has to say about it is above it, because the text itself can say anything.
 */
function Block({ label, note, text }: { label: string; note?: string | false; text: string }) {
  const id = useId()
  const noteId = useId()
  return (
    <div>
      <p id={id} className="mb-1 text-muted">
        {label}
      </p>
      {note && (
        <p id={noteId} className="mb-1">
          {note}
        </p>
      )}
      {/* With the focus, the keys scroll it. */}
      <pre
        role="group"
        aria-labelledby={id}
        aria-describedby={note ? noteId : undefined}
        tabIndex={0}
        className={`max-h-[calc(24lh+1.5rem)] overflow-y-auto rounded-md border border-line bg-panel p-3 font-mono wrap-anywhere whitespace-pre-wrap ${IN_VIEW}`}
      >
        {text}
      </pre>
    </div>
  )
}
