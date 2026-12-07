# Decisions

- **D1 Port, don't rewrite.** The repo already had versioned migrations, ndjson streaming, a scheduler, a curator, a module system with a thermal/power governor and Piper TTS. v2 moves them into the new crates instead of rewriting.
- **D2 Extra states.** `Queued` and `Paused` (governor) are kept as additional assistant states next to `idle|thinking|tool|speaking|error`.
- **D3 Old TUI face replaced** by the SDF head in `rpai-render`.
- **D4 Renderer purity.** `rpai-render` takes only `dt`, seed, events and size. No `Instant::now`, no `thread_rng`, no tokio, no threads. Keeps it wasm-safe and snapshot-testable.
- **D5 ratatui 0.30.** Ratzilla 0.3.1 depends on ratatui ^0.30.1, same as the current TUI, so one `Buffer` type is shared.
- **D6 Event bus robustness.** Every event has a monotonic `seq`; clients get a `Snapshot` on connect and after a `Lagged` error. The server sends topology only; layout is computed on the client. Visible nodes are capped (hubs + top N by recency/use).
- **D7 Data safety.** Original `rpai.db` is never moved or deleted. First run copies it with `VACUUM INTO` into `~/.local/share/rpai/`. Graph tables are new migrations; `sector_*` tables stay.
- **D8 Default bind** changes from `0.0.0.0` to `127.0.0.1`.
- **D9 wasm build only in CI.** The dev machine has no rustup/wasm32 target and no passwordless sudo. The wasm client is built by GitHub Actions; native code is checked locally.
- **D10 Config.** One flat key space (`models.chat`, `server.addr`, ...) read from `~/.config/rpai/config.toml` and overridden by `RPAI_<KEY>` env vars (dots become underscores). Legacy `JARVIS_*` variables are gone; `rpai init` writes the new file.
- **D11 Provider trait moves to the start of phase 4** (curator, recall and consolidation need chat and embeddings and their tests need the mock provider). Until then the pipeline uses `OllamaClient` directly.
- **D12 Graph is the source of truth.** `sector_memory` / `sector_projects` are frozen (no more writes). Migration v5 gives every legacy-imported entity an observation (description + embedding) so recall treats all data uniformly.
- **D13 Event streams.** `Token` and `Done` carry `stream` (`chat:<session>` or `task:<id>`); clients append only their own session's stream to the chat panel, so background agent tokens never leak into it.
- **D14 Error look is held** for 3 s by the director before the next state shows; every `Done` returns the bus to `Idle`.
- **D15 Web serving plan.** `build.rs` of the server embeds `crates/rpai-web/dist` when present (else a fallback page); CI and release builds run `trunk build` first. Implemented in phase 6. If WebGL2 lacks braille glyphs, default to `CanvasBackend`.
