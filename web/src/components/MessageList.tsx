import { memo, useId } from 'react'
import type { Message } from '../chat.ts'
import { useLost } from '../events.ts'
import { hasEnded, pieces } from '../steps.ts'
import { Fallback } from './Fallback.tsx'
import { Markdown } from './Markdown.tsx'
import { Steps } from './Steps.tsx'
import { Button, Notice, Time } from './ui.tsx'

interface Props {
  messages: Message[]
  agentName: string
  /** Sends the text of a message again. Without it, there is no Retry. */
  onRetry?: ((text: string) => void) | undefined
  retryOff?: boolean
}

const AS_WRITTEN = 'wrap-anywhere whitespace-pre-wrap'

/** The messages of a conversation, in the order in which they are given. */
export function MessageList({ messages, agentName, onRetry, retryOff = false }: Props) {
  // The message whose reply has failed, if nothing came after it.
  const last = messages.at(-1)
  const unanswered =
    last?.state === 'failed'
      ? messages.findLast((message) => message.author === 'operator')
      : undefined
  const ran = last?.steps.some(({ kind, state }) => kind === 'command' && state !== 'refused')
  const warning = useId()
  return (
    <div className="space-y-4">
      <ol aria-label="Messages" className="space-y-6">
        {messages.map((message) => (
          <Item key={message.id} message={message} agentName={agentName} />
        ))}
      </ol>
      {unanswered && onRetry && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
          <Button
            off={retryOff}
            aria-describedby={ran ? warning : undefined}
            onClick={() => onRetry(unanswered.body)}
          >
            Retry
          </Button>
          {ran && (
            <p id={warning} className="text-sm text-muted">
              This reply had run commands. The agent may run them again.
            </p>
          )}
        </div>
      )}
    </div>
  )
}

interface ItemProps {
  message: Message
  agentName: string
}

/** Drawn again only if its message has changed. */
const Item = memo(function Item(props: ItemProps) {
  return (
    <Fallback instead={<li className={AS_WRITTEN}>{props.message.body}</li>}>
      <Content {...props} />
    </Fallback>
  )
})

function Content({ message, agentName }: ItemProps) {
  const { author, body, created_at, steps } = message
  if (author === 'system') {
    return (
      <li>
        <Notice>{body}</Notice>
      </li>
    )
  }
  if (author === 'operator') {
    return (
      <li className="ml-auto w-fit max-w-[85%] rounded-md bg-accent-soft px-4 py-3">
        <Byline name="You" at={created_at} />
        <p className={AS_WRITTEN}>{body}</p>
      </li>
    )
  }
  return (
    <li className="space-y-2">
      <Byline name={agentName} at={created_at} />
      {pieces(body, steps).map((piece, index) =>
        typeof piece === 'string' ? (
          // Texts and steps take turns, so this counts the texts. An empty line
          // separates each from the one before it.
          piece.trim() && (
            <Markdown key={Math.floor(index / 2)} text={piece.replace(/^\n+/, '')} />
          )
        ) : (
          <Steps key={piece[0]!.id} steps={piece} />
        ),
      )}
      <End message={message} />
    </li>
  )
}

function Byline({ name, at }: { name: string; at: string }) {
  return (
    <p className="mb-1 text-sm wrap-anywhere text-muted">
      <span className="font-medium text-ink">{name}</span> <Time at={at} />
    </p>
  )
}

/** What there is to say about a reply below its text. */
function End({ message: { state, body, error, steps } }: { message: Message }) {
  const empty = !body.trim()
  switch (state) {
    case 'streaming':
      return <Streaming writing={!empty && steps.every(hasEnded)} />
    case 'done':
      return empty && <p className="text-muted">The agent finished without a reply.</p>
    case 'stopped':
      return <p className="text-muted">This reply was stopped.</p>
    case 'failed':
      // Not `Problem`, which would announce every old failure of a conversation.
      return (
        <p className="border-l-4 border-problem bg-panel px-3 py-2 wrap-anywhere text-problem">
          {error}
        </p>
      )
  }
}

function Streaming({ writing }: { writing: boolean }) {
  // The reply may have ended meanwhile.
  if (useLost()) return <p className="text-muted">Waiting for the connection…</p>
  return (
    <p className="flex items-center gap-2 text-muted">
      <span
        aria-hidden="true"
        className="size-2 rounded-full bg-accent motion-safe:animate-pulse"
      />
      {writing ? 'Writing…' : 'Working…'}
    </p>
  )
}
