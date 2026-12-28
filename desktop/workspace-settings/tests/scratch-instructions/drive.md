## Scratch space: Big drive

Drive: '/mnt/big drive'

Use only these folders on it:
- '/mnt/big drive/work'
- '/mnt/big drive/tmp' (shared with other users)

Leave everything else on the drive alone. '/mnt/big drive/work/builds' has its own rules.

Use it for temporary files that you can make again. Never put anything here that is not saved somewhere else, such as source code, uncommitted changes, notes, results or keys.

In a shared folder Workspace never removes links, sockets, lock files or session files. A marked folder that contains one of them stays whole. Most build folders do, so do not build there.

When you no longer need an item, mark it. Add delete-me-- to the start of its name and leave it where it is. Never overwrite an existing name. For example:

```sh
mv -nT -- '/mnt/big drive/work/my-task' '/mnt/big drive/work/delete-me--my-task'
```

To undo, rename it back before the cleanup:

```sh
mv -nT -- '/mnt/big drive/work/delete-me--my-task' '/mnt/big drive/work/my-task'
```

Workspace checks every hour. A cleanup deletes marked items that nothing has changed for 1 hour. The rename starts the wait again. Unmarked items stay.

Mark only what you made. Never mark the scratch folder itself. Do not use rm.

Workspace keeps a marked item while a program uses it, so stop your programs before you mark their files. It can remove read-only folders you own. It keeps named pipes and folders other users can write to. Leave unreadable folders and deletion warnings for the user to review. It also keeps a Git clone or worktree with changed files, untracked files or commits that are saved nowhere else. A marked clone goes when everything in it is on its remote, so push your commits first. Files that Git ignores go with the item. Before you mark it, look for files such as .env and copy the ones you still need. What Cargo and uv fetched into their tagged cache goes without a check.
