//! The one way this crate makes an HTTP client.
//!
//! rustls's default provider, aws-lc, compiles its C with warnings off, which fails the checks
//! `BinSkim` requires of the Windows program. ring's C is compiled with them, so ring is
//! installed as the process's provider before any client is made.

use std::sync::Once;
use std::time::Duration;

/// A host that answers everyone else now and then refuses, drops or ignores a connection, and
/// the download would otherwise be lost to it.
const AGAIN_AFTER: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

pub(crate) fn builder() -> reqwest::ClientBuilder {
    static RING: Once = Once::new();
    RING.call_once(|| {
        // Refused only where a provider is already installed, which is then the one in use.
        // rustls names no replacement that avoids aws-lc's C build.
        #[expect(deprecated, reason = "ring has no post-quantum key exchange")]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
    reqwest::Client::builder()
}

/// Any answer, whatever its status, is returned as it came. Only for a request that is safe to
/// repeat, as every GET is.
pub(crate) async fn send(
    request: impl Fn() -> reqwest::RequestBuilder,
) -> reqwest::Result<reqwest::Response> {
    let mut pauses = AGAIN_AFTER.iter();
    loop {
        match request().send().await {
            // The request kind covers every failure before an answer's head, TLS included. A
            // request that could not be made, or a refused redirect, is another kind and final.
            Err(failed) if failed.is_request() => match pauses.next() {
                Some(pause) => tokio::time::sleep(*pause).await,
                None => return Err(failed),
            },
            sent => return sent,
        }
    }
}

/// reqwest's own message stops at "error sending request for url (...)", leaving out the cause
/// a person can act on, so each cause under it is appended.
pub(crate) fn explained(failed: &reqwest::Error) -> String {
    let mut text = failed.to_string();
    let mut cause = std::error::Error::source(failed);
    while let Some(under) = cause {
        let said = under.to_string();
        if !text.contains(&said) {
            text.push_str(": ");
            text.push_str(&said);
        }
        cause = under.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use crate::stand_in;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_client_can_be_built_with_ring_as_the_provider() {
        super::builder().build().unwrap();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    fn hanging_up(hang_ups: usize, answer: stand_in::Answer) -> stand_in::Server {
        let asked = Arc::new(AtomicUsize::new(0));
        stand_in::Server::new(move |_| {
            if asked.fetch_add(1, Ordering::SeqCst) < hang_ups {
                stand_in::Answer::hang_up()
            } else {
                answer.clone()
            }
        })
    }

    #[tokio::test]
    async fn a_request_nobody_answered_is_sent_again_until_it_is_answered() {
        let server = hanging_up(2, stand_in::Answer::body("here"));
        let http = super::builder().build().unwrap();
        let url = format!("{}/file", server.origin());
        let response = super::send(|| http.get(&url)).await.unwrap();
        assert_eq!(response.text().await.unwrap(), "here");
        assert_eq!(server.asked().len(), 3);
    }

    #[tokio::test]
    async fn a_request_nobody_answers_is_given_up_after_its_last_pause() {
        let server = hanging_up(usize::MAX, stand_in::Answer::status(200));
        let http = super::builder().build().unwrap();
        let url = format!("{}/file", server.origin());
        let failed = super::send(|| http.get(&url)).await.unwrap_err();
        assert!(failed.is_request(), "{failed}");
        assert_eq!(server.asked().len(), super::AGAIN_AFTER.len() + 1);
    }

    #[tokio::test]
    async fn a_redirect_refused_is_not_sent_again() {
        let server =
            stand_in::Server::new(|_| stand_in::Answer::status(302).header("Location", "/file"));
        let http = super::builder()
            .redirect(reqwest::redirect::Policy::limited(2))
            .build()
            .unwrap();
        let url = format!("{}/file", server.origin());
        let failed = super::send(|| http.get(&url)).await.unwrap_err();
        assert!(failed.is_redirect(), "{failed}");
        assert_eq!(
            server.asked().len(),
            3,
            "the request and the two redirects followed"
        );
    }

    #[tokio::test]
    async fn an_answer_is_returned_as_it_came_whatever_its_status() {
        let server = stand_in::Server::new(|_| stand_in::Answer::status(503));
        let http = super::builder().build().unwrap();
        let url = format!("{}/file", server.origin());
        let response = super::send(|| http.get(&url)).await.unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(server.asked().len(), 1);
    }

    #[tokio::test]
    async fn a_failure_is_explained_down_to_its_cause() {
        // Nothing can listen on port 0. A port handed out and taken back goes to the next test.
        let http = super::builder().build().unwrap();
        let failed = http
            .get("http://127.0.0.1:0/file")
            .send()
            .await
            .unwrap_err();
        assert!(
            failed.is_request(),
            "a refused connection is sent again: {failed}"
        );
        let explained = super::explained(&failed);
        assert!(explained.starts_with(&failed.to_string()), "{explained}");
        let cause = std::error::Error::source(&failed).unwrap().to_string();
        assert!(explained.contains(&cause), "{explained}");
        assert!(explained.len() > failed.to_string().len(), "{explained}");
    }
}
