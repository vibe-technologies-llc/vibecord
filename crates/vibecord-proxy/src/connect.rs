use std::{convert::Infallible, sync::Arc, time::Duration};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::Empty;
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use tokio::{io::copy_bidirectional, net::TcpStream, time::timeout};
use tracing::{debug, warn};
use vibecord_surface::INTERCEPTED_PORT;

use crate::{ProxyError, Shared, exchange};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) async fn serve(stream: TcpStream, shared: Arc<Shared>) -> Result<(), ProxyError> {
    let service = service_fn(move |request| {
        let shared = Arc::clone(&shared);

        async move {
            let status = open(request, shared).await;
            let mut response = Response::new(Empty::<Bytes>::new());

            *response.status_mut() = status;
            Ok::<_, Infallible>(response)
        }
    });
    let connection = http1::Builder::new()
        .max_buf_size(16 * 1024)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();

    timeout(CONNECT_TIMEOUT, connection)
        .await
        .map_err(|error| ProxyError::Relay(error.into()))??;

    Ok(())
}

async fn open(request: Request<Incoming>, shared: Arc<Shared>) -> StatusCode {
    if request.method() != Method::CONNECT {
        return StatusCode::METHOD_NOT_ALLOWED;
    }

    let Some(destination) = request.uri().authority() else {
        return StatusCode::BAD_REQUEST;
    };

    if destination.as_str().contains('@') || request.uri().scheme().is_some() {
        return StatusCode::FORBIDDEN;
    }

    let host = destination.host().to_ascii_lowercase();
    let voice = shared.surface.is_voice(&host);

    let port = match destination.port_u16() {
        Some(INTERCEPTED_PORT) => INTERCEPTED_PORT,
        Some(port) if voice && port != 0 => port,
        None if voice && destination.as_str() == destination.host() => INTERCEPTED_PORT,

        port => {
            warn!(%host, ?port, "unsupported tunnel destination");
            return StatusCode::FORBIDDEN;
        }
    };
    let upstream = if !voice && shared.surface.intercepts(&host) {
        None
    } else {
        match shared.upstream.tunnel(&host, port).await {
            Ok(stream) => Some(stream),

            Err(error) => {
                debug!(%host, %error, "could not open a passthrough tunnel");
                return StatusCode::BAD_GATEWAY;
            }
        }
    };

    let upgrade = hyper::upgrade::on(request);

    tokio::spawn(async move {
        let Ok(stream) = upgrade.await else {
            return;
        };

        let mut client = TokioIo::new(stream);

        let result = match upstream {
            Some(mut server) => copy_bidirectional(&mut client, &mut server)
                .await
                .map(|_| ())
                .map_err(ProxyError::Relay),
            None => exchange::serve(client, shared, Some(&host)).await,
        };

        if let Err(error) = result {
            debug!(%host, %error, "CONNECT tunnel closed");
        }
    });

    StatusCode::OK
}
