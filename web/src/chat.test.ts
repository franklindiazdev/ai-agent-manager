import { expect, test } from 'vitest'
import { type Arrived, type Message, join, withPart, withStep } from './chat.ts'
import type { Step } from './steps.ts'
import { message, reply, step } from './testing.tsx'

function part(offset: number, text: string, message_id = 'm2') {
  return { type: 'chat.delta', conversation_id: 'c1', message_id, offset, text } as const
}

/** What a page has after these parts, in this order. */
function after(...parts: ReturnType<typeof part>[]) {
  return parts.reduce<Arrived | undefined>(withPart, undefined)
}

function shown(stored: Message[], arrived: Arrived | undefined) {
  const { messages, missing } = join(stored, arrived)
  return { text: messages?.at(-1)?.body, missing }
}

test('puts the parts behind the text that was fetched', () => {
  const arrived = after(part(3, ' site'), part(8, ' is up'))
  expect(shown([message(), reply({ body: 'The' })], arrived)).toEqual({
    text: 'The site is up',
    missing: false,
  })
})

test('ignores the parts that the fetched text has already', () => {
  const arrived = after(part(0, 'The'), part(3, ' site'), part(8, ' is up'))
  expect(shown([message(), reply({ body: 'The site' })], arrived)).toEqual({
    text: 'The site is up',
    missing: false,
  })
})

test('counts as the server does, also behind a character of two units', () => {
  const arrived = after(part('👍'.length, ' done'))
  expect(shown([message(), reply({ body: '👍' })], arrived).text).toBe('👍 done')
})

test('shows nothing behind a gap, and says that text is missing', () => {
  const arrived = after(part(3, ' site'), part(20, 'later'))
  expect(shown([message(), reply({ body: 'The' })], arrived)).toEqual({
    text: 'The site',
    missing: true,
  })
})

test('says that text is missing for a message it does not know', () => {
  expect(join([message()], after(part(0, 'The')))).toEqual({ messages: [message()], missing: true })
  expect(join(undefined, after(part(0, 'The')))).toEqual({ messages: undefined, missing: true })
})

test('ignores the parts of a reply that has ended', () => {
  for (const state of ['done', 'failed', 'stopped'] as const) {
    const stored = [message(), reply({ body: 'Up.', state })]
    expect(shown(stored, after(part(3, ' No.'), part(50, 'x')))).toEqual({
      text: 'Up.',
      missing: false,
    })
  }
})

test('begins again with the parts of another reply', () => {
  const arrived = after(part(0, 'old'), part(0, 'new', 'm4'))
  const stored = [reply({ body: 'old', state: 'done' }), message(), reply({ id: 'm4' })]
  expect(shown(stored, arrived)).toEqual({ text: 'new', missing: false })
})

test('leaves the other messages as they are, so that they are not drawn again', () => {
  const stored = [message(), reply()]
  const { messages } = join(stored, after(part(0, 'The')))
  expect(messages?.[0]).toBe(stored[0])
  expect(stored[1]?.body).toBe('')
})

// Steps

function change(fields: Partial<Step>, message_id = 'm2') {
  return { type: 'chat.step', conversation_id: 'c1', message_id, step: step(fields) } as const
}

const WAITING = { state: 'waiting', exit_code: null, duration_ms: null } as const
const RUNNING = { ...WAITING, state: 'running' } as const

/** The steps of the last message, each with its state and its place. */
function steps(stored: Message[], arrived: Arrived | undefined) {
  const { messages, missing } = join(stored, arrived)
  expect(missing).toBe(false)
  return messages?.at(-1)?.steps.map(({ id, state, place }) => `${id} ${state} ${place}`)
}

test('adds the steps that are not in what was fetched, behind the others', () => {
  const stored = [message(), reply({ body: 'One', steps: [step()] })]
  let arrived = withStep(undefined, change({ id: 's2', place: 3, ...RUNNING }))
  arrived = withStep(arrived, change({ id: 's3', place: 3, ...WAITING }))
  expect(steps(stored, arrived)).toEqual(['s1 done 0', 's2 running 3', 's3 waiting 3'])
  expect(stored[1]?.steps).toHaveLength(1)
})

test('changes a step at its place in the list', () => {
  const stored = [reply({ body: 'One', steps: [step(RUNNING), step({ id: 's2', ...WAITING })] })]
  let arrived = withStep(undefined, change({ ...RUNNING, place: 3 }))
  expect(steps(stored, arrived)).toEqual(['s1 running 3', 's2 waiting 0'])
  arrived = withStep(arrived, change({ id: 's2', place: 3, ...RUNNING }))
  arrived = withStep(arrived, change({ place: 3, state: 'failed', exit_code: 1 }))
  expect(steps(stored, arrived)).toEqual(['s1 failed 3', 's2 running 3'])
})

// Whatever was lost in a break of the connection is only in what is fetched.
test('does not take back what was fetched because of an older event', () => {
  const arrived = withStep(undefined, change({ ...RUNNING, place: 3 }))
  expect(steps([reply({ steps: [step({ place: 5 })] })], arrived)).toEqual(['s1 done 5'])
  const corrected = [reply({ steps: [step({ ...RUNNING, place: 5 })] })]
  expect(steps(corrected, arrived)).toEqual(['s1 running 5'])
})

test('keeps the text and the steps of a reply when more of the other arrives', () => {
  let arrived = withPart(undefined, part(0, 'One'))
  arrived = withStep(arrived, change({ place: 3 }))
  arrived = withPart(arrived, part(3, ' two'))
  const stored = [message(), reply()]
  expect(shown(stored, arrived).text).toBe('One two')
  expect(steps(stored, arrived)).toEqual(['s1 done 3'])
})

test('says that something is missing for a step of a message it does not know', () => {
  const arrived = withStep(undefined, change({}))
  expect(join([message()], arrived)).toEqual({ messages: [message()], missing: true })
  expect(join(undefined, arrived)).toEqual({ messages: undefined, missing: true })
})

test('ignores the steps that arrived for a reply that has ended', () => {
  const arrived = withStep(undefined, change({ ...RUNNING, place: 9 }))
  for (const state of ['done', 'failed', 'stopped'] as const) {
    expect(steps([reply({ state, steps: [step({ place: 2 })] })], arrived)).toEqual(['s1 done 2'])
  }
})

test('begins again with the steps of another reply', () => {
  let arrived = withStep(undefined, change({}))
  arrived = withPart(arrived, part(0, 'new', 'm4'))
  arrived = withStep(arrived, change({ id: 's2' }, 'm4'))
  expect(steps([reply({ state: 'done' }), reply({ id: 'm4' })], arrived)).toEqual(['s2 done 0'])
})

test('leaves the steps that have not changed as they are, so that they are not drawn again', () => {
  const stored = [reply({ steps: [step()] })]
  let arrived = withStep(undefined, change({ id: 's2', ...RUNNING }))
  const before = join(stored, arrived).messages?.[0]?.steps
  arrived = withPart(arrived, part(0, 'One'))
  const after = join(stored, arrived).messages?.[0]?.steps
  expect(after?.[0]).toBe(stored[0]?.steps[0])
  expect(after?.[1]).toBe(before?.[1])
})
