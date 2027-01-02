//! Runs the proxy, configured by its environment (README.md).

mod access;
mod body;
mod error;
mod object;
mod proxy;
mod request;
mod service;
mod signature;
mod store;
mod xml;

use std::env;
use std::sync::Arc;
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use object::Keys;
use service::{Config, Credentials, IDLE, Service};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use zeroize::Zeroizing;

type Error = Box<dyn std::error::Error + Send + Sync>;

fn required(name: &str) -> Result<String, Error> {
    env::var(name).map_err(|_| format!("{name} isn't set").into())
}

/// `SEAL_KEY_0`, `SEAL_KEY_1` and so on. A gap is an error: the keys after it would seem not to exist,
/// and their objects unreadable.
fn keys() -> Result<Keys, Error> {
    let count =
        env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("SEAL_KEY_")).count();
    let mut keys = Vec::new();
    for i in 0..count {
        let name = format!("SEAL_KEY_{i}");
        let hex = Zeroizing::new(required(&name)?);
        let mut key = Zeroizing::new([0; 32]);
        hex::decode_to_slice(&*hex, &mut *key)
            .map_err(|_| format!("{name} isn't 64 hex digits"))?;
        keys.push(key);
    }
    Ok(Keys::new(&keys)?)
}

fn config() -> Result<Config, Error> {
    let endpoint = required("AWS_ENDPOINT_URL")?;
    let endpoint = endpoint.trim_end_matches('/');
    let host = endpoint.strip_prefix("https://").or_else(|| endpoint.strip_prefix("http://"));
    if host.is_none_or(|host| host.is_empty() || host.contains('/')) {
        return Err("AWS_ENDPOINT_URL must be http[s]://<host>[:<port>]".into());
    }
    Ok(Config {
        keys: keys()?,
        endpoint: endpoint.to_owned(),
        region: env::var("AWS_REGION").unwrap_or_else(|_| "auto".into()),
        credentials: Credentials {
            id: required("AWS_ACCESS_KEY_ID")?,
            secret: required("AWS_SECRET_ACCESS_KEY")?,
        },
    })
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let proxy = Arc::new(Service::new(config()?)?);
    let listen = env::var("SEAL_LISTEN").unwrap_or_else(|_| "127.0.0.1:9000".into());
    let listener = TcpListener::bind(&listen).await?;
    eprintln!("listening on {}", listener.local_addr()?);

    // In a container this is process 1, which ignores these unless it handles them.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        () = serve(listener, proxy) => {}
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    Ok(())
}

async fn serve(listener: TcpListener, proxy: Arc<Service>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // Such as too many open files, which passes.
                eprintln!("accept: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let proxy = proxy.clone();
                async move { proxy.call(request).await }
            });
            // Clients measure the store's clock by `Date`, so seal never adds its own.
            let mut server = http1::Builder::new();
            let _ = server
                .auto_date_header(false)
                .timer(TokioTimer::new())
                .header_read_timeout(IDLE)
                // Anyone who can connect makes it hold this much, for each connection.
                .max_buf_size(64 << 10)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}
