//! A WebSocket client over TLS, enough for a Steam CM: binary frames, ping, close.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::Error;

#[derive(Debug)]
pub(crate) struct WebSocket {
    stream: StreamOwned<ClientConnection, TcpStream>,
}

impl WebSocket {
    /// Connects to `wss://host:port/cmsocket/`.
    pub(crate) fn connect(host: &str, port: u16) -> Result<Self, Error> {
        let tcp = TcpStream::connect((host, port))?;
        tcp.set_read_timeout(Some(Duration::from_secs(60)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(60)))?;
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder_with_provider(Arc::new(crate::tls_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Protocol(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = host
            .to_string()
            .try_into()
            .map_err(|_| Error::Protocol(format!("bad host name {host:?}")))?;
        let conn = ClientConnection::new(Arc::new(config), name)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let mut ws = Self {
            stream: StreamOwned::new(conn, tcp),
        };

        let key = crate::base64(&crate::random::<16>()?);
        write!(
            ws.stream,
            "GET /cmsocket/ HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )?;
        ws.stream.flush()?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8];
            ws.stream.read_exact(&mut byte)?;
            head.push(byte[0]);
            if head.len() > 16 * 1024 {
                return Err(Error::Protocol("WebSocket handshake too long".to_string()));
            }
        }
        let status =
            String::from_utf8_lossy(head.split(|b| *b == b'\r').next().unwrap_or(&[])).into_owned();
        if !status.contains(" 101 ") {
            return Err(Error::Protocol(format!("WebSocket refused: {status}")));
        }
        Ok(ws)
    }

    pub(crate) fn send(&mut self, payload: &[u8]) -> Result<(), Error> {
        self.frame(2, payload)
    }

    fn frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), Error> {
        let mut out = vec![0x80 | opcode];
        let size = payload.len();
        if let Ok(small) = u8::try_from(size)
            && small < 126
        {
            out.push(0x80 | small);
        } else if let Ok(size) = u16::try_from(size) {
            out.push(0xFE);
            out.extend_from_slice(&size.to_be_bytes());
        } else {
            out.push(0xFF);
            out.extend_from_slice(&(size as u64).to_be_bytes());
        }
        let mask = crate::random::<4>()?;
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&out)?;
        self.stream.flush()?;
        Ok(())
    }

    /// The next whole message.
    pub(crate) fn recv(&mut self) -> Result<Vec<u8>, Error> {
        let mut message = Vec::new();
        loop {
            let mut head = [0u8; 2];
            self.stream.read_exact(&mut head)?;
            let size = match head[1] & 0x7F {
                126 => {
                    let mut b = [0u8; 2];
                    self.stream.read_exact(&mut b)?;
                    u64::from(u16::from_be_bytes(b))
                }
                127 => {
                    let mut b = [0u8; 8];
                    self.stream.read_exact(&mut b)?;
                    u64::from_be_bytes(b)
                }
                n => u64::from(n),
            };
            if size > 64 << 20 {
                return Err(Error::Protocol(format!("WebSocket frame of {size} bytes")));
            }
            let mut mask = None;
            if head[1] & 0x80 != 0 {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m)?;
                mask = Some(m);
            }
            let mut data = vec![0u8; usize::try_from(size).unwrap_or(0)];
            self.stream.read_exact(&mut data)?;
            if let Some(m) = mask {
                for (i, b) in data.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            match head[0] & 0x0F {
                8 => return Err(Error::Protocol("Steam closed the connection".to_string())),
                9 => self.frame(10, &data)?,
                0..=2 => {
                    message.extend_from_slice(&data);
                    if head[0] & 0x80 != 0 {
                        return Ok(message);
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn close(&mut self) {
        let _ = self.frame(8, &[]);
        self.stream.conn.send_close_notify();
        let _ = self.stream.flush();
    }
}
