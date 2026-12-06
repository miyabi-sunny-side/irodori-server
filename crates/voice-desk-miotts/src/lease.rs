//! `comfy-router` GPU group lease acquisition, periodic renewal, and release.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::config::LeaseConfig;

#[derive(Clone)]
pub struct RouterLeaseClient {
    config: LeaseConfig,
    client: reqwest::Client,
    renew_interval_override: Option<Duration>,
}

/// Active GPU lease guard with background renewal task.
pub struct LeaseGuard {
    client: RouterLeaseClient,
    lease_id: Option<String>,
    renew_task: Option<JoinHandle<()>>,
}

impl RouterLeaseClient {
    pub fn new(config: LeaseConfig) -> Self {
        let timeout = Duration::from_secs(config.wait_secs.saturating_add(15));
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(timeout)
            .build()
            .expect("HTTP client");
        Self {
            config,
            client,
            renew_interval_override: None,
        }
    }

    #[must_use]
    pub fn with_renew_interval(mut self, interval: Duration) -> Self {
        self.renew_interval_override = Some(interval);
        self
    }

    fn renew_interval(&self) -> Duration {
        if let Some(interval) = self.renew_interval_override {
            return interval;
        }
        Duration::from_secs((self.config.ttl_secs / 3).max(5))
    }

    pub async fn acquire(&self) -> Result<LeaseGuard, String> {
        let mut payload = json!({
            "gpu_group": self.config.gpu_group,
            "holder": self.config.holder,
            "ttl_secs": self.config.ttl_secs,
            "wait_secs": self.config.wait_secs,
        });
        if let Some(free_url) = &self.config.free_url {
            payload["free_url"] = json!(free_url);
        }
        let url = format!("{}/api/lease", self.config.router_url);
        let resp = self
            .client
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("comfy-router unreachable for GPU lease: {e}"))?;
        if !resp.status().is_success() {
            let code = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            return Err(format!("GPU lease denied ({code}): {detail}"));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid comfy-router lease JSON: {e}"))?;
        let lease_id = body["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("comfy-router lease reply missing id: {body}"))?
            .to_owned();

        let renew_client = self.clone();
        let renew_id = lease_id.clone();
        let interval = self.renew_interval();
        let renew_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            // Skip immediate tick at t=0.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                renew_client.renew(&renew_id).await;
            }
        });

        Ok(LeaseGuard {
            client: self.clone(),
            lease_id: Some(lease_id),
            renew_task: Some(renew_task),
        })
    }

    async fn renew(&self, lease_id: &str) -> bool {
        let url = format!("{}/api/lease/{lease_id}/renew", self.config.router_url);
        match self
            .client
            .post(&url)
            .timeout(Duration::from_secs(10))
            .json(&json!({"ttl_secs": self.config.ttl_secs}))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => true,
            Ok(resp) => {
                warn!(lease_id, status = %resp.status(), "GPU lease renew failed");
                false
            }
            Err(err) => {
                warn!(lease_id, %err, "GPU lease renew error");
                false
            }
        }
    }

    async fn release_id(&self, lease_id: &str, freed: bool) -> bool {
        let flag = if freed { "true" } else { "false" };
        let url = format!(
            "{}/api/lease/{lease_id}?freed={flag}",
            self.config.router_url
        );
        match self
            .client
            .delete(&url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() || resp.status().as_u16() == 404 => true,
            Ok(resp) => {
                warn!(lease_id, status = %resp.status(), "GPU lease release failed");
                false
            }
            Err(err) => {
                warn!(lease_id, %err, "GPU lease release error");
                false
            }
        }
    }
}

impl LeaseGuard {
    /// Explicitly stops renewal and releases the lease with `freed` status.
    pub async fn release(mut self, freed: bool) {
        if let Some(task) = self.renew_task.take() {
            task.abort();
        }
        if let Some(id) = self.lease_id.take() {
            self.client.release_id(&id, freed).await;
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Some(task) = self.renew_task.take() {
            task.abort();
        }
        if let Some(id) = self.lease_id.take() {
            let client = self.client.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    client.release_id(&id, false).await;
                });
            }
        }
    }
}
