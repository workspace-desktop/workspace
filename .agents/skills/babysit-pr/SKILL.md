---
name: babysit-pr
description: Look after a pull request in the Workspace repository after filing it, until every review bot is done and every finding is handled. Use after you open a PR here, or when the user says "babysit".
---

# Babysit a pull request

These are the rules of this repository. If you also have a general skill for pull requests, such as `shepherd-prs`, follow both.

1. Open the PR into `develop`, not as a draft. Drafts get no review bots. Say what changed, why, and who benefits from it. Be fairly brief.
2. Wait until all review bots and checks are done. Then read the PR summary, the reviews and all comments. Some bots, such as Greptile, only write severe issues into the summary.
3. Check each finding against the code. Fix the real ones. Answer the wrong ones with the reason.
4. Push all fixes together, then go back to step 2.

The PR is ready when

- all checks and bots are done,
- no comment is without a fix or an answer,
- Greptile gives 5/5, if it reviewed the PR.

The maintainer probably does not look at a PR before that.

## Limits

- Try to stay below 40 changed files.
- The review bots are free plans for open source and have rate limits. Each push can start all of them again, so do not push many small changes. If a bot reached its limit, wait, for example 30 minutes.
- Do not merge the PR, unless the maintainer explicitly asks for it and all of the above is done.
