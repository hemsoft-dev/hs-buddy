import { convexTest } from 'convex-test'
import { makeFunctionReference, type ApiFromModules, type FunctionReturnType } from 'convex/server'
import { expect, test } from 'vitest'
import schema from '../schema'
import type * as nativeModule from '../copilotNative'

const modules = import.meta.glob('../**/*.*s')
type NativeApi = ApiFromModules<{ copilotNative: typeof nativeModule }>['copilotNative']
const reviews: NativeApi['listReviews'] = makeFunctionReference('copilotNative:listReviews')
const reviewsForPr: NativeApi['listReviewsForPr'] = makeFunctionReference(
  'copilotNative:listReviewsForPr'
)
const first = { numItems: 2, cursor: null }

test('a PR finds its runs whatever owner and repo casing they were saved with', async () => {
  const t = convexTest(schema, modules)
  await t.run(async ctx => {
    const resultId = await ctx.db.insert('copilotResults', {
      prompt: '',
      status: 'completed',
      createdAt: 1,
    })
    const saved: [string, string, number, number][] = [
      ['TEAM', 'Private', 7, 1],
      ['Team', 'PRIVATE', 7, 2],
      ['team', 'private', 7, 3],
      // Another repository's and another PR's runs are never listed.
      ['team', 'public', 7, 4],
      ['other', 'private', 7, 5],
      ['Team', 'Private', 8, 6],
    ]
    for (const [owner, repo, prNumber, createdAt] of saved) {
      await ctx.db.insert('prReviewRuns', {
        owner,
        repo,
        prNumber,
        prUrl: `https://github.com/${owner}/${repo}/pull/${prNumber}`,
        prTitle: `${owner}/${repo}`,
        status: 'completed',
        resultId,
        prompt: 'private review prompt',
        createdAt,
        updatedAt: createdAt,
      })
    }
  })
  const titles: string[] = []
  let cursor: string | null = null
  let done = false
  // Pages of two read the number's runs across repositories; following the
  // cursor collects every matching run once, newest first.
  for (let request = 0; request < 10 && !done; request += 1) {
    const page: FunctionReturnType<typeof reviewsForPr> = await t.query(reviewsForPr, {
      owner: 'Team',
      repo: 'Private',
      prNumber: 7,
      paginationOpts: { numItems: 2, cursor },
    })
    titles.push(...page.page.map(row => row.titlePreview))
    cursor = page.continueCursor
    done = page.isDone
  }
  expect(done).toBe(true)
  expect(titles).toEqual(['team/private', 'Team/PRIVATE', 'TEAM/Private'])
  // The case-sensitive query still finds only its exact spelling.
  const exact = await t.query(reviews, {
    owner: 'TEAM',
    repo: 'Private',
    prNumber: 7,
    paginationOpts: first,
  })
  expect(exact.page.map(row => row.titlePreview)).toEqual(['TEAM/Private'])
})
