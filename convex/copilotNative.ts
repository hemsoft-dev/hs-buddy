import { paginationOptsValidator, type PaginationOptions } from 'convex/server'
import { v } from 'convex/values'
import type { Doc } from './_generated/dataModel'
import { query, type QueryCtx } from './_generated/server'
import { copilotResultStatusValidator } from './lib/domain'

// Lists return display summaries; callers fetch existing full records on demand.
function pageOptions(options: PaginationOptions): PaginationOptions {
  if (!Number.isInteger(options.numItems) || options.numItems < 1 || options.numItems > 25) {
    throw new Error('Choose a page size from 1 to 25.')
  }
  return { ...options, maximumRowsRead: 25, maximumBytesRead: 2 * 1024 * 1024 }
}

// Native Chat saves its whole conversation: a preamble and earlier turns,
// then the turn that ran. Its preview names that last user turn. Electron
// prompts and captured reviews keep their whole prompt, and so does a turn
// that would leave nothing to show.
function promptForPreview(row: Doc<'copilotResults'>): string {
  if (row.nativeRequestId === undefined || row.category === 'pr-review') return row.prompt
  const marker = '\nUser: '
  const index = row.prompt.lastIndexOf(marker)
  if (index < 0) return row.prompt
  const turn = row.prompt.slice(index + marker.length)
  return turn.trim() === '' ? row.prompt : turn
}

function preview(text: string): string {
  let output = ''
  let count = 0
  for (const character of text) {
    if (count === 200) return output + '…'
    const code = character.charCodeAt(0)
    output += code <= 32 || (code >= 127 && code <= 159) ? ' ' : character
    count += 1
  }
  return output
}

// Electron opens metadata.prUrl only for pr-review results; the list needs it to offer that link.
function reviewedPullRequestUrl(row: Doc<'copilotResults'>): string | undefined {
  if (row.category !== 'pr-review') return
  const metadata: unknown = row.metadata
  if (typeof metadata !== 'object' || metadata === null || !('prUrl' in metadata)) return
  const url = metadata.prUrl
  return typeof url === 'string' && url.length <= 2048 ? url : undefined
}

// Electron's sidebar labels a pr-review result with metadata.prTitle.
function reviewedPullRequestTitle(row: Doc<'copilotResults'>): string | undefined {
  if (row.category !== 'pr-review') return
  const metadata: unknown = row.metadata
  if (typeof metadata !== 'object' || metadata === null || !('prTitle' in metadata)) return
  const title = metadata.prTitle
  return typeof title === 'string' ? preview(title) : undefined
}

function resultSummary(row: Doc<'copilotResults'>) {
  return {
    _id: row._id,
    promptPreview: preview(promptForPreview(row)),
    status: row.status,
    modelLabel: row.model === undefined ? undefined : preview(row.model),
    categoryLabel: row.category === undefined ? undefined : preview(row.category),
    createdAt: row.createdAt,
    completedAt: row.completedAt,
    duration: row.duration,
    hasOutput: row.result !== undefined,
    prUrl: reviewedPullRequestUrl(row),
    prTitle: reviewedPullRequestTitle(row),
  }
}

// Native reviews saved before metadata.prTitle kept their title only in the
// linked prReviewRuns row. One indexed read per such row, so a page of at most
// 25 summaries reads at most 25 more rows.
async function summarize(ctx: QueryCtx, row: Doc<'copilotResults'>) {
  const summary = resultSummary(row)
  if (row.category !== 'pr-review' || summary.prTitle !== undefined) return summary
  const run = await ctx.db
    .query('prReviewRuns')
    .withIndex('by_result', q => q.eq('resultId', row._id))
    .first()
  return run === null ? summary : { ...summary, prTitle: preview(run.prTitle) }
}

function summaries(ctx: QueryCtx, rows: Doc<'copilotResults'>[]) {
  return Promise.all(rows.map(row => summarize(ctx, row)))
}

function capturedHead(value: string | undefined) {
  return value !== undefined && /^(?:[a-f\d]{40}|[a-f\d]{64})$/i.test(value) ? value : undefined
}

export const listUsage = query({
  args: {
    paginationOpts: paginationOptsValidator,
    accountUsername: v.string(),
    org: v.string(),
    billingYear: v.number(),
    billingMonth: v.number(),
  },
  handler: async (ctx, args) => {
    const result = await ctx.db
      .query('copilotUsageHistory')
      .withIndex('by_account_period', q =>
        q
          .eq('accountUsername', args.accountUsername)
          .eq('org', args.org)
          .eq('billingYear', args.billingYear)
          .eq('billingMonth', args.billingMonth)
      )
      .order('desc')
      .paginate(pageOptions(args.paginationOpts))
    return result
  },
})

export const listResults = query({
  args: { paginationOpts: paginationOptsValidator },
  handler: async (ctx, args) => {
    const result = await ctx.db
      .query('copilotResults')
      .withIndex('by_created')
      .order('desc')
      .paginate(pageOptions(args.paginationOpts))
    return { ...result, page: await summaries(ctx, result.page) }
  },
})

export const listResultsByStatus = query({
  args: { paginationOpts: paginationOptsValidator, status: copilotResultStatusValidator },
  handler: async (ctx, args) => {
    const result = await ctx.db
      .query('copilotResults')
      .withIndex('by_status', q => q.eq('status', args.status))
      .order('desc')
      .paginate(pageOptions(args.paginationOpts))
    return { ...result, page: await summaries(ctx, result.page) }
  },
})

export const listResultsByCategory = query({
  args: { paginationOpts: paginationOptsValidator, category: v.string() },
  handler: async (ctx, args) => {
    const result = await ctx.db
      .query('copilotResults')
      .withIndex('by_category', q => q.eq('category', args.category))
      .order('desc')
      .paginate(pageOptions(args.paginationOpts))
    return { ...result, page: await summaries(ctx, result.page) }
  },
})

function reviewSummary(row: Doc<'prReviewRuns'>) {
  return {
    _id: row._id,
    resultId: row.resultId,
    titlePreview: preview(row.prTitle),
    status: row.status,
    modelLabel: row.model === undefined ? undefined : preview(row.model),
    accountLabel: row.ghAccount === undefined ? undefined : preview(row.ghAccount),
    reviewedHeadSha: capturedHead(row.reviewedHeadSha),
    reviewedThreadStats: row.reviewedThreadStats,
    createdAt: row.createdAt,
    updatedAt: row.updatedAt,
    completedAt: row.completedAt,
  }
}

export const listReviews = query({
  args: {
    paginationOpts: paginationOptsValidator,
    owner: v.string(),
    repo: v.string(),
    prNumber: v.number(),
  },
  handler: async (ctx, args) => {
    const result = await ctx.db
      .query('prReviewRuns')
      .withIndex('by_pr', q =>
        q.eq('owner', args.owner).eq('repo', args.repo).eq('prNumber', args.prNumber)
      )
      .order('desc')
      .paginate(pageOptions(args.paginationOpts))
    return { ...result, page: result.page.map(reviewSummary) }
  },
})

// One PR's runs, newest first, whatever owner and repo casing they were saved
// with: Electron saved the configured organization's spelling verbatim. Each
// page reads the PR number's runs (any repository) within the page bounds and
// keeps those whose owner and repo match case-insensitively, so a page can
// hold fewer rows than asked for while more remain; callers follow the cursor.
export const listReviewsForPr = query({
  args: {
    paginationOpts: paginationOptsValidator,
    owner: v.string(),
    repo: v.string(),
    prNumber: v.number(),
  },
  handler: async (ctx, args) => {
    const owner = args.owner.toLowerCase()
    const repo = args.repo.toLowerCase()
    const result = await ctx.db
      .query('prReviewRuns')
      .withIndex('by_number', q => q.eq('prNumber', args.prNumber))
      .order('desc')
      .paginate(pageOptions(args.paginationOpts))
    return {
      ...result,
      page: result.page
        .filter(row => row.owner.toLowerCase() === owner && row.repo.toLowerCase() === repo)
        .map(reviewSummary),
    }
  },
})
