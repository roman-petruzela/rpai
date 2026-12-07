# Progress

Branch: `v2`. Read this at the start of every session.

## Phases
- [x] 0 Setup (branch, agents, docs)
- [x] 1 Foundation: workspace split, proto, event bus + Snapshot/seq/lag recovery, TOML config + RPAI_* env, graph schema + migration (v4), WS endpoint, clap CLI (`serve`, `doctor`, `init`), JARVIS removed, legacy DB import
  - Deferred: `LlmProvider` trait + OpenAI-compat + mock (start of phase 5, needs tool calling), argon2 password login + session tokens (phase 6; bearer token auth works now), `rpai tui` subcommand (phase 2)
- [~] 2 Renderer MVP (end-to-end chat verified with llama3.2:3b + mock-provider WS test; web client runtime still unverified): `rpai-render` (braille canvas, graph physics, camera, director, pulses, HUD, chat panel, input layer), `rpai-tui` over WebSocket, `rpai-web` Ratzilla shell (wasm checked in CI only), CI workflow
- [x] 3 Head (SDF raymarch, expressions, monocle, collar, bow), nerve fibers with port assignment, director moods, calm glitch, boot sequence. Visual polish was checked only via `tools/ansi2png.py` frame dumps; needs a human look on a real terminal.
- [ ] 4 Memory graph, curator, recall, consolidation, UI
- [ ] 5 Agent, tools, sandbox, tasks, approvals
- [ ] 6 QoL, i18n, persona, web polish
- [ ] 7 Performance, lite, kitty, CI, docs, merge

## Known issues
- No wasm32 target locally; wasm client verified only in CI.
- Docker daemon is not running on dev machine.
- Installed models: llama3.1:8b, llama3.2:3b, nomic-embed-text.
- Running an old `target/debug/rpai` in the repo dir migrated `./rpai.db` to schema v4 in place (additive; `sector_*` tables intact, backup `rpai.db-backup-v2` created). No data lost. Never run stale binaries from the repo dir.
- Dev tip: use `RPAI_PATHS_DATABASE=/tmp/x.db` when experimenting.
- Review follow-ups (phase 5): `pipeline::spawn` needs a cancel handle so Cancel/new chat stops the run (not just the forwarder); snapshot should include `TaskProgress` state; Db poisoned-mutex recovery; doctor `docker info` should be async with timeout; two production `expect`s (scheduler, process).
- Unverified: braille/box glyph coverage in Ratzilla's WebGL2 font atlas (may need Canvas backend or custom atlas). Web client is not yet embedded in/served by the server (old `static/index.html` is still served at `/`).
- Not yet done in TUI: markdown/syntect, command palette, mouse click on nodes, hi-res kitty mode, adaptive quality driver, slash commands, sessions.
- Dev tools: `cargo run -p rpai-render --example dump -- <state> <frames> <cols> <rows> <nodes> > f.ansi` then `python3 tools/ansi2png.py f.ansi f.png`.
