## Scratch space: Tests

Folder: /home/alex/Scratch/builds

Use it for temporary files that you can make again. Never put anything here that is not saved somewhere else, such as source code, uncommitted changes, notes, results or keys.

When you no longer need an item, mark it. Add delete-me-- to the start of its name and leave it where it is. Never overwrite an existing name. For example:

```sh
mv -nT -- /home/alex/Scratch/builds/my-task /home/alex/Scratch/builds/delete-me--my-task
```

To undo, rename it back:

```sh
mv -nT -- /home/alex/Scratch/builds/delete-me--my-task /home/alex/Scratch/builds/my-task
```

Workspace never deletes anything here. Settings lists the marked items so the user can remove them.

Mark only what you made. Never mark the scratch folder itself. Do not use rm.
