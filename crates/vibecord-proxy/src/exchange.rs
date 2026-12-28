use std::{
    convert::Infallible,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, Uri, header, request};
use http_body_util::{BodyExt, Empty, Full, Limited, combinators::BoxBody};
use hyper::{
    body::Incoming,
    client::conn::http1::{self as client_http1, SendRequest},
    server::conn::http1 as server_http1,
    service::service_fn,
    upgrade::OnUpgrade,
};
use hyper_util::rt::TokioIo;
use rustls::server::Acceptor;
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::Mutex,
    time::{Instant, sleep, timeout_at},
};
use tokio_rustls::LazyConfigAcceptor;
use tracing::{debug, warn};
use vibecord_plugin_api::{
    MAX_FETCHES_PER_ROUND, RequestHead, RestRequest, RestResponse, Snowflake, SyntheticResponse,
    Timestamp,
};

use crate::{
    App, GatewayPlan, Interaction, PassthroughReason, ProxyError, Shared,
    app::Answer,
    fetch::{self, DiscordSession, Fetcher, session_headers},
    gateway,
    host::RequestStep,
    upload,
};

pub(crate) type ProxyBody = BoxBody<Bytes, hyper::Error>;

pub(crate) async fn deliver(shared: Arc<Shared>, answer: Answer, session: Option<DiscordSession>) {
    shared.app.publish(answer.events);

    let mut pending = answer.pending;

    while let Some(mut waiting) = pending {
        let fetcher =
            Fetcher::new(Arc::clone(&shared), waiting.plugin(), session.clone()).for_a_command();
        let fetched = fetcher.run_all(waiting.take_fetches()).await;
        let next = shared.app.resume(waiting, fetched, &shared.plugins);

        shared.app.publish(next.events);
        pending = next.pending;
    }
}

const BODY_LIMIT: usize = 16 * 1024 * 1024;
const JSON: &str = "application/json";
const INTERACTION_ROUTE_SUFFIX: &str = "/interactions";
const REPLY_DELAY: Duration = Duration::from_millis(60);
const MAX_REQUEST_ROUNDS: u8 = 4;
const REQUEST_FETCH_BUDGET: Duration = Duration::from_secs(6);

pub async fn serve(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    shared: Arc<Shared>,
    target: Option<&str>,
) -> Result<(), ProxyError> {
    let start = LazyConfigAcceptor::new(Acceptor::default(), stream)
        .await
        .map_err(ProxyError::ClientHandshake)?;
    let host = start
        .client_hello()
        .server_name()
        .ok_or(ProxyError::MissingServerName)?
        .to_ascii_lowercase();

    if target.is_some_and(|expected| expected != host) {
        return Err(ProxyError::MismatchedServerName);
    }

    let config = shared.authority.server_config(&host)?;

    let tls = start
        .into_stream(config)
        .await
        .map_err(ProxyError::ClientHandshake)?;

    let connection = Arc::new(Connection {
        host,
        shared,
        upstream: Mutex::new(None),
    });
    let service = service_fn(move |request| {
        let connection = Arc::clone(&connection);
        async move { Ok::<_, Infallible>(connection.handle(request).await) }
    });

    server_http1::Builder::new()
        .preserve_header_case(true)
        .serve_connection(TokioIo::new(tls), service)
        .with_upgrades()
        .await?;

    Ok(())
}

enum Hooked {
    Forward(ProxyBody),
    Respond(Response<ProxyBody>),
}

struct Connection {
    host: String,
    shared: Arc<Shared>,
    upstream: Mutex<Option<SendRequest<ProxyBody>>>,
}

impl Connection {
    async fn handle(&self, mut request: Request<Incoming>) -> Response<ProxyBody> {
        let mut head = RequestHead {
            method: request.method().clone(),
            host: self.host.clone(),
            path: request.uri().path().to_owned(),
            query: request.uri().query().map(str::to_owned),
        };

        if self.shared.plugins.request_target(&mut head) {
            let target = match &head.query {
                Some(query) => format!("{}?{query}", head.path),
                None => head.path.clone(),
            };

            match Uri::builder().path_and_query(target).build() {
                Ok(uri) => *request.uri_mut() = uri,

                Err(error) => {
                    warn!(%error, path = %head.path, "a plugin rewrote a request target into an invalid URI; sending the original");
                    head.path = request.uri().path().to_owned();
                    head.query = request.uri().query().map(str::to_owned);
                }
            }
        }

        let outcome = if is_websocket_upgrade(request.headers()) {
            self.upgrade(request, head.clone()).await
        } else {
            self.exchange(request, head.clone()).await
        };

        outcome.unwrap_or_else(|error| {
            warn!(host = %head.host, path = %head.path, %error, "proxying a request failed");
            status_only(StatusCode::BAD_GATEWAY)
        })
    }

    async fn connect(&self) -> Result<SendRequest<ProxyBody>, ProxyError> {
        let tls = self.shared.upstream.connect(&self.host).await?;
        let (sender, connection) = client_http1::Builder::new()
            .preserve_header_case(true)
            .handshake(TokioIo::new(tls))
            .await?;
        let host = self.host.clone();

        tokio::spawn(async move {
            if let Err(error) = connection.with_upgrades().await {
                debug!(%host, %error, "upstream connection ended with an error");
            }
        });

        Ok(sender)
    }

    async fn send(
        &self,
        request: Request<ProxyBody>,
        hands_off_connection: bool,
    ) -> Result<Response<Incoming>, ProxyError> {
        let mut slot = self.upstream.lock().await;

        let mut sender = match slot.take() {
            Some(sender) if !sender.is_closed() => sender,
            _ => self.connect().await?,
        };

        if sender.ready().await.is_err() {
            sender = self.connect().await?;
            sender.ready().await?;
        }

        let response = sender.send_request(request).await?;

        if !hands_off_connection {
            *slot = Some(sender);
        }

        Ok(response)
    }

    fn remember_session(&self, head: &RequestHead, headers: &HeaderMap) {
        if !headers.contains_key(header::AUTHORIZATION) {
            return;
        }

        if let Some(session) = DiscordSession::from_request(head, headers) {
            *self.shared.latest_session.lock() = Some(session);
        }
    }

    async fn exchange(
        &self,
        request: Request<Incoming>,
        head: RequestHead,
    ) -> Result<Response<ProxyBody>, ProxyError> {
        if upload::is_local(&head) {
            return Ok(upload::answer(&self.shared, request, head).await);
        }

        let plugins = &self.shared.plugins;
        let extends_index = App::is_command_index(&head);

        let wants_response = plugins.wants_response(&head) || extends_index;
        let (mut parts, body) = request.into_parts();

        debug!(
            method = %head.method,
            host = %head.host,
            path = %head.path,
            content_type = ?parts.headers.get(header::CONTENT_TYPE),
            "request"
        );
        plugins.request_headers(&head, &mut parts.headers);
        self.remember_session(&head, &parts.headers);

        let body = if App::is_interaction(&head) {
            let bytes = Limited::new(body, BODY_LIMIT)
                .collect()
                .await
                .map_err(ProxyError::RequestBody)?
                .to_bytes();
            let content_type = parts
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();

            if let Some(interaction) = App::recognise(content_type, &bytes) {
                return Ok(self.answer(&interaction, &parts.headers, &head).await);
            }

            full(bytes)
        } else if plugins.wants_request(&head) {
            match self
                .run_request_hooks(&mut parts, body, head.clone())
                .await?
            {
                Hooked::Forward(body) => body,

                Hooked::Respond(response) => {
                    debug!(
                        method = %head.method,
                        host = %head.host,
                        path = %head.path,
                        status = %response.status(),
                        "answered by a plugin"
                    );

                    return Ok(response);
                }
            }
        } else {
            body.boxed()
        };

        if wants_response {
            parts.headers.insert(
                header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
        }

        let response = self.send(Request::from_parts(parts, body), false).await?;
        let (mut parts, body) = response.into_parts();

        parts.headers.remove(header::ALT_SVC);

        if !wants_response || !is_json(&parts.headers) {
            return Ok(Response::from_parts(parts, body.boxed()));
        }

        let bytes = body
            .collect()
            .await
            .map_err(ProxyError::ResponseBody)?
            .to_bytes();

        let Ok(json) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok(Response::from_parts(parts, full(bytes)));
        };

        let original = RestResponse {
            status: parts.status.as_u16(),
            body: Some(json),
        };
        let mut rewritten = original.clone();

        plugins.response(&head, &mut rewritten);

        if extends_index && let Some(index) = rewritten.body.as_mut() {
            self.shared.app.extend_index(index, plugins);
        }

        if rewritten == original {
            return Ok(Response::from_parts(parts, full(bytes)));
        }

        parts.status = StatusCode::from_u16(rewritten.status).unwrap_or(parts.status);

        let bytes = rewritten
            .body
            .map_or(bytes, |body| Bytes::from(body.to_string()));

        set_length(&mut parts.headers, bytes.len());

        Ok(Response::from_parts(parts, full(bytes)))
    }

    async fn answer(
        &self,
        interaction: &Interaction,
        headers: &HeaderMap,
        head: &RequestHead,
    ) -> Response<ProxyBody> {
        let target = match App::message_to_fetch(interaction, &self.shared.plugins) {
            Some((channel, message)) => self.fetch_message(headers, head, channel, message).await,
            None => None,
        };

        debug!(
            ?interaction,
            found_target = target.is_some(),
            "answering a vibecord interaction locally"
        );

        let answer = self.shared.app.respond(
            interaction,
            target.as_ref(),
            &self.shared.plugins,
            Timestamp::now(),
        );

        let delivery = deliver(
            Arc::clone(&self.shared),
            answer,
            DiscordSession::from_request(head, headers),
        );

        tokio::spawn(async move {
            sleep(REPLY_DELAY).await;
            delivery.await;
        });

        status_only(StatusCode::NO_CONTENT)
    }

    async fn fetch_message(
        &self,
        headers: &HeaderMap,
        head: &RequestHead,
        channel: Snowflake,
        message: Snowflake,
    ) -> Option<Value> {
        let prefix = head.path.strip_suffix(INTERACTION_ROUTE_SUFFIX)?;
        let fetch = RequestHead {
            method: http::Method::GET,
            host: head.host.clone(),
            path: format!("{prefix}/channels/{channel}/messages"),
            query: Some(fetch::target_query(message)),
        };

        let mut request = Request::builder()
            .method(http::Method::GET)
            .uri(format!(
                "{}?{}",
                fetch.path,
                fetch.query.as_deref().unwrap_or_default()
            ))
            .body(full(Bytes::new()))
            .ok()?;

        *request.headers_mut() = session_headers(headers);
        request.headers_mut().insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        self.shared
            .plugins
            .request_headers(&fetch, request.headers_mut());

        let response = match self.send(request, false).await {
            Ok(response) if response.status().is_success() => response,

            Ok(response) => {
                debug!(status = %response.status(), "fetching the message a command targets was refused");
                return None;
            }

            Err(error) => {
                debug!(%error, "fetching the message a command targets failed");
                return None;
            }
        };

        let bytes = response.into_body().collect().await.ok()?.to_bytes();
        let messages: Vec<Value> = serde_json::from_slice(&bytes).ok()?;

        fetch::target_in(messages, message)
    }

    async fn settle(
        &self,
        request: &mut RestRequest,
        session: Option<DiscordSession>,
    ) -> Option<SyntheticResponse> {
        let plugins = &self.shared.plugins;
        let deadline = Instant::now() + REQUEST_FETCH_BUDGET;
        let mut step = plugins.request(request);
        let mut rounds = (None, 0);

        loop {
            let (plugin, mut fetches) = match step {
                RequestStep::Forward => return None,
                RequestStep::Respond(response) => return Some(response),
                RequestStep::Fetch { plugin, fetches } => (plugin, fetches),
            };

            rounds = match rounds {
                (Some(asking), count) if asking == plugin => (Some(plugin), count + 1),
                _ => (Some(plugin), 1),
            };

            if rounds.1 > MAX_REQUEST_ROUNDS {
                warn!(
                    plugin,
                    "a plugin asked for more than {MAX_REQUEST_ROUNDS} rounds of requests to answer one; passing it on"
                );
                step = plugins.request_after(plugin, request);
                continue;
            }

            if fetches.len() > MAX_FETCHES_PER_ROUND {
                warn!(
                    plugin,
                    asked = fetches.len(),
                    "a plugin asked for too many fetches to answer a request; the rest are dropped"
                );
                fetches.truncate(MAX_FETCHES_PER_ROUND);
            }

            let fetcher = Fetcher::new(Arc::clone(&self.shared), plugin, session.clone());

            step = match timeout_at(deadline, fetcher.run_all(fetches)).await {
                Ok(fetched) => plugins.request_fetched(plugin, request, &fetched),

                Err(_) => {
                    debug!(
                        plugin,
                        "a plugin's requests took too long; passing the request on"
                    );
                    plugins.request_after(plugin, request)
                }
            };
        }
    }

    async fn run_request_hooks(
        &self,
        parts: &mut request::Parts,
        body: Incoming,
        head: RequestHead,
    ) -> Result<Hooked, ProxyError> {
        let session = DiscordSession::from_request(&head, &parts.headers);

        if !is_json(&parts.headers) {
            let mut request = RestRequest { head, body: None };

            return Ok(match self.settle(&mut request, session).await {
                None => Hooked::Forward(body.boxed()),
                Some(response) => Hooked::Respond(synthetic(response)),
            });
        }

        let bytes = Limited::new(body, BODY_LIMIT)
            .collect()
            .await
            .map_err(ProxyError::RequestBody)?
            .to_bytes();

        let original = serde_json::from_slice::<Value>(&bytes).ok();
        let mut request = RestRequest {
            head,
            body: original.clone(),
        };

        if let Some(response) = self.settle(&mut request, session).await {
            return Ok(Hooked::Respond(synthetic(response)));
        }

        let bytes = match request.body {
            Some(body) if Some(&body) != original.as_ref() => Bytes::from(body.to_string()),
            _ => bytes,
        };

        set_length(&mut parts.headers, bytes.len());

        Ok(Hooked::Forward(full(bytes)))
    }

    async fn upgrade(
        &self,
        mut request: Request<Incoming>,
        head: RequestHead,
    ) -> Result<Response<ProxyBody>, ProxyError> {
        let plan = GatewayPlan::for_request(
            &self.shared.surface,
            &self.host,
            head.query.as_deref(),
            !self.shared.upstream_inflate_failed.load(Ordering::Relaxed),
        );

        debug!(host = %head.host, query = ?head.query, ?plan, "websocket upgrade");

        match &plan {
            GatewayPlan::Bridge { upstream_query, .. } => {
                let target = if upstream_query.is_empty() {
                    head.path.clone()
                } else {
                    format!("{}?{upstream_query}", head.path)
                };

                *request.uri_mut() = Uri::builder().path_and_query(target).build()?;
            }

            GatewayPlan::Passthrough(PassthroughReason::NotGateway) => {}

            GatewayPlan::Passthrough(reason) => {
                warn!(host = %self.host, ?reason, "gateway connection has an unrecognised shape; relaying it without plugins");
            }
        }

        request
            .headers_mut()
            .remove(header::SEC_WEBSOCKET_EXTENSIONS);
        self.shared
            .plugins
            .request_headers(&head, request.headers_mut());

        let downstream = hyper::upgrade::on(&mut request);
        let (parts, body) = request.into_parts();

        let mut response = self
            .send(Request::from_parts(parts, body.boxed()), true)
            .await?;

        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            debug!(host = %self.host, status = %response.status(), "websocket upgrade refused upstream");
            return Ok(response.map(BodyExt::boxed));
        }

        let upstream = hyper::upgrade::on(&mut response);
        let shared = Arc::clone(&self.shared);
        let host = self.host.clone();

        tokio::spawn(async move {
            if let Err(error) = relay(downstream, upstream, plan, shared).await {
                debug!(%host, %error, "websocket relay ended with an error");
            }
        });

        let (parts, _) = response.into_parts();

        Ok(Response::from_parts(
            parts,
            Empty::new().map_err(|never| match never {}).boxed(),
        ))
    }
}

async fn relay(
    downstream: OnUpgrade,
    upstream: OnUpgrade,
    plan: GatewayPlan,
    shared: Arc<Shared>,
) -> Result<(), ProxyError> {
    let (downstream, upstream) = tokio::try_join!(downstream, upstream)?;
    let mut downstream = TokioIo::new(downstream);
    let mut upstream = TokioIo::new(upstream);

    match plan {
        GatewayPlan::Bridge {
            encoding,
            compression,
            inflate_upstream,
            ..
        } => {
            gateway::bridge(
                downstream,
                upstream,
                encoding,
                compression,
                inflate_upstream,
                shared,
            )
            .await
        }

        GatewayPlan::Passthrough(_) => {
            tokio::io::copy_bidirectional(&mut downstream, &mut upstream)
                .await
                .map(drop)
                .map_err(ProxyError::Relay)
        }
    }
}

fn header_has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    header_has_token(headers, header::CONNECTION, "upgrade")
        && header_has_token(headers, header::UPGRADE, "websocket")
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with(JSON))
}

fn set_length(headers: &mut HeaderMap, length: usize) {
    headers.remove(header::TRANSFER_ENCODING);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
}

fn full(bytes: Bytes) -> ProxyBody {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

fn status_only(status: StatusCode) -> Response<ProxyBody> {
    let mut response = Response::new(full(Bytes::new()));

    *response.status_mut() = status;
    response
}

pub(crate) fn synthetic(synthetic: SyntheticResponse) -> Response<ProxyBody> {
    let Ok(status) = StatusCode::from_u16(synthetic.status) else {
        return status_only(StatusCode::BAD_GATEWAY);
    };

    let (bytes, content_type) = match (synthetic.body, synthetic.raw) {
        (Some(body), _) => (
            Bytes::from(body.to_string()),
            HeaderValue::from_static(JSON),
        ),
        (None, Some(raw)) => match HeaderValue::from_str(&raw.content_type) {
            Ok(content_type) => (Bytes::from(raw.data), content_type),
            Err(_) => return status_only(StatusCode::BAD_GATEWAY),
        },
        (None, None) => return status_only(status),
    };

    let mut response = Response::new(full(bytes));

    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_websocket_upgrades() {
        let mut headers = HeaderMap::new();

        headers.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, Upgrade"),
        );
        headers.insert(header::UPGRADE, HeaderValue::from_static("WebSocket"));

        assert!(is_websocket_upgrade(&headers));

        headers.insert(header::UPGRADE, HeaderValue::from_static("h2c"));

        assert!(!is_websocket_upgrade(&headers));
    }

    #[test]
    fn json_detection_ignores_parameters() {
        let mut headers = HeaderMap::new();

        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("Application/JSON; charset=utf-8"),
        );

        assert!(is_json(&headers));

        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=x"),
        );

        assert!(!is_json(&headers));
    }
}
