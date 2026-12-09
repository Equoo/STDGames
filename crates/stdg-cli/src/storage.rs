//! `stdgames storage`: the chosen location of each storage name and its size.

use stdg_launcher::storage::{self, human};

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run() -> anyhow::Result<()> {
    let report = storage::report()?;
    for s in &report.storages {
        let Some(usage) = &s.usage else {
            println!("{}: none usable of {:?}", s.name, s.candidates);
            continue;
        };
        println!(
            "{}: {}  {}",
            s.name,
            usage.path.display(),
            human(usage.size)
        );
        if let Some(limit) = s.warn_above_mb
            && s.over_limit()
        {
            println!("  warning: over {limit} MB");
        }
    }
    for other in &report.others {
        println!("other: {}  {}", other.path.display(), human(other.size));
    }
    Ok(())
}
