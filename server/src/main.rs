#[tokio::main]
async fn main() -> std::io::Result<()> {
    let url = std::env::var("DATABASE_URL")
        .map_err(|_| std::io::Error::other("Set DATABASE_URL for CWallet PostgreSQL"))?;
    let config = std::fs::read_to_string(
        std::env::var("CWALLET_CONFIG").unwrap_or_else(|_| "agent.toml".into()),
    )?;
    let app = cwallet_backend::app(&url, &config).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8787").await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
}
