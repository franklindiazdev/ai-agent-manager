import { useQuery, useQueryClient } from '@tanstack/react-query'
import { type MouseEvent, type ReactNode, useEffect, useMemo, useRef, useState } from 'react'
import { Link, Navigate, useLocation, useNavigate, useParams } from 'react-router'
import { type Agent, useAgent } from '../agents.ts'
import { api, hasCode } from '../api.ts'
import {
  type Arrived,
  type Conversation,
  type Message,
  TITLE_LIMIT,
  conversationsQuery,
  join,
  messagesQuery,
  withPart,
  withStep,
} from '../chat.ts'
import { Composer } from '../components/Composer.tsx'
import { MessageList } from '../components/MessageList.tsx'
import {
  type AnswerProps,
  Button,
  FIELD_LOOK,
  Field,
  LoadProblem,
  Notice,
  ONE_AT_A_TIME,
  Problem,
  Question,
  Time,
  TooLong,
  buttonLook,
  isTooLong,
  useRow,
} from '../components/ui.tsx'
import { fetchAgain, useEvents, useLost } from '../events.ts'
import { dropSent, getKept, keep, keptUnder, useKept } from '../kept.ts'
import { usePaced } from '../paced.ts'
import { useRequest } from '../request.ts'

/** Stands for the id of a conversation that has no message yet. */
const NEW = 'new'

function chatPath(agentId: string, conversation = NEW) {
  return `/agents/${agentId}/chat/${conversation}`
}

/** Goes to the latest conversation of the agent, or to an empty one. */
export function LatestChat() {
  const agent = useAgent()
  const list = useQuery(conversationsQuery(agent.id))
  if (list.error) {
    return (
      <div className="column">
        <LoadProblem error={list.error} retry={() => void list.refetch()} />
      </div>
    )
  }
  // An older list is not enough: another tab may have begun a conversation.
  if (!list.data || !list.isFetchedAfterMount) {
    return (
      <div className="column">
        <Loading />
      </div>
    )
  }
  return <Navigate to={chatPath(agent.id, list.data[0]?.id)} replace />
}

/** All conversations with the agent, newest first. */
export function Conversations() {
  const agent = useAgent()
  const { data: conversations, error, refetch } = useConversations(agent)
  const { state } = useLocation()
  const heading = useRef<HTMLHeadingElement>(null)
  // The button that had the focus was on the page of the deleted conversation.
  useEffect(() => {
    if (state?.deleted) heading.current?.focus()
  }, [])
  return (
    <section className="column space-y-4" {...ONE_AT_A_TIME}>
      <h2 ref={heading} tabIndex={-1} className="text-lg font-semibold">
        Conversations
      </h2>
      {agent.state === 'archived' && <Archived agent={agent} />}
      {error && <LoadProblem error={error} retry={() => void refetch()} />}
      {!conversations && !error && <p className="text-muted">Loading the conversations…</p>}
      {conversations?.length === 0 && (
        <p className="text-muted">There are no conversations with this agent yet.</p>
      )}
      <ul
        aria-label="Conversations"
        className="divide-y divide-line border-y border-line empty:hidden"
      >
        {conversations?.map((conversation) => (
          <Row key={conversation.id} agent={agent} conversation={conversation} />
        ))}
      </ul>
    </section>
  )
}

/**
 * The conversations with the agent, also after one was renamed or deleted elsewhere.
 * What was typed as the title of one that is gone is dropped, because nothing shows
 * it any more.
 */
function useConversations(agent: Agent) {
  const client = useQueryClient()
  const query = conversationsQuery(agent.id)
  useEvents((event) => {
    if (event.type === 'conversation.changed' && event.agent_id === agent.id) {
      fetchAgain(client, query.queryKey)
    }
  })
  const list = useQuery(query)
  useEffect(() => {
    if (!list.data) return
    for (const id of keptUnder(titleKey(agent.id, ''))) {
      if (!list.data.some((one) => one.id === id)) keep(titleKey(agent.id, id))
    }
  }, [agent.id, list.data])
  return list
}

interface OneProps {
  agent: Agent
  conversation: Conversation
}

function Row({ agent, conversation }: OneProps) {
  const row = useRow()
  return (
    <li ref={row} tabIndex={-1} className="py-1">
      <Link
        to={chatPath(agent.id, conversation.id)}
        className="block px-3 pt-2 pb-1 hover:bg-accent-soft"
      >
        <span className="block text-sm text-muted">
          <Time at={conversation.created_at} />
        </span>{' '}
        <span className="line-clamp-2 wrap-anywhere">
          <Name conversation={conversation} />
        </span>
      </Link>
      <div className="px-3">
        <Actions agent={agent} conversation={conversation} />
      </div>
    </li>
  )
}

function Name({ conversation: { title, preview } }: { conversation: Conversation }) {
  return title || preview || <span className="text-muted">No messages yet</span>
}

/** Renames or deletes a conversation. Needs `ONE_AT_A_TIME` around it. */
function Actions({ agent, conversation }: OneProps) {
  const client = useQueryClient()
  const { id, title, preview } = conversation
  /** What the operator has written in the field, once it is not the old title. */
  const [typed, keepTyped] = useKept<string>(titleKey(agent.id, id))
  const [asking, setAsking] = useState<'title' | 'delete'>()
  /** What gets the focus when it appears, because the button that has it goes. */
  const [next, setNext] = useState<'title' | 'rename' | 'question' | 'delete'>()

  const rename = useRequest(
    `chat/title/${id}`,
    (title: string) => api<Conversation>('PUT', `/api/conversations/${id}/title`, { title }),
    (renamed) => {
      keepTyped()
      setAsking(undefined)
      const { queryKey } = conversationsQuery(agent.id)
      client.setQueryData(queryKey, (list) => list?.map((one) => (one.id === id ? renamed : one)))
      fetchAgain(client, queryKey)
    },
  )
  const remove = useDelete(agent, id)

  if (agent.state === 'archived') return null
  if (asking === 'delete' || remove.busy || remove.error) {
    return (
      <Question
        text="Delete this conversation, with its commands and their results? This cannot be undone. The agent keeps its notes and its files."
        autoFocus={next === 'question'}
        busy={remove.busy}
        error={remove.error}
        onDelete={() => remove.run(id)}
        onCancel={() => {
          setNext('delete')
          setAsking(undefined)
          remove.reset()
        }}
      />
    )
  }
  if (asking === 'title' || typed !== undefined || rename.busy || rename.error) {
    return (
      <Rename
        title={typed ?? title ?? preview}
        onTitle={keepTyped}
        autoFocus={next === 'title'}
        busy={rename.busy}
        error={rename.error}
        onSave={(title) => {
          setNext('rename')
          rename.run(title)
        }}
        onCancel={() => {
          setNext('rename')
          setAsking(undefined)
          keepTyped()
          rename.reset()
        }}
      />
    )
  }
  return (
    <div className="flex flex-wrap gap-x-5">
      <Button
        look="quiet"
        autoFocus={next === 'rename'}
        onClick={() => {
          setNext('title')
          setAsking('title')
        }}
      >
        Rename
      </Button>
      <Button
        look="quiet"
        autoFocus={next === 'delete'}
        onClick={() => {
          setNext('question')
          setAsking('delete')
        }}
      >
        Delete
      </Button>
    </div>
  )
}

function Rename({
  title,
  onTitle,
  onSave,
  autoFocus,
  busy,
  error,
  onCancel,
}: AnswerProps & {
  title: string
  onTitle: (title: string) => void
  onSave: (title: string) => void
}) {
  const field = useRef<HTMLInputElement>(null)
  // So that typing replaces it.
  useEffect(() => {
    if (autoFocus) field.current?.select()
  }, [])
  // As the server counts, which keeps one space between the words.
  const words = title.trim().replace(/\s+/g, ' ')
  return (
    <form
      className="space-y-3 py-1"
      onSubmit={(event) => {
        event.preventDefault()
        onSave(title)
      }}
      onKeyDown={(event) => {
        // The Escape that ends the composition of a character is part of typing.
        if (event.key === 'Escape' && !event.nativeEvent.isComposing && !busy) onCancel()
      }}
    >
      <Field label="Title" hint="An empty title brings back the start of the first message.">
        {(props) => (
          <input
            {...props}
            ref={field}
            autoFocus={autoFocus}
            autoComplete="off"
            enterKeyHint="done"
            readOnly={busy}
            className={FIELD_LOOK}
            value={title}
            onChange={(event) => onTitle(event.target.value)}
          />
        )}
      </Field>
      <TooLong what="title" text={words} limit={TITLE_LIMIT} />
      <Problem error={error} />
      <div className="flex flex-wrap gap-x-5 gap-y-2">
        <Button type="submit" look="primary" off={busy || isTooLong(words, TITLE_LIMIT)}>
          Save
        </Button>
        <Button look="plain" off={busy} onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  )
}

/** What is typed as the title of a conversation. */
const titleKey = (agentId: string, id: string) => `typed/title/${agentId}/${id}`
/** The text in the composer, which is one for each agent. */
const textKey = (agentId: string) => `typed/chat/${agentId}`
/** The conversation that was open when this text was typed. */
const typedInKey = (agentId: string) => `chat/${agentId}/typed-in`

/** Deletes a conversation, and all that this page has of it. Run it with its id. */
function useDelete(agent: Agent, id: string | undefined) {
  const client = useQueryClient()
  const navigate = useNavigate()
  return useRequest(
    `chat/delete/${id}`,
    async (id: string) => {
      try {
        await api<void>('DELETE', `/api/conversations/${id}`)
      } catch (error) {
        // Then somebody else has deleted it.
        if (!hasCode(error, 'not_found')) throw error
      }
    },
    (_, id) => {
      const all = chatPath(agent.id, 'all')
      if (isAt(chatPath(agent.id, id))) navigate(all, { replace: true, state: { deleted: true } })
      keep(titleKey(agent.id, id))
      if (getKept(typedInKey(agent.id)) === id) keep(textKey(agent.id))
      client.removeQueries(messagesQuery(id))
      const { queryKey } = conversationsQuery(agent.id)
      client.setQueryData(queryKey, (list) => list?.filter((one) => one.id !== id))
      fetchAgain(client, queryKey)
    },
  )
}

/** One conversation, or an empty one that begins with its first message. */
export function Chat() {
  const agent = useAgent()
  const navigate = useNavigate()
  const client = useQueryClient()
  const { conversation } = useParams()
  const id = conversation === NEW ? undefined : conversation
  const { messages, error, retry } = useMessages(id)
  const { data: conversations } = useConversations(agent)
  const known = conversations?.find((one) => one.id === id)
  // Without a connection, nobody knows whether a reply is being written. Then
  // sending is offered, and says why it does not work.
  const lost = useLost()
  const { goToBottom, stay, opening } = useFollowing(conversation)

  const reply = messages?.at(-1)
  const busy = reply?.state === 'streaming' && !lost
  const status = useStatus(messages, agent.name)
  const statusLine = useRef<HTMLParagraphElement>(null)

  // One text and one request for each agent, because there is one composer.
  const key = `chat/${agent.id}`
  const [text = '', keepText] = useKept<string>(textKey(agent.id))
  const [, keepTypedIn] = useKept<string>(typedInKey(agent.id))
  /** The conversation that the last message went to, for its failure. */
  const [sentTo, keepSentTo] = useKept<string>(`${key}/sent-to`)
  const send = useRequest(
    `${key}/send`,
    async ({ text }: { text: string; typed: boolean }) => {
      keepSentTo(id)
      const to = id ?? (await begin())
      try {
        await api('POST', `/api/conversations/${to}/messages`, { text })
      } finally {
        // Also after a failure: another tab may have sent something.
        fetchAgain(client, messagesQuery(to).queryKey)
        // The first message is the name of the conversation until it gets a title.
        fetchAgain(client, conversationsQuery(agent.id).queryKey)
      }
      return to
    },
    (to, { text, typed }) => {
      if (typed) dropSent(textKey(agent.id), text)
      if (!isAt(chatPath(agent.id, to))) return
      goToBottom()
      // Retry had the focus and is about to go.
      if (!typed) statusLine.current?.focus({ preventScroll: true })
    },
  )

  /** Creates the conversation. If its first message fails, the page is there. */
  const begin = async () => {
    const path = `/api/agents/${agent.id}/conversations`
    const { id: created } = await api<Conversation>('POST', path)
    keepSentTo(created)
    keepTypedIn(created)
    if (isAt(chatPath(agent.id))) navigate(chatPath(agent.id, created), { replace: true })
    return created
  }

  /** The reply that the operator has stopped. It ends some time later. */
  const [stopped, keepStopped] = useKept<string>(`chat/stopped/${id}`)
  const stop = useRequest(
    `chat/stop/${id}`,
    async (reply: string) => {
      keepStopped(reply)
      try {
        await api<void>('POST', `/api/conversations/${id}/stop`)
      } catch (error) {
        keepStopped()
        throw error
      }
    },
    () => {},
  )
  const stopping = busy && stopped === reply.id

  const remove = useDelete(agent, id)
  useEvents((event) => {
    switch (event.type) {
      // The first event of each connection: the server answers again.
      case 'web.version':
        for (const request of [send, stop]) {
          if (hasCode(request.error, 'no_answer')) request.reset()
        }
        break
      // It may be this one that was deleted.
      case 'conversation.changed':
        if (id && event.agent_id === agent.id) fetchAgain(client, messagesQuery(id).queryKey)
        break
      // Another tab may have sent the first message.
      case 'chat.ended':
        if (event.conversation_id === id && !known?.preview) {
          fetchAgain(client, conversationsQuery(agent.id).queryKey)
        }
    }
  })

  // If this page has deleted it, it goes to the list by itself. The address is that
  // of the list before the page is.
  const leaving = remove.busy || !isAt(chatPath(agent.id, id))
  const gone = hasCode(error, 'not_found')
  if (gone && !leaving) return <Gone agent={agent} typed={text.trim() !== ''} />

  const archived = agent.state === 'archived'
  return (
    // As high as the rest of the window, so that the composer is at its end.
    <div className="-mb-12 flex min-h-[calc(100dvh-10rem-var(--notice))] flex-col md:min-h-[calc(100dvh-11.5rem-var(--notice))] lg:min-h-[calc(100dvh-8.75rem-var(--notice))]">
      <div className="column space-y-4 pb-6" {...ONE_AT_A_TIME}>
        {known ? (
          <div {...stay}>
            <h2 className="text-lg font-semibold wrap-anywhere">
              <Name conversation={known} />
            </h2>
            <Actions key={known.id} agent={agent} conversation={known} />
          </div>
        ) : (
          <h2 className="sr-only">Conversation</h2>
        )}
        {messages && messages.length > 0 && (
          <div {...opening}>
            <MessageList
              messages={messages}
              agentName={agent.name}
              onRetry={archived ? undefined : (text) => send.run({ text, typed: false })}
              retryOff={send.busy}
            />
          </div>
        )}
        {id && !messages && !error && <Loading />}
        {(!id || messages?.length === 0) && (
          <p className="text-muted">There are no messages here yet.</p>
        )}
        {/* If there are messages, the notice about the connection is enough. */}
        {error && !gone && !(lost && messages) && <LoadProblem error={error} retry={retry} />}
      </div>
      <p ref={statusLine} role="status" tabIndex={-1} className="sr-only">
        {stopping ? `Stopping the reply of ${agent.name}.` : !lost && status}
      </p>
      <Bottom>
        {archived ? (
          <Archived agent={agent} />
        ) : (
          <>
            <Problem error={sentTo === id ? send.error : null} />
            <Problem error={busy ? stop.error : null} />
            <Composer
              text={text}
              onText={(text) => {
                keepTypedIn(id)
                keepText(text)
              }}
              onSend={(text) => send.run({ text, typed: true })}
              // Whether a reply is being written is not known before.
              off={send.busy || (id !== undefined && !messages)}
              busy={busy}
              onStop={() => reply && stop.run(reply.id)}
              stopping={stopping}
            />
          </>
        )}
      </Bottom>
    </div>
  )
}

/** In the place of a conversation that somebody has deleted. */
function Gone({ agent, typed }: { agent: Agent; typed: boolean }) {
  const text = useRef<HTMLParagraphElement>(null)
  // What had the focus may have gone with the conversation.
  useEffect(() => {
    if (document.activeElement === document.body) text.current?.focus()
  }, [])
  return (
    <div className="column space-y-4">
      <h2 className="sr-only">Conversation</h2>
      <p ref={text} tabIndex={-1}>
        This conversation is no longer there.
      </p>
      {typed && (
        <p>What you typed is not lost. It is in the message field of the next one that you open.</p>
      )}
      <Link to={chatPath(agent.id, 'all')} className={buttonLook('secondary')}>
        All conversations
      </Link>
    </div>
  )
}

function Archived({ agent }: { agent: Agent }) {
  return (
    <Notice>
      This agent is archived. You can read its conversations. To go on with them, restore it in{' '}
      <Link to={`/agents/${agent.id}/settings`} className="text-accent underline">
        Settings
      </Link>
      .
    </Notice>
  )
}

function Loading() {
  return <p className="text-muted">Loading the conversation…</p>
}

/** For the row of the tabs, which is always in view. */
export function ChatLinks({ agent }: { agent: Agent }) {
  return (
    // A screen that still has no room for them next to the tabs shows them below.
    <div className="flex flex-1 justify-end gap-3 border-b border-line min-[360px]:gap-4 lg:gap-6">
      {agent.state === 'active' && (
        <ChatLink to={chatPath(agent.id)} text="New" rest="conversation" />
      )}
      <ChatLink to={chatPath(agent.id, 'all')} text="All" rest="conversations" />
    </div>
  )
}

/** Only a wide screen has room for the whole name. */
function ChatLink({ to, text, rest }: { to: string; text: string; rest: string }) {
  return (
    <Link to={to} className={`${buttonLook('plain')} -mb-px whitespace-nowrap`}>
      <span>
        {text} <span className="sr-only lg:not-sr-only">{rest}</span>
      </span>
    </Link>
  )
}

/** Stays at the lower edge of the window while the messages scroll. */
function Bottom({ children }: { children: ReactNode }) {
  return (
    <div className="sticky bottom-0 -mx-4 mt-auto border-t border-line bg-page px-4 py-3 md:-mx-10 md:px-10">
      <div className="column space-y-2">{children}</div>
    </div>
  )
}

/** The page at this moment, for a request that ends later than it was sent. */
function isAt(path: string) {
  return window.location.pathname.replace(/\/$/, '') === path
}

/** The messages of a conversation, with the text and the steps of a reply as they arrive. */
function useMessages(id: string | undefined) {
  const client = useQueryClient()
  const query = messagesQuery(id ?? NEW)
  const { data: stored, error, refetch } = useQuery({ ...query, enabled: id !== undefined })
  const arrived = useRef<Arrived>(undefined)
  const [drawn, draw] = usePaced<Arrived>()

  useEvents((event) => {
    if (!('conversation_id' in event) || event.conversation_id !== id) return
    if (event.type === 'chat.ended') {
      fetchAgain(client, query.queryKey)
      return
    }
    const before = arrived.current
    const after =
      event.type === 'chat.step' ? withStep(before, event) : withPart(before, event)
    arrived.current = after
    const now = client.getQueryData(query.queryKey)
    // Once for each gap: what is fetched now has all parts up to this one, and
    // the next ones fit behind it.
    const known = before?.message_id === after.message_id && join(now, before).missing
    if (!known && join(now, after).missing) fetchAgain(client, query.queryKey)
    draw(after)
  })

  const messages = useMemo(() => join(stored, drawn).messages, [stored, drawn])
  return { messages, error, retry: () => void refetch() }
}

/**
 * What a screen reader is told about the reply that is written while the page
 * is open: that it is, and how it ended.
 */
function useStatus(messages: Message[] | undefined, name: string) {
  const [watched, setWatched] = useState<string>()
  const last = messages?.at(-1)
  if (last?.state === 'streaming' && last.id !== watched) setWatched(last.id)
  const reply = messages?.find((message) => message.id === watched)
  switch (reply?.state) {
    case 'streaming':
      return `${name} is writing a reply.`
    case 'done':
      return `${name} has replied.`
    case 'stopped':
      return `The reply of ${name} was stopped.`
    case 'failed':
      return `The reply of ${name} failed. ${reply.error}`
    default:
      return ''
  }
}

/** So close to the end, in pixels, the operator counts as being there. */
const NEAR = 24

/**
 * Keeps the end of the page in view while it changes, unless the operator has
 * scrolled up, or has the focus in the part that `stay` is for, or has opened
 * something in the part that `opening` is for. Another conversation begins at its
 * end.
 */
function useFollowing(conversation: string | undefined) {
  const following = useRef(true)
  const last = useRef(0)

  const below = () =>
    document.documentElement.scrollHeight - window.innerHeight - window.scrollY
  const goToBottom = () => {
    following.current = true
    window.scrollTo({ top: document.documentElement.scrollHeight })
    last.current = window.scrollY
  }
  useEffect(() => {
    following.current = true
    last.current = window.scrollY
    const onScroll = () => {
      // A small step up is on purpose too. Without this, fast text would pull
      // the operator down again.
      if (window.scrollY < last.current && below() >= 1) following.current = false
      else if (below() <= NEAR) following.current = true
      last.current = window.scrollY
    }
    const follow = () => {
      if (following.current) goToBottom()
    }
    const sizes = new ResizeObserver(follow)
    sizes.observe(document.body)
    // Also at once after each change. When the page gets shorter, the browser
    // moves the window up and tells so later. If there is more text by then, that
    // looks like a step of the operator.
    const changes = new MutationObserver(follow)
    changes.observe(document.body, { childList: true, characterData: true, subtree: true })
    window.addEventListener('scroll', onScroll, { passive: true })
    return () => {
      sizes.disconnect()
      changes.disconnect()
      window.removeEventListener('scroll', onScroll)
    }
  }, [conversation])

  const stay = {
    onFocus: () => {
      following.current = false
    },
    onBlur: () => {
      following.current = below() <= NEAR
    },
  }
  const opening = {
    onClick: ({ target }: MouseEvent) => {
      const button = (target as Element).closest('[aria-expanded]')
      if (!button) return
      // What was opened stays where it is, and the end moves away from it.
      following.current = false
      if (button.ariaExpanded === 'false') return
      // Closing can bring the end back, once the page is drawn without it.
      requestAnimationFrame(() => {
        following.current = below() <= NEAR
      })
    },
  }
  return { goToBottom, stay, opening }
}
