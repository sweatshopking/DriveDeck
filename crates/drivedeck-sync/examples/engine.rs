//! The sync program alone, without the app: scripts/nextcloud-try.py runs it against throwaway servers.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(drivedeck_sync::run::main(&args, &|| false));
}
