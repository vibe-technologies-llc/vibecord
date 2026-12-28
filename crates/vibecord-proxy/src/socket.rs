use std::{net::Ipv4Addr, time::Duration};

use futures_util::{SinkExt, StreamExt};
use tokio::{
    net::TcpStream,
    sync::mpsc::{self, error::TrySendError},
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{self, Message, protocol::WebSocketConfig},
};
use tracing::{debug, warn};
use vibecord_plugin_api::SocketEvent;

const CONNECT_LIMIT: Duration = Duration::from_secs(5);
const WRITE_LIMIT: Duration = Duration::from_secs(5);
const CLOSE_LIMIT: Duration = Duration::from_secs(1);
const MESSAGE_LIMIT: usize = 64 * 1024;
const OUTGOING_DEPTH: usize = 128;

#[derive(Debug, thiserror::Error)]
enum ConnectError {
    #[error("connecting to the local port failed")]
    Tcp(#[source] std::io::Error),
    #[error("the WebSocket handshake failed")]
    Handshake(#[source] Box<tungstenite::Error>),
    #[error("connecting took too long")]
    TimedOut,
}

#[derive(Debug)]
pub struct SocketConnection {
    pub(crate) plugin: &'static str,
    pub(crate) serial: u64,
    port: u16,
    outgoing: mpsc::Receiver<String>,
}

#[derive(Default)]
pub(crate) struct PluginSocket {
    serial: u64,
    outgoing: Option<mpsc::Sender<String>>,
    cut: bool,
}

impl PluginSocket {
    pub(crate) fn open(&mut self, plugin: &'static str, port: u16) -> SocketConnection {
        let (sender, outgoing) = mpsc::channel(OUTGOING_DEPTH);

        self.serial += 1;
        self.outgoing = Some(sender);
        self.cut = false;

        SocketConnection {
            plugin,
            serial: self.serial,
            port,
            outgoing,
        }
    }

    pub(crate) fn send(&mut self, plugin: &'static str, text: String) {
        let Some(outgoing) = &self.outgoing else {
            debug!(plugin, "no socket is open for a plugin's message");
            return;
        };

        if let Err(TrySendError::Full(_)) = outgoing.try_send(text) {
            warn!(plugin, "a plugin's socket fell behind; closing it");
            self.outgoing = None;
        }
    }

    pub(crate) fn close(&mut self) {
        self.outgoing = None;
    }

    pub(crate) fn cut(&mut self) {
        self.cut |= self.outgoing.take().is_some();
        self.serial += 1;
    }

    pub(crate) fn refuse(&mut self) {
        self.cut();
        self.cut = true;
    }

    pub(crate) fn take_cut(&mut self) -> bool {
        std::mem::take(&mut self.cut)
    }

    pub(crate) fn forget_cut(&mut self) {
        self.cut = false;
    }

    pub(crate) fn accepts(&mut self, serial: u64, event: &SocketEvent) -> bool {
        let current = self.serial == serial;

        if current && *event == SocketEvent::Closed {
            self.outgoing = None;
        }

        current
    }
}

async fn connect(port: u16) -> Result<WebSocketStream<TcpStream>, ConnectError> {
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MESSAGE_LIMIT))
        .max_frame_size(Some(MESSAGE_LIMIT));
    let handshake = async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(ConnectError::Tcp)?;
        let (socket, _) =
            client_async_with_config(format!("ws://127.0.0.1:{port}/"), stream, Some(limits))
                .await
                .map_err(|source| ConnectError::Handshake(Box::new(source)))?;

        Ok(socket)
    };

    timeout(CONNECT_LIMIT, handshake)
        .await
        .map_err(|_| ConnectError::TimedOut)?
}

async fn relay(
    socket: &mut WebSocketStream<TcpStream>,
    outgoing: &mut mpsc::Receiver<String>,
    report: &impl Fn(SocketEvent),
) {
    loop {
        tokio::select! {
            queued = outgoing.recv() => {
                let Some(text) = queued else {
                    let _ = timeout(CLOSE_LIMIT, socket.close(None)).await;
                    return;
                };
                let written = timeout(WRITE_LIMIT, socket.send(Message::text(text))).await;

                if !matches!(written, Ok(Ok(()))) {
                    return;
                }
            }

            received = socket.next() => match received {
                Some(Ok(Message::Text(text))) => {
                    report(SocketEvent::Text(text.as_str().to_owned()));
                }

                Some(Ok(Message::Close(_))) => {
                    let _ = timeout(CLOSE_LIMIT, socket.flush()).await;
                    return;
                }

                Some(Ok(_)) => {}

                Some(Err(error)) => {
                    debug!(%error, "a plugin's socket failed");
                    return;
                }

                None => return,
            },
        }
    }
}

pub(crate) async fn run(connection: SocketConnection, report: impl Fn(SocketEvent)) {
    let SocketConnection {
        plugin,
        port,
        mut outgoing,
        ..
    } = connection;

    match connect(port).await {
        Ok(mut socket) => {
            report(SocketEvent::Opened);
            relay(&mut socket, &mut outgoing, &report).await;
        }

        Err(error) => debug!(plugin, port, %error, "a plugin's socket did not open"),
    }

    report(SocketEvent::Closed);
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::{net::TcpListener, sync::mpsc::UnboundedSender};
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::handshake::server::{ErrorResponse, Request, Response},
    };
    use vibecord_plugin_api::{
        Dispatch, DispatchFlow, Effect, HookContext, Plugin, PluginMeta, PluginSettings,
        SocketRequest,
    };
    use vibecord_surface::Surface;

    use super::*;
    use crate::{
        CertificateAuthority, HostedPlugin, PluginHost, Proxy, Resolver, SessionOnlySettings,
        Upstream,
    };

    const PATIENCE: Duration = Duration::from_secs(10);
    const ID: &str = "talker";

    static META: PluginMeta = PluginMeta {
        id: ID,
        name: "Talker",
        description: "",
        authors: &[],
        enabled_by_default: true,
        required: false,
        settings: &[],
        message_commands: &[],
        chat_commands: &[],
    };

    struct Talker {
        heard: UnboundedSender<SocketEvent>,
        pending: Vec<Effect>,
    }

    impl Plugin for Talker {
        fn meta(&self) -> &'static PluginMeta {
            &META
        }

        fn wants_dispatch(&self, _name: &str) -> bool {
            true
        }

        fn on_dispatch(&mut self, _context: HookContext<'_>, event: &mut Dispatch) -> DispatchFlow {
            let request = match event.name.as_str() {
                "OPEN" => SocketRequest::Open {
                    port: event.data.as_u64().unwrap() as u16,
                },
                "SAY" => SocketRequest::Send(event.data.as_str().unwrap().to_owned()),
                _ => SocketRequest::Close,
            };

            self.pending.push(Effect::Socket(request));
            DispatchFlow::Forward
        }

        fn take_effects(&mut self) -> Vec<Effect> {
            std::mem::take(&mut self.pending)
        }

        fn on_socket(&mut self, _context: HookContext<'_>, event: &SocketEvent) {
            if let SocketEvent::Text(text) = event {
                assert!(text != "boom", "boom");

                self.pending
                    .push(Effect::Socket(SocketRequest::Send(format!("heard {text}"))));
            }

            let _ = self.heard.send(event.clone());
        }
    }

    struct Rig {
        proxy: Proxy,
        heard: mpsc::UnboundedReceiver<SocketEvent>,
        listener: TcpListener,
        port: u16,
    }

    async fn bound(plugin: Box<dyn Plugin>) -> Proxy {
        let settings = PluginSettings::defaults(plugin.meta().settings);
        let host = PluginHost::new(vec![HostedPlugin {
            plugin,
            settings,
            enabled: true,
        }]);

        Proxy::bind(
            "127.0.0.1:0".parse().unwrap(),
            CertificateAuthority::ephemeral(vec!["discord.com".into()]).unwrap(),
            Upstream::public(Resolver::System),
            host,
            Box::new(SessionOnlySettings),
            Surface::default(),
        )
        .await
        .unwrap()
    }

    impl Rig {
        async fn new() -> Self {
            let (sender, heard) = mpsc::unbounded_channel();

            let proxy = bound(Box::new(Talker {
                heard: sender,
                pending: Vec::new(),
            }))
            .await;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();

            Self {
                proxy,
                heard,
                listener,
                port,
            }
        }

        fn host(&self) -> &PluginHost {
            &self.proxy.shared.plugins
        }

        fn dispatch(&self, name: &str, data: serde_json::Value) {
            let text = json!({ "op": 0, "t": name, "s": 1, "d": data }).to_string();

            self.host().inbound(&text);
        }

        async fn open(&self) -> WebSocketStream<TcpStream> {
            self.dispatch("OPEN", json!(self.port));

            self.accept().await
        }

        async fn accept(&self) -> WebSocketStream<TcpStream> {
            let (stream, peer) = timeout(PATIENCE, self.listener.accept())
                .await
                .unwrap()
                .unwrap();

            assert!(peer.ip().is_loopback());

            #[allow(clippy::result_large_err)]
            let check = |request: &Request, response: Response| -> Result<_, ErrorResponse> {
                let headers = request.headers();

                assert!(!headers.contains_key("origin"));
                assert!(!headers.contains_key("user-agent"));

                Ok(response)
            };

            accept_hdr_async(stream, check).await.unwrap()
        }

        async fn event(&mut self) -> SocketEvent {
            timeout(PATIENCE, self.heard.recv()).await.unwrap().unwrap()
        }
    }

    async fn text(peer: &mut WebSocketStream<TcpStream>) -> Option<String> {
        loop {
            match timeout(PATIENCE, peer.next()).await.unwrap() {
                Some(Ok(Message::Text(text))) => return Some(text.as_str().to_owned()),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                Some(Ok(_)) => {}
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn messages_go_both_ways_and_binary_frames_are_ignored() {
        let mut rig = Rig::new().await;

        let mut peer = rig.open().await;

        assert_eq!(rig.event().await, SocketEvent::Opened);

        peer.send(Message::binary(vec![1, 2, 3])).await.unwrap();
        peer.send(Message::text("hi")).await.unwrap();

        assert_eq!(rig.event().await, SocketEvent::Text("hi".into()));
        assert_eq!(text(&mut peer).await.as_deref(), Some("heard hi"));

        rig.dispatch("SAY", json!("on my own"));

        assert_eq!(text(&mut peer).await.as_deref(), Some("on my own"));

        peer.close(None).await.unwrap();

        assert_eq!(rig.event().await, SocketEvent::Closed);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_connection_is_reported_as_closed() {
        let mut rig = Rig::new().await;
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = unused.local_addr().unwrap().port();

        drop(unused);
        rig.dispatch("OPEN", json!(port));

        assert_eq!(rig.event().await, SocketEvent::Closed);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_over_the_limit_closes_the_socket() {
        let mut rig = Rig::new().await;

        let mut peer = rig.open().await;

        assert_eq!(rig.event().await, SocketEvent::Opened);

        let _ = peer
            .send(Message::text("a".repeat(MESSAGE_LIMIT + 1)))
            .await;

        assert_eq!(rig.event().await, SocketEvent::Closed);
        assert_eq!(text(&mut peer).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn disabling_closes_the_socket_and_enabling_again_says_so() {
        let mut rig = Rig::new().await;

        let mut peer = rig.open().await;

        assert_eq!(rig.event().await, SocketEvent::Opened);

        rig.host().set_enabled(ID, false).unwrap();

        assert_eq!(text(&mut peer).await, None);
        assert!(rig.heard.try_recv().is_err());

        rig.host().set_enabled(ID, true).unwrap();

        assert_eq!(rig.event().await, SocketEvent::Closed);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn events_of_a_replaced_socket_are_dropped() {
        let mut rig = Rig::new().await;

        let mut first = rig.open().await;

        assert_eq!(rig.event().await, SocketEvent::Opened);

        let mut second = rig.open().await;

        assert_eq!(rig.event().await, SocketEvent::Opened);
        assert_eq!(text(&mut first).await, None);

        rig.host()
            .socket_event(ID, 1, &SocketEvent::Text("late".into()));
        second.send(Message::text("now")).await.unwrap();

        assert_eq!(rig.event().await, SocketEvent::Text("now".into()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_panic_in_the_hook_closes_the_socket() {
        let mut rig = Rig::new().await;

        let mut peer = rig.open().await;

        assert_eq!(rig.event().await, SocketEvent::Opened);

        peer.send(Message::text("boom")).await.unwrap();

        assert_eq!(text(&mut peer).await, None);
        assert_eq!(
            rig.host().plugin(ID).unwrap().fault.unwrap().hook,
            "on_socket"
        );
    }

    async fn commands(peer: &mut WebSocketStream<TcpStream>, count: usize) -> Vec<String> {
        let mut commands = Vec::new();

        for _ in 0..count {
            let message: serde_json::Value =
                serde_json::from_str(&text(peer).await.unwrap()).unwrap();

            commands.push(message["cmd"].as_str().unwrap().to_owned());
        }

        commands
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn orbolay_bridge_follows_a_call_across_a_reconnect() {
        let proxy = bound(Box::new(vibecord_plugins::OrbolayBridge::default())).await;
        let host = &proxy.shared.plugins;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dispatch = |name: &str, data: serde_json::Value| {
            host.inbound(&json!({ "op": 0, "t": name, "s": 1, "d": data }).to_string());
        };
        let voice = |user: &str, channel: serde_json::Value, mute: bool| {
            dispatch(
                "VOICE_STATE_UPDATE",
                json!({ "user_id": user, "guild_id": "7", "channel_id": channel, "self_mute": mute }),
            );
        };
        let accept = || async {
            let (stream, _) = timeout(PATIENCE, listener.accept()).await.unwrap().unwrap();

            tokio_tungstenite::accept_async(stream).await.unwrap()
        };

        host.update_setting("orbolay-bridge", "port", &json!(port))
            .unwrap();
        dispatch("READY", json!({ "user": { "id": "1" } }));

        let mut peer = accept().await;

        assert_eq!(
            commands(&mut peer, 2).await,
            ["REGISTER_CONFIG", "STREAMER_MODE"]
        );

        voice("1", json!("200"), false);
        voice("2", json!("200"), false);
        voice("2", json!("200"), true);
        voice("2", json!(null), false);
        voice("1", json!("300"), false);
        voice("1", json!(null), false);

        assert_eq!(
            commands(&mut peer, 6).await,
            [
                "CHANNEL_JOINED",
                "VOICE_STATE_UPDATE",
                "VOICE_STATE_UPDATE",
                "VOICE_STATE_UPDATE",
                "CHANNEL_JOINED",
                "CHANNEL_LEFT",
            ]
        );

        voice("1", json!("200"), false);

        assert_eq!(commands(&mut peer, 1).await, ["CHANNEL_JOINED"]);

        drop(peer);

        let mut again = accept().await;

        assert_eq!(
            commands(&mut again, 3).await,
            ["REGISTER_CONFIG", "STREAMER_MODE", "CHANNEL_JOINED"]
        );
    }

    #[test]
    fn a_full_queue_closes_the_socket_instead_of_growing() {
        let mut socket = PluginSocket::default();

        let mut connection = socket.open(ID, 1);

        for _ in 0..=OUTGOING_DEPTH {
            socket.send(ID, "x".into());
        }

        let queued = std::iter::from_fn(|| connection.outgoing.try_recv().ok()).count();

        assert_eq!(queued, OUTGOING_DEPTH);
        assert!(connection.outgoing.is_closed() && socket.outgoing.is_none());
    }
}
