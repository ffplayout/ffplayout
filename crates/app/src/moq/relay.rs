use std::{
    env,
    net::SocketAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result};
use moq_relay::{Config, Relay};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::db::storage;
use crate::{player::controller::ChannelController, utils::logging::Target};

use super::access::{self, Tickets};

pub(super) const RETENTION: Duration = Duration::from_secs(2);
pub(super) static RUNTIME: OnceLock<Arc<Runtime>> = OnceLock::new();

pub(super) struct Runtime {
    pub(super) origin: moq_net::origin::Producer,
    pub(super) port: u16,
    pub(super) public_url: Option<String>,
    pub(super) tickets: Arc<Tickets>,
}

pub struct Server {
    stopped: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn relay_config(bind: SocketAddr) -> Result<Config> {
    let mut config = Config::default();

    config.listen.bind = Some(bind.to_string().parse()?);
    config.listen.tls.generate = vec!["localhost".into(), "127.0.0.1".into()];
    config.web.http.listen = Some(bind);
    config.cache.capacity = Some((32_u64 * 1024 * 1024).into());
    config.cache.duration = Some(RETENTION.into());
    config.drain_timeout = Some(Duration::from_millis(500).into());

    Ok(config)
}

impl Server {
    pub async fn start(
        pool: storage::Pool,
        controller: Arc<RwLock<ChannelController>>,
    ) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let bind: SocketAddr = env::var("FFPLAYOUT_MOQ_BIND")
            .unwrap_or_else(|_| {
                crate::ARGS
                    .host
                    .moq
                    .bind
                    .map_or_else(|| "0.0.0.0:8089".into(), |bind| bind.to_string())
            })
            .parse()
            .context("invalid FFPLAYOUT_MOQ_BIND")?;
        let public_url = env::var("FFPLAYOUT_MOQ_PUBLIC_URL")
            .ok()
            .or_else(|| crate::ARGS.host.moq.public_url.clone());
        let mut relay = Relay::load(relay_config(bind)?).await?;
        let stopped = CancellationToken::new();
        let tickets = Arc::new(Tickets::default());
        let admissions = relay.admissions().context("MoQ admissions unavailable")?;
        access::run(
            admissions,
            pool,
            tickets.clone(),
            stopped.clone(),
            controller,
        );
        let port = relay
            .web_addrs()
            .http
            .context("MoQ HTTP listener unavailable")?
            .port();
        let runtime = Arc::new(Runtime {
            origin: relay.cluster().origin.clone(),
            port,
            public_url,
            tickets,
        });
        RUNTIME
            .set(runtime)
            .map_err(|_| anyhow::anyhow!("MoQ runtime already initialized"))?;
        let token = stopped.clone();
        let trigger = relay.shutdown_trigger().clone();
        let task = tokio::spawn(async move {
            let run = relay.with_signals(false).run();
            tokio::pin!(run);
            tokio::select! {
                result = &mut run => if let Err(error) = result { log::error!(target: Target::Console.as_str(), "MoQ relay stopped: {error}"); },
                _ = token.cancelled() => { trigger.start(); if let Err(error) = run.await { log::warn!(target: Target::Console.as_str(), "MoQ relay shutdown: {error}"); } }
            }
        });
        log::info!(target: Target::Console.as_str(), "MoQ relay listening on {bind} (TCP/UDP)");

        Ok(Self { stopped, task })
    }

    pub async fn stop(self) {
        self.stopped.cancel();
        let mut task = self.task;

        if tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relay_serves_the_tls_fingerprint_and_shuts_down() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let bind = "127.0.0.1:0".parse().unwrap();
        let mut relay = Relay::load(relay_config(bind).unwrap()).await.unwrap();
        let _admissions = relay.admissions().unwrap();
        let ready = relay.ready();
        let http = relay.web_addrs().http.unwrap();
        let shutdown = relay.shutdown_trigger().clone();

        assert_ne!(relay.quic_addr().unwrap().port(), 0);

        let task = tokio::spawn(relay.with_signals(false).run());
        tokio::time::timeout(Duration::from_secs(3), ready.wait())
            .await
            .unwrap()
            .unwrap();

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{http}/certificate.sha256"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let fingerprint = response.text().await.unwrap();

        assert_eq!(fingerprint.trim().len(), 64);
        assert!(
            fingerprint
                .trim()
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        shutdown.start();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
