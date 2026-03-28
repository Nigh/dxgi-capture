mod dxgi;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tracing::warn;

use crate::models::{MonitorInfo, RawImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureFailureKind {
    RetryableSessionReset,
    TopologyChanged,
    Fatal,
}

pub struct CaptureManager {
    sessions: Vec<Arc<Mutex<dxgi::MonitorSession>>>,
    monitors: Vec<MonitorInfo>,
}

impl CaptureManager {
    pub fn initialize() -> Result<Self> {
        let monitors = dxgi::enumerate_monitors()?;
        let mut sessions = Vec::with_capacity(monitors.len());
        for monitor in &monitors {
            let session = dxgi::MonitorSession::new(monitor.id)
                .with_context(|| format!("initialize monitor session {} failed", monitor.id))?;
            sessions.push(Arc::new(Mutex::new(session)));
        }
        Ok(Self { sessions, monitors })
    }

    pub fn monitors(&self) -> &[MonitorInfo] {
        &self.monitors
    }

    pub fn capture(&mut self, display_id: u32) -> Result<RawImage> {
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
        let replacement = Self::initialize()?;
        self.sessions = replacement.sessions;
        self.monitors = replacement.monitors;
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
