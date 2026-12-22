# Third-party notices

Workspace is licensed under the GNU General Public License, version 3 (see
`LICENSE`). Some of it started life as code from other projects under more
permissive licences. Their terms travel with that code and are reproduced here.

## Smithay (MIT)

The compositor, `m0/the-core`, is built on the [Smithay](https://github.com/Smithay/smithay)
library and grew out of its example compositors. The following are derived from the
`smallvil` and `anvil` examples in the Smithay repository:

- `m0/the-core/src/grabs/move_grab.rs` and `m0/the-core/src/grabs/resize_grab.rs`:
  the interactive move and resize pointer grabs, lifted from `smallvil` and renamed.
- `m0/the-core/src/input.rs`, `src/state.rs`, `src/handlers.rs` and `src/winit.rs`:
  the skeleton of each began as the `smallvil` equivalent and has since been rewritten
  around it.
- `m0/the-core/resources/cursor.rgba`: the 64×64 fallback cursor image from `anvil`.

```
MIT License

Copyright (c) 2017 Victor Berger and Victoria Brekenfeld

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Rust dependencies

Every crate the two Rust programs link is under one of the licences allowed in
`deny.toml` at the repository root: the permissive MIT, Apache-2.0, BSD, ISC,
Zlib, 0BSD, Unlicense and Unicode-3.0; CDLA-Permissive-2.0 for the `webpki-roots`
certificate bundle; and MPL-2.0, a file-level copyleft, for `option-ext`
(modifications to that crate's own files must be published under the MPL, which
does not extend to the rest of the program). CI checks the graph against that
list; `cargo deny --config ../../deny.toml list` in either crate directory
prints the full inventory.

## Sounds

Files in `m0/the-theme/sounds`. The ones not listed here belong to Workspace.

- `startup.ogg`: "UI Completed Status Alert Notification SFX002" by Headphaze,
  made shorter and quieter. <https://freesound.org/people/Headphaze/sounds/277032/>,
  licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
- `warning.ogg`: "Warning sound notification" by Froey_.
  <https://freesound.org/people/Froey_/sounds/818442/>, released under
  [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).
