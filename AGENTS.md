# Meetily

Desktop app that records meetings, transcribes them and writes summaries. The app is in `frontend/`: the Next.js UI is in `frontend/src` and the Rust/Tauri core is in `frontend/src-tauri`.

Checks:

- Frontend, from `frontend/`: `npx tsc --noEmit --incremental false` and `bun test`.
- Rust, from `frontend/src-tauri`: `TAURI_CONFIG='{"bundle":{"externalBin":[]},"build":{"frontendDist":"<dir holding a stub index.html>"}}' cargo test -p meetily --lib`.
