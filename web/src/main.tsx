import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import './authFetch'
import { BackToPhone } from './mobile/shell/BackToPhone.tsx'
import { chooseLayout, readChoice, readDevice } from './mobile/shell/layout.ts'

// Decided once, at the start. Only the chosen layout is loaded.
const choice = readChoice()
const layout = chooseLayout(choice, readDevice())
const load = layout === 'mobile' ? import('./mobile/shell/MobileShell.tsx') : import('./App.tsx')
const rootElement = document.getElementById('root')!

load.then(
  ({ default: Layout }) =>
    createRoot(rootElement).render(
      <StrictMode>
        <Layout />
        {layout === 'full' && choice === 'full' && <BackToPhone />}
      </StrictMode>,
    ),
  () => {
    rootElement.textContent = 'Harness could not be loaded. Check the connection, then reload.'
  },
)
