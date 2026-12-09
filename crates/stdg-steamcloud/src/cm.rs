//! A logged-on session with a Steam connection manager (CM), as the Steam client keeps.

use std::collections::VecDeque;
use std::io::Read as _;
use std::time::{Duration, Instant};

use crate::proto::{Message, Writer};
use crate::ws::WebSocket;
use crate::{Error, Login, eresult_name};

const PROTO: u32 = 0x8000_0000;
const EMSG_MULTI: u32 = 1;
const EMSG_SERVICE_RESPONSE: u32 = 147;
const EMSG_SERVICE_CALL: u32 = 151;
const EMSG_HEARTBEAT: u32 = 703;
const EMSG_LOGOFF: u32 = 706;
const EMSG_LOGON_RESPONSE: u32 = 751;
const EMSG_LOGGED_OFF: u32 = 757;
const EMSG_LOGON: u32 = 5514;
const PROTOCOL_VERSION: u64 = 65_580;
/// An individual account's `SteamID` before logon: universe 1, type 1, instance 1.
const ANON_STEAMID: u64 = 76_561_197_960_265_728;

#[derive(Debug)]
struct Packet {
    emsg: u32,
    header: Message,
    body: Vec<u8>,
}

/// A CM connection, logged on as one account.
#[derive(Debug)]
pub(crate) struct Cm {
    ws: WebSocket,
    steamid: u64,
    session: u64,
    job: u64,
    queue: VecDeque<Packet>,
    heartbeat: Duration,
    last_sent: Instant,
}

impl Cm {
    /// Connects to a CM from Steam's directory and logs on with `login`.
    pub(crate) fn logon(login: &Login) -> Result<Self, Error> {
        let list: serde_json::Value = crate::http::get_json(
            "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0",
        )?;
        let endpoints: Vec<&str> = list["response"]["serverlist"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["type"] == "websockets")
            .filter_map(|s| s["endpoint"].as_str())
            .collect();
        let mut failure = Error::Protocol("Steam listed no CM servers".to_string());
        for endpoint in endpoints.iter().take(3) {
            match Self::connect(endpoint) {
                Ok(mut cm) => {
                    cm.logon_as(login)?;
                    return Ok(cm);
                }
                Err(e) => {
                    tracing::debug!("CM {endpoint}: {e}");
                    failure = e;
                }
            }
        }
        Err(failure)
    }

    fn connect(endpoint: &str) -> Result<Self, Error> {
        let (host, port) = endpoint
            .rsplit_once(':')
            .and_then(|(h, p)| Some((h, p.parse().ok()?)))
            .ok_or_else(|| Error::Protocol(format!("bad CM endpoint {endpoint:?}")))?;
        Ok(Self {
            ws: WebSocket::connect(host, port)?,
            steamid: ANON_STEAMID,
            session: 0,
            job: 0,
            queue: VecDeque::new(),
            heartbeat: Duration::from_secs(9),
            last_sent: Instant::now(),
        })
    }

    fn logon_as(&mut self, login: &Login) -> Result<(), Error> {
        let body = Writer::new()
            .varint(1, PROTOCOL_VERSION)
            .varint(7, 16) // client_os_type
            .varint(8, 1) // should_remember_password
            .string(50, &login.account)
            .string(96, "stdgames") // machine_name
            .string(108, &login.refresh_token) // access_token
            .finish();
        self.send(EMSG_LOGON, &body, None, None)?;
        loop {
            let packet = self.next()?;
            if packet.emsg != EMSG_LOGON_RESPONSE {
                continue;
            }
            let resp = Message::parse(&packet.body)?;
            let result = resp.int(1).unwrap_or(2);
            if result != 1 {
                return Err(Error::Logon(eresult_name(result)));
            }
            self.steamid = packet.header.int(1).unwrap_or(self.steamid);
            self.session = packet.header.int(2).unwrap_or(0);
            if let Some(secs) = resp.int(3).filter(|s| *s > 0) {
                self.heartbeat = Duration::from_secs(secs);
            }
            return Ok(());
        }
    }

    fn send(
        &mut self,
        emsg: u32,
        body: &[u8],
        job: Option<u64>,
        method: Option<&str>,
    ) -> Result<(), Error> {
        let mut header = Writer::new()
            .fixed64(1, self.steamid)
            .varint(2, self.session);
        if let Some(job) = job {
            header = header.fixed64(10, job);
        }
        if let Some(method) = method {
            header = header.string(12, method);
        }
        let header = header.finish();
        let mut out = Vec::with_capacity(8 + header.len() + body.len());
        out.extend_from_slice(&(emsg | PROTO).to_le_bytes());
        out.extend_from_slice(&u32::try_from(header.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(body);
        self.ws.send(&out)?;
        self.last_sent = Instant::now();
        Ok(())
    }

    /// Calls a service method, e.g. `Cloud.GetAppFileChangelist#1`.
    pub(crate) fn call(&mut self, method: &str, body: &[u8]) -> Result<Message, Error> {
        if self.last_sent.elapsed() >= self.heartbeat {
            self.send(EMSG_HEARTBEAT, &[], None, None)?;
        }
        self.job += 1;
        let job = self.job;
        self.send(EMSG_SERVICE_CALL, body, Some(job), Some(method))?;
        loop {
            let packet = self.next()?;
            if packet.emsg == EMSG_LOGGED_OFF {
                let result = Message::parse(&packet.body)?.int(1).unwrap_or(2);
                return Err(Error::Logon(format!(
                    "logged off by Steam ({})",
                    eresult_name(result)
                )));
            }
            if packet.emsg == EMSG_SERVICE_RESPONSE && packet.header.int(11) == Some(job) {
                let result = packet.header.int(13).unwrap_or(2);
                if result != 1 {
                    return Err(Error::Call {
                        method: method.to_string(),
                        result: eresult_name(result),
                    });
                }
                return Message::parse(&packet.body);
            }
        }
    }

    fn next(&mut self) -> Result<Packet, Error> {
        loop {
            if let Some(packet) = self.queue.pop_front() {
                return Ok(packet);
            }
            let raw = self.ws.recv()?;
            self.unpack(&raw)?;
        }
    }

    fn unpack(&mut self, raw: &[u8]) -> Result<(), Error> {
        let bad = || Error::Protocol("truncated CM message".to_string());
        let word = |i: usize| -> Result<u32, Error> {
            Ok(u32::from_le_bytes(
                raw.get(i..i + 4)
                    .ok_or_else(bad)?
                    .try_into()
                    .map_err(|_| bad())?,
            ))
        };
        let emsg = word(0)?;
        if emsg & PROTO == 0 {
            return Ok(());
        }
        let emsg = emsg & !PROTO;
        let hlen = word(4)? as usize;
        let header = Message::parse(raw.get(8..8 + hlen).ok_or_else(bad)?)?;
        let body = &raw[8 + hlen..];
        if emsg != EMSG_MULTI {
            self.queue.push_back(Packet {
                emsg,
                header,
                body: body.to_vec(),
            });
            return Ok(());
        }
        let multi = Message::parse(body)?;
        let mut data = multi.bytes(2).unwrap_or_default().to_vec();
        if multi.int(1).unwrap_or(0) > 0 {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(data.as_slice()).read_to_end(&mut out)?;
            data = out;
        }
        let mut i = 0;
        while i + 4 <= data.len() {
            let size = u32::from_le_bytes(data[i..i + 4].try_into().map_err(|_| bad())?) as usize;
            let inner = data.get(i + 4..i + 4 + size).ok_or_else(bad)?.to_vec();
            self.unpack(&inner)?;
            i += 4 + size;
        }
        Ok(())
    }
}

impl Drop for Cm {
    fn drop(&mut self) {
        let _ = self.send(EMSG_LOGOFF, &[], None, None);
        self.ws.close();
    }
}
