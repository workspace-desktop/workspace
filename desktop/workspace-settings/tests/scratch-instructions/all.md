## Scratch spaces

These folders are for temporary files on this computer. Each one has its own rules.

- Never put anything in these folders that is not saved somewhere else, such as source code, uncommitted changes, notes, results or keys.
- Mark only what you made. Never mark a scratch folder itself. Do not use rm.
- Workspace keeps a marked item while a program uses it, so stop your programs before you mark their files. It can remove read-only folders you own. It keeps named pipes and folders other users can write to. Leave unreadable folders and deletion warnings for the user to review. It also keeps a Git clone or worktree with changed or untracked files. It checks the branches, tags, stashes and the current commit, and keeps the item when one of them is saved nowhere else. Dropped commits go with the item, for example after git reset --hard, git commit --amend, a rebase or git branch -D. Give those you still need a branch and push it. A marked clone goes when everything in it is on its remote, so push your commits first. Files that Git ignores go with the item, except that names such as .env, *.key, *.sqlite and notes.md keep it outside build folders and caches. Before you mark it, look for ignored files and copy the ones you still need. What Cargo and uv fetched into their tagged cache goes without a check.

### Agent temporary files

Do not use /tmp. Use this folder instead: /home/alex/Scratch/agent-tmp

Set this in every shell you start:

```sh
export TMPDIR=/home/alex/Scratch/agent-tmp
```

Use it for logs, downloads, test data and other short-lived files.

When you no longer need an item, mark it. Add delete-me-- to the start of its name and leave it where it is. Never overwrite an existing name. For example:

```sh
mv -nT -- /home/alex/Scratch/agent-tmp/my-task /home/alex/Scratch/agent-tmp/delete-me--my-task
```

To undo, rename it back before the cleanup:

```sh
mv -nT -- /home/alex/Scratch/agent-tmp/delete-me--my-task /home/alex/Scratch/agent-tmp/my-task
```

Automatic cleanup is off. The user starts each cleanup in Settings. A cleanup deletes marked items that nothing has changed for 7 days. The rename starts the wait again. Unmarked items stay.

### Builds

Folder: /home/alex/Scratch/builds

Use it for build output, compiler caches and package caches.

Make one folder for each task. Run this before you build, with your own name instead of my-build:

```sh
SCRATCH=/home/alex/Scratch/builds/my-build
mkdir -p -- "$SCRATCH"
export CARGO_TARGET_DIR="$SCRATCH/target"
export GOCACHE="$SCRATCH/go-cache"
export npm_config_cache="$SCRATCH/npm-cache"
export PIP_CACHE_DIR="$SCRATCH/pip-cache"
export CCACHE_DIR="$SCRATCH/ccache"
```

For CMake, run `cmake -B "$SCRATCH/cmake"`.

When you no longer need an item, mark it. Add delete-me-- to the start of its name and leave it where it is. Never overwrite an existing name. For example:

```sh
mv -nT -- /home/alex/Scratch/builds/my-build /home/alex/Scratch/builds/delete-me--my-build
```

To undo, rename it back before the cleanup:

```sh
mv -nT -- /home/alex/Scratch/builds/delete-me--my-build /home/alex/Scratch/builds/my-build
```

Automatic cleanup is off. The user starts each cleanup in Settings. A cleanup deletes marked items that nothing has changed for 1 hour. The rename starts the wait again. Unmarked items stay.

### Tests

Folder: /home/alex/Scratch/tests

Use it for logs, downloads, test data and other short-lived files.

Workspace checks every 6 hours. A cleanup deletes everything in this folder that nothing has changed for 7 days. Reading a file does not count. Time when the computer is off does not count. Sleep counts. You do not need to mark anything.

You cannot undo a deletion. To keep something, move it out of this folder in time.
