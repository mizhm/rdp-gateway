#[tokio::main]
async fn main() -> std::process::ExitCode {
    rdp_gateway::run().await
}
