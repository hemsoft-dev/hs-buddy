// hs-buddy Aspire AppHost
// Orchestrates the Convex backend and the native GPUI desktop app (with opt-in Vite+Electron)
// Run with: aspire run (or: bun run aspire)
// Docs: https://aspire.dev

import { createBuilder } from './.aspire/modules/aspire.mjs'

// Aspire SDK transport layer depends on this.
import 'vscode-jsonrpc'

const builder = await createBuilder()

// Convex local dev server (backend on port 3210, dashboard on 6790)
const convex = await builder
  .addJavaScriptApp('convex', '..')
  .withBun({ install: false })
  .withRunScript('convex:dev')

// Native GPUI desktop app is the default Aspire desktop target.
// Skip it when BUDDY_ASPIRE_NATIVE=0, or when BUDDY_DEBUG_PORT is set for
// Electron-only debugging/benchmarking unless BUDDY_ASPIRE_NATIVE=1 is explicit.
const electronDebugOnly =
  Boolean(process.env.BUDDY_DEBUG_PORT) && process.env.BUDDY_ASPIRE_NATIVE !== '1'
if (process.env.BUDDY_ASPIRE_NATIVE !== '0' && !electronDebugOnly) {
  await builder
    .addJavaScriptApp('buddy-native', '..')
    .withBun({ install: false })
    .withRunScript('native:dev')
    .withReference(convex)
    .waitFor(convex)
    .withOtlpExporter()
}

// Vite dev server + Electron remains available via BUDDY_ASPIRE_ELECTRON=1 (or BUDDY_DEBUG_PORT).
if (process.env.BUDDY_ASPIRE_ELECTRON === '1' || Boolean(process.env.BUDDY_DEBUG_PORT)) {
  await builder
    .addViteApp('buddy', '..')
    .withBun({ install: false })
    .withReference(convex)
    .waitFor(convex)
    .withExternalHttpEndpoints()
    .withOtlpExporter()
}

await builder.build().run()
