import type { Agent } from './agents.ts'

/** Where a note or a file belongs: to one agent, or to General, which every agent can read. */
export type Section = { agent: Agent } | 'general'

/** The address of its routes. */
export function sectionPath(section: Section) {
  return `/api/${sectionKey(section)}`
}

/** For the keys of queries, requests and kept text. Every section has its own. */
export function sectionKey(section: Section) {
  return section === 'general' ? 'general' : `agents/${section.agent.id}`
}

/** Whether an event with this `agent_id` is about the section. */
export function isOfSection(section: Section, agent_id: string | null) {
  return agent_id === (section === 'general' ? null : section.agent.id)
}
