import { useLayoutEffect } from 'react'
import { Outlet, useLocation } from 'react-router'
import { BackToAgents, Tabs } from '../components/ui.tsx'

/** What all agents share, with a tab for each kind. */
export function General() {
  const { pathname } = useLocation()
  // Each tab begins at its top, also when the operator comes from the end of a long page.
  useLayoutEffect(() => window.scrollTo({ top: 0 }), [pathname])
  return (
    <>
      <title>General - AI agent manager</title>
      <div className="column">
        <BackToAgents />
        <h1 className="mb-2 text-2xl font-semibold lg:pr-10">General</h1>
      </div>
      <div className="sticky top-(--notice) z-10 bg-page">
        <div className="column">
          <Tabs
            label="General"
            tabs={[
              { to: '/general/notes', text: 'Notes' },
              { to: '/general/files', text: 'Files' },
            ]}
          />
        </div>
      </div>
      <div className="column pt-6">
        <Outlet />
      </div>
    </>
  )
}
