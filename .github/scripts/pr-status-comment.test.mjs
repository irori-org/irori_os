import assert from "node:assert/strict";
import test from "node:test";
import {
  COMMENT_AUTHOR,
  COMMENT_MARKER,
  formatSummaryComment,
  reconcileSummary,
  summarizeStatus,
} from "./pr-status-comment.mjs";

function makePr(overrides = {}) {
  return {
    number: 310,
    state: "OPEN",
    isDraft: false,
    headRefOid: "a58ac3d81234567890",
    reviewDecision: "REVIEW_REQUIRED",
    latestOpinionatedReviews: { nodes: [] },
    reviewThreads: { nodes: [] },
    ...overrides,
  };
}

test("classifies draft, waiting on review, waiting on author, and ready to merge", () => {
  assert.equal(summarizeStatus(makePr({ isDraft: true })).status, "Draft");
  assert.equal(summarizeStatus(makePr()).status, "Waiting on review");
  assert.equal(
    summarizeStatus(
      makePr({
        latestOpinionatedReviews: {
          nodes: [{ state: "CHANGES_REQUESTED", author: { login: "nicosandller" } }],
        },
      }),
    ).status,
    "Waiting on author",
  );
  assert.equal(
    summarizeStatus(
      makePr({
        reviewDecision: "APPROVED",
        reviewThreads: {
          nodes: [
            {
              isResolved: false,
              isOutdated: false,
              path: "crates/irori/src/server.rs",
              line: 42,
              comments: {
                nodes: [
                  {
                    url: "https://github.com/irori-org/irori_os/pull/310#discussion_r1",
                    author: { login: "superflyer11" },
                  },
                ],
              },
            },
          ],
        },
      }),
    ).status,
    "Waiting on author",
  );
  assert.equal(
    summarizeStatus(makePr({ reviewDecision: "APPROVED" })).status,
    "Ready to merge",
  );
});

test("links unresolved threads safely and ignores non-GitHub URLs", () => {
  const summary = summarizeStatus(
    makePr({
      reviewThreads: {
        nodes: [
          {
            isResolved: false,
            isOutdated: true,
            path: "crates/irori/src/main.rs",
            line: null,
            originalLine: 18,
            comments: {
              nodes: [
                {
                  url: "https://github.com/irori-org/irori_os/pull/310#discussion_r2",
                  author: { login: "nicosandller" },
                },
              ],
            },
          },
          {
            isResolved: false,
            isOutdated: false,
            path: "evil/`path`",
            line: 1,
            comments: {
              nodes: [{ url: "https://evil.example/x", author: { login: "attacker" } }],
            },
          },
        ],
      },
    }),
  );

  const body = formatSummaryComment(summary);
  assert.match(body, /Waiting on author/);
  assert.match(
    body,
    /\[`crates\/irori\/src\/main\.rs:18`\]\(https:\/\/github\.com\/irori-org\/irori_os\/pull\/310#discussion_r2\) — nicosandller \(outdated\)/,
  );
  assert.doesNotMatch(body, /evil\.example/);
});

test("creates one bot comment, avoids no-op edits, and updates in place", async () => {
  let currentPr = makePr();
  const comments = [];
  const calls = [];
  const api = {
    async graphql() {
      return { repository: { pullRequest: currentPr } };
    },
    async request(path, options = {}) {
      const method = options.method ?? "GET";
      calls.push({ method, path });
      if (method === "GET") return comments;
      if (method === "POST") {
        const created = { id: 10, user: { login: COMMENT_AUTHOR }, body: options.data.body };
        comments.push(created);
        return created;
      }
      if (method === "PATCH") {
        comments[0].body = options.data.body;
        return comments[0];
      }
      throw new Error(`Unexpected ${method} ${path}`);
    },
  };

  const first = await reconcileSummary(api, "irori-org/irori_os", 310);
  assert.equal(first.action, "created");
  assert.equal(comments.length, 1);
  assert.ok(comments[0].body.startsWith(COMMENT_MARKER));

  const second = await reconcileSummary(api, "irori-org/irori_os", 310);
  assert.equal(second.action, "unchanged");
  assert.equal(calls.filter((c) => c.method === "PATCH").length, 0);

  currentPr = makePr({ reviewDecision: "APPROVED" });
  const third = await reconcileSummary(api, "irori-org/irori_os", 310);
  assert.equal(third.action, "updated");
  assert.match(comments[0].body, /Ready to merge/);
});
