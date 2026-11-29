//! A SIGTERM to the launcher reaches the game, and the launcher lives on.

use std::path::PathBuf;
use std::time::Duration;

use stdg_core::{CommandSpec, PathValue};

#[test]
fn sigterm_is_passed_to_the_child_and_the_launcher_waits_for_it() {
    let mut spec = CommandSpec::new(PathValue::Host(PathBuf::from("/bin/sh")));
    for arg in ["-c", "trap 'exit 7' TERM; sleep 5 & wait"] {
        spec.push_arg_literal(arg);
    }
    let me = std::process::id().to_string();
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        std::process::Command::new("kill")
            .args(["-TERM", &me])
            .status()
            .expect("kill");
    });
    let status = stdg_exec::spawn::spawn_and_wait(&spec, &[]).expect("ran");
    killer.join().expect("killer");
    assert_eq!(status.code(), Some(7));
}
