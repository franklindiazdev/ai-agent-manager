import { newFormatter } from './format.ts'

const format = newFormatter()

self.onmessage = ({ data }) => self.postMessage(format(data))

// Loading this takes some time, for which no text is to blame.
self.postMessage('ready')
