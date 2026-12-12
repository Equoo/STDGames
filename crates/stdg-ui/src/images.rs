//! Downloading game art into the image cache, as `stdg-gui/src/images.rs`
//! does (same URL → file naming, see `state::cache_file_name`).

use std::{path::Path, sync::OnceLock, time::Duration};

use anyhow::Context as _;
use stdg_launcher::server;
use ureq::Agent;

const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

pub fn download(url: &str, path: &Path) -> anyhow::Result<()> {
    let mut response = agent()?.get(url).call().context("request")?;
    let status = response.status().as_u16();
    anyhow::ensure!(status == 200, "HTTP {status}");
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_IMAGE_BYTES)
        .read_to_vec()
        .context("body")?;
    let dir = path.parent().context("cache path has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // Written aside then renamed: a half-written file is never read as an image.
    let partial = path.with_extension("part");
    std::fs::write(&partial, bytes).with_context(|| format!("writing {}", partial.display()))?;
    std::fs::rename(&partial, path).with_context(|| format!("renaming to {}", path.display()))
}

/// The server's TLS setup (`$STDG_SERVER_CA` too), with a longer timeout.
pub fn agent() -> anyhow::Result<&'static Agent> {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    if let Some(agent) = AGENT.get() {
        return Ok(agent);
    }
    let agent = server::http_agent(Duration::from_secs(60))?;
    Ok(AGENT.get_or_init(|| agent))
}
