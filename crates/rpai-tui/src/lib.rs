//! Terminal client: draws the shared scene with ratatui and talks to the
//! server over a WebSocket.

use std::{
    io::{self, Stdout},
    time::{Duration, Instant},
};

use crossterm::{
    event::{
        DisableMouseCapture, EnableMouseCapture, Event as TermEvent, EventStream, KeyCode,
        KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::{SinkExt, StreamExt};
use ratatui::{backend::CrosstermBackend, Terminal};
use rpai_proto::{ClientMsg, ServerMsg};
use rpai_render::{
    app::{Action, App, Key},
    color::ColorMode,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const FRAME: Duration = Duration::from_millis(33);
const MIN_COLS: u16 = 40;
const MIN_ROWS: u16 = 12;

#[derive(Clone, Debug)]
pub struct Options {
    /// Server base URL, e.g. `http://127.0.0.1:3000`.
    pub url: String,
    pub token: Option<String>,
    pub session: String,
    pub lite: bool,
    pub reduced_motion: bool,
    pub ansi256: bool,
    pub no_intro: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:3000".into(),
            token: None,
            session: "default".into(),
            lite: false,
            reduced_motion: false,
            ansi256: false,
            no_intro: false,
        }
    }
}

type Term = Terminal<CrosstermBackend<Stdout>>;

fn setup() -> io::Result<Term> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    Terminal::new(CrosstermBackend::new(out))
}

fn restore() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
}

fn ws_url(options: &Options) -> String {
    let base = options
        .url
        .trim_end_matches('/')
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    match &options.token {
        Some(token) => format!("{base}/api/ws?token={token}"),
        None => format!("{base}/api/ws"),
    }
}

/// Connection task: reconnects with backoff, forwards messages both ways.
async fn connection(
    options: Options,
    incoming: mpsc::UnboundedSender<ServerMsg>,
    mut outgoing: mpsc::UnboundedReceiver<ClientMsg>,
    status: mpsc::UnboundedSender<bool>,
) {
    let mut delay = Duration::from_millis(500);
    loop {
        match tokio_tungstenite::connect_async(ws_url(&options)).await {
            Ok((socket, _)) => {
                delay = Duration::from_millis(500);
                let _ = status.send(true);
                let (mut sink, mut stream) = socket.split();
                loop {
                    tokio::select! {
                        frame = stream.next() => match frame {
                            Some(Ok(Message::Text(text))) => {
                                if let Ok(message) = serde_json::from_str::<ServerMsg>(&text) {
                                    if incoming.send(message).is_err() {
                                        return;
                                    }
                                }
                            }
                            Some(Ok(_)) => {}
                            _ => break,
                        },
                        message = outgoing.recv() => match message {
                            Some(message) => {
                                if let Ok(text) = serde_json::to_string(&message) {
                                    if sink.send(Message::text(text)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            None => return,
                        },
                    }
                }
                let _ = status.send(false);
            }
            Err(_) => {
                let _ = status.send(false);
            }
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(8));
    }
}

#[derive(serde::Deserialize)]
struct HistoryEntry {
    role: String,
    content: String,
}

async fn load_history(options: &Options, app: &mut App) {
    let url = format!(
        "{}/api/history?session_id={}&limit=40",
        options.url.trim_end_matches('/'),
        options.session
    );
    let client = reqwest::Client::new();
    let mut request = client.get(url).timeout(Duration::from_secs(5));
    if let Some(token) = &options.token {
        request = request.bearer_auth(token);
    }
    let Ok(response) = request.send().await else {
        return;
    };
    let Ok(entries) = response.json::<Vec<HistoryEntry>>().await else {
        return;
    };
    for entry in entries {
        if entry.role == "user" {
            app.scene.chat.push_user(entry.content);
        } else {
            app.scene.chat.push_assistant(entry.content);
        }
    }
}

fn map_key(code: KeyCode, mods: KeyModifiers) -> Option<Key> {
    Some(match code {
        KeyCode::Char(c) if mods.contains(KeyModifiers::CONTROL) => {
            Key::Ctrl(c.to_ascii_lowercase())
        }
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Enter => Key::Enter,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        _ => return None,
    })
}

fn truecolor_supported() -> bool {
    std::env::var("COLORTERM")
        .map(|v| v == "truecolor" || v == "24bit")
        .unwrap_or(false)
}

/// Runs the terminal client until the user quits.
pub async fn run(options: Options) -> io::Result<()> {
    let mut terminal = setup()?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));

    let size = terminal.size()?;
    let seed = Instant::now().elapsed().as_nanos() as u64 ^ std::process::id() as u64;
    let mut app = App::new(seed, size.width as usize, size.height as usize);
    app.scene.lite = options.lite;
    app.scene.reduced_motion = options.reduced_motion;
    app.scene.intro = !options.no_intro;
    if options.ansi256 || !truecolor_supported() {
        app.scene.color_mode = ColorMode::Ansi256;
    }
    load_history(&options, &mut app).await;

    let (in_tx, mut in_rx) = mpsc::unbounded_channel();
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (status_tx, mut status_rx) = mpsc::unbounded_channel();
    let connection_task = tokio::spawn(connection(options.clone(), in_tx, out_rx, status_tx));

    let mut events = EventStream::new();
    let mut ticker = tokio::time::interval(FRAME);
    let mut last = Instant::now();
    let result = loop {
        tokio::select! {
            _ = ticker.tick() => {
                let now = Instant::now();
                let dt = now.duration_since(last).as_secs_f32();
                last = now;
                app.scene.tick(dt);
                let draw = terminal.draw(|frame| {
                    let area = frame.area();
                    if area.width < MIN_COLS || area.height < MIN_ROWS {
                        let note = format!("terminal too small ({}x{}, need {MIN_COLS}x{MIN_ROWS})", area.width, area.height);
                        frame.buffer_mut().set_string(0, 0, note, ratatui::style::Style::default());
                    } else {
                        app.scene.draw(frame.buffer_mut(), area);
                    }
                });
                if let Err(error) = draw {
                    break Err(error);
                }
            }
            Some(message) = in_rx.recv() => app.apply(&message),
            Some(up) = status_rx.recv() => app.set_connected(up),
            Some(event) = events.next() => {
                let Ok(event) = event else { continue };
                match event {
                    TermEvent::Key(key) if key.kind != KeyEventKind::Release => {
                        if let Some(key) = map_key(key.code, key.modifiers) {
                            let mut quit = false;
                            for action in app.handle_key(key) {
                                match action {
                                    Action::Send(message) => {
                                        let _ = out_tx.send(ClientMsg::Chat {
                                            message,
                                            session_id: Some(options.session.clone()),
                                            use_search: app.use_search,
                                        });
                                    }
                                    Action::Cancel => { let _ = out_tx.send(ClientMsg::Cancel); }
                                    Action::Quit => quit = true,
                                    Action::Copy(text) => copy_osc52(&text),
                                }
                            }
                            if quit {
                                break Ok(());
                            }
                        }
                    }
                    TermEvent::Mouse(mouse) => match mouse.kind {
                        MouseEventKind::ScrollUp => app.scene.chat.scroll_by(3),
                        MouseEventKind::ScrollDown => app.scene.chat.scroll_by(-3),
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    };
    connection_task.abort();
    restore();
    result
}

/// Copies text through the OSC 52 terminal escape (works over SSH too).
fn copy_osc52(text: &str) {
    use std::io::Write;
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in text.as_bytes().chunks(3) {
        let n = chunk.len();
        let v = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(v >> 18) as usize & 63] as char);
        out.push(TABLE[(v >> 12) as usize & 63] as char);
        out.push(if n > 1 {
            TABLE[(v >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if n > 2 {
            TABLE[v as usize & 63] as char
        } else {
            '='
        });
    }
    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b]52;c;{out}\x07");
    let _ = stdout.flush();
}
