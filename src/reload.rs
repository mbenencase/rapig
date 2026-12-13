use crate::{Current, build_state, export, metrics, parser};
use std::sync::{Arc, Mutex};

pub struct Reloader {
    current: Arc<Current>,
    metrics: metrics::Metrics,
    exporter: Option<export::Exporter>,
    stopped: Mutex<bool>,
}

impl Reloader {
    pub fn new(
        current: Arc<Current>,
        metrics: metrics::Metrics,
        exporter: Option<export::Exporter>,
    ) -> Self {
        Self {
            current,
            metrics,
            exporter,
            stopped: Mutex::new(false),
        }
    }

    pub fn attempt(
        &self,
        config: Result<parser::Config, String>,
        path: &str,
        trigger: &'static str,
    ) -> Option<Result<usize, String>> {
        let stopped = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if *stopped {
            return None;
        }
        let outcome = config.and_then(|config| self.swap(config));
        match &outcome {
            Ok(endpoints) => tracing::info!(
                "gateway.config_path" = %path,
                "gateway.reload_trigger" = trigger,
                "gateway.endpoints" = endpoints,
                "Config reloaded"
            ),
            Err(e) => tracing::error!(
                "gateway.config_path" = %path,
                "gateway.reload_trigger" = trigger,
                "error" = %e,
                "Config reload failed; the running config is kept"
            ),
        }
        Some(outcome)
    }

    fn swap(&self, config: parser::Config) -> Result<usize, String> {
        let old = self.current.load();
        let state = build_state(config, Some(&old), &self.metrics, self.exporter.clone())?;
        let endpoints = state.config.endpoints.len();
        self.metrics
            .configure(state.config.endpoints.iter().map(|e| e.path.as_str()));
        drop(self.current.store(Arc::new(state)));
        Ok(endpoints)
    }

    pub fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    #[cfg(test)]
    pub fn reload(&self, text: &str) -> Result<usize, String> {
        self.attempt(parser::parse_config_from_str(text), "config.json", "SIGHUP")
            .unwrap_or_else(|| Err("the reloader is stopped".to_string()))
    }

    #[cfg(test)]
    pub fn current(&self) -> Arc<crate::AppState> {
        self.current.load()
    }
}

#[cfg(unix)]
pub struct Hangup(tokio::signal::unix::Signal);

#[cfg(unix)]
impl Hangup {
    pub fn install() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::hangup()).map(Self)
    }

    async fn recv(&mut self) {
        if self.0.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(not(unix))]
pub struct Hangup;

#[cfg(not(unix))]
impl Hangup {
    pub fn install() -> std::io::Result<Self> {
        Ok(Self)
    }

    async fn recv(&mut self) {
        std::future::pending::<()>().await;
    }
}

pub async fn watch(reloader: Arc<Reloader>, path: String, mut hangup: Hangup) {
    loop {
        hangup.recv().await;
        let (reloader, path) = (reloader.clone(), path.clone());
        let _ = tokio::task::spawn_blocking(move || {
            let config = parser::load_config_file(&path, &mut |_, _| {});
            reloader.attempt(config, &path, "SIGHUP")
        })
        .await;
    }
}
