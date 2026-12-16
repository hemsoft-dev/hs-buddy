# GPUI parity checklist

This checklist compares the Electron app with its native Rust/GPUI replacement,
capability by capability. It is the source-linked checklist that
[#823](https://github.com/hemsoft-dev/hs-buddy/issues/823) requires before the
native app can become the primary desktop app.

It reflects `main` at commit
[`55e4ee06`](https://github.com/hemsoft-dev/hs-buddy/commit/55e4ee0653124c0aa52d3d354d2eba246356bb41)
(2026-11-21). Every source link is a permalink to that commit, so the links keep
working as the code moves, and a row is out of date as soon as its code changes.
A row ported later links the commit that ported it instead, starting with
Escape in the Tempo worklog editor
([#984](https://github.com/hemsoft-dev/hs-buddy/pull/984), commit `0f9af531`).
The remaining work is tracked per area in #988 to #995.

## Result

Of 622 capabilities found in the Electron app, 486 are ported,
0 are partly ported, 0 are missing natively, 0 are a
placeholder natively and 136 do not apply to a native app.

| Area | Capabilities | Missing | Placeholder | Partly ported | Ported | Not applicable |
| --- | --- | --- | --- | --- | --- | --- |
| [Shell, dashboard and settings](parity/shell.md) | 99 | 0 | 0 | 0 | 77 | 22 |
| [GitHub repositories and pull requests](parity/github.md) | 82 | 0 | 0 | 0 | 66 | 16 |
| [Terminal workspaces, prompt tools and folder explorer](parity/terminal.md) | 47 | 0 | 0 | 0 | 39 | 8 |
| [Copilot chat, assistant, results, usage and sessions](parity/copilot.md) | 74 | 0 | 0 | 0 | 64 | 10 |
| [Todoist and Tempo](parity/planning.md) | 71 | 0 | 0 | 0 | 60 | 11 |
| [Automation, Ralph and Crew](parity/automation.md) | 89 | 0 | 0 | 0 | 70 | 19 |
| [Bookmarks, embedded browser, insights and remaining routes](parity/browser.md) | 59 | 0 | 0 | 0 | 37 | 22 |
| [Configuration, data migration, integrations and telemetry](parity/data.md) | 101 | 0 | 0 | 0 | 73 | 28 |
| **All areas** | **622** | **0** | **0** | **0** | **486** | **136** |

The second acceptance criterion of #823 says no implemented workflow may be
silently dropped. The Missing and Partly ported rows are the work that remains
against it. Each area page lists them first, with the concrete difference.

Not applicable also covers 109 rows accepted as deliberate differences on
2026-11-30, after a triage of every open row. Each says so at the start of its
gap, with the reason. Most are Electron-only or negligible differences. The
others record Franz's product decisions: native keeps navigation inside the
views instead of Electron's sidebar trees, ships as the drop-in `Buddy`
(`com.hemsoft.buddy`) replacement on Windows (#1042) while staying a separate
"Buddy Native" app on macOS and Linux for now, drops delayed AI reviews, keeps
its current telemetry, and starts fresh without one-time migration of
Electron-only stores (browser storage, the Electron data cache, Crew files and
Electron-held credentials). The upgrade criteria of #823 and #988 to #995 were
amended to match, so these rows are decisions, not silent drops.

## How to read a row

- **Capability**: one user-visible thing the Electron app does: a route, a
  sidebar or assistant flow, an action, a menu item, a keyboard shortcut, a
  persisted setting or data store, a migration, or an external integration.
- **Electron**: *Implemented* means real behavior. *Placeholder* means the
  route or control exists but does nothing yet. *Label only* means a label or
  enum entry with no behavior behind it.
- **Native state**:
  - *Ported*: the native app has equivalent behavior. A deliberate difference,
    such as a safer default, is named in the row's Difference column.
  - *Partly ported*: it has the capability with a named difference.
  - *Missing*: no native counterpart was found.
  - *Placeholder*: the native app shows a placeholder.
  - *Not applicable*: Electron-only by nature, such as Chromium DevTools, or a
    difference accepted as deliberate. An accepted row's gap starts with
    "Accepted difference" and the date and reason of the decision.
- **Native evidence**: tests or installed scenes found in the source that
  exercise the native behavior. "None found" means no test was found, not that
  the behavior is broken.

## Electron placeholders

These 42 rows are not implemented workflows in Electron, so the
native app is not held to them. They are listed here so they are not mistaken
for gaps.

| Capability | Area | Electron | Electron source | Native |
| --- | --- | --- | --- | --- |
| Edit menu: Undo / Redo / Cut / Copy / Paste / Select All items | [Shell, dashboard and settings](parity/shell.md) | Label only | [TitleBar.tsx:110](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/TitleBar.tsx#L110) | Ported |
| View menu: Full Screen item | [Shell, dashboard and settings](parity/shell.md) | Label only | [TitleBar.tsx:142](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/TitleBar.tsx#L142) | Ported |
| Insights section (Productivity, Activity) | [Shell, dashboard and settings](parity/shell.md) | Placeholder | [SidebarPanel.tsx:36](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/SidebarPanel.tsx#L36)<br>[appContentViewLabels.ts:14](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/appContentViewLabels.ts#L14)<br>[AppContentRouter.tsx:437](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L437) | Ported |
| ui.sidebarWidth store key | [Shell, dashboard and settings](parity/shell.md) | Label only | [configHandlers.ts:66](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/configHandlers.ts#L66)<br>[config.ts:47](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/types/config.ts#L47) | Not applicable to the native app |
| Dashboard quick action: Jobs | [Shell, dashboard and settings](parity/shell.md) | Placeholder | [WelcomePanel.tsx:288](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/WelcomePanel.tsx#L288)<br>[AppContentRouter.tsx:437](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L437) | Ported |
| Switch the global gh CLI account (github:switch-account IPC) | [GitHub repositories and pull requests](parity/github.md) | Label only | [githubHandlers.ts:680](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/githubHandlers.ts#L680)<br>[preload.ts:89](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L89) | Not applicable to the native app |
| Edit menu Copy / Paste / Select All applied to the terminal (Electron: title-bar items have no action; only the macOS application menu's editMenu role acts) | [Terminal workspaces, prompt tools and folder explorer](parity/terminal.md) | Label only | [TitleBar.tsx:116](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/TitleBar.tsx#L116)<br>[menu.ts:105](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/menu.ts#L105) | Ported |
| Resize split panes and move a pane to another workspace node (Electron: hook functions updateLayoutSizes / movePaneToNode with no UI caller; panes render at fixed flex sizes) | [Terminal workspaces, prompt tools and folder explorer](parity/terminal.md) | Label only | [useTerminalWorkspace.tsx:363](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useTerminalWorkspace.tsx#L363)<br>[useTerminalWorkspace.tsx:370](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useTerminalWorkspace.tsx#L370)<br>[TerminalWorkspaceView.tsx:102](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/terminal-workspace/TerminalWorkspaceView.tsx#L102) | Ported |
| Granular workspace node mutations terminalWorkspaces:updateNode / removeNode / setActiveNode (Convex functions with no Electron caller; the UI saves the whole document) | [Terminal workspaces, prompt tools and folder explorer](parity/terminal.md) | Label only | [terminalWorkspaces.ts:196](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/terminalWorkspaces.ts#L196)<br>[terminalWorkspaces.ts:227](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/terminalWorkspaces.ts#L227)<br>[terminalWorkspaces.ts:250](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/terminalWorkspaces.ts#L250)<br>[useTerminalWorkspace.tsx:187](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useTerminalWorkspace.tsx#L187) | Not applicable to the native app |
| startupCommand option on terminal spawn (Electron: IPC/prop parameter that no component passes) | [Terminal workspaces, prompt tools and folder explorer](parity/terminal.md) | Label only | [TerminalPane.tsx:21](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/terminal/TerminalPane.tsx#L21)<br>[terminalHandlers.ts:335](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/terminalHandlers.ts#L335)<br>[preload.ts:215](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L215) | Not applicable to the native app |
| Cancel a running saved prompt, and in-memory active-count query (IPC copilot:cancel / copilot:active-count are registered and exposed in preload, but no renderer code calls them) | [Copilot chat, assistant, results, usage and sessions](parity/copilot.md) | Label only | [copilotHandlers.ts:31](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/copilotHandlers.ts#L31)<br>[copilotHandlers.ts:41](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/copilotHandlers.ts#L41)<br>[preload.ts:272](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L272)<br>[copilotService.ts:304](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/copilotService.ts#L304) | Ported |
| Results by category / by status server queries (copilotResults.listByCategory and listByStatus exist in Convex but no Electron hook or view calls them; Electron filters the 50 loaded rows client-side) | [Copilot chat, assistant, results, usage and sessions](parity/copilot.md) | Label only | [copilotResults.ts:37](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/copilotResults.ts#L37)<br>[copilotResults.ts:53](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/copilotResults.ts#L53) | Ported |
| Old-result cleanup mutation (copilotResults.cleanup is defined and wrapped in useCopilotResultMutations, but no component or cron calls it) | [Copilot chat, assistant, results, usage and sessions](parity/copilot.md) | Label only | [copilotResults.ts:183](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/copilotResults.ts#L183)<br>[useConvex.ts:274](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useConvex.ts#L274) | Not applicable to the native app |
| Org Copilot seat list with per-member monthly requests (useCopilotSeats hook over github:get-copilot-seats; no component imports the hook) | [Copilot chat, assistant, results, usage and sessions](parity/copilot.md) | Label only | [useCopilotSeats.ts:149](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useCopilotSeats.ts#L149)<br>[preload.ts:101](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L101) | Not applicable to the native app |
| sessionDigests Convex table and functions (defined, but the Electron digest stays in component state and nothing calls them) | [Copilot chat, assistant, results, usage and sessions](parity/copilot.md) | Label only | [sessionDigests.ts:9](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/sessionDigests.ts#L9)<br>[schema.ts:401](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L401)<br>[SessionDetail.tsx:240](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/sessions/SessionDetail.tsx#L240) | Not applicable to the native app |
| Route tasks-projects (Electron renders the default Upcoming planner; no project behavior) | [Todoist and Tempo](parity/planning.md) | Placeholder | [AppContentRouter.tsx:133](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L133)<br>[SidebarPanel.tsx:33](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/SidebarPanel.tsx#L33) | Ported |
| Create a task with description, priority and project (the IPC and hook accept them; the Electron UI only sends name and due date) | [Todoist and Tempo](parity/planning.md) | Label only | [todoistHandlers.ts:62](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/todoistHandlers.ts#L62)<br>[useTodoist.ts:143](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useTodoist.ts#L143)<br>[TaskPlannerView.tsx:270](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/planner/TaskPlannerView.tsx#L270) | Ported |
| IPC todoist:update-task (edit name, due date, priority, description); no Electron component calls it | [Todoist and Tempo](parity/planning.md) | Label only | [todoistHandlers.ts:84](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/todoistHandlers.ts#L84)<br>[preload.ts:192](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L192) | Ported |
| IPC todoist:delete-task; the useTaskActions 'remove' wrapper exists but no component uses it | [Todoist and Tempo](parity/planning.md) | Label only | [todoistHandlers.ts:100](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/todoistHandlers.ts#L100)<br>[useTodoist.ts:158](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useTodoist.ts#L158) | Ported |
| IPC todoist:reopen-task; the useTaskActions 'reopen' wrapper exists but no component uses it | [Todoist and Tempo](parity/planning.md) | Label only | [todoistHandlers.ts:54](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/todoistHandlers.ts#L54)<br>[useTodoist.ts:134](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useTodoist.ts#L134) | Not applicable to the native app |
| IPC todoist:get-today; no Electron renderer code calls it | [Todoist and Tempo](parity/planning.md) | Label only | [todoistHandlers.ts:28](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/todoistHandlers.ts#L28)<br>[preload.ts:182](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L182) | Not applicable to the native app |
| IPC tempo:get-range (arbitrary date range read); no Electron renderer code calls it | [Todoist and Tempo](parity/planning.md) | Label only | [tempoHandlers.ts:29](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/tempoHandlers.ts#L29)<br>[preload.ts:145](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L145) | Ported |
| Create schedule (Electron: ScheduleEditor has a create mode and a 'Create Schedule' title, but its only mount passes an existing scheduleId, so there is no entry point) | [Automation, Ralph and Crew](parity/automation.md) | Label only | [ScheduleEditor.tsx:236](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/automation/ScheduleEditor.tsx#L236)<br>[ScheduleEditor.tsx:218](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/automation/ScheduleEditor.tsx#L218)<br>[ScheduleDetailPanel.tsx:248](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/automation/ScheduleDetailPanel.tsx#L248) | Ported |
| Jobs list view 'automation-jobs' (Electron: the sidebar item only expands the tree, and the dashboard Jobs quick action navigates to an unrouted view that renders 'This feature is coming soon!') | [Automation, Ralph and Crew](parity/automation.md) | Placeholder | [WelcomePanel.tsx:290](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/WelcomePanel.tsx#L290)<br>[AutomationSidebarSection.tsx:134](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/sidebar-panel/AutomationSidebarSection.tsx#L134)<br>[AppContentRouter.tsx:443](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L443) | Ported |
| Create job from scratch (Electron: JobEditor has a 'Create Job' mode, but it is mounted only from JobDetailPanel for edit or duplicate of an existing job) | [Automation, Ralph and Crew](parity/automation.md) | Label only | [JobEditor.tsx:27](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/automation/JobEditor.tsx#L27)<br>[useJobEditorForm.ts:152](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/automation/job-editor/useJobEditorForm.ts#L152)<br>[JobDetailPanel.tsx:209](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/automation/JobDetailPanel.tsx#L209) | Ported |
| Convex automation functions with no app caller: runs:markRunning (hook defined, never invoked), runs:countsByJob, schedules:advanceNextRun, jobs:listByType, jobs:getByName | [Automation, Ralph and Crew](parity/automation.md) | Label only | [runs.ts:131](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/runs.ts#L131)<br>[useConvex.ts:166](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useConvex.ts#L166)<br>[runs.ts:324](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/runs.ts#L324)<br>[schedules.ts:206](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schedules.ts#L206)<br>[jobs.ts:22](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/jobs.ts#L22)<br>[jobs.ts:43](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/jobs.ts#L43) | Not applicable to the native app |
| Convex ralphRuns table and convex/ralphRuns.ts (list, get, listByRepo, listByStatus, create, updateStatus): defined, but no call site in src/ or electron/ | [Automation, Ralph and Crew](parity/automation.md) | Label only | [ralphRuns.ts:44](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/ralphRuns.ts#L44)<br>[schema.ts:447](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L447)<br>[ralphService.ts:56](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/ralphService.ts#L56) | Not applicable to the native app |
| Launch config options without a form control: workUntil, skipReview, noPR, noAudio (accepted over IPC and turned into -WorkUntil / -SkipReview / -NoPR / -NoAudio) | [Automation, Ralph and Crew](parity/automation.md) | Label only | [ralph.ts:96](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/types/ralph.ts#L96)<br>[RalphLaunchForm.tsx:110](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/ralph-loops/RalphLaunchForm.tsx#L110)<br>[ralphService.ts:434](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/ralphService.ts#L434) | Ported |
| IPC ralph get-scripts-path (window.ralph.getScriptsPath): handler and preload bridge exist, no renderer caller | [Automation, Ralph and Crew](parity/automation.md) | Label only | [ralphHandlers.ts:66](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/ralphHandlers.ts#L66)<br>[preload.ts:247](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/preload.ts#L247)<br>[ralphService.ts:110](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/ralphService.ts#L110) | Not applicable to the native app |
| Orphaned-run detection (Electron: 'orphaned' status and initRalphService exist, but the run map is in memory and empty at startup, so nothing is ever marked) | [Automation, Ralph and Crew](parity/automation.md) | Label only | [ralphService.ts:895](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/ralphService.ts#L895)<br>[main.ts:363](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/main.ts#L363)<br>[ralph.ts:5](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/types/ralph.ts#L5) | Ported |
| View label 'crew-projects' ('The Crew'): a label entry with no route and no navigation to it (selecting The Crew in Electron only switches the sidebar) | [Automation, Ralph and Crew](parity/automation.md) | Label only | [appContentViewLabels.ts:25](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/appContentViewLabels.ts#L25)<br>[CrewSidebar.tsx:33](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/crew/CrewSidebar.tsx#L33) | Ported |
| Crew: Changed Files panel (Electron: the panel renders only for a non-empty session.changedFiles, and the only writer, Keep, removes entries; nothing ever adds one, so it never appears) | [Automation, Ralph and Crew](parity/automation.md) | Placeholder | [CrewProjectView.tsx:145](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/crew/CrewProjectView.tsx#L145)<br>[CrewProjectView.tsx:413](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/crew/CrewProjectView.tsx#L413)<br>[crewService.ts:256](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/crewService.ts#L256) | Ported |
| Crew: Keep / Undo a changed file (Electron: Keep drops the entry, Undo runs 'git checkout HEAD -- <file>'; both sit behind the never-populated panel) | [Automation, Ralph and Crew](parity/automation.md) | Placeholder | [CrewProjectView.tsx:409](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/crew/CrewProjectView.tsx#L409)<br>[CrewProjectView.tsx:418](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/crew/CrewProjectView.tsx#L418)<br>[crewService.ts:274](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/services/crewService.ts#L274) | Ported |
| Insights section: activity-bar entry and sidebar group listing Productivity and Activity | [Bookmarks, embedded browser, insights and remaining routes](parity/browser.md) | Placeholder | [ActivityBar.tsx:50](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/ActivityBar.tsx#L50)<br>[SidebarPanel.tsx:36](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/SidebarPanel.tsx#L36) | Ported |
| Route `insights-productivity` (label 'Productivity') | [Bookmarks, embedded browser, insights and remaining routes](parity/browser.md) | Placeholder | [appContentViewLabels.ts:14](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/appContentViewLabels.ts#L14)<br>[AppContentRouter.tsx:437](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L437) | Ported |
| Route `insights-activity` (label 'Activity') | [Bookmarks, embedded browser, insights and remaining routes](parity/browser.md) | Placeholder | [appContentViewLabels.ts:15](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/appContentViewLabels.ts#L15)<br>[AppContentRouter.tsx:437](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L437) | Ported |
| Catch-all for a view id with no route ('This feature is coming soon!') | [Bookmarks, embedded browser, insights and remaining routes](parity/browser.md) | Placeholder | [AppContentRouter.tsx:437](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/components/AppContentRouter.tsx#L437) | Ported |
| Feature intake (Convex backend only; no dialog, route or IPC in either desktop app) | [Bookmarks, embedded browser, insights and remaining routes](parity/browser.md) | Label only | [featureIntakeUtils.ts:1](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/utils/featureIntakeUtils.ts#L1)<br>[featureIntakes.ts:279](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/featureIntakes.ts#L279) | Not applicable to the native app |
| config key ui.sidebarWidth (schema entry and generic get/set channel, no renderer caller) | [Configuration, data migration, integrations and telemetry](parity/data.md) | Label only | [config.ts:47](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/types/config.ts#L47)<br>[contracts.ts:29](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/ipc/contracts.ts#L29) | Not applicable to the native app |
| IPC handlers with no renderer caller: github:switch-account, github:collect-copilot-snapshots, and the Copilot seat list / batch monthly requests handlers reached only through the unused useCopilotSeats hook | [Configuration, data migration, integrations and telemetry](parity/data.md) | Label only | [githubHandlers.ts:680](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/githubHandlers.ts#L680)<br>[githubHandlers.ts:1054](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/githubHandlers.ts#L1054)<br>[githubHandlers.ts:995](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/githubHandlers.ts#L995)<br>[githubHandlers.ts:1016](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/electron/ipc/githubHandlers.ts#L1016)<br>[useCopilotSeats.ts:149](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/src/hooks/useCopilotSeats.ts#L149) | Not applicable to the native app |
| Counters repoDetailViews, settingsChanged and searchesPerformed (declared in the buddyStats schema, incremented by nothing) | [Configuration, data migration, integrations and telemetry](parity/data.md) | Label only | [schema.ts:184](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L184)<br>[schema.ts:191](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L191)<br>[schema.ts:192](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L192)<br>[buddyStats.ts:47](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/buddyStats.ts#L47) | Not applicable to the native app |
| Convex tables with no client in either app (ralphRuns, sessionDigests, featureIntakes) | [Configuration, data migration, integrations and telemetry](parity/data.md) | Label only | [schema.ts:447](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L447)<br>[schema.ts:401](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L401)<br>[schema.ts:314](https://github.com/hemsoft-dev/hs-buddy/blob/55e4ee0653124c0aa52d3d354d2eba246356bb41/convex/schema.ts#L314) | Not applicable to the native app |

## How this was made, and its limits

The rows come from reading source, not from running either app. For each of the
eight areas, one pass enumerated the Electron routes, components, IPC handlers,
menu items, shortcut registrations and store keys and looked for the native
counterpart of each. A second, independent pass then opened every cited line,
corrected the state where the code did not support it, and searched for
capabilities the first pass had missed. The second pass made 209
corrections. A script then confirmed that every cited path exists and that
every cited line number is inside its file. Review of the pull request that
added these pages corrected two more rows.

What that does and does not establish:

- A state is a judgment from source. Nothing was built, launched or tested to
  produce this list.
- An evidence entry means a test or scene exists that covers the behavior. It
  was not executed for this checklist.
- 58 points could not be settled from this repository, mostly because the
  deciding code is in an external crate or package. Each area page ends with
  its own list.
- Granularity is uneven by design: one row per route or meaningful action
  group, not one per button.
- *Ported* is the least checked state. Review of the pull request that added
  these pages sampled the rows and found two marked *Ported* that differ in
  behavior: the embedded browser's address check and the Today task list. Both
  are corrected, but the remaining *Ported* rows have not been re-checked
  since. Treat a *Ported* row as "no difference found", not as "proven equal".

## Keeping it current

When a change ports, alters or removes a capability, update its row in the same
pull request: the state, the native source link (as a permalink to a commit that
contains the code), the difference and the evidence. When a new Electron
capability lands, add a row. Regenerating the whole list is only worth it if
the two apps have drifted far from these pages.
