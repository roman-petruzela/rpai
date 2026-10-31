//! Application state and the main event loop.

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc::{self, UnboundedSender},
    task::JoinHandle,
};

use crate::{
    api::{ApiError, Client, DoneSummary, HistoryEntry, ServerEvent, Source, Status},
    face::FaceState,
    system::{self, Resources},
};

const TICK: Duration = Duration::from_millis(100);
const STATUS_INTERVAL: Duration = Duration::from_secs(10);
const MAX_LOG_LINES: usize = 40;
const HISTORY_ON_START: usize = 30;
/// How long a token keeps the face in the "speaking" state.
const TOKEN_ACTIVITY: Duration = Duration::from_millis(400);

pub enum AppEvent {
    Server(ServerEvent),
    RequestFinished(Result<(), ApiError>),
    Status(Result<Status, ApiError>),
    History(Result<Vec<HistoryEntry>, ApiError>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
}

pub struct Entry {
    pub role: Role,
    pub text: String,
    pub note: Option<String>,
}

pub struct Activity {
    pub started: Instant,
    pub first_token: Option<Duration>,
    pub last_token_at: Option<Instant>,
    pub server_state: String,
    task: JoinHandle<()>,
}

pub struct App {
    client: Client,
    events: UnboundedSender<AppEvent>,
    pub entries: Vec<Entry>,
    pub input: String,
    /// Cursor position in characters.
    pub cursor: usize,
    /// Lines scrolled up from the bottom of the conversation.
    pub scroll: u16,
    pub tick: u64,
    pub activity: Option<Activity>,
    flash: Option<(FaceState, Instant)>,
    pub last_summary: Option<DoneSummary>,
    pub logs: VecDeque<String>,
    pending_sources: Vec<Source>,
    pub status: Option<Status>,
    pub connection_error: Option<String>,
    pub use_search: bool,
    pub resources: Option<Resources>,
    pub should_quit: bool,
}

impl App {
    fn new(client: Client, events: UnboundedSender<AppEvent>) -> Self {
        Self {
            client,
            events,
            entries: Vec::new(),
            input: String::new(),
            cursor: 0,
            scroll: 0,
            tick: 0,
            activity: None,
            flash: None,
            last_summary: None,
            logs: VecDeque::new(),
            pending_sources: Vec::new(),
            status: None,
            connection_error: None,
            use_search: true,
            resources: system::read(),
            should_quit: false,
        }
    }

    pub fn session(&self) -> &str {
        &self.client.config().session_id
    }

    pub fn face_state(&self) -> FaceState {
        if let Some((state, until)) = self.flash {
            if Instant::now() < until {
                return state;
            }
        }
        match &self.activity {
            Some(activity) => {
                let recent_token = activity
                    .last_token_at
                    .is_some_and(|at| at.elapsed() < TOKEN_ACTIVITY);
                if recent_token {
                    FaceState::Speaking
                } else if activity.server_state == "searching" {
                    FaceState::Searching
                } else {
                    FaceState::Thinking
                }
            }
            None if !self.input.is_empty() => FaceState::Listening,
            None => FaceState::Idle,
        }
    }

    fn flash(&mut self, state: FaceState, duration: Duration) {
        self.flash = Some((state, Instant::now() + duration));
    }

    fn log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }

    fn system_message(&mut self, text: impl Into<String>) {
        self.entries.push(Entry {
            role: Role::System,
            text: text.into(),
            note: None,
        });
    }

    fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if self.tick % 20 == 0 {
            self.resources = system::read();
        }
    }

    fn on_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Server(event) => self.on_server_event(event),
            AppEvent::RequestFinished(result) => self.on_request_finished(result),
            AppEvent::Status(Ok(status)) => {
                self.status = Some(status);
                self.connection_error = None;
            }
            AppEvent::Status(Err(error)) => {
                self.status = None;
                self.connection_error = Some(error.to_string());
            }
            AppEvent::History(Ok(history)) => {
                let restored: Vec<Entry> = history
                    .into_iter()
                    .filter(|h| h.role == "user" || h.role == "assistant")
                    .map(|h| Entry {
                        role: if h.role == "user" {
                            Role::User
                        } else {
                            Role::Assistant
                        },
                        note: (h.status == "interrupted").then(|| "(interrupted)".to_string()),
                        text: h.content,
                    })
                    .collect();
                // Keep anything typed while history was loading.
                let current = std::mem::take(&mut self.entries);
                self.entries = restored;
                self.entries.extend(current);
            }
            AppEvent::History(Err(error)) => self.log(format!("history unavailable: {error}")),
        }
    }

    fn current_assistant(&mut self) -> Option<&mut Entry> {
        self.entries
            .last_mut()
            .filter(|entry| entry.role == Role::Assistant)
    }

    fn on_server_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::Token(token) => {
                if let Some(activity) = &mut self.activity {
                    activity
                        .first_token
                        .get_or_insert(activity.started.elapsed());
                    activity.last_token_at = Some(Instant::now());
                }
                if let Some(entry) = self.current_assistant() {
                    entry.text.push_str(&token);
                }
            }
            ServerEvent::Status(state) => {
                if let Some(activity) = &mut self.activity {
                    activity.server_state = state;
                }
            }
            ServerEvent::Log(line) => self.log(line),
            ServerEvent::Sources(sources) => self.pending_sources = sources,
            ServerEvent::Done(summary) => {
                let sources = std::mem::take(&mut self.pending_sources);
                let complete = summary.status == "complete";
                if let Some(entry) = self.current_assistant() {
                    let mut notes = Vec::new();
                    if !complete {
                        notes.push(format!("({})", summary.status));
                    }
                    for (index, source) in sources.iter().enumerate() {
                        notes.push(format!("[{}] {} — {}", index + 1, source.title, source.url));
                    }
                    if !notes.is_empty() {
                        entry.note = Some(notes.join("\n"));
                    }
                }
                if complete {
                    self.flash(FaceState::Success, Duration::from_millis(1800));
                }
                self.last_summary = Some(summary);
            }
            ServerEvent::Error(message) => {
                self.system_message(message);
                self.flash(FaceState::Error, Duration::from_secs(4));
            }
        }
    }

    fn on_request_finished(&mut self, result: Result<(), ApiError>) {
        self.activity = None;
        if let Some(index) = self
            .entries
            .iter()
            .rposition(|e| e.role == Role::Assistant && e.text.is_empty())
        {
            self.entries.remove(index);
        }
        if let Err(error) = result {
            self.system_message(format!("Request failed: {error}"));
            self.flash(FaceState::Error, Duration::from_secs(4));
        }
    }

    fn send(&mut self) {
        let message = self.input.trim().to_string();
        if message.is_empty() || self.activity.is_some() {
            return;
        }
        self.input.clear();
        self.cursor = 0;
        self.scroll = 0;
        self.entries.push(Entry {
            role: Role::User,
            text: message.clone(),
            note: None,
        });
        self.entries.push(Entry {
            role: Role::Assistant,
            text: String::new(),
            note: None,
        });
        self.pending_sources.clear();

        let client = self.client.clone();
        let events = self.events.clone();
        let use_search = self.use_search;
        let task = tokio::spawn(async move {
            let result = client
                .stream_chat(message, use_search, false, events.clone())
                .await;
            let _ = events.send(AppEvent::RequestFinished(result));
        });
        self.activity = Some(Activity {
            started: Instant::now(),
            first_token: None,
            last_token_at: None,
            server_state: "thinking".into(),
            task,
        });
    }

    /// Aborting the request closes the connection; the server then stops
    /// generating and stores the partial answer as interrupted.
    fn cancel(&mut self) {
        if let Some(activity) = self.activity.take() {
            activity.task.abort();
            if let Some(entry) = self.current_assistant() {
                entry.note = Some("(cancelled)".into());
            }
            self.on_request_finished(Ok(()));
            self.log("request cancelled");
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => self.should_quit = true,
            KeyCode::Char('d') if ctrl && self.input.is_empty() => self.should_quit = true,
            KeyCode::Char('s') if ctrl => {
                self.use_search = !self.use_search;
                self.log(format!(
                    "web search {}",
                    if self.use_search { "allowed" } else { "off" }
                ));
            }
            KeyCode::Char('u') if ctrl => {
                self.input.clear();
                self.cursor = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                let at = self.byte_index(self.cursor);
                self.input.insert(at, c);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                let at = self.byte_index(self.cursor);
                self.input.remove(at);
            }
            KeyCode::Delete if self.cursor < self.input.chars().count() => {
                let at = self.byte_index(self.cursor);
                self.input.remove(at);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.input.chars().count()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.chars().count(),
            KeyCode::Enter => self.send(),
            KeyCode::Esc if self.activity.is_some() => self.cancel(),
            KeyCode::Esc => {
                self.input.clear();
                self.cursor = 0;
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_add(10),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Up => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            _ => {}
        }
    }

    fn byte_index(&self, chars: usize) -> usize {
        self.input
            .char_indices()
            .nth(chars)
            .map(|(index, _)| index)
            .unwrap_or(self.input.len())
    }
}

fn spawn_status_poller(client: Client, events: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(STATUS_INTERVAL);
        loop {
            interval.tick().await;
            if events
                .send(AppEvent::Status(client.status().await))
                .is_err()
            {
                return;
            }
        }
    });
}

pub async fn run(terminal: &mut DefaultTerminal, client: Client) -> std::io::Result<()> {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let mut app = App::new(client.clone(), sender.clone());

    spawn_status_poller(client.clone(), sender.clone());
    {
        let sender = sender.clone();
        tokio::spawn(async move {
            let _ = sender.send(AppEvent::History(client.history(HISTORY_ON_START).await));
        });
    }

    let mut keys = EventStream::new();
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    while !app.should_quit {
        terminal.draw(|frame| crate::ui::draw(frame, &app))?;

        #[cfg(unix)]
        let terminated = terminate.recv();
        #[cfg(not(unix))]
        let terminated = std::future::pending::<Option<()>>();

        tokio::select! {
            _ = ticker.tick() => app.on_tick(),
            Some(event) = receiver.recv() => app.on_event(event),
            key = keys.next() => match key {
                Some(Ok(Event::Key(key))) => app.on_key(key),
                Some(Ok(_)) => {} // Resize and others: the next draw adapts.
                Some(Err(error)) => return Err(error),
                None => break,
            },
            _ = terminated => break,
        }
    }

    if let Some(activity) = app.activity.take() {
        activity.task.abort();
    }
    Ok(())
}
