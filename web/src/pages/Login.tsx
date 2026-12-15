import { useRef } from 'react'
import { useLocation, useNavigate } from 'react-router'
import { api } from '../api.ts'
import { Button, FIELD_LOOK, Field, Problem } from '../components/ui.tsx'
import { useRequest } from '../request.ts'

export function Login() {
  const navigate = useNavigate()
  const { state } = useLocation() as { state: { from?: string } | null }
  const input = useRef<HTMLInputElement>(null)
  const login = useRequest(
    'login',
    (password: string) => api<void>('POST', '/api/login', { password }),
    (_, __, here) => {
      if (here) navigate(state?.from ?? '/', { replace: true })
    },
  )
  return (
    <main className="mx-auto max-w-sm px-4 pt-[18dvh] pb-12">
      <title>Log in - AI agent manager</title>
      <h1 className="mb-6 text-2xl font-semibold">AI agent manager</h1>
      <form
        className="space-y-4"
        onSubmit={(event) => {
          event.preventDefault()
          login.run(input.current?.value ?? '')
          input.current?.focus()
        }}
      >
        <Field label="Password">
          {(field) => (
            // Read when it is sent: a password that the browser fills in is not
            // announced.
            <input
              {...field}
              ref={input}
              type="password"
              name="password"
              autoComplete="current-password"
              autoFocus
              required
              className={FIELD_LOOK}
            />
          )}
        </Field>
        <Problem error={login.error} />
        <Button type="submit" look="primary" off={login.busy}>
          Log in
        </Button>
      </form>
    </main>
  )
}
