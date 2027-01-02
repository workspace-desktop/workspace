# Branches and releases

Start feature and fix branches from `develop` and open their PRs into `develop`.
Use names such as `feature/display-settings` or `fix/resolver-reload`. `develop`
is the default branch and contains work accepted for integration.

| Branch or channel | Purpose | Build publication |
| --- | --- | --- |
| `develop` | Integrate reviewed changes | Nightly at 03:30 UTC when the source commit has changed |
| `preview` | Test a selected release candidate | A separate prerelease for each passing preview push |
| `main` | Record accepted releases | A versioned release when a maintainer pushes a tag like `v1` or `v1.1`, or a prerelease for `v1-alpha`, `v1-beta` and `v1-rc` |

Nightly is a build channel, not a branch. Its rolling `nightly` tag is replaced
on each successful publication. Preview tags include the full source commit and
remain available for testers to identify their build. The workflow rejects a version
tag when its commit is not on `main`.

## Version numbers

A version is one number, like in GNOME. Before it is finished it is an alpha, then a beta,
then a release candidate. The first of each has no number of its own. The next smaller
version has a number after a dot and goes through the same stages:

| people read | tag | pacman | RPM and dpkg |
| --- | --- | --- | --- |
| Workspace 1 Alpha | `v1-alpha` | `1alpha` | `1~alpha` |
| Workspace 1 Alpha 2 | `v1-alpha.2` | `1alpha.2` | `1~alpha.2` |
| Workspace 1 Beta | `v1-beta` | `1beta` | `1~beta` |
| Workspace 1 Release Candidate | `v1-rc` | `1rc` | `1~rc` |
| Workspace 1 | `v1` | `1` | `1` |
| Workspace 1.1 Alpha | `v1.1-alpha` | `1.1alpha` | `1.1~alpha` |
| Workspace 1.1 | `v1.1` | `1.1` | `1.1` |
| Workspace 2 Alpha | `v2-alpha` | `2alpha` | `2~alpha` |

Every package manager sorts them in this order.

Every project of the organization uses these numbers, also Filespace, the newsreader and
each new app. The first version of an app is 1 Alpha, never 0.1.0.

- `Cargo.toml` and `package.json` only accept three numbers. Write `1.0.0-alpha`,
  `1.0.0-alpha.2`, `1.0.0-beta`, `1.0.0-rc`, `1.0.0` or `1.1.0-alpha` there. No window,
  menu, file name, web page or text for people shows that form.
- A program that is a part of Workspace has no version of its own. Its `Cargo.toml` says
  `0.0.0`, and its About page shows the version of Workspace.

All three branches run CI on pushes. Pull requests run CI against their proposed
merge commit. Release builds run the same CI workflow against the exact source
commit before compiling and publishing the archive. CI covers automated checks;
it does not establish that a desktop works on real hardware.

## Promote a release

1. Test a nightly from `develop` and record its full source commit. Create a
   temporary `release/<version>` branch at that commit and open a maintainer
   promotion PR into `preview`. Using a fixed branch keeps later `develop`
   changes out of the candidate. Do not use the moving `develop` branch itself
   as the promotion PR head.
2. Merge the promotion after review. Use a merge commit for promotions so branch
   ancestry is preserved. The push to `preview` runs CI and produces a prerelease.
   Test the result in a disposable VM on every system that the table in
   [packaging/README.md](../packaging/README.md) names, also on Ubuntu, Mint and Debian
   each, including installation, startup, input, displays, and resource use. A PR into `develop` needs only one system.
3. Keep unrelated development on `develop` while testing the candidate. Fix a
   candidate bug through `develop`, then cherry-pick the needed fix onto a
   temporary `release/<version>-fix` branch based on `preview` and open another
   maintainer promotion PR into `preview`. Check that the fix exists in both
   branches before continuing.
4. Open a maintainer promotion PR from `preview` into `main`. After review and
   explicit maintainer approval, merge it with a merge commit. Tag that commit
   with the chosen version and push the tag. CI and release builds run again.
   The stable archive is a new build of the accepted source, not the identical
   binary archive previously published for preview.

The explicit approval in step 4 is a merged post for the news site. The post is in the
private repository [`blog`](https://github.com/workspace-desktop/blog), whose RELEASES.md
describes how to write it. It names the version and the tested commit on `preview`. When
Silas merges it, an agent may merge that commit from `preview` into `main` and push the tag
of that version. The approval is for nothing else, and every test, check and review in this
guide is still needed. The one exception is a system that the pull request of the post names
as not tested. By merging it, Silas accepts that.

The promotion PR merges whatever is on `preview` at that moment. Merge it with
`gh pr merge --merge --match-head-commit <approved commit>`, which refuses any other commit.
If `preview` has moved on, ask for a new approval.

Agents file ordinary work into `develop`. They can also test a release and write its post. For
the pull requests and the tag of a release, these rules count:

- When Silas asks for a release, an agent may open the PRs into `preview`. It merges them only
  if Silas asks for that too.
- When Silas has merged the post for the news site, an agent may open the PR from `preview`
  into `main`, merge the approved commit and push the version tag. That is step 4 above.

Every other merge or tag of a release is up to the maintainer. No workflow automatically merges
a PR. The `PR target` check accepts ordinary PRs into `develop`, same-repository `release/*`
PRs into `preview`, and same-repository `preview` PRs into `main`.

## Builds and retries

The Actions workflow named **Release builds** supports manual nightlies. Select
`develop`; select `force` to rebuild an unchanged commit. Manual runs from other
branches fail rather than publishing an incorrectly labelled nightly.

Archives contain source and release binaries for the runner's architecture.
Release notes state the build distribution and glibc version. Extract the archive
and run `bash desktop/session/install-systemd-session.sh --no-build` after installing
runtime dependencies from [the session guide](../desktop/RUNNING-AS-A-SESSION.md).
Older distributions may need to build from source.

The workflow does not build packages. For a versioned release, a maintainer runs
[`packaging/obs/prepare.sh`](../packaging/README.md#for-a-build-service) at its tag and
uploads the result to the openSUSE Build Service, first to a test project. Each package is
tried in a virtual machine, as a new install and as an update of the last version. Then the
same source packages go to the project that people install from. The
[install page](../INSTALL.md) has the commands, and `workspacedesktop.org/packages/` leads
to that project.

A failed test or build prevents publication. A failed run can be rerun from Actions.

GitHub does not let the workflow publish a commit when the workflow files on `develop` have
changed since then. A nightly run fails in that case, and the last nightly stays. Start a
new run on `develop`, because a rerun builds the same commit again. A preview
has the same limit: do not merge changes to workflow files into `develop` until its build
is published.

The rolling nightly uses separate delete and create operations. If publication fails
between them, its URL can be unavailable or point to an incomplete release. Start a manual
run on `develop` with `force` enabled to rebuild and replace it.
Existing preview and stable releases are not overwritten by reruns.
If a publication needs repair, inspect its tag, source commit, and assets before
making a manual correction. Do not move stable tags to different source commits.

## Repository settings

Set `develop` as the GitHub default. Keep `preview` and `main` when deleting merged
feature branches. CodeRabbit is configured to review all three target branches;
other review apps need equivalent repository access and branch coverage.

Once the repository is public, GitHub offers branch protection for it. Protect
`develop`, `preview`, and `main` against deletion and force pushes. Protect `v*`
tags against updates and deletion as well; workflow checks cannot prevent a maintainer
from moving an unprotected tag after publication. Require passing CI and resolved review
conversations, and restrict release promotions to maintainers. The workflow's
`PR target` check only reports violations until GitHub requires it for merging.
Making the repository public is a separate maintainer decision.
