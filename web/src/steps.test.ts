import { expect, test } from 'vitest'
import { duration, pieces, visible, visibleName, visibleOutput } from './steps.ts'
import { step } from './testing.tsx'

/** The pieces, with the ids of the steps in each group. */
function cut(body: string, ...places: number[]) {
  const steps = places.map((place, index) => step({ id: `s${index + 1}`, place }))
  return pieces(body, steps).map((piece) =>
    typeof piece === 'string' ? piece : piece.map(({ id }) => id),
  )
}

test('puts the steps between the text before and after them', () => {
  expect(cut('')).toEqual([])
  expect(cut('One')).toEqual(['One'])
  expect(cut('One\n\ntwo', 3)).toEqual(['One', ['s1'], '\n\ntwo'])
  expect(cut('One two', 3, 5)).toEqual(['One', ['s1'], ' t', ['s2'], 'wo'])
})

test('has a step before the text, behind it, and without any', () => {
  expect(cut('One', 0)).toEqual([['s1'], 'One'])
  expect(cut('One', 3)).toEqual(['One', ['s1']])
  expect(cut('', 0)).toEqual([['s1']])
})

test('puts steps at the same place in one group, in their order', () => {
  expect(cut('One two', 3, 3, 7, 7)).toEqual(['One', ['s1', 's2'], ' two', ['s3', 's4']])
})

test('puts a step whose text is not there yet at the end', () => {
  expect(cut('One', 50)).toEqual(['One', ['s1']])
  expect(cut('One', 3, 50, 60)).toEqual(['One', ['s1', 's2', 's3']])
})

test('counts places as the server does', () => {
  expect(cut('¡Olé! 🎉 fin', '¡Olé! 🎉'.length)).toEqual(['¡Olé! 🎉', ['s1'], ' fin'])
})

// Two pages are read at the same time, and the place of the first one is
// corrected a moment before that of the second.
test('has no text twice if a place is behind the one that follows', () => {
  expect(cut('One two', 7, 3)).toEqual(['One', ['s2'], ' two', ['s1']])
})

// Bash runs what is behind the `;`, and `>` writes to a file.
test.each([
  ['echo hi \x1b[;. ./x', 'echo hi ⟨U+001B⟩[;. ./x'],
  ['cat \x1b[>/a', 'cat ⟨U+001B⟩[>/a'],
  ['echo \x1b[31mred\x1b[0m', 'echo ⟨U+001B⟩[31mred⟨U+001B⟩[0m'],
  ['\x1b7ls', '⟨U+001B⟩7ls'],
])('leaves nothing out of a command: %j', (command, shown) => {
  expect(visible(command)).toBe(shown)
})

test('makes visible what would hide or turn around a part of a text', () => {
  expect(visible('rm -rf ~\r# list files')).toBe('rm -rf ~⟨U+000D⟩# list files')
  expect(visible('a\r\nb')).toBe('a⟨U+000D⟩\nb')
  expect(visible('a\u202egnp.exe')).toBe('a⟨U+202E⟩gnp.exe')
  expect(visible('\x00\x7f\x85')).toBe('⟨U+0000⟩⟨U+007F⟩⟨U+0085⟩')
})

test('has no colours, and no steps of the cursor, in an output', () => {
  expect(visibleOutput('\x1b[1;31mred\x1b[0m \x1b[38;5;196mand\x1b[m more')).toBe('red and more')
  expect(visibleOutput('\x1b[2K\x1b[1A\x1b[?25l50 %\x1b[?25h')).toBe('50 %')
  expect(visibleOutput('\x1b]0;title\x07 a\u202eb')).toBe('⟨U+001B⟩]0;title⟨U+0007⟩ a⟨U+202E⟩b')
})

test('begins a new line in an output where the cursor went back', () => {
  expect(visibleOutput('HTTP/2 200\r\nage: 1\r\n\r\n10 %\r100 %\r')).toBe(
    'HTTP/2 200\nage: 1\n\n10 %\n100 %\n',
  )
})

test.each([
  ['a  b.txt', 'a  b.txt'],
  ['a.txt ', 'a.txt⟨U+0020⟩'],
  ['  a.txt   ', '⟨U+0020 × 2⟩a.txt⟨U+0020 × 3⟩'],
  ['   ', '⟨U+0020 × 3⟩'],
  ['\u202e a ', '⟨U+202E⟩ a⟨U+0020⟩'],
])('shows the spaces around the name %j', (name, shown) => {
  expect(visibleName(name)).toBe(shown)
})

test('writes a character once if it is there many times in a row', () => {
  expect(visible(`a${'\0'.repeat(500)}5\x01\x01\x02`)).toBe('a⟨U+0000 × 500⟩5⟨U+0001 × 2⟩⟨U+0002⟩')
  expect(visible('\u{e0041}'.repeat(3))).toBe('⟨U+E0041 × 3⟩')
  expect(visible('aaa  \n\n\n')).toBe('aaa  \n\n\n')
})

test.each([
  [0x202a, 0x202e],
  [0x2066, 0x2069],
  [0x200b, 0x200f],
  [0xfeff, 0xfeff],
  [0x00ad, 0x00ad],
  [0x061c, 0x061c],
  [0x2028, 0x2029],
  [0x2060, 0x2064],
  [0xe0001, 0xe0001],
  [0xe0020, 0xe007f],
])('makes every character from %i to %i visible', (first, last) => {
  for (let code = first; code <= last; code++) {
    const name = `⟨U+${code.toString(16).toUpperCase().padStart(4, '0')}⟩`
    expect(visible(`a${String.fromCodePoint(code)}b`)).toBe(`a${name}b`)
  }
})

// Bash takes such a space as part of a word, and the others are drawn as nothing.
test.each([
  ['a space', 0x00a0, 0x00a0],
  ['a space', 0x1680, 0x1680],
  ['a space', 0x2000, 0x200a],
  ['a space', 0x202f, 0x202f],
  ['a space', 0x205f, 0x205f],
  ['a space', 0x3000, 0x3000],
  ['nothing', 0x034f, 0x034f],
  ['nothing', 0x115f, 0x1160],
  ['nothing', 0x17b4, 0x17b5],
  ['nothing', 0x3164, 0x3164],
  ['nothing', 0xffa0, 0xffa0],
  ['nothing', 0xe0100, 0xe01ef],
])('makes what looks like %s visible in a command, but not in an output: %i to %i', (_, first, last) => {
  for (let code = first; code <= last; code++) {
    const text = `rm${String.fromCodePoint(code)}-rf`
    const name = `⟨U+${code.toString(16).toUpperCase().padStart(4, '0')}⟩`
    expect(visible(text)).toBe(`rm${name}-rf`)
    expect(visibleOutput(text)).toBe(text)
  }
})

test('leaves everything else as it is', () => {
  const text = 'if x:\n\tprint("¡Olé! 🎉 ❤️ مرحبا")\n\n<b>&amp;</b>'
  expect(visible(text)).toBe(text)
  expect(visibleOutput(text)).toBe(text)
})

test.each([
  [0, '< 1 s'],
  [999, '< 1 s'],
  [1000, '1 s'],
  [4900, '4 s'],
  [59_999, '59 s'],
  [60_000, '1 min 0 s'],
  [605_000, '10 min 5 s'],
])('says how long %i ms are', (ms, words) => {
  expect(duration(ms)).toBe(words)
})
