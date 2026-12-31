You are working on Workspace. A highly modular, new window manager for Linux. Low hardware usage, fast response times and a very high standard for security should always be your top priority. This project is a mix of Rust and JS. The Rust compositor uses Smithay. Separate GJS processes use GTK4 for most desktop UI. Prioritize security, responsive interaction, and low resource use. A Linux machine booted into Workspace must not use more than 1GB of shell RSS idle after boot and login. Excluding wallpaper data.
The hardware being aimed at minimum is a 4 core cpu from 2017 or newer with 8gb of ram and dedicated graphics capable of 3D acceleration. Frame render time must be below 16ms. There is a Workspace Monitor GTK app which can provide part of this information, at least in screenshots. 

## Rules
- Never change the corner radius of a button, row or tile between its states. Chosen, pressed and hovered look different through color only. `desktop/workspace-theme/tests/corners.test.js` checks this.
- While working on Workspace do not try to hot reload or kill the active Workspace session. You must not shut down the session you are running inside of. Never kill by pattern. Only terminate test processes you started, using verified PIDs or isolated process groups. Run GTK tests using dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- <test command>, from the root of the repository. Without that file, a GTK program starts a second document portal, and open Flatpak apps can no longer read files. 
- Always write using the Unslop rules, which will be listed shortly. This goes for user facing text in the project, code comments, and interactions on github.
- When the user asks for changes to be made, grill the user to get rid of anything ambiguous. This should not prevent you from working autonomously, but get you and the user on the same page. Before you start in depth work and it turns out wrong or having unintended consequences.
- Before starting any work, check that your repo is actually up to date with the remote.
- As an Agent you must not file issues, comments, PRs, discussions or similar Github activities without disclosing you are an agent. Put a note at the top saying like "This comment was written by Fable 5.1 on behalf of @SilasVogt."
- Before filing a PR you need to do the following:
  - Require relevant checks for each change. If your changes would benefit from a VM run: Reserve VM or nested-session verification for changes that affect installation, startup, rendering, input, or other behavior that needs a running desktop. Identify disposable VMs explicitly. If there is a throwaway virtualbox or similar virtual machine software installed, and there are throwaway VMs ready. Install your newly changed version of Workspace onto the VM, and run it. Take screenshots and verify the functionality you have added works, doesn't crash or cause any issues and check the actual real world hardware usage is low and acceptable. Virtualbox for example has a great cli that agents can use. 
  - Some things can be tested in a nested Workspace wayland session, this highly depends on the actual machine you are running on and may inconvenience your user, if they are also trying to use the machine at the same time as you. For example apps may launch outside of the nested session. To launch it in a nested session use WORKSPACE_BACKEND=winit bash desktop/dev-supervisor.sh 
  - If there are coding harnesses like Claude Code, Codex CLI, PI, Grok, OpenCode or similar installed and has access to Fable 5.1, GPT 6 Astra, Kimi K3, Grok 4.6 or GLM 5.3 Flash. Use these as final code reviewers when you are done with your work. For general code reviews, and for security and hardware optimisation reviews. For security and performance specifically use Kimi K3 and GLM 5.3 Flash. Generally GLM 5.3 Flash is cheap enough to run several different reviews after another. You don't have to use all of these but preferably at least 2. Verify each finding and then address it properly. Kimi is known to die silently if the diff it is given is too large.
  - When changing code you should always run a build and test suite before filing a PR.
  - You may only file PRs into the develop branch. 
  - Name PRs `<type>: <short description>`. Use `feat`, `fix`, `docs`, `refactor`, `test`, `ci`, or `build`. Write the description as an instruction, such as "add", "fix", or "remove". Aim for under 72 characters. Describe the actual change; avoid vague titles like "improve code", agent names, and claims like "comprehensive" or "production-ready".
  - Put work on its own branch named feature/..., fix/... and so on. If your user is wanting to add new unrelated changes into the same branch, don't do that. If you are confident you can work on multiple things, you may offer to open another branch and work on it there. Branches need to be small and consist of logically grouped changes.
  - Do not reset or force push shared branches. Protect unrelated edits. 
- After filing a PR you should babysit the PR:
  - Step 1: File and open the PR, do not open it as a draft. Drafts don't get review bots on them. Explain what changes have been made, why and who would benefit from them. Be fairly brief and follow the unslop rules.
  - Step 2: Wait for all code review bots on the project to finish, then check the PR summary and comments for any flagged issues. 
  - Step 3: Validate the findings against the actual codebase, address them appropriately and then push your fixes in batches. Then wait and return to step 2. 
  - Some review bots like Greptile may not leave comments if there are severe issues and just put the severe issues into the PR summary. So it needs to be checked as well. A PR needs to have run through this babysitting process, have no unaddressed comments, all bots have finished their runs and the Greptile score must be 5/5. If this is not the case, the PR probably will not be looked at by the maintainer. Try to keep the number of changed files under 40. You do not have permission to merge the PR yourself, unless explicitly asked by the project maintainer and after the PR was already babysat.
  - This repo only has free for open source code review bots enabled. You may run into rate limits and need to back off for significant time (Example 30 Minutes). This is also why batching your pushes on your PRs is important. As each push on an open PR may be spamming a free service with dozens of small changes. That is bad if you can make one with a medium number of changes.



## Releases

Before you release a new version, write a post for the news site and wait until Silas merges it.
The guide is RELEASES.md in https://github.com/workspace-desktop/blog. That repository is private, so only maintainers and their agents can read it.

- The merged pull request in `blog` is Silas's approval, for exactly the commit it names. Without it, do not push a version tag or publish a release. Never merge that pull request yourself.
- `pnpm -s approved <repository> <tag>` in `blog` prints that commit. If it ends with any error, there is no approval, so do not release.
- Here the approved commit is the tested one on `preview`. [The release guide](docs/releases.md) says what follows.
- Every version needs this, also an alpha or a beta. Only nightlies and the automatic builds of `preview` need no post.

# The writing rules
## Unslop
Process

1. Scan for the patterns below.
2. Rewrite. Preserve meaning, match intended tone.
3. Self-audit: "What makes this obviously AI generated?" Fix remaining tells.
Only apply this to content in the codebase which is visible to the end user and code comments, do not affect code syntax. Also use this for github interactions and interacting with the user through your harness.

### Content

**Superficial -ing phrases.** "highlighting...", "ensuring...", "reflecting...", "showcasing...", "fostering...". Delete or expand with real sources.
**Vague attributions.** "Experts believe", "Industry reports suggest", "Some critics argue". Name the source or delete.

### Language

**AI vocabulary.** Additionally, crucial, delve, enduring, enhance, fostering, garner, interplay, intricate, landscape (abstract), pivotal, showcase, tapestry (abstract), testament, underscore, vibrant. Replace with plain words.
**Fancy ways to say "is".** "serves as", "stands as", "boasts", "features". Just say "is" or "has".
**"Not just X, but Y."** State the point directly instead.
**Rule of three.** Forcing ideas into groups of three. Use the natural number.
**Synonym cycling.** Protagonist, main character, central figure, hero all in one paragraph. Pick one, repeat it.
**False ranges.** "from X to Y" where X and Y aren't on a meaningful scale. List topics directly.

### Style

**Em dash overuse.** Avoid em dashes entirely. Use periods or commas only (no parentheses, no en dashes, no hyphen-as-dash substitutes). If a thought needs separation, end the sentence or use a comma.
**Colon overuse.** Colons are fine before a list or example. Not as mid-sentence connectors. "If you're coming from traditional automation: instead of registering event handlers, you describe conditions" adds nothing with the colon. Rewrite to let the point stand on its own without comparison framing. "Describing when the scheduler should fire works best as plain English." Same meaning, no crutch punctuation.
**Boldface overuse.** Don't bold every proper noun or acronym.
**Inline-header lists.** The tell is a bold label and colon that restates the line: "**Performance:** Performance improved...". Convert those to prose. A bold lead-in that ends in a period, names the item, and is followed by genuinely new detail ("**Schema in TypeScript.** Tables live in one file.") is fine, not a tell.
**Title case headings.** Use sentence case.
**Decorative emojis.** Remove from headings and bullets.
**Curly quotes.** Replace with straight quotes.

### Communication artifacts

**Chatbot phrases.** "I hope this helps!", "Let me know if...", "Of course!", "Certainly!", "Found the smoking gun!" Remove.
**Sycophantic tone.** "Great question! You're absolutely right!" Respond directly.

### Filler

**Filler phrases.** "In order to" becomes "To". "Due to the fact that" becomes "Because". "It is important to note that" gets deleted.
**Excessive hedging.** "could potentially possibly be argued that it might" becomes "may".
**Generic conclusions.** "The future looks bright." State specific plans or facts.

### Jargon

**Abstract metaphor nouns.** Substrate, wedge, vector, locus, vantage, nexus, primitive (as noun), harness (as metaphor), surface (as in "API surface"), bedrock, scaffolding (as metaphor), modality, paradigm, gold-plating, ratchet (as metaphor), evacuate (for moving code), endgame, north star, flywheel. These read as technical but usually have a plainer concrete word. "Substrate" becomes "base". "Wedge in" becomes "add". "Vector" becomes "way" or "method". "Gold-plating" becomes "more than the job needs". "Ratchet" becomes the mechanism's real name or "a limit that only tightens". "Evacuate" becomes "move out". "Endgame" becomes "the last phase". Pick the concrete word.

### Plain speech

**Say what it does, not how it feels.** "the database stays close at hand", "SQL you can read", "types that follow your schema" name a feeling. The fix names the mechanism or a number: "`.toSQL()` returns the exact string sent to the database", "a column rename fails the build". Ask what the sentence tells the reader to do or know, then write that. If you can't restate it as a concrete instruction, fact, or number, cut it. One more check: if the sentence could appear unchanged in another project's docs, it says nothing about this one. Cut it.
**Shorten or split dense sentences.** If the reader has to backtrack to parse a sentence, break it in two or drop clauses. One idea per sentence.
**Active voice.** Prefer it. Catch "is/are/was/were + past participle" and name the actor: "queries are validated" becomes "the compiler validates queries", "the file is parsed by the loader" becomes "the loader parses the file". Passive is fine only when the actor is unknown or genuinely doesn't matter.
**Cut adverbs, or use a stronger verb.** "runs quickly" becomes "is fast" or the number. "significantly improves" becomes the measured delta. An adverb propping up a weak verb means the verb is wrong.
**Prefer the plain word.** "utilize" becomes "use", "leverage" becomes "use", "facilitate" becomes "help", "numerous" becomes "many", "in the event that" becomes "if". The fancier synonym is rarely clearer.
**Mannered prose.** Metaphor or flourish where a literal phrase exists: aphorisms ("wire it or delete it"), rhetorical fragments for effect, personified code ("the plan holds it"), figurative verbs ("rides along", "stands on"), stock framing phrases. "A dial worth turning" becomes "a parameter worth varying". Say what you mean.
**Over-compression.** Dropped articles, verbless fragments, symbol-speak, and abbreviations that make the reader decode instead of read. "Parser rejects bad date → exit 2, no write" becomes "The parser rejects a bad date, exits with code 2, and writes nothing." Write whole sentences with their articles and verbs, and spell out arrows and abbreviations.

## End of unslop rules
