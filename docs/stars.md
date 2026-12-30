# Starred files

A person can give files and folders a star, in the file picker and in any other program that
follows this page. All of them read and write one file:

`$XDG_DATA_HOME/workspace/stars`, usually `~/.local/share/workspace/stars`

## Format

One star is one line with a `file://` URI, and every line ends with a newline. The newest star
is last. There is no header. An example:

```
file:///home/anna/Documents/Tax%202026
file:///home/anna/Pictures/%FFold.jpg color=blue
```

- A name on Linux is a row of bytes and need not be UTF-8. Percent-encode the path byte by byte.
  These stay as they are: letters and digits of ASCII, and `!$&'()*+,-./:=@_~`. Everything else
  becomes `%` and two capital hex digits. GLib writes the same.
- The path is absolute, without `.` or `..`. A folder has no slash at its end. Links are not
  followed.
- Two lines with the same path are one star, and the first line counts.
- After the URI, a line can have fields. Each has a space in front and is `name=value`, with the
  value percent-encoded like the path. The URI has no space, so the first space ends it.
- `color` is reserved for the color of the star. Without it, the star has the usual color. No
  program writes it yet, and there is no list of colors yet.
- Ignore fields that you do not know, and keep them when you write.
- A line that is not a `file://` URI of this computer means nothing to the file picker. Do not
  show it, and keep it when you write.

A star can point to something that is gone or on a drive that is not there. Keep it, because the
drive can come back. The picker leaves such stars out of its list and never deletes them by
itself.

## Writing

1. Create the folder if it is missing.
2. Open `stars.lock` next to the file, create it if it is missing, and take an exclusive
   `flock` on it. The lock is on a file of its own because step 5 replaces `stars`. Never
   delete `stars.lock`.
3. Read `stars` again. Another program may have changed it since you last read it.
4. Change only the lines of the path in question. Keep all others byte for byte. If the path has a
   star already, giving it one again changes nothing: its line keeps its place and its fields.
5. Write everything to a new file in the same folder and rename it over `stars`. If `stars` is a
   symbolic link, replace the file it points to.
6. Release the lock.

Reading needs no lock, because the rename shows either the old file or the new one. To notice a
change, watch the folder and not the file.

## Filespace

Until Filespace uses this file, its own stars are in `starred` in
`$XDG_CONFIG_HOME/filespace/userdata.json`, a list of paths. The picker shows them together with the
others and does not change them. After Filespace has moved to the file above, it should remove
`starred` from its own, or stars that somebody takes away would come back in the picker.

The code is in `desktop/workspace-picker/src/stars.rs`.
