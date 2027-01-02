use std::{
    convert::Infallible,
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, combinators::BoxBody};
use hyper::{Request, Response, StatusCode, body::Incoming, header, service::service_fn};
use hyper_util::rt::TokioIo;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tauri::{AppHandle, Manager as _};
use tokio_util::sync::CancellationToken;

use super::{mcp::Server, settings::Settings, text};

fn token_file(local: &Path) -> PathBuf {
    local.join("mcp-http-token")
}

fn local_data(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_local_data_dir().map_err(text)
}

fn draw_token() -> io::Result<String> {
    let mut drawn = [0_u8; 32];
    getrandom::fill(&mut drawn).map_err(io::Error::other)?;
    Ok(super::mcp::hex(&drawn))
}

fn write_token(local: &Path, token: &str) -> io::Result<()> {
    std::fs::create_dir_all(local)?;
    let file = token_file(local);
    let fresh = file.with_extension("new");
    std::fs::write(&fresh, token)?;
    #[cfg(unix)]
    std::fs::set_permissions(
        &fresh,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600),
    )?;
    std::fs::rename(fresh, file)
}

fn token(local: &Path) -> io::Result<String> {
    if let Ok(kept) = std::fs::read_to_string(token_file(local)) {
        let kept = kept.trim();
        if kept.len() == 64 {
            return Ok(kept.to_owned());
        }
    }
    let token = draw_token()?;
    write_token(local, &token)?;
    Ok(token)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Answering {
    Off,
    On { port: u16, token: String },
    Failed { port: u16, why: String },
}

type Bearer = Arc<Mutex<String>>;

#[derive(Debug, Default)]
pub(super) struct Http {
    state: Mutex<Option<(Answering, CancellationToken)>>,
    bearer: Bearer,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Reach {
    pub address: Option<String>,
    pub token: Option<String>,
    pub problem: Option<String>,
}

pub(super) fn reach(app: &AppHandle) -> Reach {
    let state = app.state::<Http>();
    let state = state
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match state.as_ref().map(|(answering, _)| answering) {
        Some(Answering::On { port, token }) => Reach {
            address: Some(address(*port)),
            token: Some(token.clone()),
            problem: None,
        },
        Some(Answering::Failed { port, why }) => Reach {
            address: None,
            token: None,
            problem: Some(format!("Nothing answers on port {port}: {why}")),
        },
        Some(Answering::Off) | None => Reach {
            address: None,
            token: None,
            problem: None,
        },
    }
}

fn address(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

pub(super) fn follow(app: &AppHandle) {
    let settings = Settings::load(app);
    let wanted = settings.answer_over_http.then_some(settings.http_port);
    let token = match (wanted, local_data(app)) {
        (Some(_), Ok(local)) => token(&local).map_err(text),
        (Some(_), Err(why)) => Err(why),
        (None, _) => Ok(String::new()),
    };
    let http = app.state::<Http>();
    let mut state = http
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = match (wanted, &token) {
        (None, _) => Answering::Off,
        (Some(port), Ok(token)) => Answering::On {
            port,
            token: token.clone(),
        },
        (Some(port), Err(why)) => Answering::Failed {
            port,
            why: why.clone(),
        },
    };
    turn_to(&mut state, &http.bearer, now, |listener, port, stop| {
        let bearer = Arc::clone(&http.bearer);
        tauri::async_runtime::spawn(serve(app.clone(), listener, port, bearer, stop));
    });
}

fn turn_to(
    state: &mut Option<(Answering, CancellationToken)>,
    bearer: &Bearer,
    now: Answering,
    serve: impl FnOnce(std::net::TcpListener, u16, CancellationToken),
) {
    if state.as_ref().is_some_and(|(was, _)| *was == now) {
        return;
    }
    if let Answering::On { token, .. } = &now {
        token.clone_into(
            &mut bearer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
    // The server on this port keeps its listener: a second bind would find the port still taken.
    if let (Some((was, _)), Answering::On { port, .. }) = (state.as_mut(), &now)
        && matches!(was, Answering::On { port: kept, .. } if kept == port)
    {
        *was = now;
        return;
    }
    if let Some((_, stop)) = state.take() {
        stop.cancel();
    }
    let stop = CancellationToken::new();
    if let Answering::On { port, .. } = &now {
        let listening =
            std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).and_then(|listener| {
                listener.set_nonblocking(true)?;
                Ok(listener)
            });
        match listening {
            Ok(listener) => {
                serve(listener, *port, stop.clone());
            }
            Err(error) => {
                let why = if error.kind() == io::ErrorKind::AddrInUse {
                    "another program has it; choose another port".to_owned()
                } else {
                    error.to_string()
                };
                *state = Some((Answering::Failed { port: *port, why }, stop));
                return;
            }
        }
    }
    *state = Some((now, stop));
}

pub(super) fn new_token(app: &AppHandle) -> Result<(), String> {
    let local = local_data(app)?;
    write_token(&local, &draw_token().map_err(text)?).map_err(text)?;
    follow(app);
    Ok(())
}

fn carries(headers: &header::HeaderMap, token: &str) -> bool {
    let Some(given) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return false;
    };
    same(given.as_bytes(), token.as_bytes())
}

fn same(given: &[u8], token: &[u8]) -> bool {
    given.len() == token.len()
        && given
            .iter()
            .zip(token)
            .fold(0_u8, |differs, (a, b)| differs | (a ^ b))
            == 0
}

fn admits(headers: &header::HeaderMap, bearer: &Bearer) -> bool {
    carries(
        headers,
        &bearer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn refused() -> Response<BoxBody<Bytes, Infallible>> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(
            b"SteamGauge answers only a request that carries its token, which its AI assistants page shows",
        ))
        .boxed(),
    );
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Bearer"),
    );
    response
}

async fn serve(
    app: AppHandle,
    listener: std::net::TcpListener,
    port: u16,
    bearer: Bearer,
    stop: CancellationToken,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts([format!("127.0.0.1:{port}"), format!("localhost:{port}")])
        .enforce_origin_validation()
        .with_cancellation_token(stop.child_token());
    let service = Arc::new(StreamableHttpService::new(
        move || Ok(Server::new(app.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    ));
    loop {
        let stream = tokio::select! {
            () = stop.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(_) => continue,
            },
        };
        let service = Arc::clone(&service);
        let bearer = Arc::clone(&bearer);
        let stop = stop.clone();
        tauri::async_runtime::spawn(async move {
            let answer = service_fn(move |request: Request<Incoming>| {
                let service = Arc::clone(&service);
                let bearer = Arc::clone(&bearer);
                async move {
                    Ok::<_, Infallible>(if admits(request.headers(), &bearer) {
                        service.handle(request).await
                    } else {
                        refused()
                    })
                }
            });
            let connection = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), answer);
            tokio::select! {
                () = stop.cancelled() => {}
                _ = connection => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whole_token_is_the_token() {
        assert!(same(b"abcd", b"abcd"));
        assert!(!same(b"abce", b"abcd"));
        assert!(!same(b"abc", b"abcd"));
        assert!(!same(b"", b"abcd"));
    }

    #[test]
    fn two_wrong_bytes_never_make_up_for_each_other() {
        assert!(!same(b"xy", b"yx"));
    }

    fn bearing(value: &str) -> header::HeaderMap {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_str(value).unwrap(),
        );
        headers
    }

    #[test]
    fn a_request_carries_the_token_when_it_bears_it() {
        assert!(carries(&bearing("Bearer abcd"), "abcd"));
    }

    #[test]
    fn a_request_with_another_token_or_none_does_not_carry_it() {
        assert!(!carries(&bearing("Bearer abce"), "abcd"));
        assert!(!carries(&bearing("abcd"), "abcd"));
        assert!(!carries(&header::HeaderMap::new(), "abcd"));
    }

    #[tokio::test]
    async fn a_request_without_the_token_is_answered_unauthorised_with_the_reason() {
        let answer = refused();
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(answer.headers()[header::WWW_AUTHENTICATE], "Bearer");
        let body = answer.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("carries its token"));
    }

    #[test]
    fn a_token_is_drawn_once_and_kept() {
        let folder = std::env::temp_dir().join(format!("steamgauge-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let first = token(&folder).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(token(&folder).unwrap(), first);
        write_token(&folder, &draw_token().unwrap()).unwrap();
        assert_ne!(token(&folder).unwrap(), first);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_new_token_on_the_same_port_is_taken_up_by_the_server_already_there() {
        let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let on = |token: &str| Answering::On {
            port,
            token: token.to_owned(),
        };
        let mut state = None;
        let bearer = Bearer::default();
        let mut serving = Vec::new();
        for token in ["old", "new"] {
            turn_to(&mut state, &bearer, on(token), |listener, _, stop| {
                serving.push((listener, stop));
            });
        }
        assert!(admits(&bearing("Bearer new"), &bearer));
        assert!(!admits(&bearing("Bearer old"), &bearer));
        assert_eq!(state.unwrap().0, on("new"));
        assert_eq!(serving.len(), 1);
        assert!(!serving[0].1.is_cancelled());
        let mut second = None;
        turn_to(&mut second, &bearer, on("new"), |_, _, _| {});
        let why = "another program has it; choose another port".to_owned();
        assert_eq!(second.unwrap().0, Answering::Failed { port, why });
    }

    #[test]
    fn the_address_names_the_loopback_and_the_port() {
        assert_eq!(address(47_800), "http://127.0.0.1:47800/mcp");
    }
}
