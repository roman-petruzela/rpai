use futures_util::{SinkExt, StreamExt};
use rpai_core::{
    config::{Config, Source},
    db::Db,
    llm::{MockProvider, MockReply},
    state::AppState,
};
use rpai_proto::{AssistantState, ClientMsg, Event, ServerMsg};
use tokio_tungstenite::tungstenite::Message;

async fn next_event(
    socket: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Event {
    loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(10), socket.next())
            .await
            .expect("timeout")
            .expect("open")
            .expect("ok");
        if let Message::Text(text) = msg {
            if let ServerMsg::Event(e) = serde_json::from_str(&text).expect("json") {
                return e.event;
            }
        }
    }
}

#[tokio::test]
async fn chat_over_websocket_streams_states_tokens_and_returns_to_idle() {
    let mut config = Config::from_source(&Source::default()).expect("config");
    config.api_token = None;
    config.memory.auto_analysis = false;
    config.web_search_enabled = false;
    config.modules.dir = "/nonexistent-rpai-modules".into();
    let db = Db::open(":memory:").expect("db");
    let mock = MockProvider::new([MockReply::Text("Good evening sir".into())]);
    let state = AppState::with_provider(config, db, reqwest::Client::new(), mock)
        .await
        .expect("state");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(rpai_server::serve(listener, state));
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/api/ws"))
        .await
        .expect("connect");
    let _snapshot = socket.next().await;

    let chat = ClientMsg::Chat {
        message: "hello".into(),
        session_id: Some("t1".into()),
        use_search: false,
    };
    socket
        .send(Message::text(serde_json::to_string(&chat).expect("json")))
        .await
        .expect("send");

    let mut states = Vec::new();
    let mut text = String::new();
    loop {
        match next_event(&mut socket).await {
            Event::StateChanged { state } => {
                states.push(state);
                if state == AssistantState::Idle {
                    break;
                }
            }
            Event::Token { text: t, stream } => {
                assert_eq!(stream, "chat:t1");
                text.push_str(&t);
            }
            _ => {}
        }
    }
    assert_eq!(text, "Good evening sir");
    assert_eq!(states.first(), Some(&AssistantState::Thinking));
    assert!(states.contains(&AssistantState::Speaking));
    assert_eq!(states.last(), Some(&AssistantState::Idle));
}
