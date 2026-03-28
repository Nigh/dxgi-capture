mod dxgi;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tracing::warn;

use crate::models::{MonitorInfo, MonitorKey, RawImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureFailureKind {
    RetryableSessionReset,
    TopologyChanged,
    Fatal,
}

pub struct CaptureManager {
    sessions: Vec<Arc<Mutex<dxgi::MonitorSession>>>,
    monitors: Vec<MonitorInfo>,
    keys: Vec<MonitorKey>,
}

impl CaptureManager {
    pub fn initialize() -> Result<Self> {
        let outputs = dxgi::enumerate_outputs()?;
        let mut monitors = Vec::with_capacity(outputs.len());
        let mut keys = Vec::with_capacity(outputs.len());
        let mut sessions = Vec::with_capacity(outputs.len());
        for entry in &outputs {
            let mut session = dxgi::MonitorSession::new(entry)
                .with_context(|| format!("initialize monitor session {} failed", entry.monitor.id))?;
            let mut monitor = entry.monitor.clone();
            match session.capture_frame() {
                Ok(_) => {
                    monitor.available = true;
                    monitor.last_error = None;
                }
                Err(err) => {
                    monitor.available = false;
                    monitor.last_error = Some(err.to_string());
                }
            }
            sessions.push(Arc::new(Mutex::new(session)));
            monitors.push(monitor);
            keys.push(entry.key.clone());
        }
        Ok(Self { sessions, monitors, keys })
    }

    pub fn monitors(&self) -> &[MonitorInfo] {
        &self.monitors
    }

    pub fn capture(&mut self, display_id: u32) -> Result<RawImage> {
        if let Some(monitor) = self.monitors.get(display_id as usize) {
            if !monitor.available {
                let reason = monitor
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "monitor capture self-test failed during startup".to_string());
                anyhow::bail!("display {} is unavailable: {}", display_id, reason);
            }
        }
        match self.capture_once(display_id) {
            Ok(image) => Ok(image),
            Err(err) => match classify_error(&err) {
                CaptureFailureKind::RetryableSessionReset => {
                    warn!(display_id, "session reset requested, rebuilding capture manager");
                    self.reinitialize()?;
                    self.capture_once(display_id)
                }
                CaptureFailureKind::TopologyChanged => {
                    warn!(display_id, "display topology changed, rebuilding capture manager");
                    self.reinitialize()?;
                    self.capture_once(display_id)
                }
                CaptureFailureKind::Fatal => Err(err),
            },
        }
    }

    fn capture_once(&self, display_id: u32) -> Result<RawImage> {
        let session = self
            .sessions
            .get(display_id as usize)
            .context("display_id not found")?;
        let mut guard = session
            .lock()
            .map_err(|_| anyhow::anyhow!("capture session poisoned"))?;
        guard.capture_frame()
    }

    fn reinitialize(&mut self) -> Result<()> {
        let outputs = dxgi::enumerate_outputs()?;
        let mut rebuilt_sessions = Vec::with_capacity(self.monitors.len());
        let mut rebuilt_monitors = Vec::with_capacity(self.monitors.len());
        let mut rebuilt_keys = Vec::with_capacity(self.monitors.len());

        for (requested_id, old_key) in self.keys.iter().enumerate() {
            let matched = outputs
                .iter()
                .find(|entry| &entry.key == old_key)
                .or_else(|| outputs.get(requested_id))
                .with_context(|| format!("unable to match monitor {} during rebuild", requested_id))?;

            let mut monitor = matched.monitor.clone();
            monitor.id = requested_id as u32;
            let mut entry = matched.clone();
            entry.monitor.id = monitor.id;

            let mut session = dxgi::MonitorSession::new(&entry)
                .with_context(|| format!("initialize monitor session {} failed", monitor.id))?;
            match session.capture_frame() {
                Ok(_) => {
                    monitor.available = true;
                    monitor.last_error = None;
                }
                Err(err) => {
                    monitor.available = false;
                    monitor.last_error = Some(err.to_string());
                }
            }
            rebuilt_sessions.push(Arc::new(Mutex::new(session)));
            rebuilt_monitors.push(monitor);
            rebuilt_keys.push(entry.key);
        }

        self.sessions = rebuilt_sessions;
        self.monitors = rebuilt_monitors;
        self.keys = rebuilt_keys;
        Ok(())
    }
}

fn classify_error(err: &anyhow::Error) -> CaptureFailureKind {
    let message = err.to_string();
    if message.contains("access lost") {
        CaptureFailureKind::TopologyChanged
    } else if message.contains("display_id not found") || message.contains("topology changed") {
        CaptureFailureKind::TopologyChanged
    } else if message.contains("session reset") {
        CaptureFailureKind::RetryableSessionReset
    } else {
        CaptureFailureKind::Fatal
    }
}
