import { act, cleanup, render } from '@testing-library/react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { Markdown } from './components/Markdown.tsx'
import { LIMIT, MOST_ON_PAGE, REST } from './formatted.ts'
import { FakeWorker } from './testing.tsx'

/** When the page gives up a text. */
const LIMIT_AND_GRACE = 1.1 * LIMIT
/** Certainly long enough to give up a text and to begin with the next. */
const TOO_LONG = 2 * LIMIT + REST

beforeEach(() => {
  FakeWorker.byHand = true
  vi.useFakeTimers()
})

afterEach(() => {
  // The next test begins with no worker and without a wait.
  cleanup()
  pass(TOO_LONG)
})

const pass = (time: number) => act(() => vi.advanceTimersByTime(time))
const worker = () => FakeWorker.all.at(-1)!
/** For each worker that the page has started, whether it has been ended. */
const ended = () => FakeWorker.all.map(({ ended }) => ended)
const asked = () => worker().questions.map(({ text }) => text)

/** Several texts, in the order in which they are on the page. */
function page(...texts: string[]) {
  const all = (texts: string[]) => texts.map((text, index) => <Markdown key={index} text={text} />)
  const { rerender, unmount } = render(all(texts))
  return { show: (...texts: string[]) => rerender(all(texts)), leave: unmount }
}

/** What is formatted, and what is as it was written. */
function shown() {
  return [...document.querySelectorAll('.formatted')].map(({ firstElementChild, textContent }) =>
    firstElementChild?.className === 'whitespace-pre-wrap'
      ? `plain: ${textContent}`
      : `formatted: ${textContent}`,
  )
}

test('shows a text as it was written until it is formatted', () => {
  page('*one*')
  expect(shown()).toEqual(['plain: *one*'])
  worker().says('ready')
  expect(shown()).toEqual(['plain: *one*'])
  worker().answers()
  expect(shown()).toEqual(['formatted: one'])
})

test('gives up a text without an answer in time, and goes on with the others', () => {
  const { show } = page('*one*', '*slow*')
  worker().says('ready')
  // The end of a conversation is what the operator sees first.
  expect(asked()).toEqual(['*slow*'])
  pass(LIMIT_AND_GRACE)
  expect(shown()).toEqual(['plain: *one*', 'plain: *slow*'])
  // The browser lets it compute for some time, with all its memory.
  expect(ended()).toEqual([true])
  pass(REST - 1)
  expect(ended()).toEqual([true])
  pass(1)
  expect(ended()).toEqual([true, false])
  worker().says('ready')
  expect(asked()).toEqual(['*one*'])
  worker().answers()
  expect(shown()).toEqual(['formatted: one', 'plain: *slow*'])
  // For good, also if there is more of it.
  show('*one*', '*slow* and more')
  expect(asked()).toEqual(['*one*'])
  expect(shown()).toEqual(['formatted: one', 'plain: *slow* and more'])
})

test('formats a normal text among ten slow ones', () => {
  const slow = Array.from({ length: 5 }, (_, index) => `slow ${index}`)
  page(...slow, '*one*', ...slow)
  for (let round = 0; round < 11; round++) {
    worker().says('ready')
    if (asked()[0] === '*one*') worker().answers()
    pass(TOO_LONG)
  }
  expect(shown().filter((text) => text.startsWith('formatted'))).toEqual(['formatted: one'])
  expect(shown()).toHaveLength(11)
})

test('counts neither the start of the worker nor the time for other texts', () => {
  page('*one*', '*two*', '*three*')
  pass(10 * LIMIT)
  worker().says('ready')
  for (let text = 0; text < 3; text++) {
    pass(0.9 * LIMIT)
    worker().answers()
  }
  expect(shown()).toEqual(['formatted: one', 'formatted: two', 'formatted: three'])
  expect(FakeWorker.all).toHaveLength(1)
})

test('takes an answer that came in time, but while the page was busy', () => {
  page('*one*')
  worker().says('ready')
  // The browser has both when the page is free again, and may begin with the timer.
  pass(LIMIT)
  worker().answers()
  pass(TOO_LONG)
  expect(shown()).toEqual(['formatted: one'])
  expect(worker().ended).toBe(false)
})

test('formats only the newest state of a text that grows', () => {
  const { show } = page('*one*')
  worker().says('ready')
  worker().answers()
  show('*one* *two*')
  // The last state stays until there is a newer one.
  expect(shown()).toEqual(['formatted: one'])
  show('*one* *two* *three*')
  show('*one* *two* *three* *four*')
  worker().answers()
  expect(shown()).toEqual(['formatted: one two'])
  worker().answers()
  expect(shown()).toEqual(['formatted: one two three four'])
  expect(asked()).toEqual(['*one*', '*one* *two*', '*one* *two* *three* *four*'])
})

test('gives other texts their turn while one grows', () => {
  const { show } = page('*old*', '*one*')
  worker().says('ready')
  show('*old*', '*one* *two*')
  worker().answers()
  expect(asked()).toEqual(['*one*', '*old*'])
  worker().answers()
  expect(asked()).toEqual(['*one*', '*old*', '*one* *two*'])
})

test('shows a text that becomes too slow as it was written, for good', () => {
  const { show } = page('*one*')
  worker().says('ready')
  worker().answers()
  show('*one* *slow*')
  show('*one* *slow* and')
  pass(TOO_LONG)
  expect(shown()).toEqual(['plain: *one* *slow* and'])
  show('*one* *slow* and more')
  pass(TOO_LONG)
  expect(shown()).toEqual(['plain: *one* *slow* and more'])
  expect(FakeWorker.all).toHaveLength(1)
  expect(worker().ended).toBe(true)
})

test('shows a text that becomes too much for the page as it was written, for good', () => {
  const { show } = page('*one*', 'x')
  worker().says('ready')
  worker().answers()
  worker().answers()
  show('*one* *much*', 'x')
  show('*one* *much* and', 'x')
  worker().says(null)
  expect(shown()).toEqual(['plain: *one* *much* and', 'formatted: x'])
  show('*one* *much* and more', 'x *y*')
  worker().answers()
  expect(shown()).toEqual(['plain: *one* *much* and more', 'formatted: x y'])
  expect(asked()).toEqual(['x', '*one*', '*one* *much*', 'x *y*'])
  // It has answered, so there is nothing wrong with it.
  expect(FakeWorker.all).toHaveLength(1)
})

test('formats no more texts than the page has memory for', () => {
  const answers = (elements: number) => {
    const { place: _, text } = worker().questions.at(-1)!
    const children = [{ type: 'text', value: text }]
    worker().says({ same: 0, elements, pieces: [{ type: 'root', children }] })
  }
  const { show } = page('one', 'two', 'three')
  worker().says('ready')
  answers(MOST_ON_PAGE - 1)
  answers(2)
  answers(1)
  expect(shown()).toEqual(['formatted: one', 'plain: two', 'formatted: three'])
  // Its own elements from before do not count while it grows.
  show('one', 'two', 'three and')
  answers(MOST_ON_PAGE - 1)
  expect(shown()).toEqual(['formatted: one', 'plain: two', 'formatted: three and'])
  show('one and')
  answers(MOST_ON_PAGE)
  expect(shown()).toEqual(['formatted: one and'])
  // One that becomes plain leaves room for others.
  show('one and more', 'four')
  worker().says(null)
  answers(MOST_ON_PAGE)
  expect(shown()).toEqual(['plain: one and more', 'formatted: four'])
})

test('does not show the answer for a text that is not there any more', () => {
  const { show } = page('*one*', '*two*')
  worker().says('ready')
  show('*one*', '*other*')
  worker().answers()
  expect(shown()).toEqual(['plain: *one*', 'plain: *other*'])
  show('*one*')
  worker().answers()
  expect(shown()).toEqual(['formatted: one'])
})

test('does not have a text formatted that has left the page', () => {
  const { show } = page('*one*', '*two*', '*three*')
  worker().says('ready')
  show('*one*')
  worker().answers()
  expect(asked()).toEqual(['*three*', '*one*'])
})

test('ends the worker with the last text on the page', () => {
  const { show, leave } = page('*one*', '*two*')
  worker().says('ready')
  worker().answers()
  worker().answers()
  show('*one*')
  expect(ended()).toEqual([false])
  leave()
  expect(ended()).toEqual([true])
  expect(vi.getTimerCount()).toBe(0)
})

test('lets the worker finish a text that has left the page, and goes on with it', () => {
  page('*one*').leave()
  // It was only loading.
  expect(ended()).toEqual([true])
  const { leave } = page('*one*')
  worker().says('ready')
  leave()
  // If it was ended now, the next conversation would have to wait.
  expect(ended()).toEqual([true, false])
  page('*two*')
  worker().answers()
  worker().answers()
  expect(shown()).toEqual(['formatted: two'])
  expect(FakeWorker.all).toHaveLength(2)
})

test('ends a worker that finishes for nobody', () => {
  const { leave } = page('*one*')
  worker().says('ready')
  leave()
  worker().answers()
  expect(ended()).toEqual([true])
  expect(vi.getTimerCount()).toBe(0)
})

test('waits after a slow text also if another page is open by then', () => {
  const { leave } = page('*slow*')
  worker().says('ready')
  leave()
  pass(LIMIT_AND_GRACE)
  expect(ended()).toEqual([true])
  page('*one*')
  pass(REST - 1)
  expect(ended()).toEqual([true])
  pass(1)
  expect(ended()).toEqual([true, false])
  worker().says('ready')
  worker().answers()
  expect(shown()).toEqual(['formatted: one'])
  expect(vi.getTimerCount()).toBe(0)
})

test('shows all texts as they were written if there can be no worker', () => {
  vi.stubGlobal(
    'Worker',
    class {
      constructor() {
        throw new Error('not allowed')
      }
    },
  )
  const { show } = page('*one*', '*two*')
  show('*one* and', '*two* and')
  expect(shown()).toEqual(['plain: *one* and', 'plain: *two* and'])
  expect(vi.getTimerCount()).toBe(0)
})

test('shows all texts as they were written if the worker cannot start', () => {
  const { show } = page('*one*', '*two*')
  worker().fails()
  show('*one* and', '*two* and')
  expect(shown()).toEqual(['plain: *one* and', 'plain: *two* and'])
  expect(ended()).toEqual([true])
  // The next text can have more luck.
  show('*one*', '*two*', '*three*')
  pass(REST)
  worker().says('ready')
  worker().answers()
  expect(shown()).toEqual(['plain: *one*', 'plain: *two*', 'formatted: three'])
})

test('gives up only the text with which the worker fails', () => {
  page('*one*', '*two*')
  worker().says('ready')
  worker().fails()
  pass(REST)
  worker().says('ready')
  worker().answers()
  expect(shown()).toEqual(['formatted: one', 'plain: *two*'])
})

test('does not draw a growing text all the time if that is slow', () => {
  const { show } = page('*one*')
  worker().says('ready')
  // The browser arranges the page when it is asked for its height.
  const arranged = vi
    .spyOn(document.documentElement, 'scrollHeight', 'get')
    .mockImplementation(() => (vi.advanceTimersByTime(200), 0))
  worker().answers()
  show('*one* *two*')
  worker().answers()
  show('*one* *two* *three*')
  worker().answers()
  expect(shown()).toEqual(['formatted: one'])
  expect(arranged).toHaveBeenCalledTimes(1)
  pass(LIMIT)
  expect(shown()).toEqual(['formatted: one two three'])
  expect(arranged).toHaveBeenCalledTimes(2)
})
