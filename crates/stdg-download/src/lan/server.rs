//! Serves chunks to LAN peers. A request must name the version's manifest id,
//! which only the game server hands out.

use std::sync::Arc;

use stdg_depot::Id;
use tiny_http::{Header, Method, Response, ResponseBox};

use super::Shares;
use crate::Error;

/// Binds `port` (any free one if taken or 0) and serves `shares` on `threads` threads.
pub(crate) fn start(port: u16, shares: &Shares, threads: usize) -> Result<u16, Error> {
    let server = tiny_http::Server::http(("0.0.0.0", port))
        .or_else(|_| tiny_http::Server::http(("0.0.0.0", 0)))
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
