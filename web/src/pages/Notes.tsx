import { Link } from 'react-router'
import { useAgent } from '../agents.ts'
import { NotesPart } from '../components/NotesPart.tsx'
import { Notice } from '../components/ui.tsx'

/** The journal of the agent. */
export function Notes() {
  const agent = useAgent()
  const archived = agent.state === 'archived'
  return (
    <div className="max-w-3xl space-y-8">
      {archived && (
        <Notice>
          This agent is archived. You can read its notes. To change them, restore it in{' '}
          <Link to={`/agents/${agent.id}/settings`} className="text-accent underline">
            Settings
          </Link>
          .
        </Notice>
      )}
      <NotesPart section={{ agent }} readOnly={archived} />
    </div>
  )
}
