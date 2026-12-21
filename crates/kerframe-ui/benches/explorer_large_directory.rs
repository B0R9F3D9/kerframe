//! Large-directory explorer benchmark entry point (`cargo bench --features bench`).

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "benchmark prints its timing report and errors"
)]

fn main() {
    match kerframe_ui::app::bench_support::run_explorer_large_directory() {
        Ok(report) => println!("{report}"),
        Err(error) => {
            eprintln!("explorer benchmark failed: {error}");
            std::process::exit(1);
        }
    }
}
