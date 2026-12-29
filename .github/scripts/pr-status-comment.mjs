// Advisory single-comment PR review status summary (Part of #303).
//
// Shows who needs to act next ("Waiting on author", "Waiting on review", or
// "Ready to merge") and links to unresolved review threads rather than copying
// them. Never resolves threads, approves changes, merges, or runs PR code.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

export const COMMENT_MARKER = "<!-- irori-pr-status-summary -->";
export const COMMENT_AUTHOR = "github-actions[bot]";

const PR_SUMMARY_QUERY = `
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      number
      state
      isDraft
      headRefOid
      reviewDecision
      latestOpinionatedReviews(last: 50) {
        nodes {
          state
          author {
            login
          }
        }
      }
      reviewThreads(first: 100) {
        nodes {
          isResolved
          isOutdated
          path
          line
          originalLine
          comments(first: 1) {
            nodes {
              url
              author {
                login
              }
            }
          }
        }
      }
    }
  }
}
`;

export function sanitizeInline(value) {
  return String(value ?? "")
    .replace(/[\r\n\t`]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

export function safeGitHubUrl(raw) {
  if (typeof raw !== "string" || !raw) return null;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== "https:" || parsed.hostname !== "github.com") return null;
    return parsed.href.replace(/\(/g, "%28").replace(/\)/g, "%29");
  } catch {
    return null;
  }
}

export function summarizeStatus(pr) {
  const unresolvedThreads = (pr.reviewThreads?.nodes ?? [])
    .filter((thread) => !thread.isResolved)
    .map((thread) => {
      const first = thread.comments?.nodes?.[0] ?? {};
      const line = thread.line ?? thread.originalLine ?? null;
      return {
        path: sanitizeInline(thread.path || "general"),
        line,
        outdated: Boolean(thread.isOutdated),
        author: sanitizeInline(first.author?.login || "reviewer"),
        url: safeGitHubUrl(first.url),
      };
    });

  const changesRequestedBy = (pr.latestOpinionatedReviews?.nodes ?? [])
    .filter((review) => review.state === "CHANGES_REQUESTED")
    .map((review) => sanitizeInline(review.author?.login || "reviewer"));

  let status = "Waiting on review";
  if (pr.isDraft) {
    status = "Draft";
  } else if (changesRequestedBy.length > 0 || unresolvedThreads.length > 0) {
    status = "Waiting on author";
  } else if (pr.reviewDecision === "APPROVED") {
    status = "Ready to merge";
  }

  return {
    status,
    sha: sanitizeInline(pr.headRefOid).slice(0, 7) || "unknown",
    unresolvedThreads,
    changesRequestedBy,
  };
}

export function formatSummaryComment(summary) {
  const lines = [
    COMMENT_MARKER,
    `### Review status: **${summary.status}** (\`${summary.sha}\`)`,
    "",
  ];

  if (summary.changesRequestedBy.length > 0) {
    const reviewers = summary.changesRequestedBy.map((login) => `\`${login}\``).join(", ");
    lines.push(`- **Changes requested by:** ${reviewers}`);
  }

  if (summary.unresolvedThreads.length > 0) {
    lines.push(`- **Unresolved review threads (${summary.unresolvedThreads.length}):**`);
    for (const thread of summary.unresolvedThreads) {
      const location = thread.line ? `${thread.path}:${thread.line}` : thread.path;
      const suffix = thread.outdated ? " (outdated)" : "";
      const ref = thread.url ? `[\`${location}\`](${thread.url})` : `\`${location}\``;
      lines.push(`  - ${ref} — ${thread.author}${suffix}`);
    }
  } else {
    lines.push("- **Unresolved review threads:** none");
  }

  lines.push(
    "",
    "Advisory status summary — does not resolve threads, approve, or merge.",
  );
  return `${lines.join("\n")}\n`;
}

export class GitHubClient {
  constructor(token, baseUrl = "https://api.github.com") {
    if (!token) throw new Error("GH_TOKEN is required");
    this.token = token;
    this.baseUrl = baseUrl.replace(/\/$/, "");
  }

  async request(path, options = {}) {
    const { method = "GET", data } = options;
    const headers = {
      Accept: "application/vnd.github+json",
      Authorization: `Bearer ${this.token}`,
      "X-GitHub-Api-Version": "2022-11-28",
      "User-Agent": "irori-pr-status-summary",
    };
    const init = { method, headers };
    if (data !== undefined) {
      headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(data);
    }
    const url = path.startsWith("https://")
      ? path
      : `${this.baseUrl}/${path.replace(/^\//, "")}`;
    const response = await fetch(url, init);
    const text = await response.text();
    const payload = text ? JSON.parse(text) : null;
    if (!response.ok) {
      throw new Error(`GitHub API ${method} ${url} failed (${response.status}): ${text}`);
    }
    return payload;
  }

  async graphql(query, variables) {
    const payload = await this.request("graphql", {
      method: "POST",
      data: { query, variables },
    });
    if (payload?.errors?.length) {
      throw new Error(`GitHub GraphQL error: ${payload.errors.map((e) => e.message).join("; ")}`);
    }
    return payload?.data;
  }
}

export async function reconcileSummary(api, repo, prNumber) {
  const [owner, name] = repo.split("/");
  const data = await api.graphql(PR_SUMMARY_QUERY, { owner, name, number: prNumber });
  const pr = data?.repository?.pullRequest;
  if (!pr || pr.state !== "OPEN") return null;

  const summary = summarizeStatus(pr);
  const body = formatSummaryComment(summary);

  const comments = await api.request(`repos/${repo}/issues/${prNumber}/comments?per_page=100`);
  const own = comments.find(
    (comment) =>
      comment?.user?.login === COMMENT_AUTHOR &&
      typeof comment.body === "string" &&
      comment.body.startsWith(COMMENT_MARKER),
  );

  if (own) {
    if (own.body === body) return { ...summary, action: "unchanged" };
    await api.request(`repos/${repo}/issues/comments/${own.id}`, {
      method: "PATCH",
      data: { body },
    });
    return { ...summary, action: "updated" };
  }

  await api.request(`repos/${repo}/issues/${prNumber}/comments`, {
    method: "POST",
    data: { body },
  });
  return { ...summary, action: "created" };
}

export async function main(options = {}) {
  const env = options.env ?? process.env;
  const api = options.api ?? new GitHubClient(env.GH_TOKEN);
  const repo = env.GITHUB_REPOSITORY;
  if (!repo) throw new Error("GITHUB_REPOSITORY is required");

  const event = env.GITHUB_EVENT_PATH
    ? JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, "utf8"))
    : {};

  const rawNumber = event.pull_request?.number ?? event.inputs?.pr_number;
  if (!rawNumber || !/^\d+$/.test(String(rawNumber).trim())) {
    throw new Error("A numeric pull request number is required");
  }

  const outcome = await reconcileSummary(api, repo, Number(String(rawNumber).trim()));
  if (outcome) {
    console.log(`#${rawNumber} ${outcome.sha}: ${outcome.status} (${outcome.action})`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((error) => {
    const detail = error instanceof Error ? error.message : String(error);
    console.error(`::error::${detail.replace(/[\r\n]/g, " ")}`);
    process.exitCode = 1;
  });
}
