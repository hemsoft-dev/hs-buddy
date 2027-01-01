# Native automation

Open Automation in Buddy Native to manage jobs, their schedules and run
history. The data lives in the same Convex deployment as Electron Buddy, so
both apps show and edit the same jobs. Jobs, Schedules and Runs are tabs.
Filter searches the loaded names, commands, prompts, cron expressions and run
states. Lists scroll continuously through loaded items; Tab reaches every input
and action.

The status line shows the connection and what the dispatcher is doing. When
the backend is unreachable, the last loaded lists stay visible and the status
says Offline. Buddy reloads the lists every few seconds and after each change.

## Jobs

New job opens the editor. Every job has a name, an optional description and a
worker:

| Worker    | Fields                                                                                                                                                             |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Command   | Command, shell (PowerShell, Bash or Command Prompt), optional working directory, timeout and environment as a JSON object of variable names and string values |
| AI prompt | Prompt, optional model, target repository as `owner/name` and timeout                                                                                              |
| Skill     | Skill name, optional action, parameters as JSON and timeout                                                                                                        |

Input parameters, a JSON array of `{ "name", "type", "required" }` objects,
describe what a run may receive. Timeouts are whole milliseconds from 1 to
86,400,000. Without one, a command stops after 30 seconds and an AI or
skill run after two minutes. Editing keeps
fields the native editor does not show, such as `maxTokens` and
`temperature`. Clearing a field removes it. Duplicate opens a copy named
"… copy" that is saved as a new job. Delete asks for confirmation.

AI and skill jobs use the GitHub account and model from Copilot settings
unless the job names a model. When the account setting is empty, Buddy uses
the GitHub CLI's active account, checked again every few minutes. Each run
keeps the account it started with. Skills are read from `~/.agents/skills`.
An AI or skill run shows its response in Runs as it arrives. Its private
working state is removed when the run ends, including after a cancel or
timeout.

## Running a job

Run now asks for optional JSON input and queues one run. Buddy saves the
request with its own ID before sending it. If the reply is lost, the request
stays on screen: Check again asks the server whether it arrived, and Retry
same request sends the same ID, which the server accepts at most once. Discard
removes a request the server rejected, for example because the job was
deleted; if the server did receive it, the run still appears in Runs. No
new run can be queued until the request is resolved or discarded.

## Schedules

A schedule runs one job on a five-field cron expression (minute, hour, day of
month, month, weekday) in an IANA timezone such as `America/New_York`. The
visual Cron Builder offers all `00..59` minutes for Hourly and other recurring
frequencies. When
missed decides what happens to times that passed while no app was running:
skip them, run the latest one, or run every one. Schedules can carry JSON
parameters for the job. Pause and Enable send the intended state, not a
toggle, so a repeated click cannot flip it back. The cron expression and
timezone are checked when a schedule is saved, even while it is paused.

The server calculates next run times and missed runs. The Schedules tab shows
the next and last run in the schedule's own timezone, such as
"Tue 2026-10-20 09:00 EDT", so it reads against the cron expression. Buddy Native has no
local scheduler; it only takes queued runs from the server.

## The dispatcher

The dispatcher starts when Buddy Native opens, whichever section is visible,
and checks the queue every two seconds. It takes the oldest queued run first,
one at a time.
The server's claim is atomic, so when Electron and Native are both open, each
run executes in exactly one of them.

Before a worker starts, Buddy records a durable permit next to the
configuration file. After a crash, restart or lost reply, Buddy asks the
server what happened to that run and reports a result it already has. It
never starts the same run a second time. If the outcome cannot be settled
safely, the status says the dispatcher needs attention and no other run starts.
Cancel stuck run, shown in the status area, settles it even when the run is no
longer in the recent Runs list.

Each run's output is captured up to 512,000 bytes. The editor allows up to
1,024 environment variables with 65,536 bytes of names and values, the same
limit the command worker enforces. Cancel run on the Runs
tab asks the server to cancel. Once the server records it, a run this app is
executing stops its process and every process that process started, at once;
Buddy then waits up to five seconds for the remaining output. If the server
cannot be reached, the job keeps running and Cancel can be tried again.
Processes the job did not start are left alone. A timeout stops the run the
same way and records a failure.

## Runs

Runs lists recent runs with their state, job, whether a schedule or a
person started them, start time in local time and duration. Failures show
their error. Show output opens the run's standard output, followed by any
standard error; a running job's output updates live. Outputs longer than 16 KB
open on their trailing 16 KB preview with a **Show full output** button to
expand the complete captured text without dropping earlier bytes.

## Unconfirmed changes

Saving, deleting, pausing and enabling are recorded before they are sent.
If the reply is lost, Buddy does not send the change again, because it may
already have been applied. Editing stays locked: Refresh shows whether the
change landed, then Discard removes the local record. Discarding never undoes
a change on the server. A confirmed change whose local cleanup failed offers
Finish cleanup.

## Privacy

Commands, prompts, environment values, inputs and outputs are not written to
logs. Recovery records stay in the configuration folder and hold only what is
needed to settle the pending request.
