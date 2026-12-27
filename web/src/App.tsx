import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { useState } from 'react'
import { BrowserRouter, Link, Navigate, Route, Routes } from 'react-router'
import { FilesPart } from './components/FilesPart.tsx'
import { Home, Layout } from './components/Layout.tsx'
import { NotesPart } from './components/NotesPart.tsx'
import { Agent } from './pages/Agent.tsx'
import { AppSettings } from './pages/AppSettings.tsx'
import { Chat, Conversations, LatestChat } from './pages/Chat.tsx'
import { Files } from './pages/Files.tsx'
import { General } from './pages/General.tsx'
import { Login } from './pages/Login.tsx'
import { DescribeAgent, FillInAgent, ImportAgent, NewAgent } from './pages/NewAgent.tsx'
import { Notes } from './pages/Notes.tsx'
import { Settings } from './pages/Settings.tsx'

export function App() {
  const [client] = useState(newClient)
  return (
    <QueryClientProvider client={client}>
      <BrowserRouter>
        <Routes>
          <Route path="login" element={<Login />} />
          <Route element={<Layout />}>
            <Route index element={<Home />} />
            <Route path="new" element={<NewAgent />}>
              <Route index element={<DescribeAgent />} />
              <Route path="form" element={<FillInAgent />} />
              <Route path="import" element={<ImportAgent />} />
            </Route>
            <Route path="agents/:id" element={<Agent />}>
              <Route index element={<Navigate to="chat" replace />} />
              <Route path="chat" element={<LatestChat />} />
              <Route path="chat/all" element={<Conversations />} />
              <Route path="chat/:conversation" element={<Chat />} />
              <Route path="notes" element={<Notes />} />
              <Route path="files" element={<Files />} />
              <Route path="settings" element={<Settings />} />
            </Route>
            <Route path="general" element={<General />}>
              <Route index element={<Navigate to="notes" replace />} />
              <Route path="notes" element={<NotesPart section="general" />} />
              <Route path="files" element={<FilesPart section="general" />} />
            </Route>
            <Route path="settings" element={<AppSettings />} />
            <Route path="*" element={<NoPage />} />
          </Route>
        </Routes>
      </BrowserRouter>
    </QueryClientProvider>
  )
}

function newClient() {
  return new QueryClient({
    defaultOptions: {
      // The server is on this computer, so it can be reached without a network,
      // and trying again at once does not help. After a break, the event stream
      // fetches everything again.
      queries: { networkMode: 'always', retry: false },
    },
  })
}

function NoPage() {
  return (
    <>
      <title>AI agent manager</title>
      <p className="column">
        There is no such page.{' '}
        <Link to="/" className="text-accent underline">
          All agents
        </Link>
      </p>
    </>
  )
}
