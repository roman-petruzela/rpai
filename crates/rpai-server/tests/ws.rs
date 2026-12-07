use futures_util::StreamExt;
use rpai_core::{
    config::{Config, Source},
    db::Db,
    state::AppState,
};
use rpai_proto::{AssistantState, Event, ServerMsg};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn websocket_sends_snapshot_then_events() {
    let mut config = Config::from_source(&Source::default()).expect("config");
    config.database_path = ":memory:".into();
    config.api_token = None;
    let db = Db::open(":memory:").expect("db");
    let state = AppState::new(config, db).await.expect("state");
    let bus = state.bus.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(rpai_server::serve(listener, state));

    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/api/ws"))
        .await
        .expect("connect");

    let first = socket.next().await.expect("msg").expect("ok");
    let Message::Text(text) = first else {
        panic!("expected text");
    };
    let ServerMsg::Snapshot(snapshot) = serde_json::from_str(&text).expect("json") else {
        panic!("expected snapshot first");
    };
    assert_eq!(snapshot.bot_name, "RPAI");

    bus.emit(Event::StateChanged {
        state: AssistantState::Thinking,
    });
    let second = socket.next().await.expect("msg").expect("ok");
    let Message::Text(text) = second else {
        panic!("expected text");
    };
    let ServerMsg::Event(envelope) = serde_json::from_str(&text).expect("json") else {
        panic!("expected event");
    };
    assert_eq!(envelope.seq, 1);
}
