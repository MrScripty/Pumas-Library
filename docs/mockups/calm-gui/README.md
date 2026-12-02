# Calm GUI mockup

Open `index.html` in a browser. It is self-contained apart from the Google
Fonts link and the plugin icons it borrows from `frontend/public/`. Everything
is clickable mock data; nothing talks to a real Pumas backend.

Deep links for review: `#run=gemma3-12b`, `#plugin=llama`, `#plugin=torch`,
`#discover`, and `,light` or `,dark` to force a theme (e.g. `#run=flux,dark`).

## What changed from the current GUI

- **Running a model is one guided panel.** ▶ on any library row opens it:
  1 engine (only compatible plugins are selectable; a missing one installs in
  place), 2 where it runs (GPU / GPU and CPU / CPU, with a live fit check), and
  3 context length for text models. Device layers, alias, keep-loaded and
  presets (runtime profiles) sit under "More settings".
- **Memory is a peripheral band.** RAM and VRAM bars along the bottom, split
  into one segment per loaded model in its engine's colour. Hovering ▶ or
  configuring a run shows a hatched preview of what it will add; the bar is
  outlined in red when it would not fit. Click a segment to find its model.
- **Plugins stay in the rail with state on the ring.** Dashed ring = not
  installed, grey = stopped, coloured = running, the dot = loaded, and a slow
  ripple on the dot = handling a request. Left and right arcs show RAM and VRAM
  share, as in the current app. Each plugin page shows what's loaded, which
  library models it can run (link toggle for Ollama), presets, version, address
  and log.
- **In-use models are visible in the library.** A coloured edge, an engine
  badge with memory and placement, and the same ripple while a request is
  running. The "Running" filter lists them.
- **Library rows keep the symbol-first controls** (star, kind, input → output,
  hold-to-delete, convert) but hide secondary actions until hover or focus.

## Calm Technology choices

- Colour only means "this engine"; everything else is neutral.
- The only ambient motion is the request ripple, and it respects reduced
  motion. Background updates never move keyboard focus.
- Failures say what to do: a damaged file offers re-download, a model that
  won't fit offers the placement that will.
- Symbols carry meaning; words are in tooltips and can fold away at narrow
  widths.
