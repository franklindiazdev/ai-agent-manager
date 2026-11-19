import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defaultClientConditions, loadEnv } from 'vite'
import { defineConfig } from 'vitest/config'

// A build empties `dist`. The Rust build needs that folder, so `public` has a
// copy of its `.gitkeep`, which the build puts back.
export default defineConfig(({ mode }) => {
  const { AGENT_MANAGER_PORT = '7420' } = loadEnv(mode, '.', 'AGENT_MANAGER_')
  const server = `127.0.0.1:${AGENT_MANAGER_PORT}`
  return {
    plugins: [react(), tailwindcss()],
    // A library of the worker has a variant that needs a page. This condition
    // comes first there and has the other one.
    resolve: { conditions: ['worker', ...defaultClientConditions] },
    server: {
      proxy: {
        '/api': {
          target: `http://${server}`,
          changeOrigin: true,
          // The server only accepts changes from its own pages. For this page
          // that is the address of Vite. Other sites are still refused.
          configure: (proxy) => {
            proxy.on('proxyReq', (outgoing, incoming) => {
              if (incoming.headers.origin === `http://${incoming.headers.host}`) {
                outgoing.setHeader('origin', `http://${server}`)
              }
            })
          },
        },
      },
    },
    test: {
      environment: 'jsdom',
      // React Testing Library cleans up after each test only with globals.
      globals: true,
      setupFiles: 'src/testing.tsx',
      // So that no test fails only because the computer is busy.
      testTimeout: 30_000,
      // Far from UTC, so that a time in the wrong zone makes a test fail.
      env: { TZ: 'Asia/Tokyo' },
    },
  }
})
