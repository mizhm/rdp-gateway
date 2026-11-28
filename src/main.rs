use rdp_gateway::config::Config;

fn main() {
    if let Err(e) = Config::from_lookup(|k| std::env::var(k).ok()) {
        eprintln!("rdp-gateway: {e}");
        std::process::exit(2);
    }
}
