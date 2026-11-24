import { type KeyboardEvent, type MouseEvent, useId, useState } from 'react'
import { MESSAGE_LIMIT } from '../chat.ts'
import { Button, FIELD_LOOK, TooLong, isTooLong } from './ui.tsx'

interface Props {
  onSend: (text: string) => void
  /** A reply is being written, so that Send is Stop. */
  busy: boolean
  onStop: () => void
  /**
   * The text, if the page keeps it, and how to change it. Then it is also up to
   * the page to clear it after sending.
   */
  text?: string
  onText?: (text: string) => void
  /** Nothing can be sent now, but it can be written. */
  off?: boolean
  /** Stop has been clicked, and the reply has not ended yet. */
  stopping?: boolean
}

/** Where the operator writes a message. */
export function Composer({
  onSend,
  busy,
  onStop,
  text: given,
  onText,
  off = false,
  stopping = false,
}: Props) {
  const id = useId()
  const [own, setOwn] = useState('')
  const text = given ?? own
  const sendable = !off && !busy && text.trim() !== '' && !isTooLong(text, MESSAGE_LIMIT)

  const send = () => {
    if (!sendable) return
    onSend(text)
    setOwn('')
  }
  const onKeyDown = (event: KeyboardEvent) => {
    // The Enter that ends the composition of a character is part of typing.
    if (event.key !== 'Enter' || event.shiftKey || event.nativeEvent.isComposing) return
    event.preventDefault()
    send()
  }
  const onClick = (event: MouseEvent) => {
    // The second click of a double click on Send would stop the reply.
    if (event.detail > 1) return
    if (busy) onStop()
    else send()
  }
  return (
    <div>
      <div className="mb-1 flex flex-wrap items-baseline justify-between gap-x-4">
        <label htmlFor={id} className="font-medium">
          Message
        </label>
        <p id={`${id}-hint`} className="text-sm text-muted">
          Enter sends, Shift+Enter adds a line
        </p>
      </div>
      <div className="flex items-end gap-2">
        <textarea
          id={id}
          aria-describedby={`${id}-hint`}
          rows={1}
          enterKeyHint="send"
          className={`${FIELD_LOOK} field-sizing-content max-h-[30dvh] min-w-0 flex-1 resize-none`}
          value={text}
          onChange={(event) => {
            setOwn(event.target.value)
            onText?.(event.target.value)
          }}
          onKeyDown={onKeyDown}
        />
        {/* One button, so that it keeps the focus. */}
        <Button
          look={busy ? 'secondary' : 'primary'}
          off={busy ? stopping : !sendable}
          onClick={onClick}
        >
          {busy ? (stopping ? 'Stopping…' : 'Stop') : 'Send'}
        </Button>
      </div>
      <TooLong what="message" text={text} limit={MESSAGE_LIMIT} />
    </div>
  )
}
