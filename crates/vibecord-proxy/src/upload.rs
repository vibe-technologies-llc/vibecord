use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, header};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::{
    body::{Body, Frame, Incoming, SizeHint},
    client::conn::http1 as client_http1,
};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use serde_json::json;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tracing::{debug, warn};
use vibecord_plugin_api::{
    FetchError, FetchResponse, RequestHead, SyntheticResponse, UPLOAD_PATH, Upload, UploadError,
    UploadFraming, UploadRequest, UploadTarget, Uploaded,
};

use crate::{
    Shared,
    exchange::{ProxyBody, synthetic},
    fetch::{self, Destination},
    host::UploadStep,
};

const CONNECT_LIMIT: Duration = Duration::from_secs(20);
const IDLE_LIMIT: Duration = Duration::from_secs(60);
const ANSWER_LIMIT: Duration = Duration::from_secs(300);
const ANSWER_BODY_LIMIT: usize = 1024 * 1024;
const BOUNDARY_BYTES: usize = 16;
const BAD_REQUEST: u16 = 400;
const NOT_FOUND: u16 = 404;
const BAD_GATEWAY: u16 = 502;

pub(crate) fn is_local(head: &RequestHead) -> bool {
    head.path.starts_with(UPLOAD_PATH)
}

fn refusal(status: u16, message: &str) -> SyntheticResponse {
    SyntheticResponse::json(status, json!({ "message": message, "code": 0 }))
}

pub(crate) async fn answer(
    shared: &Shared,
    request: Request<Incoming>,
    head: RequestHead,
) -> Response<ProxyBody> {
    let (parts, body) = request.into_parts();

    if parts.headers.contains_key(header::CONTENT_RANGE) {
        warn!("the client sent part of a file; only whole files can be passed to another host");

        return synthetic(refusal(BAD_REQUEST, "vibecord takes a file only whole"));
    }

    let request = UploadRequest {
        head,
        content_type: parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
        length: body.size_hint().exact(),
    };

    let (plugin, generation, upload) = match shared.plugins.upload(&request) {
        UploadStep::Unclaimed => {
            return synthetic(refusal(NOT_FOUND, "no plugin takes this upload"));
        }

        UploadStep::Respond(response) => return synthetic(response),

        UploadStep::Stream {
            plugin,
            generation,
            upload,
        } => (plugin, generation, upload),
    };

    let uploaded = stream(shared, upload, body).await;

    match &uploaded {
        Ok(response) => debug!(plugin, status = response.status, "streamed an upload"),
        Err(error) => debug!(plugin, %error, "streaming an upload failed"),
    }

    let response = shared
        .plugins
        .uploaded(plugin, generation, &request, &uploaded)
        .unwrap_or_else(|| refusal(BAD_GATEWAY, "the plugin taking this upload stopped"));

    synthetic(response)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Moving,
    Whole,
    ClientGone,
}

struct Progress {
    state: Mutex<(Stage, Instant)>,
}

impl Progress {
    fn new() -> Self {
        Self {
            state: Mutex::new((Stage::Moving, Instant::now())),
        }
    }

    fn mark(&self, stage: Stage) {
        *self.state.lock() = (stage, Instant::now());
    }

    fn restart_clock(&self) {
        self.state.lock().1 = Instant::now();
    }

    fn stage(&self) -> Stage {
        self.state.lock().0
    }

    fn deadline(&self) -> Instant {
        let (stage, moved) = *self.state.lock();

        moved
            + match stage {
                Stage::Moving => IDLE_LIMIT,
                Stage::Whole | Stage::ClientGone => ANSWER_LIMIT,
            }
    }

    async fn stalled(&self) {
        loop {
            let deadline = self.deadline();

            if deadline <= Instant::now() {
                return;
            }

            sleep_until(deadline).await;
        }
    }
}

struct Framed<B> {
    before: Option<Bytes>,
    file: B,
    after: Option<Bytes>,
    progress: Arc<Progress>,
}

impl<B: Body<Data = Bytes> + Unpin> Framed<B> {
    fn new(before: Option<Bytes>, file: B, after: Option<Bytes>, progress: Arc<Progress>) -> Self {
        let framed = Self {
            before,
            file,
            after,
            progress,
        };

        if framed.is_end_stream() {
            framed.progress.mark(Stage::Whole);
        }

        framed
    }

    fn moved(&self) {
        self.progress.mark(if self.is_end_stream() {
            Stage::Whole
        } else {
            Stage::Moving
        });
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Framed<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if let Some(before) = self.before.take() {
            self.moved();

            return Poll::Ready(Some(Ok(Frame::data(before))));
        }

        loop {
            match std::task::ready!(Pin::new(&mut self.file).poll_frame(context)) {
                Some(Ok(frame)) if frame.is_data() => {
                    self.moved();

                    return Poll::Ready(Some(Ok(frame)));
                }

                Some(Ok(_)) => {}

                Some(Err(error)) => {
                    self.progress.mark(Stage::ClientGone);

                    return Poll::Ready(Some(Err(error)));
                }

                None => {
                    let after = self.after.take();

                    self.progress.mark(Stage::Whole);

                    return Poll::Ready(after.map(|after| Ok(Frame::data(after))));
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.before.is_none() && self.after.is_none() && self.file.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let framing = [&self.before, &self.after]
            .into_iter()
            .flatten()
            .map(|bytes| bytes.len() as u64)
            .sum::<u64>();
        let file = self.file.size_hint();
        let mut hint = SizeHint::new();

        hint.set_lower(file.lower().saturating_add(framing));

        if let Some(upper) = file.upper().and_then(|upper| upper.checked_add(framing)) {
            hint.set_upper(upper);
        }

        hint
    }
}

struct Framing {
    content_type: String,
    before: Option<Bytes>,
    after: Option<Bytes>,
}

fn boundary() -> Result<String, graviola::Error> {
    let mut random = [0; BOUNDARY_BYTES];

    graviola::random::fill(&mut random)?;

    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn quoted(text: &str) -> String {
    text.replace(['"', '\\', '\r', '\n'], "_")
}

fn framing(framing: UploadFraming, boundary: &str) -> Framing {
    match framing {
        UploadFraming::Raw { content_type } => Framing {
            content_type,
            before: None,
            after: None,
        },

        UploadFraming::FilePart {
            field,
            filename,
            content_type,
        } => {
            let before = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                quoted(field),
                quoted(&filename),
                content_type.replace(['\r', '\n'], " "),
            );

            Framing {
                content_type: format!("multipart/form-data; boundary={boundary}"),
                before: Some(Bytes::from(before)),
                after: Some(Bytes::from(format!("\r\n--{boundary}--\r\n"))),
            }
        }
    }
}

async fn stream(shared: &Shared, upload: Upload, file: Incoming) -> Uploaded {
    let destination = match &upload.target {
        UploadTarget::Server { url } => fetch::parse_server_url(url)?,
        UploadTarget::Loopback { url } => fetch::parse_loopback_url(url)?,
    };
    let host = destination.host.clone();
    let exchange_failed = || FetchError::Exchange { host: host.clone() };

    let boundary = boundary().map_err(|error| {
        debug!(%error, "the system random source failed");
        exchange_failed()
    })?;
    let framing = framing(upload.framing, &boundary);
    let progress = Arc::new(Progress::new());

    let body = Framed::new(framing.before, file, framing.after, Arc::clone(&progress));

    let mut headers = HeaderMap::new();

    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static(fetch::USER_AGENT),
    );
    fetch::add_headers(&mut headers, &upload.headers)?;
    headers.insert(
        header::HOST,
        HeaderValue::from_str(&host).map_err(|_| FetchError::InvalidHeaderValue {
            name: header::HOST.to_string(),
        })?,
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&framing.content_type).map_err(|_| {
            FetchError::InvalidHeaderValue {
                name: header::CONTENT_TYPE.to_string(),
            }
        })?,
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );

    if let Some(length) = body.size_hint().exact() {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }

    let mut request = Request::builder()
        .method(upload.method)
        .uri(&destination.path_and_query)
        .body(body)
        .map_err(|error| {
            debug!(%host, %error, "building an upload failed");
            exchange_failed()
        })?;

    *request.headers_mut() = headers;

    match destination.loopback_port {
        Some(port) => {
            let stream = connected(&host, fetch::connect_loopback(port)).await?;

            progress.restart_clock();
            exchange(&destination, stream, request, &progress).await
        }

        None => {
            let connecting = fetch::connect_tls(&shared.upstream, &destination);
            let stream = connected(&host, connecting).await?;

            progress.restart_clock();
            exchange(&destination, stream, request, &progress).await
        }
    }
}

async fn connected<S, E: std::fmt::Display>(
    host: &str,
    connecting: impl Future<Output = Result<S, E>>,
) -> Result<S, FetchError> {
    match timeout(CONNECT_LIMIT, connecting).await {
        Ok(Ok(stream)) => Ok(stream),

        Ok(Err(error)) => {
            debug!(%host, %error, "connecting for an upload failed");
            Err(FetchError::Connect {
                host: host.to_owned(),
            })
        }

        Err(_) => Err(FetchError::TimedOut {
            host: host.to_owned(),
        }),
    }
}

async fn exchange<S, B>(
    destination: &Destination,
    stream: S,
    request: Request<Framed<B>>,
    progress: &Progress,
) -> Uploaded
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let host = &destination.host;

    let outcome = tokio::select! {
        outcome = converse(host, stream, request) => outcome,
        () = progress.stalled() => return Err(UploadError::Stalled { host: host.clone() }),
    };

    match (progress.stage(), outcome) {
        (Stage::ClientGone, _) => Err(UploadError::ClientGone),

        (Stage::Moving, Ok(response)) if response.is_success() => {
            Err(UploadError::AnsweredEarly { host: host.clone() })
        }

        (_, outcome) => Ok(outcome?),
    }
}

async fn converse<S, B>(
    host: &str,
    stream: S,
    request: Request<Framed<B>>,
) -> Result<FetchResponse, FetchError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let failed = |error: hyper::Error| {
        debug!(%host, %error, "an upload failed");
        FetchError::Exchange {
            host: host.to_owned(),
        }
    };

    let (mut sender, connection) = client_http1::handshake(TokioIo::new(stream))
        .await
        .map_err(failed)?;
    let mut aborted_when_dropped = JoinSet::new();

    aborted_when_dropped.spawn(connection);

    let response = sender.send_request(request).await.map_err(failed)?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    let body = Limited::new(response.into_body(), ANSWER_BODY_LIMIT)
        .collect()
        .await
        .map_err(|error| {
            if error.is::<LengthLimitError>() {
                return FetchError::TooLarge {
                    host: host.to_owned(),
                    limit: ANSWER_BODY_LIMIT,
                };
            }

            debug!(%host, %error, "reading the answer to an upload failed");
            FetchError::Exchange {
                host: host.to_owned(),
            }
        })?
        .to_bytes();

    Ok(FetchResponse {
        status,
        content_type,
        body: body.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use http_body_util::Full;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    use super::*;

    fn part() -> Framing {
        framing(
            UploadFraming::FilePart {
                field: "file",
                filename: "a\"b.png".into(),
                content_type: "image/png".into(),
            },
            "edge",
        )
    }

    fn request(progress: &Arc<Progress>) -> Request<Framed<Full<Bytes>>> {
        let framing = part();

        Request::post("/upload")
            .body(Framed::new(
                framing.before,
                Full::new(Bytes::from_static(b"PNG")),
                framing.after,
                Arc::clone(progress),
            ))
            .unwrap()
    }

    fn destination() -> Destination {
        fetch::parse_loopback_url("http://127.0.0.1:1/upload").unwrap()
    }

    #[tokio::test]
    async fn one_file_part_is_framed_with_its_exact_length() {
        let progress = Arc::new(Progress::new());
        let body = request(&progress).into_body();
        let length = body.size_hint().exact().unwrap();

        assert_eq!(progress.stage(), Stage::Moving);

        let sent = body.collect().await.unwrap().to_bytes();

        assert_eq!(sent.len() as u64, length);
        assert_eq!(progress.stage(), Stage::Whole);
        assert_eq!(
            &sent[..],
            b"--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a_b.png\"\r\nContent-Type: image/png\r\n\r\nPNG\r\n--edge--\r\n"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_stops_reading_stalls_the_upload() {
        let progress = Arc::new(Progress::new());
        let (near, _far) = duplex(8);
        let started = Instant::now();

        let uploaded = exchange(&destination(), near, request(&progress), &progress).await;

        assert_eq!(
            uploaded,
            Err(UploadError::Stalled {
                host: "127.0.0.1:1".into()
            })
        );
        assert!(started.elapsed() >= IDLE_LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_upload_that_keeps_moving_outlasts_the_idle_limit() {
        let progress = Progress::new();

        let moving = async {
            for _ in 0..10 {
                tokio::time::sleep(IDLE_LIMIT / 2).await;
                progress.mark(Stage::Moving);
            }
        };

        tokio::select! {
            () = moving => {}
            () = progress.stalled() => panic!("a moving upload was given up"),
        }
    }

    #[tokio::test]
    async fn an_answer_before_the_whole_file_is_no_success() {
        let progress = Arc::new(Progress::new());
        let (near, mut far) = duplex(1024);
        let (writer, body) = http_body_util::channel::Channel::<Bytes>::new(1);

        let request = Request::post("/upload")
            .body(Framed::new(None, body, None, Arc::clone(&progress)))
            .unwrap();

        tokio::spawn(async move {
            let mut head = [0; 256];

            let _ = far.read(&mut head).await;

            far.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });

        let uploaded = exchange(&destination(), near, request, &progress).await;

        drop(writer);

        assert_eq!(
            uploaded,
            Err(UploadError::AnsweredEarly {
                host: "127.0.0.1:1".into()
            })
        );
    }
}
