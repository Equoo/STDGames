//! Compiles the Slint UI into Rust.

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_edition((1, 19));
    if let Err(error) = slint_build::compile_with_config("ui/app.slint", config) {
        // A build script reports failures through cargo's output.
        #[allow(clippy::print_stderr)]
        {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }
}
