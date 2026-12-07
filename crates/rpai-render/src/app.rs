//! Input handling shared by the terminal and web clients. Clients translate
//! their native key events into [`Key`], feed server messages in, and execute
//! the returned [`Action`]s. The transport stays outside this crate.

use rpai_proto::{Event, ServerMsg};

use crate::scene::{Scene, ViewMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Esc,
    Tab,
    Ctrl(char),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Send(String),
    Cancel,
    Quit,
    /// Copy text to the system clipboard.
    Copy(String),
}

pub struct App {
    pub scene: Scene,
    input: Vec<char>,
    cursor: usize,
    busy: bool,
    pub show_help: bool,
    /// Permits (does not force) a web search for the next messages.
    pub use_search: bool,
    pub session: String,
}

impl App {
    pub fn new(seed: u64, cols: usize, rows: usize) -> Self {
        Self {
            scene: {
                let mut scene = Scene::new(seed, cols, rows);
                scene.search_on = true;
                scene
            },
            input: Vec::new(),
            cursor: 0,
            busy: false,
            show_help: false,
            use_search: true,
            session: "default".into(),
        }
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Feeds a server message into the scene and the chat transcript.
    pub fn apply(&mut self, message: &ServerMsg) {
        if let ServerMsg::Snapshot(snapshot) = message {
            // A fresh snapshot means we may have missed the end of an answer.
            if snapshot.state == rpai_proto::AssistantState::Idle {
                self.busy = false;
                self.scene.chat.finish();
            }
        }
        if let ServerMsg::Event(envelope) = message {
            let own = format!("chat:{}", self.session);
            match &envelope.event {
                Event::Token { text, stream } if *stream == own => self.scene.chat.push_token(text),
                Event::Done { stream, .. } if *stream == own => {
                    self.scene.chat.finish();
                    self.busy = false;
                }
                Event::Error { .. } => {
                    self.scene.chat.finish();
                    self.busy = false;
                }
                _ => {}
            }
        }
        self.scene.apply(message);
    }

    /// Call when the transport connects or drops.
    pub fn set_connected(&mut self, up: bool) {
        self.scene.connected = up;
        if !up {
            self.busy = false;
            self.scene.chat.finish();
        }
    }

    fn sync_prompt(&mut self) {
        self.scene.prompt = self.input.iter().collect();
    }

    pub fn handle_key(&mut self, key: Key) -> Vec<Action> {
        let mut actions = Vec::new();
        if self.scene.booting() {
            // Any key skips the intro.
            self.scene.skip_boot();
            return actions;
        }
        match key {
            Key::Char(c) => {
                self.input.insert(self.cursor, c);
                self.cursor += 1;
            }
            Key::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.input.remove(self.cursor);
                }
            }
            Key::Delete => {
                if self.cursor < self.input.len() {
                    self.input.remove(self.cursor);
                }
            }
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(self.input.len()),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.input.len(),
            Key::PageUp => self.scene.chat.scroll_by(5),
            Key::PageDown => self.scene.chat.scroll_by(-5),
            Key::Tab => {
                self.scene.view = match self.scene.view {
                    ViewMode::Show => ViewMode::Read,
                    ViewMode::Read => ViewMode::Show,
                };
            }
            Key::Esc => {
                if self.show_help {
                    self.show_help = false;
                } else if self.busy {
                    actions.push(Action::Cancel);
                    self.busy = false;
                    self.scene.chat.finish();
                }
            }
            Key::Enter => {
                let text: String = self.input.iter().collect::<String>().trim().to_string();
                if !text.is_empty() && !self.busy {
                    self.scene.chat.push_user(text.clone());
                    self.input.clear();
                    self.cursor = 0;
                    self.busy = true;
                    actions.push(Action::Send(text));
                }
            }
            Key::Ctrl('c') | Key::Ctrl('q') => actions.push(Action::Quit),
            Key::Ctrl('l') => self.scene.chat.clear(),
            Key::Ctrl('s') => {
                self.use_search = !self.use_search;
                self.scene.search_on = self.use_search;
            }
            Key::Ctrl('y') => {
                if let Some(last) = self.scene.chat.last_assistant() {
                    actions.push(Action::Copy(last.to_string()));
                }
            }
            Key::Ctrl(_) => {}
        }
        self.sync_prompt();
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(Key::Char(c));
        }
    }

    #[test]
    fn enter_sends_once_while_busy() {
        let mut app = App::new(1, 80, 24);
        type_text(&mut app, "hello");
        assert_eq!(
            app.handle_key(Key::Enter),
            vec![Action::Send("hello".into())]
        );
        type_text(&mut app, "again");
        assert!(app.handle_key(Key::Enter).is_empty());
        assert_eq!(app.scene.prompt, "again");
    }

    #[test]
    fn editing_in_the_middle() {
        let mut app = App::new(1, 80, 24);
        type_text(&mut app, "ac");
        app.handle_key(Key::Left);
        app.handle_key(Key::Char('b'));
        assert_eq!(app.scene.prompt, "abc");
        app.handle_key(Key::Backspace);
        assert_eq!(app.scene.prompt, "ac");
    }

    #[test]
    fn esc_cancels_only_when_busy() {
        let mut app = App::new(1, 80, 24);
        assert!(app.handle_key(Key::Esc).is_empty());
        type_text(&mut app, "x");
        app.handle_key(Key::Enter);
        assert_eq!(app.handle_key(Key::Esc), vec![Action::Cancel]);
        assert!(!app.busy());
    }

    #[test]
    fn done_event_frees_input() {
        let mut app = App::new(1, 80, 24);
        type_text(&mut app, "x");
        app.handle_key(Key::Enter);
        app.apply(&ServerMsg::Event(rpai_proto::Envelope {
            seq: 1,
            event: Event::Done {
                ok: true,
                stream: "chat:default".into(),
            },
        }));
        assert!(!app.busy());
    }
}
