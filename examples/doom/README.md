# Doom Example

Example project running doom through tinywasm, using WASI P1.

From the repo root, run:

```sh
cargo doom /path/to/doom1.wad
```

On Linux, audio requires ALSA development headers.
Saves and settings go in `tinywasm-doom` under your platform’s user config directory.
