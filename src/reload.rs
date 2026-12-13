use crate::{Current, build_state, export, metrics, parser};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

pub struct Reading {
    pub config: Result<parser::Config, String>,
    pub digest: Vec<u8>,
}

pub fn read(path: &str) -> Reading {
    let mut context = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    let mut add = |bytes: &[u8]| {
        context.update(&(bytes.len() as u64).to_le_bytes());
        context.update(bytes);
    };
    let config = parser::load_config_file(path, &mut |file, read| {
        add(file.as_bytes());
        match read {
            Ok(bytes) => {
                add(b"bytes");
                add(bytes);
            }
            Err(e) => {
                add(b"error");
                add(e.to_string().as_bytes());
            }
        }
    });
    Reading {
        config,
        digest: context.finish().as_ref().to_vec(),
    }
}

pub struct Poll {
    attempted: Vec<u8>,
    seen: Option<Vec<u8>>,
}

impl Poll {
    pub fn new(attempted: Vec<u8>) -> Self {
        Self {
            attempted,
            seen: None,
        }
    }

    pub fn step(&mut self, reading: &[u8]) -> bool {
        if reading == self.attempted {
            self.seen = None;
            return false;
        }
        if self.seen.as_deref() == Some(reading) {
            self.attempted(reading);
            return true;
        }
        self.seen = Some(reading.to_vec());
        false
    }

    pub fn attempted(&mut self, reading: &[u8]) {
        self.attempted = reading.to_vec();
        self.seen = None;
    }
}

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

pub async fn watch(
    reloader: Arc<Reloader>,
    path: String,
    mut hangup: Hangup,
    mut poll: Poll,
    interval: Duration,
) {
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let trigger = tokio::select! {
            () = hangup.recv() => "SIGHUP",
            _ = ticks.tick() => "file change",
        };
        let read_path = path.clone();
        let Ok(reading) = tokio::task::spawn_blocking(move || read(&read_path)).await else {
            continue;
        };
        if trigger == "SIGHUP" {
            poll.attempted(&reading.digest);
        } else if !poll.step(&reading.digest) {
            continue;
        }
        let (reloader, path) = (reloader.clone(), path.clone());
        let _ =
            tokio::task::spawn_blocking(move || reloader.attempt(reading.config, &path, trigger))
                .await;
    }
}
