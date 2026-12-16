//! Serves chunks to LAN peers. A request must name the version's manifest id,
//! which only the game server hands out.

use std::net::TcpListener;
use std::sync::Arc;

use stdg_depot::Id;
use tiny_http::{Header, Method, Response, ResponseBox};

use super::Shares;
use crate::Error;

/// Binds `port` (any free one if taken or 0) and serves `shares` on `threads` threads.
pub(crate) fn start(port: u16, shares: &Shares, threads: usize) -> Result<u16, Error> {
    let server = listen(port)
        .or_else(|_| listen(0))
        .map_err(Into::into)
        .and_then(|listener| tiny_http::Server::from_listener(listener, None))
        .map_err(|e| Error::Http(format!("peer server: {e}")))?;
    let bound = server.server_addr().to_ip().map_or(0, |a| a.port());
    let server = Arc::new(server);
    for _ in 0..threads.max(1) {
        let server = Arc::clone(&server);
        let shares = shares.clone();
        std::thread::spawn(move || {
            while let Ok(req) = server.recv() {
                let resp = answer(&shares, req.method(), req.url());
                let _ = req.respond(resp);
            }
        });
    }
    Ok(bound)
}

/// Listens on `port`; accepted connections inherit `TCP_NODELAY`. Without it
/// the end of most answers waits for the client's delayed ACK, 40 ms each.
fn listen(port: u16) -> std::io::Result<TcpListener> {
    let listener = TcpListener::bind(("0.0.0.0", port))?;
    socket2::SockRef::from(&listener).set_tcp_nodelay(true)?;
    Ok(listener)
}

fn answer(shares: &Shares, method: &Method, url: &str) -> ResponseBox {
    let not_found = || Response::empty(404).boxed();
    if *method != Method::Get {
        return Response::empty(405).boxed();
    }
    let parts: Vec<&str> = url.split('/').skip(1).collect();
    match parts.as_slice() {
        ["v1", "has", manifest] => match manifest.parse::<Id>().ok().and_then(|m| shares.get(&m)) {
            Some(_) => Response::empty(200).boxed(),
            None => not_found(),
        },
        ["v1", "chunks", manifest, chunk] => {
            let (Ok(manifest), Ok(chunk)) = (manifest.parse::<Id>(), chunk.parse::<Id>()) else {
                return not_found();
            };
            match shares.get(&manifest).and_then(|s| s.read(&chunk)) {
                Some(raw) => {
                    let mut resp = Response::from_data(raw).boxed();
                    if let Ok(h) =
                        Header::from_bytes(&b"Content-Type"[..], &b"application/octet-stream"[..])
                    {
                        resp.add_header(h);
                    }
                    resp
                }
                None => not_found(),
            }
        }
        _ => not_found(),
    }
}

#[cfg(test)]
mod tests {
    use super::listen;

    #[test]
    fn connections_send_without_delay() {
        let listener = listen(0).expect("listen");
        let port = listener.local_addr().expect("addr").port();
        let _client = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let (accepted, _) = listener.accept().expect("accept");
        assert!(accepted.nodelay().expect("option"));
    }
}
