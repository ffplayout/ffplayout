# Graphics: projects to watch

Projects that might become useful for the [native graphics engine](graphics_todo.md).
Nothing here is decided. Keep an eye on them and re-evaluate from time to time.

## fframes

- [ ] Watch [fframes](https://github.com/dmtrKovalenko/fframes) (Rust, MIT,
  programmatic video rendering with SVG frames and Skia GPU export) and decide
  later whether it fits ffplayout.
- [ ] Possible uses: animated overlays (lower thirds, logo, ticker, clock, now
  and next) fed with live playlist data, and pre-rendered filler, intro, outro
  and error clips from templates.
- [ ] Check before any use: real-time frame generation (it targets offline
  rendering), alpha output, headless operation without a GPU, the Skia build
  and size impact on Docker images and packages, and the integration path
  (pipe, socket or native compositor).

## Graphite

- [ ] Watch [Graphite](https://github.com/GraphiteEditor/Graphite) (Rust,
  node-based procedural 2D graphics and motion graphics engine) and check
  whether its graph engine (for example the `graphene` crates) can be used as a
  library for template-based, data-driven graphics.
- [ ] Check license, API stability, whether it can be embedded without the
  editor, and real-time rendering performance.
