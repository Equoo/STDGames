//! `stdgames server`: which `STDGames` server is used, and where its address
//! came from.

use stdg_launcher::server::{self, Lang, MetadataCache};

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(ping: bool) -> anyhow::Result<()> {
    let Some(address) = server::address()? else {
        println!("server: none: local only");
        return Ok(());
    };
    println!("server: {} (from {})", address.url, address.source);
    println!("metadata language: {}", Lang::current());
    if let Some(dir) = MetadataCache::default_dir() {
        println!("metadata cache: {}", dir.display());
    }
    if ping {
        server::ping(&address.url)?;
        println!("ping: ok");
    }
    Ok(())
}
