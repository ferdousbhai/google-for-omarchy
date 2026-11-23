//! `google-session <command>`: see `google_session::cli`.

fn main() {
    std::process::exit(google_session::cli::run().into());
}
