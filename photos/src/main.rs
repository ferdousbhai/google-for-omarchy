//! `google-photos <command>`: see `google_photos::cli`.

fn main() {
    std::process::exit(google_photos::cli::run().into());
}
