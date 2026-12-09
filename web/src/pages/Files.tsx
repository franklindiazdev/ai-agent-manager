import { Link } from 'react-router'
import { useAgent } from '../agents.ts'
import { FilesPart } from '../components/FilesPart.tsx'
import { Notice } from '../components/ui.tsx'

/** What the operator and the agent hand to each other. */
export function Files() {
  const agent = useAgent()
  const archived = agent.state === 'archived'
  return (
    <div className="max-w-3xl space-y-8">
      {archived && (
        <Notice>
          This agent is archived. You can download its files. To change them, restore it in{' '}
          <Link to={`/agents/${agent.id}/settings`} className="text-accent underline">
            Settings
          </Link>
          .
        </Notice>
      )}
      <FilesPart section={{ agent }} readOnly={archived} />
    </div>
  )
}
