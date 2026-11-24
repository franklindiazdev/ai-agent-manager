/** The conversations with an agent, and how live text joins what is stored. */
import { queryOptions } from '@tanstack/react-query'
import { api } from './api.ts'
import type { AppEvent } from './events.ts'
import { type Step, withChanges } from './steps.ts'

export interface Conversation {
  id: string
  created_at: string
  /** What the operator calls it. */
  title: string | null
  /** The beginning of the operator's first message. Empty before there is one. */
  preview: string
}

export interface Message {
  id: string
  author: 'operator' | 'agent' | 'system'
  body: string
  state: 'streaming' | 'done' | 'failed' | 'stopped'
  /** Only for `failed`. */
  error: string | null
  created_at: string
  /** What the agent did for this reply, in this order. */
  steps: Step[]
}

/** The most characters that the server accepts in a message. */
export const MESSAGE_LIMIT = 20_000

/** The most characters that the server accepts in a title. */
export const TITLE_LIMIT = 100

/** Newest first. */
export const conversationsQuery = (agentId: string) =>
  queryOptions({
    queryKey: ['conversations', agentId],
    queryFn: () => api<Conversation[]>('GET', `/api/agents/${agentId}/conversations`),
  })

/** Oldest first. The order is that of the server, which the times do not show. */
export const messagesQuery = (conversationId: string) =>
  queryOptions({
    queryKey: ['messages', conversationId],
    queryFn: async () => {
      const path = `/api/conversations/${conversationId}/messages`
      const messages = await api<(Omit<Message, 'steps'> & { steps?: Step[] })[]>('GET', path)
      // A server that is older than this page sends no steps.
      return messages.map((message) => ({ ...message, steps: message.steps ?? [] }))
    },
  })

type Part = Extract<AppEvent, { type: 'chat.delta' }>
type StepChange = Extract<AppEvent, { type: 'chat.step' }>

/** What has arrived of one reply. */
export interface Arrived {
  message_id: string
  /** In the order in which they arrived. */
  parts: Pick<Part, 'offset' | 'text'>[]
  /** Each step as it was in its last event. */
  steps: Step[]
}

function ofReply(message_id: string, arrived: Arrived | undefined): Arrived {
  return arrived?.message_id === message_id ? arrived : { message_id, parts: [], steps: [] }
}

/** `arrived` with one more part. A part of another reply begins again. */
export function withPart(
  arrived: Arrived | undefined,
  { message_id, offset, text }: Part,
): Arrived {
  const before = ofReply(message_id, arrived)
  return { ...before, parts: [...before.parts, { offset, text }] }
}

/** `arrived` with a step that has begun or changed, also of another reply. */
export function withStep(arrived: Arrived | undefined, { message_id, step }: StepChange): Arrived {
  const before = ofReply(message_id, arrived)
  const known = before.steps.some(({ id }) => id === step.id)
  const steps = known
    ? before.steps.map((other) => (other.id === step.id ? step : other))
    : [...before.steps, step]
  return { ...before, steps }
}

/**
 * The messages as the page shows them: what was fetched last, and behind it the
 * parts that follow, with the steps that have changed. Because all of these are
 * kept, it does not matter which of them arrived before a fetch, during it or
 * after it.
 *
 * `missing` says that there is text between the two that the page does not
 * have, or that the message is unknown. Then the messages must be fetched again.
 */
export function join(
  stored: Message[] | undefined,
  arrived: Arrived | undefined,
): { messages: Message[] | undefined; missing: boolean } {
  if (!arrived) return { messages: stored, missing: false }
  const reply = stored?.find((message) => message.id === arrived.message_id)
  if (!stored || !reply) return { messages: stored, missing: true }
  // What is stored at the end can be different from the parts, and it counts.
  if (reply.state !== 'streaming') return { messages: stored, missing: false }

  let { body } = reply
  let missing = false
  for (const { offset, text } of arrived.parts) {
    if (offset > body.length) {
      missing = true
      break
    }
    // Otherwise the page has this part already.
    if (offset === body.length) body += text
  }
  const steps = withChanges(reply.steps, arrived.steps)
  const messages = stored.map((message) =>
    message === reply ? { ...reply, body, steps } : message,
  )
  return { messages, missing }
}
