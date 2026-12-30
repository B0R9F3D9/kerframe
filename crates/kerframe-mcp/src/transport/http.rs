use super::{McpServerHandle, McpServerStatus, Server, listen};
use http_body_util::{BodyExt, Empty, Full, LengthLimitError, Limited};
use hyper::body::Body;
use hyper::{HeaderMap, Response, StatusCode, header, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::time::Duration;
use std::{fmt::Write, io, net::Ipv4Addr, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_service::Service;
use zeroize::Zeroizing;

const MAX_BODY: usize = 8 * 1024 * 1024;

fn reject(
    status: StatusCode,
) -> Response<http_body_util::combinators::BoxBody<hyper::body::Bytes, std::convert::Infallible>> {
    let mut response = Response::new(Empty::new().boxed());
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );

    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }

    response
}

async fn bounded(
    req: hyper::Request<hyper::body::Incoming>,
) -> Result<hyper::Request<Full<hyper::body::Bytes>>, StatusCode> {
    if req.body().size_hint().lower() > MAX_BODY as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }

    let (parts, body) = req.into_parts();
    let data = Limited::new(body, MAX_BODY)
        .collect()
        .await
        .map_err(|error| {
            if error.is::<LengthLimitError>() {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
        })?;

    Ok(hyper::Request::from_parts(
        parts,
        Full::new(data.to_bytes()),
    ))
}

fn token() -> io::Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).map_err(io::Error::other)?;
    let mut text = Zeroizing::new(String::with_capacity(64));

    for byte in bytes.iter() {
        write!(text, "{byte:02x}").map_err(io::Error::other)?;
    }

    Ok(text)
}

fn authorize(headers: &HeaderMap, port: u16, secret: &str) -> Result<(), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }

    let mut hosts = headers.get_all(header::HOST).iter();
    let host = hosts
        .next()
        .and_then(|h| h.to_str().ok())
        .ok_or(StatusCode::FORBIDDEN)?;

    if hosts.next().is_some()
        || !["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .any(|name| host.eq_ignore_ascii_case(&format!("{name}:{port}")))
    {
        return Err(StatusCode::FORBIDDEN);
    }

    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let value = auth
        .next()
        .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;

    if auth.next().is_some() || !bool::from(value.ct_eq(secret.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(())
}

pub(super) fn connection_builder() -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5));

    builder
}

pub(super) async fn bind(
    port: u16,
    server: Server,
) -> io::Result<(McpServerHandle, McpServerStatus)> {
    let listener = Arc::new(match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?
        }
        result => result?,
    });

    let address = listener.local_addr()?;
    let secret = Arc::new(token()?);
    let status = McpServerStatus {
        endpoint: address.to_string(),
        bearer_token: Some(Arc::clone(&secret)),
    };
    let cancel = CancellationToken::new();

    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_json_response(true)
            .with_max_request_body_bytes(MAX_BODY)
            .with_cancellation_token(cancel.child_token()),
    );

    Ok(listen(
        status,
        cancel,
        move || {
            let listener = Arc::clone(&listener);
            async move { listener.accept().await.map(|p| p.0) }
        },
        move |stream, _| {
            let secret = Arc::clone(&secret);
            let service = service.clone();

            async move {
                let handler = service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                    let mut service = service.clone();
                    let auth = authorize(req.headers(), address.port(), &secret);
                    req.headers_mut().remove(header::AUTHORIZATION);

                    async move {
                        if let Err(status) = auth {
                            return Ok(reject(status));
                        }

                        let req = match bounded(req).await {
                            Ok(request) => request,
                            Err(status) => return Ok(reject(status)),
                        };
                        service.call(req).await
                    }
                });

                let _ = connection_builder()
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            }
        },
    ))
}
