//! `google-keep <command>`: see `google_keep::cli`.

fn main() {
    std::process::exit(google_keep::cli::run().into());
}
