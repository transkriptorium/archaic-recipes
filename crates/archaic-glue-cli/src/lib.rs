//! `glue`: makes, checks, builds and publishes glue functions. Three of its commands are services: `serve` answers for one function, `builder` compiles and runs code that people typed on
//! a website, and `publisher` turns a program the builder made into an image in a registry.
pub mod audit;
pub mod builder;
pub mod check;
pub mod closed;
pub mod compile;
pub mod form;
pub mod image;
pub mod init;
pub mod loaded;
pub mod problem;
pub mod program;
pub mod publisher;
pub mod receipt;
pub mod rustc;
pub mod scaffold;
pub mod serve;
pub mod walled;
pub mod walls;

/// Listens on all addresses of its container.
pub async fn listen(app: axum::Router, port: u16) -> Result<(), String> {
    let l = tokio::net::TcpListener::bind(("0.0.0.0", port)).await;
    let l = l.map_err(|e| format!("{port}: {e}"))?;
    println!(
        "listening on {}",
        l.local_addr().map_err(|e| e.to_string())?
    );
    let stop = async {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut s) = signal(SignalKind::terminate()) {
            s.recv().await;
        }
    };
    let served = axum::serve(l, app).with_graceful_shutdown(stop).await;
    served.map_err(|e| e.to_string())
}
