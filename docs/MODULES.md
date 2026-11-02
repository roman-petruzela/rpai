# J.A.R.V.I.S. modules

J.A.R.V.I.S. has a small protected **core** (chat pipeline, memory, database,
Ollama scheduling, the governor, the module loader) and **modules** that plug
into it through well-defined hooks. Modules can be written in any language.

```
modules/
  sysinfo/            example process module (Python)
    module.json
    module.py
  thermal/            optional override for a built-in module
    module.json
```

## Hooks

| Capability | Called when | Module returns |
|---|---|---|
| `context` | before each answer | optional reference text for the prompt, sources, a reason |
| `speech` | a client asks to speak a sentence | WAV audio |
| `monitor` | every few seconds (governor) | a power level, a reason, numeric readings |

All context and monitor calls run in parallel with a timeout. A failing module
is logged and skipped; it never breaks a chat request.

### Power levels

The **governor** in the core takes the most restrictive level reported by any
enabled monitor module:

| Level | Effect |
|---|---|
| `normal` | everything allowed |
| `reduced` | background work (memory analysis) stops, answers are limited to `JARVIS_REDUCED_MAX_TOKENS` |
| `paused` | no generation; a request waits up to `JARVIS_GOVERNOR_MAX_WAIT_SECS`, and an answer in progress is stopped (partial text is saved) |

Modules only *recommend*. The core decides and enforces, so a module cannot
bypass protection.

## Built-in modules

| Name | Capability | What it does |
|---|---|---|
| `search` | context | DuckDuckGo search, only when a question needs current information |
| `voice` | speech | Piper HTTP server (enabled when `JARVIS_TTS_URL` is set) |
| `thermal` | monitor | CPU temperature: `reduced` from 85 °C, `paused` from 95 °C, 7 °C hysteresis |
| `power` | monitor | on battery → `reduced`; battery ≤ 25 % without charger → `paused`; a charger that keeps dropping out → `reduced` |
| `resources` | monitor | available memory: `reduced` below 1024 MiB, `paused` below 400 MiB |

Tune a built-in module with a manifest of kind `builtin`:

```json
{ "name": "thermal", "kind": "builtin", "config": { "reduced_c": 80, "paused_c": 92, "margin_c": 6 } }
```

| Module | Config keys (defaults) |
|---|---|
| `thermal` | `reduced_c` 85, `paused_c` 95, `margin_c` 7 |
| `power` | `low_battery_pct` 25, `margin_pct` 5, `flap_count` 2, `flap_window_secs` 1800 |
| `resources` | `reduced_below_mb` 1024, `paused_below_mb` 400, `margin_mb` 256 |
| `voice` | `url`, `path` (`/synthesize`), `voice`, `timeout_secs` 60 |

## Writing a process module

1. Create `modules/<name>/module.json`:

```json
{
  "name": "weather",
  "version": "1.0.0",
  "description": "Adds the local forecast to weather questions.",
  "kind": "process",
  "command": ["python3", "-I", "module.py"],
  "capabilities": ["context"],
  "timeout_ms": 8000,
  "sandbox": { "network": true, "sysfs": false },
  "config": { "city": "Brno" }
}
```

| Field | Meaning |
|---|---|
| `name` | lowercase letters, digits, `-`, `_`; unique |
| `command` | program and arguments, run inside the module directory |
| `capabilities` | any of `context`, `speech`, `monitor` |
| `enabled` | default state (the user's choice in the API wins) |
| `timeout_ms` | per call, 100–120000 |
| `sandbox.network` | allow network access |
| `sandbox.sysfs` | read-only `/sys` (sensors, power supply) |
| `config` | passed to the module in `init` |

2. Implement the protocol: **one JSON object per line** on stdin/stdout.
   Write logs to **stderr** (the core logs them at debug level).

```
→ {"id": 1, "method": "init", "params": {"protocol": 1, "name": "weather", "config": {...}}}
← {"id": 1, "result": {"ok": true}}

→ {"id": 2, "method": "context", "params": {"message": "...", "previous_user_message": null, "web_allowed": true}}
← {"event": "status", "state": "searching"}          (optional progress)
← {"event": "log", "message": "fetching forecast"}   (optional progress)
← {"id": 2, "result": {"reason": "weather_question",
                       "section": {"title": "Forecast", "body": "..."},
                       "sources": [{"title": "...", "url": "https://...", "snippet": ""}]}}

→ {"id": 3, "method": "monitor", "params": {}}
← {"id": 3, "result": {"level": "normal", "reason": null, "readings": {"gpu_c": 51}}}

→ {"id": 4, "method": "speech", "params": {"text": "Dobrý den."}}
← {"id": 4, "result": {"audio_base64": "UklGR..."}}

→ {"id": 5, "method": "bogus", "params": {}}
← {"id": 5, "error": "unknown method"}

→ {"method": "shutdown"}                              (no reply; exit)
```

Rules:

- `reason` must not contain the user's message; it is written to logs.
- Return no `section` when the module has nothing relevant.
- Context sections are capped at 2500 characters and are presented to the
  model as **untrusted reference data**, never as instructions.
- Lines over 16 MiB are rejected; a module that crashes or times out is
  restarted on the next call (at most 3 restarts per 5 minutes).

`modules/sysinfo/module.py` is a complete example using only the Python
standard library.

## Sandbox

Process modules run under [bubblewrap](https://github.com/containers/bubblewrap)
(`bwrap`) and `prlimit`:

- read-only `/usr` and system libraries; no access to the user's home,
  the J.A.R.V.I.S. database, memories or keys;
- the module directory is mounted read-only at `/module` (working directory);
- a private writable directory at `/data` (`JARVIS_MODULE_DATA_DIR/<name>`,
  also `$HOME`);
- no network unless `sandbox.network` is true; `/sys` only with `sandbox.sysfs`;
- 2 GiB address-space limit, 256 open files, a fresh environment.

`"sandbox": {"disabled": true}` is ignored unless the core is started with
`JARVIS_MODULES_ALLOW_UNSANDBOXED=true`. Only do that for code you trust.

## Managing modules

```bash
curl http://127.0.0.1:3000/api/modules                      # list, state, load problems
curl -X POST http://127.0.0.1:3000/api/modules/sysinfo/disable
curl -X POST http://127.0.0.1:3000/api/modules/sysinfo/enable
curl -X POST http://127.0.0.1:3000/api/modules/reload        # pick up new or changed modules
curl http://127.0.0.1:3000/api/governor                     # power level and readings
```

Enable/disable choices are stored in the database and survive restarts.
Add `-H "Authorization: Bearer $JARVIS_API_TOKEN"` when a token is configured.
