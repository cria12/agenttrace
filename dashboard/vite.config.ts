import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

// A API do AgentTrace (`ianinja-agenttrace serve`) roda em 127.0.0.1:4545.
// O proxy evita CORS: o navegador só fala com o Vite, que repassa /api.
const api = process.env.AGENTTRACE_API ?? 'http://127.0.0.1:4545'

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    proxy: { '/api': { target: api } },
  },
  preview: {
    host: '127.0.0.1',
    proxy: { '/api': { target: api } },
  },
})
