# J.A.R.V.I.S.

A local personal AI assistant built with Rust, Axum, SQLite and Ollama. It has
a web interface, an animated terminal client, long-term memory, selective web
search and optional local speech through Piper.

## Requirements

- Rust toolchain (`rustc` and `cargo`)
- Ollama running locally, with the models `llama3.1:8b` and `nomic-embed-text`
- Optional: a Piper HTTP server for speech, and an audio player
  (`pw-play`, `paplay`, `aplay` or `ffplay`) for the terminal client

## Setup and run

```bash
./setup.sh                    # checks Ollama, pulls models, builds everything
cargo run --release           # server + web interface on http://127.0.0.1:3000
cargo run --release -p jarvis-tui   # terminal client (separate process)
```

The server can run headless (for example as a systemd service). The terminal
client connects to it over HTTP (`JARVIS_URL`), so it can also run from another
machine. Both clients share the `default` session.

Terminal keys: `Enter` send · `Esc` cancel generation and speech · `Ctrl+S`
toggle web search · `Ctrl+T` toggle voice · `Ctrl+F` large face view ·
`PgUp/PgDn` scroll · `Ctrl+C` quit. In the web interface, click the face to
enlarge it.

## Configuration

All settings are environment variables. `.env.example` lists every one with
its default. The most important ones:

| Variable | Default | Purpose |
|---|---|---|
| `JARVIS_ADDR` | `0.0.0.0:3000` | Bind address. Use `127.0.0.1:3000` for local-only access. |
| `JARVIS_API_TOKEN` | – | Requires a bearer token for `/api/*`. **Set this whenever the server is reachable from the network.** |
| `OLLAMA_HOST` | `http://127.0.0.1:11434` | Ollama URL. |
| `JARVIS_MODEL` | `llama3.1:8b` | Chat model. |
| `JARVIS_MEMORY_MODEL` | chat model | Model for memory analysis. |
| `JARVIS_KEEP_ALIVE` | `30m` | How long Ollama keeps the model loaded. |
| `JARVIS_WEB_SEARCH` | `true` | `false` disables web search entirely. |
| `JARVIS_MEMORY_AUTO` | `true` | Automatic memory analysis. |
| `JARVIS_TTS_URL` | – | Piper HTTP server; enables voice. |
| `JARVIS_MODULES_DIR` | `modules` | Module manifests (see [docs/MODULES.md](docs/MODULES.md)). |
| `RUST_LOG` | `info` | Log level. |

The server logs a warning at startup if it listens on a non-loopback address
without `JARVIS_API_TOKEN`.

## Voice (Piper)

Speech is optional. Without `JARVIS_TTS_URL` everything else works normally.

1. Install Piper with its HTTP server (in a virtual environment):
   ```bash
   python3 -m venv ~/.local/share/piper-venv
   ~/.local/share/piper-venv/bin/pip install 'piper-tts[http]'
   ```
2. Download a Czech voice. `cs_CZ-jirka-medium` (about 63 MB, CC0 according
   to its model card) is a good default; `cs_CZ-kasandra-medium` is another
   option. Check the model card of the voice you choose for its license.
   ```bash
   mkdir -p ~/.local/share/piper-voices
   ~/.local/share/piper-venv/bin/python -m piper.download_voices \
       --data-dir ~/.local/share/piper-voices cs_CZ-jirka-medium
   ```
3. Run the persistent Piper server (the model stays loaded):
   ```bash
   ~/.local/share/piper-venv/bin/python -m piper.http_server \
       --data-dir ~/.local/share/piper-voices -m cs_CZ-jirka-medium \
       --host 127.0.0.1 --port 5000
   ```
4. Start J.A.R.V.I.S. with `JARVIS_TTS_URL=http://127.0.0.1:5000`, then enable
   **Voice** in the web interface or press `Ctrl+T` in the terminal client.

How it works: while the model is still generating, the server splits the
answer into speakable sentences (no code blocks, URLs, citations or Markdown)
and sends them as `speech` events. Clients fetch audio for each sentence from
`POST /api/tts`, which forwards it to Piper one request at a time. Playback is
sequential, so speech starts before the answer is complete. The terminal face
animates its mouth while a clip plays. This is simple alternation, not
lip-sync, because Piper's HTTP API provides no phoneme timing.

The terminal client plays audio on the machine where it runs. Over SSH with
no audio device, playback fails and an error appears in the activity log.

## Modules and device protection

J.A.R.V.I.S. is a protected core with pluggable modules. Built-in modules
handle web search, voice and device protection. External modules can be
written in any language, run in a bubblewrap sandbox and talk to the core
over JSON Lines. See **[docs/MODULES.md](docs/MODULES.md)** for the hooks,
manifest format, protocol and sandbox.

Device protection: the `thermal`, `power` and `resources` modules report a
power level every few seconds. The core then stops background work and
shortens answers (`reduced`), or stops generating until the device recovers
(`paused`). For example, generation pauses when the battery drops to 25 %
without a charger, or when the CPU passes 95 °C. The current level and
readings are shown in both clients and at `GET /api/governor`.

## Architecture

```
src/
  main.rs        startup, routes, graceful shutdown
  config.rs      environment configuration
  state.rs       shared state (DB, Ollama client, scheduler, memory queue)
  api.rs         status/history/memory/profile endpoints, auth, errors
  chat/          chat handlers, generation pipeline, prompt, SSE events
  llm/           Ollama client, NDJSON stream decoder, request scheduler
  memory/        storage + recall, curator, filters, background worker
  search/        search decision heuristics, DuckDuckGo client
  modules/       module loader, built-in modules, sandboxed processes, governor
  db/            SQLite access (blocking pool) and versioned migrations
  speech.rs      streaming sentence segmentation for TTS
  tts.rs         /api/tts through the enabled speech module
modules/         external modules (example: sysinfo in Python)
docs/MODULES.md  module developer guide
tui/             jarvis-tui terminal client (ratatui + crossterm)
static/          web interface (embedded into the server binary)
```

### API

| Method | Path | Notes |
|---|---|---|
| POST | `/api/chat` | `{message, session_id?, use_search?}` → `{reply}` |
| POST | `/api/chat/stream` | SSE. Events: `message` (token), `log`, `error`, plus `status`, `sources`, `speech`, `done` (JSON metrics) |
| GET | `/api/status` | Model, Ollama and TTS reachability |
| GET | `/api/history?session_id=&limit=` | Recent messages |
| GET / DELETE | `/api/memories`, `/api/memories/{id}` | Review and delete long-term memories |
| GET / PUT / DELETE | `/api/profile`, `/api/profile/{key}` | e.g. `user_name` (how to address you) |
| POST | `/api/projects` | `{category, content}` project notes |
| POST | `/api/tts` | `{text}` → `audio/wav` |
| GET | `/api/modules` | Modules, their state and load problems |
| POST | `/api/modules/{name}/enable`, `/disable`, `/api/modules/reload` | Manage modules |
| GET | `/api/governor` | Power level, restrictions, device readings |

Request fields `use_search` and `speak` are permissions and preferences: with
`use_search: true`, search only runs when the message needs it.

### Reliability notes

- **Streaming:** Ollama's NDJSON stream is decoded incrementally. Objects
  split across chunks, several objects per chunk, a final unterminated line
  and malformed lines are handled. A response counts as complete only when
  Ollama sends `done: true`.
- **Timeouts:** connect and idle (read) timeouts, no total timeout. The old
  180 s total timeout cut long answers off at exactly 3 minutes and showed up
  as `error decoding response body`.
- **Cancellation:** if the client disconnects (or presses Stop/Esc), the
  server stops generation in Ollama and saves the partial answer marked
  `interrupted`. Each answer is stored exactly once.
- **Scheduling:** generation requests are limited by
  `JARVIS_OLLAMA_CONCURRENCY`. Memory analysis runs in a background queue,
  only after chat has been idle, and is cancelled and re-queued as soon as a
  chat request arrives.
- **Prompt cache:** the system prompt and history stay byte-identical across
  turns; per-turn context (memories, web results) goes into the last user
  message. The history window moves in steps. This lets Ollama reuse its
  prompt cache.
- **Database:** schema versions are tracked with `PRAGMA user_version`.
  Before migrating, the database is copied to `rpai.db-backup-v<N>`.
  Migrations only add columns and indexes.

### Web search

The toggle permits searching; it does not search every message. A keyword
classifier (Czech and English, diacritics-insensitive, no extra model call)
triggers a search for explicit requests ("vyhledej…", "search for…") and
time-sensitive questions (news, prices, weather, latest versions, results,
recent years). It does not search for greetings, memory commands, references
to the conversation, or general explanations. Logs record the reason code, not
the message. Results are passed to the model as untrusted data and shown as
source links.

### Memory

After a complete answer, the user's message is screened cheaply: messages
that are too short, small talk, impersonal questions or anything that looks
like a secret are skipped. Messages that pass are queued for the curator
model. Quoted text and code blocks are removed first. The curator sees
related existing memories, so it updates keys instead of duplicating them;
near-identical memories are merged. A forget request ("zapomeň…") deletes
only memories the curator identifies among the related ones. Credentials and
sensitive traits are rejected. Model-based extraction is not infallible:
review stored memories in the web interface (**Memory** button) and delete
what you don't want.

## Performance on this hardware

Measured on the development machine (i5-5200U, 2 cores / 4 threads; GeForce
840M with 2 GB, of which Ollama offloads only 2 of 33 layers):

| Phase | llama3.1:8b |
|---|---|
| Cold model load | ~73 s |
| Prompt evaluation | ~18 tokens/s |
| Generation | ~0.9–1.1 tokens/s |
| First token, warm, cached prefix | ~9–10 s |

Generation speed is limited by memory bandwidth on this CPU, and these changes
do not alter it. What they do change: model reloads are avoided
(`JARVIS_KEEP_ALIVE`), only new tokens are evaluated on follow-up turns
(stable prompt prefix), and memory analysis no longer competes with chat.
Options worth testing, with measurements rather than assumptions:

- A smaller model, such as a 3B one (`JARVIS_MODEL`, `JARVIS_MEMORY_MODEL`).
  This trades quality, especially in Czech, for speed.
- `OLLAMA_NUM_PARALLEL=2` in the Ollama service. Background memory analysis
  then no longer evicts the chat's prompt cache, at the cost of RAM.
- Whether CPU-only inference is faster than the 2-layer GPU split
  (`num_gpu: 0`).

## Notes

- The SQLite database `rpai.db` and its backups are ignored by Git.
- DuckDuckGo's HTML markup may change; search parsing may then need updates.
- The assistant cannot execute commands. Commands it suggests are text for
  you to review.
