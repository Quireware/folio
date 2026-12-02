//! Blocking Kavita calls. Rustls verifies certificates unless the caller opts out.
//!
//! The Auth Key is sent as a header. It is not written to the error text.

use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use ureq::tls::TlsConfig;
use ureq::{Agent, Body};

use crate::kavita_api::KavitaRequest;
use crate::ServerError;

/// Longest wait to connect, or for the next bytes of a request or reply. It bounds silence, not
/// the whole request, so a long reply that keeps arriving is not cut off.
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY: u64 = 256 * 1024 * 1024;

/// Perform `request`. A 401 or 403 is [`ServerError::Refused`]. Any other non-success
/// HTTP status (including 3xx redirects) is [`ServerError::Feed`]. A name that does not resolve
/// is [`ServerError::Dns`]. Any other socket failure is [`ServerError::Transport`].
///
/// `allow_invalid_certs` skips certificate checks. The default caller passes `false`.
///
/// # Errors
///
/// Returns [`ServerError::Secret`] when the request has no Auth Key,
/// [`ServerError::Refused`] when the status is 401 or 403,
/// [`ServerError::Feed`] when another status is not 2xx or the body is too large,
/// [`ServerError::Dns`] when the name does not resolve,
/// and [`ServerError::Transport`] when the host cannot be reached.
pub fn execute(request: &KavitaRequest, allow_invalid_certs: bool) -> Result<Vec<u8>, ServerError> {
    let agent = if allow_invalid_certs {
        insecure_agent()
    } else {
        strict_agent()
    };
    send(agent, request)
}

fn send(agent: &Agent, request: &KavitaRequest) -> Result<Vec<u8>, ServerError> {
    let key = request.header("x-api-key").ok_or(ServerError::Secret)?;
    let url = request.url().as_str();
    let result = match request.body() {
        Some(body) => agent
            .post(url)
            .header("x-api-key", key)
            .header("Content-Type", "application/json")
            .send(body),
        None => agent.get(url).header("x-api-key", key).call(),
    };
    match result {
        Ok(response) => {
            if !response.status().is_success() {
                return Err(ServerError::Feed);
            }
            read_limited(response.into_body())
        }
        Err(ureq::Error::StatusCode(401 | 403)) => Err(ServerError::Refused),
        Err(ureq::Error::StatusCode(_)) => Err(ServerError::Feed),
        Err(ureq::Error::HostNotFound) => Err(ServerError::Dns),
        Err(_) => Err(ServerError::Transport),
    }
}

fn read_limited(body: Body) -> Result<Vec<u8>, ServerError> {
    let limit = usize::try_from(MAX_BODY).unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    body.into_reader()
        .take(MAX_BODY.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| ServerError::Transport)?;
    if bytes.len() > limit {
        return Err(ServerError::Feed);
    }
    Ok(bytes)
}

fn strict_agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        Agent::config_builder()
            .timeout_connect(Some(TIMEOUT))
            .timeout_per_read(Some(TIMEOUT))
            .timeout_per_write(Some(TIMEOUT))
            .max_redirects(0)
            .build()
            .new_agent()
    })
}

fn insecure_agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let tls = TlsConfig::builder().disable_verification(true).build();
        Agent::config_builder()
            .timeout_connect(Some(TIMEOUT))
            .timeout_per_read(Some(TIMEOUT))
            .timeout_per_write(Some(TIMEOUT))
            .max_redirects(0)
            .tls_config(tls)
            .build()
            .new_agent()
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::execute;
    use crate::{epub_page_request, libraries_request, ServerError};

    #[test]
    fn loopback_epub_page_sends_the_key_header() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = [0u8; 4096];
            let count = stream.read(&mut buffer).expect("read");
            let text = String::from_utf8_lossy(&buffer[..count]);
            assert!(text.to_ascii_lowercase().contains("x-api-key: raw-api-key"));
            assert!(!text.contains("apiKey="));
            let body = "<p>page</p>";
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).expect("head");
            stream.write_all(body.as_bytes()).expect("body");
        });
        let mut base = url::Url::parse("http://127.0.0.1/").expect("url");
        base.set_port(Some(port)).expect("port");
        let request = epub_page_request(base.as_str(), "raw-api-key", 9, 0).expect("request");
        let bytes = execute(&request, false).expect("execute");
        assert_eq!(bytes, b"<p>page</p>");
        handle.join().expect("server");
    }

    #[test]
    fn a_closed_port_is_transport_and_hides_the_key() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        let mut base = url::Url::parse("http://127.0.0.1/").expect("url");
        base.set_port(Some(port)).expect("port");
        let request = libraries_request(base.as_str(), "raw-api-key").expect("request");
        let error = execute(&request, false).expect_err("closed");
        assert!(matches!(error, ServerError::Transport));
        assert!(!error.to_string().contains("raw-api-key"));
    }

    #[test]
    fn a_refused_key_is_not_copied_into_the_error() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = [0u8; 1024];
            let _count = stream.read(&mut buffer);
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("write");
        });
        let mut base = url::Url::parse("http://127.0.0.1/").expect("url");
        base.set_port(Some(port)).expect("port");
        let request = libraries_request(base.as_str(), "raw-api-key").expect("request");
        let error = execute(&request, false).expect_err("refused");
        assert!(matches!(error, ServerError::Refused));
        assert!(!error.to_string().contains("raw-api-key"));
        handle.join().expect("server");
    }

    #[test]
    fn redirect_responses_are_rejected_as_feed_errors() {
        for status_line in [
            "301 Moved Permanently",
            "302 Found",
            "307 Temporary Redirect",
            "308 Permanent Redirect",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let reply = format!(
                "HTTP/1.1 {status_line}\r\nLocation: https://other.example/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK"
            );
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buffer = [0u8; 1024];
                let _count = stream.read(&mut buffer);
                stream.write_all(reply.as_bytes()).expect("write");
            });
            let mut base = url::Url::parse("http://127.0.0.1/").expect("url");
            base.set_port(Some(port)).expect("port");
            let request = libraries_request(base.as_str(), "raw-api-key").expect("request");
            let error = execute(&request, false).expect_err("redirect");
            assert!(
                matches!(error, ServerError::Feed),
                "{status_line}: {error:?}"
            );
            handle.join().expect("server");
        }
    }
}
