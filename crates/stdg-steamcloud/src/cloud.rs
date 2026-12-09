//! The Steam Cloud service calls the Steam client makes.

use std::io::Read as _;

use sha1::{Digest as _, Sha1};

use crate::cm::Cm;
use crate::proto::{Message, Writer};
use crate::{Error, Login};

/// One file in a game's cloud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    /// Steam's name, e.g. `%WinAppDataLocalLow%Studio/Game/save.dat`.
    pub name: String,
    /// SHA-1 of the content.
    pub sha: [u8; 20],
    /// Last change, in Unix seconds.
    pub time: u64,
    /// Size in bytes.
    pub size: u64,
}

/// A game's cloud files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Bumped by Steam on every change.
    pub change: u64,
    /// The files.
    pub files: Vec<RemoteFile>,
}

/// A file to upload.
#[derive(Debug, Clone)]
pub struct Upload {
    /// Steam's name for it.
    pub name: String,
    /// The content.
    pub data: Vec<u8>,
    /// Its time, in Unix seconds.
    pub time: u64,
}

/// A logged-on session for cloud calls.
#[derive(Debug)]
pub struct Session {
    cm: Cm,
}

/// SHA-1 of `data`.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    Sha1::digest(data).into()
}

impl Session {
    /// Logs on to Steam.
    pub fn open(login: &Login) -> Result<Self, Error> {
        Ok(Self {
            cm: Cm::logon(login)?,
        })
    }

    /// The cloud files of `app`.
    pub fn list(&mut self, app: u32) -> Result<Listing, Error> {
        let resp = self.cm.call(
            "Cloud.GetAppFileChangelist#1",
            &Writer::new().varint(1, app.into()).finish(),
        )?;
        let prefixes: Vec<String> = resp
            .all_bytes(4)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        let mut files = Vec::new();
        for f in resp.messages(2)? {
            // persist_state: 0 kept, 1 forgotten, 2 deleted.
            if f.int(5).unwrap_or(0) != 0 {
                continue;
            }
            let prefix = f
                .int(7)
                .and_then(|i| prefixes.get(usize::try_from(i).ok()?))
                .map_or("", String::as_str);
            let sha: [u8; 20] = f
                .bytes(2)
                .and_then(|b| b.try_into().ok())
                .ok_or_else(|| Error::Protocol("cloud file without SHA-1".to_string()))?;
            files.push(RemoteFile {
                name: format!("{prefix}{}", f.string(1)),
                sha,
                time: f.int(3).unwrap_or(0),
                size: f.int(4).unwrap_or(0),
            });
        }
        Ok(Listing {
            change: resp.int(1).unwrap_or(0),
            files,
        })
    }

    /// The content of `name`, checked against `sha`.
    pub fn download(&mut self, app: u32, name: &str, sha: &[u8; 20]) -> Result<Vec<u8>, Error> {
        let resp = self.cm.call(
            "Cloud.ClientFileDownload#1",
            &Writer::new().varint(1, app.into()).string(2, name).finish(),
        )?;
        if resp.int(11).unwrap_or(0) != 0 {
            return Err(Error::Protocol(format!("{name}: encrypted, not supported")));
        }
        let scheme = if resp.int(9).unwrap_or(0) != 0 {
            "https"
        } else {
            "http"
        };
        let url = format!("{scheme}://{}{}", resp.string(7), resp.string(8));
        let mut data = crate::http::download(&url, &headers(&resp, 10)?)?;
        if &sha1(&data) != sha && data.starts_with(b"PK\x03\x04") {
            data = unzip(&data)?;
        }
        if &sha1(&data) != sha {
            return Err(Error::Protocol(format!(
                "{name}: downloaded content does not match"
            )));
        }
        Ok(data)
    }

    /// Uploads `uploads` and deletes `deletes` in one batch.
    pub fn change(
        &mut self,
        app: u32,
        uploads: &[Upload],
        deletes: &[String],
    ) -> Result<(), Error> {
        let mut begin = Writer::new().varint(1, app.into()).string(2, "stdgames");
        for u in uploads {
            begin = begin.string(3, &u.name);
        }
        for d in deletes {
            begin = begin.string(4, d);
        }
        let batch = self
            .cm
            .call("Cloud.BeginAppUploadBatch#1", &begin.finish())?
            .int(1)
            .unwrap_or(0);
        let result = self.run_batch(app, batch, uploads, deletes);
        let done = self.cm.call(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            &Writer::new()
                .varint(1, app.into())
                .varint(2, batch)
                .varint(3, if result.is_ok() { 1 } else { 2 })
                .finish(),
        );
        result.and(done.map(drop))
    }

    fn run_batch(
        &mut self,
        app: u32,
        batch: u64,
        uploads: &[Upload],
        deletes: &[String],
    ) -> Result<(), Error> {
        for u in uploads {
            self.upload(app, batch, u)?;
        }
        for name in deletes {
            self.cm.call(
                "Cloud.ClientDeleteFile#1",
                &Writer::new()
                    .varint(1, app.into())
                    .string(2, name)
                    .varint(3, 1) // is_explicit_delete
                    .varint(4, batch)
                    .finish(),
            )?;
        }
        Ok(())
    }

    fn upload(&mut self, app: u32, batch: u64, u: &Upload) -> Result<(), Error> {
        let sha = sha1(&u.data);
        let size = u.data.len() as u64;
        let resp = self.cm.call(
            "Cloud.ClientBeginFileUpload#1",
            &Writer::new()
                .varint(1, app.into())
                .varint(2, size)
                .varint(3, size)
                .bytes(4, &sha)
                .varint(5, u.time)
                .string(6, &u.name)
                .varint(7, 0xFFFF_FFFF) // platforms_to_sync: all
                .varint(13, batch)
                .finish(),
        )?;
        if resp.int(1).unwrap_or(0) != 0 {
            return Err(Error::Protocol(format!(
                "{}: Steam wants it encrypted",
                u.name
            )));
        }
        let mut sent = Ok(());
        for block in resp.messages(2)? {
            if block.bytes(8).is_some_and(|b| !b.is_empty()) {
                sent = Err(Error::Protocol(format!(
                    "{}: unsupported upload block",
                    u.name
                )));
                break;
            }
            let start = usize::try_from(block.int(6).unwrap_or(0)).unwrap_or(usize::MAX);
            let len = usize::try_from(block.int(7).unwrap_or(size)).unwrap_or(0);
            let Some(chunk) = u
                .data
                .get(start..start.saturating_add(len).min(u.data.len()))
            else {
                sent = Err(Error::Protocol(format!("{}: bad upload block", u.name)));
                break;
            };
            let scheme = if block.int(3).unwrap_or(0) != 0 {
                "https"
            } else {
                "http"
            };
            let url = format!("{scheme}://{}{}", block.string(1), block.string(2));
            let method = if block.int(4) == Some(3) {
                "POST"
            } else {
                "PUT"
            };
            sent = crate::http::upload(&url, method, &headers(&block, 5)?, chunk);
            if sent.is_err() {
                break;
            }
        }
        let commit = self.cm.call(
            "Cloud.ClientCommitFileUpload#1",
            &Writer::new()
                .varint(1, u64::from(sent.is_ok()))
                .varint(2, app.into())
                .bytes(3, &sha)
                .string(4, &u.name)
                .finish(),
        )?;
        sent?;
        if commit.int(1).unwrap_or(0) == 0 {
            return Err(Error::Protocol(format!(
                "{}: Steam did not keep it",
                u.name
            )));
        }
        Ok(())
    }
}

fn headers(msg: &Message, num: u32) -> Result<Vec<(String, String)>, Error> {
    Ok(msg
        .messages(num)?
        .iter()
        .map(|h| (h.string(1), h.string(2)))
        .collect())
}

/// The first file of a zip archive: how Steam stores some files.
fn unzip(data: &[u8]) -> Result<Vec<u8>, Error> {
    let bad = || Error::Protocol("bad zip from Steam Cloud".to_string());
    let u16_at = |i: usize| -> Result<usize, Error> {
        Ok(usize::from(u16::from_le_bytes(
            data.get(i..i + 2)
                .ok_or_else(bad)?
                .try_into()
                .map_err(|_| bad())?,
        )))
    };
    let method = u16_at(8)?;
    let start = 30 + u16_at(26)? + u16_at(28)?;
    let body = data.get(start..).ok_or_else(bad)?;
    match method {
        0 => {
            let size = u32::from_le_bytes(
                data.get(22..26)
                    .ok_or_else(bad)?
                    .try_into()
                    .map_err(|_| bad())?,
            );
            Ok(body.get(..size as usize).ok_or_else(bad)?.to_vec())
        }
        8 => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(body).read_to_end(&mut out)?;
            Ok(out)
        }
        _ => Err(Error::Protocol(format!(
            "zip method {method} not supported"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn zipped_files_are_unpacked() {
        let mut deflated =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        deflated.write_all(b"hello save").expect("deflate");
        let deflated = deflated.finish().expect("finish");
        let mut zip = b"PK\x03\x04".to_vec();
        zip.extend_from_slice(&[20, 0, 8, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&[0; 8]); // sizes, in a data descriptor
        zip.extend_from_slice(&[1, 0, 0, 0]); // name length 1, no extra
        zip.push(b'f');
        zip.extend_from_slice(&deflated);
        assert_eq!(unzip(&zip).expect("unzip"), b"hello save");
    }
}
