//! External modules: separate processes speaking JSON Lines over stdio.
//!
//! Protocol (one JSON object per line, UTF-8):
//! - core → module: `{"id": 1, "method": "context", "params": {...}}`
//! - module → core: `{"id": 1, "result": {...}}` or `{"id": 1, "error": "..."}`
//! - module → core, any time before the result: progress notifications
//!   `{"event": "status", "state": "searching"}`, `{"event": "log", "message": "..."}`
//!
//! The first request is `init` with the module configuration. Modules run
//! inside a bubblewrap sandbox: read-only system files, their own directory
//! read-only, a private writable data directory, no access to the user's
//! home, and no network unless the manifest asks for it.

use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex as StdMutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

use super::{
    manifest::Manifest,
    types::{
        ContextReply, ContextRequest, Module, ModuleError, ModuleInfo, ModuleState, MonitorReport,
        Progress, ProgressSink,
    },
};

const PROTOCOL_VERSION: u32 = 1;
/// Upper bound for one protocol line (audio is the largest payload).
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_LINE: usize = 4096;
const RESTART_WINDOW: Duration = Duration::from_secs(300);
const MAX_RESTARTS: usize = 3;
const MEMORY_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Settings from the core that apply to every process module.
#[derive(Clone, Debug)]
pub struct ProcessRuntime {
    pub data_root: PathBuf,
    pub allow_unsandboxed: bool,
}

/// Failure of one protocol exchange.
enum CallError {
    /// The process misbehaved or went away; it must be restarted.
    Transport(String),
    /// The module answered with an error; the process is fine.
    Module(String),
}

impl From<CallError> for ModuleError {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Transport(text) | CallError::Module(text) => ModuleError(text),
        }
    }
}

struct Connection {
    // Held so the process is killed (kill_on_drop) when the connection drops.
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub struct ProcessModule {
    info: ModuleInfo,
    manifest: Manifest,
    runtime: ProcessRuntime,
    connection: Mutex<Option<Connection>>,
    state: StdMutex<ModuleState>,
    restarts: StdMutex<VecDeque<Instant>>,
    next_id: AtomicU64,
}

fn in_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Reads one line without letting a misbehaving module grow the buffer
/// without bound. Returns `None` at end of stream.
async fn read_line_limited<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        match available.iter().position(|b| *b == b'\n') {
            Some(index) => {
                line.extend_from_slice(&available[..index]);
                reader.consume(index + 1);
                return Ok(Some(line));
            }
            None => {
                let length = available.len();
                line.extend_from_slice(available);
                reader.consume(length);
            }
        }
        if line.len() > limit {
            return Err(std::io::Error::other(
                "line exceeds the protocol size limit",
            ));
        }
    }
}

impl ProcessModule {
    pub fn new(manifest: Manifest, runtime: ProcessRuntime) -> Self {
        let info = ModuleInfo {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            capabilities: manifest.capabilities.clone(),
            kind: "process",
        };
        Self {
            info,
            manifest,
            runtime,
            connection: Mutex::new(None),
            state: StdMutex::new(ModuleState::Stopped),
            restarts: StdMutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
        }
    }

    fn set_state(&self, state: ModuleState) {
        if let Ok(mut current) = self.state.lock() {
            *current = state;
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.runtime.data_root.join(&self.manifest.name)
    }

    fn sandboxed(&self) -> bool {
        !(self.manifest.sandbox.disabled && self.runtime.allow_unsandboxed)
    }

    /// Builds the command line, wrapping the module in prlimit + bwrap.
    fn command(&self, module_dir: &Path, data_dir: &Path) -> Result<Command, ModuleError> {
        let program = &self.manifest.command;
        if !self.sandboxed() {
            let mut command = Command::new(&program[0]);
            command.args(&program[1..]).current_dir(module_dir);
            return Ok(command);
        }
        if !in_path("bwrap") {
            return Err(ModuleError(
                "bubblewrap (bwrap) is required to run sandboxed modules".into(),
            ));
        }

        let mut args: Vec<String> = Vec::new();
        let mut push = |items: &[&str]| args.extend(items.iter().map(|s| s.to_string()));
        push(&["--die-with-parent", "--unshare-all", "--new-session"]);
        push(&["--ro-bind", "/usr", "/usr"]);
        push(&[
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
        ]);
        push(&[
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/bin",
            "/sbin",
        ]);
        push(&["--ro-bind-try", "/etc/ld.so.cache", "/etc/ld.so.cache"]);
        push(&["--ro-bind-try", "/etc/localtime", "/etc/localtime"]);
        push(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
        if self.manifest.sandbox.network {
            push(&["--share-net"]);
            for path in [
                "/etc/resolv.conf",
                "/etc/hosts",
                "/etc/nsswitch.conf",
                "/etc/ssl",
                "/etc/ca-certificates",
            ] {
                push(&["--ro-bind-try", path, path]);
            }
        }
        if self.manifest.sandbox.sysfs {
            push(&["--ro-bind", "/sys", "/sys"]);
        }
        let module_dir = module_dir.to_string_lossy();
        let data_dir = data_dir.to_string_lossy();
        push(&["--ro-bind", &module_dir, "/module", "--chdir", "/module"]);
        push(&["--bind", &data_dir, "/data"]);
        push(&[
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "LANG",
            "C.UTF-8",
        ]);
        push(&[
            "--setenv",
            "HOME",
            "/data",
            "--setenv",
            "JARVIS_MODULE_DATA",
            "/data",
        ]);
        push(&["--setenv", "JARVIS_MODULE_NAME", &self.manifest.name, "--"]);
        args.extend(program.iter().cloned());

        let mut command = if in_path("prlimit") {
            let mut command = Command::new("prlimit");
            command
                .arg(format!("--as={MEMORY_LIMIT_BYTES}"))
                .arg("--nofile=256")
                .arg("--")
                .arg("bwrap");
            command
        } else {
            Command::new("bwrap")
        };
        command.args(args);
        Ok(command)
    }

    fn take_restart_budget(&self) -> Result<(), ModuleError> {
        let mut restarts = self
            .restarts
            .lock()
            .map_err(|_| ModuleError("state poisoned".into()))?;
        while restarts
            .front()
            .is_some_and(|t| t.elapsed() > RESTART_WINDOW)
        {
            restarts.pop_front();
        }
        if restarts.len() >= MAX_RESTARTS {
            return Err(ModuleError(format!(
                "module restarted {MAX_RESTARTS} times within {} minutes; giving up for now",
                RESTART_WINDOW.as_secs() / 60
            )));
        }
        restarts.push_back(Instant::now());
        Ok(())
    }

    async fn spawn(&self) -> Result<Connection, ModuleError> {
        self.take_restart_budget()?;
        let module_dir = self
            .manifest
            .directory
            .canonicalize()
            .map_err(|e| ModuleError(format!("module directory: {e}")))?;
        let data_dir = self.data_dir();
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| ModuleError(format!("data directory: {e}")))?;
        let data_dir = data_dir
            .canonicalize()
            .map_err(|e| ModuleError(format!("data directory: {e}")))?;

        let mut child = self
            .command(&module_dir, &data_dir)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| ModuleError(format!("cannot start module: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ModuleError("no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ModuleError("no stdout".into()))?;
        if let Some(stderr) = child.stderr.take() {
            let name = self.manifest.name.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                while let Ok(Some(line)) = read_line_limited(&mut reader, MAX_STDERR_LINE).await {
                    let line = String::from_utf8_lossy(&line);
                    tracing::debug!(module = %name, "stderr: {}", crate::text::truncate_chars(&line, 300));
                }
            });
        }

        let mut connection = Connection {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
        };
        let init = json!({
            "protocol": PROTOCOL_VERSION,
            "name": self.manifest.name,
            "config": self.manifest.config,
        });
        self.exchange(&mut connection, "init", init, None)
            .await
            .map_err(ModuleError::from)?;
        tracing::info!(module = %self.manifest.name, sandboxed = self.sandboxed(), "module process started");
        Ok(connection)
    }

    /// Sends one request and waits for its response, forwarding progress.
    async fn exchange(
        &self,
        connection: &mut Connection,
        method: &str,
        params: Value,
        progress: Option<&ProgressSink>,
    ) -> Result<Value, CallError> {
        let transport = |e: std::io::Error| CallError::Transport(format!("module I/O failed: {e}"));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut line = json!({ "id": id, "method": method, "params": params }).to_string();
        line.push('\n');
        connection
            .stdin
            .write_all(line.as_bytes())
            .await
            .map_err(transport)?;
        connection.stdin.flush().await.map_err(transport)?;

        loop {
            let line = read_line_limited(&mut connection.stdout, MAX_LINE_BYTES)
                .await
                .map_err(transport)?
                .ok_or_else(|| CallError::Transport("module exited".into()))?;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let message: Value = match serde_json::from_slice(&line) {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(module = %self.manifest.name, %error, "ignoring malformed protocol line");
                    continue;
                }
            };
            if message.get("event").is_some() {
                if let (Some(sink), Ok(event)) =
                    (progress, serde_json::from_value::<Progress>(message))
                {
                    let _ = sink.send(event);
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let text = error
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| error.to_string());
                return Err(CallError::Module(crate::text::truncate_chars(&text, 300)));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Calls a hook, starting the process if needed. Any transport failure
    /// or timeout stops the process; the next call starts a fresh one.
    async fn call(
        &self,
        method: &str,
        params: Value,
        progress: Option<&ProgressSink>,
    ) -> Result<Value, ModuleError> {
        let timeout = Duration::from_millis(self.manifest.timeout_ms);
        let mut guard = self.connection.lock().await;
        let result = tokio::time::timeout(timeout, async {
            if guard.is_none() {
                *guard = Some(self.spawn().await.map_err(|e| CallError::Transport(e.0))?);
            }
            let connection = guard.as_mut().expect("connection was just created");
            self.exchange(connection, method, params, progress).await
        })
        .await
        .unwrap_or_else(|_| {
            Err(CallError::Transport(format!(
                "{method} timed out after {timeout:?}"
            )))
        });

        match result {
            Ok(value) => {
                self.set_state(ModuleState::Running);
                Ok(value)
            }
            // The module reported an error itself; keep the process.
            Err(CallError::Module(text)) => {
                self.set_state(ModuleState::Running);
                Err(ModuleError(text))
            }
            Err(CallError::Transport(text)) => {
                *guard = None;
                self.set_state(ModuleState::Failed(text.clone()));
                tracing::warn!(module = %self.manifest.name, error = %text, "module call failed; process stopped");
                Err(ModuleError(text))
            }
        }
    }
}

impl Module for ProcessModule {
    fn info(&self) -> &ModuleInfo {
        &self.info
    }

    fn state(&self) -> ModuleState {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(ModuleState::Failed("state poisoned".into()))
    }

    fn context<'a>(
        &'a self,
        request: &'a ContextRequest,
        progress: &'a ProgressSink,
    ) -> BoxFuture<'a, Result<ContextReply, ModuleError>> {
        Box::pin(async move {
            let params = serde_json::to_value(request).map_err(|e| ModuleError(e.to_string()))?;
            let result = self.call("context", params, Some(progress)).await?;
            serde_json::from_value(result)
                .map_err(|e| ModuleError(format!("invalid context reply: {e}")))
        })
    }

    fn synthesize<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ModuleError>> {
        Box::pin(async move {
            let result = self.call("speech", json!({ "text": text }), None).await?;
            let encoded = result
                .get("audio_base64")
                .and_then(Value::as_str)
                .ok_or_else(|| ModuleError("speech reply lacks audio_base64".into()))?;
            decode_base64(encoded)
                .ok_or_else(|| ModuleError("speech reply is not valid base64".into()))
        })
    }

    fn poll(&self) -> BoxFuture<'_, Result<MonitorReport, ModuleError>> {
        Box::pin(async move {
            let result = self.call("monitor", json!({}), None).await?;
            serde_json::from_value(result)
                .map_err(|e| ModuleError(format!("invalid monitor reply: {e}")))
        })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut guard = self.connection.lock().await;
            if let Some(connection) = guard.as_mut() {
                let line = format!("{}\n", json!({ "method": "shutdown" }));
                let _ = connection.stdin.write_all(line.as_bytes()).await;
            }
            *guard = None; // kill_on_drop stops the process
            self.set_state(ModuleState::Stopped);
        })
    }
}

/// Standard base64 decoding (RFC 4648), ignoring whitespace.
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for (index, chunk) in clean.chunks(4).enumerate() {
        let last = index == clean.len() / 4 - 1;
        let padding = chunk.iter().rev().take_while(|b| **b == b'=').count();
        if padding > 2 || (padding > 0 && !last) {
            return None;
        }
        let mut bits = 0u32;
        for &byte in &chunk[..4 - padding] {
            bits = (bits << 6) | value(byte)?;
        }
        bits <<= 6 * padding as u32;
        let bytes = [(bits >> 16) as u8, (bits >> 8) as u8, bits as u8];
        out.extend_from_slice(&bytes[..3 - padding]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64() {
        assert_eq!(decode_base64("UklGRg==").unwrap(), b"RIFF");
        assert_eq!(decode_base64("YWJj\nZGVm").unwrap(), b"abcdef");
        assert_eq!(decode_base64("YQ==").unwrap(), b"a");
        assert!(decode_base64("YQ=").is_none());
        assert!(decode_base64("Y===").is_none());
        assert!(decode_base64("YQ==YQ==").is_none());
    }

    #[tokio::test]
    async fn line_reader_enforces_limit() {
        let data: &[u8] = b"short\nthis line is far too long\n";
        let mut reader = BufReader::with_capacity(4, data);
        assert_eq!(
            read_line_limited(&mut reader, 10).await.unwrap().unwrap(),
            b"short"
        );
        assert!(read_line_limited(&mut reader, 10).await.is_err());
    }
}

#[cfg(test)]
mod sandbox_tests {
    use super::*;
    use crate::modules::manifest::Manifest;

    const MODULE: &str = r#"
import json, os, sys, time
for line in sys.stdin:
    request = json.loads(line)
    method, rid = request.get("method"), request.get("id")
    if method == "shutdown":
        break
    if method == "context":
        print(json.dumps({"event": "status", "state": "searching"}), flush=True)
        print(json.dumps({"event": "log", "message": "working"}), flush=True)
        print("not json", flush=True)
        home_visible = os.path.exists(os.path.expanduser("~admin")) or os.path.isdir("/home")
        print(json.dumps({"id": rid, "result": {"reason": "home=%s" % home_visible,
              "section": {"title": "T", "body": request["params"]["message"].upper()}}}), flush=True)
    elif method == "fail":
        print(json.dumps({"id": rid, "error": "deliberate"}), flush=True)
    elif method == "crash":
        sys.exit(3)
    elif method == "slow":
        time.sleep(5)
    else:
        print(json.dumps({"id": rid, "result": {"ok": True}}), flush=True)
"#;

    fn tools_available() -> bool {
        in_path("bwrap") && in_path("python3")
    }

    fn module(timeout_ms: u64) -> (ProcessModule, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "jarvis-proc-test-{}-{timeout_ms}",
            std::process::id()
        ));
        let dir = root.join("modules/probe");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("module.py"), MODULE).unwrap();
        std::fs::write(
            dir.join("module.json"),
            format!(r#"{{"name":"probe","kind":"process","command":["python3","-I","module.py"],"capabilities":["context"],"timeout_ms":{timeout_ms}}}"#),
        )
        .unwrap();
        let manifest = Manifest::load(&dir).unwrap();
        let runtime = ProcessRuntime {
            data_root: root.join("data"),
            allow_unsandboxed: false,
        };
        (ProcessModule::new(manifest, runtime), root)
    }

    #[tokio::test]
    async fn sandboxed_module_lifecycle() {
        if !tools_available() {
            eprintln!("skipping: bwrap or python3 not installed");
            return;
        }
        let (module, root) = module(3000);
        let (progress, mut updates) = tokio::sync::mpsc::unbounded_channel();
        let request = ContextRequest {
            message: "ahoj".into(),
            previous_user_message: None,
            web_allowed: false,
        };

        let reply = module.context(&request, &progress).await.unwrap();
        assert_eq!(reply.section.unwrap().body, "AHOJ");
        assert_eq!(reply.reason, "home=False", "the sandbox must hide /home");
        assert!(
            matches!(updates.recv().await, Some(Progress::Status { state }) if state == "searching")
        );
        assert!(matches!(updates.recv().await, Some(Progress::Log { .. })));
        assert!(matches!(module.state(), ModuleState::Running));

        // An error reported by the module keeps the process alive.
        let error = module.call("fail", json!({}), None).await.unwrap_err();
        assert_eq!(error.0, "deliberate");
        assert!(matches!(module.state(), ModuleState::Running));

        // A crash is a transport failure; the next call starts a new process.
        assert!(module.call("crash", json!({}), None).await.is_err());
        assert!(matches!(module.state(), ModuleState::Failed(_)));
        assert!(module.context(&request, &progress).await.is_ok());

        module.shutdown().await;
        assert!(matches!(module.state(), ModuleState::Stopped));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn hung_module_times_out() {
        if !tools_available() {
            return;
        }
        let (module, root) = module(800);
        let started = Instant::now();
        let error = module.call("slow", json!({}), None).await.unwrap_err();
        assert!(error.0.contains("timed out"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(4));
        std::fs::remove_dir_all(root).unwrap();
    }
}
