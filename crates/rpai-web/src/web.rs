//! Ratzilla glue: terminal backend, input, WebSocket transport.

use std::{cell::RefCell, rc::Rc};

use ratzilla::{
    event::{KeyCode, KeyEvent},
    ratatui::Terminal,
    CanvasBackend, WebGl2Backend, WebRenderer,
};
use rpai_proto::{ClientMsg, ServerMsg};
use rpai_render::app::{Action, App, Key};
use wasm_bindgen::{closure::Closure, JsCast};
use web_sys::{MessageEvent, WebSocket};

type Shared<T> = Rc<RefCell<T>>;

fn now_seconds() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now() / 1000.0)
        .unwrap_or(0.0)
}

/// `ws(s)://host/api/ws?token=...`; the token comes from `?token=` once and is then kept in localStorage.
fn ws_url() -> Option<String> {
    let window = web_sys::window()?;
    let location = window.location();
    let scheme = if location.protocol().ok()? == "https:" {
        "wss"
    } else {
        "ws"
    };
    let host = location.host().ok()?;
    let storage = window.local_storage().ok().flatten();
    let query = location.search().unwrap_or_default();
    let from_query = query
        .trim_start_matches('?')
        .split('&')
        .find_map(|kv| kv.strip_prefix("token=").map(str::to_string));
    if let (Some(token), Some(storage)) = (&from_query, &storage) {
        let _ = storage.set_item("rpai.token", token);
    }
    let token =
        from_query.or_else(|| storage.and_then(|s| s.get_item("rpai.token").ok().flatten()));
    Some(match token {
        Some(t) => format!("{scheme}://{host}/api/ws?token={t}"),
        None => format!("{scheme}://{host}/api/ws"),
    })
}

fn connect(app: Shared<App>, socket: Shared<Option<WebSocket>>) {
    let Some(url) = ws_url() else { return };
    let Ok(ws) = WebSocket::new(&url) else { return };

    let on_message = {
        let app = app.clone();
        Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            if let Some(text) = event.data().as_string() {
                if let Ok(message) = serde_json::from_str::<ServerMsg>(&text) {
                    app.borrow_mut().apply(&message);
                }
            }
        })
    };
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    on_message.forget();

    let on_close = {
        let app = app.clone();
        let socket = socket.clone();
        Closure::<dyn FnMut()>::new(move || {
            app.borrow_mut().set_connected(false);
            *socket.borrow_mut() = None;
            // Reconnect after a short pause.
            let app = app.clone();
            let socket = socket.clone();
            let retry = Closure::once_into_js(move || connect(app, socket));
            if let Some(window) = web_sys::window() {
                let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                    retry.unchecked_ref(),
                    1500,
                );
            }
        })
    };
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    on_close.forget();

    *socket.borrow_mut() = Some(ws);
}

fn send(socket: &Shared<Option<WebSocket>>, message: &ClientMsg) {
    if let (Some(ws), Ok(text)) = (socket.borrow().as_ref(), serde_json::to_string(message)) {
        let _ = ws.send_with_str(&text);
    }
}

fn map_key(event: &KeyEvent) -> Option<Key> {
    Some(match event.code {
        KeyCode::Char(c) if event.ctrl => Key::Ctrl(c.to_ascii_lowercase()),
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

pub fn run() {
    let app: Shared<App> = Rc::new(RefCell::new(App::new(now_seconds().to_bits(), 120, 40)));
    let socket: Shared<Option<WebSocket>> = Rc::new(RefCell::new(None));
    connect(app.clone(), socket.clone());

    // WebGL2 first, canvas as fallback.
    let (mut gl, mut canvas) = (None, None);
    match WebGl2Backend::new() {
        Ok(backend) => gl = Terminal::new(backend).ok(),
        Err(_) => {
            canvas = CanvasBackend::new()
                .ok()
                .and_then(|b| Terminal::new(b).ok())
        }
    }

    let key_app = app.clone();
    let key_socket = socket.clone();
    let on_key = move |event: KeyEvent| {
        let Some(key) = map_key(&event) else { return };
        let (actions, use_search) = {
            let mut app = key_app.borrow_mut();
            let actions = app.handle_key(key);
            (actions, app.use_search)
        };
        for action in actions {
            match action {
                Action::Send(message) => send(
                    &key_socket,
                    &ClientMsg::Chat {
                        message,
                        session_id: None,
                        use_search,
                    },
                ),
                Action::Cancel => send(&key_socket, &ClientMsg::Cancel),
                Action::Copy(text) => {
                    if let Some(window) = web_sys::window() {
                        let _ = window.navigator().clipboard().write_text(&text);
                    }
                }
                Action::Quit => {}
            }
        }
    };

    // Terminal creation differs per backend; the rest is shared.
    if let Some(terminal) = gl {
        start(terminal, app, on_key);
    } else if let Some(terminal) = canvas {
        start(terminal, app, on_key);
    }
}

fn start<B>(mut terminal: Terminal<B>, app: Shared<App>, on_key: impl FnMut(KeyEvent) + 'static)
where
    B: ratzilla::ratatui::backend::Backend + 'static,
    Terminal<B>: WebRenderer,
{
    let _ = terminal.on_key_event(on_key);
    let mut last = now_seconds();
    terminal.draw_web(move |frame| {
        let now = now_seconds();
        let dt = (now - last) as f32;
        last = now;
        let area = frame.area();
        let mut app = app.borrow_mut();
        app.scene.tick(dt);
        app.scene.draw(frame.buffer_mut(), area);
    });
}
