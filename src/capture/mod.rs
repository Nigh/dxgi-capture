mod dxgi;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

use crate::models::{MonitorInfo, RawImage};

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

    pub fn capture(&self, display_id: u32) -> Result<RawImage> {
        let session = self.sessions.get(display_id as usize).context("display_id not found")?;
        let mut guard = session.lock().map_err(|_| anyhow::anyhow!("capture session poisoned"))?;
        guard.capture_frame()
    }
}
