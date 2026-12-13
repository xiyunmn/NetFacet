//! Bounded local diagnostics for the desktop process, including release builds without a console.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_LINE_CHARS: usize = 2048;

struct FileLog {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
}

impl FileLog {
    fn open(path: PathBuf) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            path,
            file: Some(file),
            bytes,
        })
    }

    fn append(&mut self, line: &str) -> io::Result<()> {
        if self.bytes + line.len() as u64 > MAX_FILE_BYTES {
            self.file.take();
            let previous = self.path.with_file_name("app.previous.log");
            match fs::remove_file(&previous) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            fs::rename(&self.path, previous)?;
            self.bytes = 0;
        }
        if self.file.is_none() {
            self.file = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            );
        }
        self.file.as_mut().unwrap().write_all(line.as_bytes())?;
        self.bytes += line.len() as u64;
        Ok(())
    }
}

struct DesktopLogger(Mutex<FileLog>);

impl log::Log for DesktopLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
            || (metadata.level() <= log::Level::Info && metadata.target().starts_with("netfacet"))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        // One bounded line per record: no multiline log injection or wire payload dumps.
        let message: String = record
            .args()
            .to_string()
            .chars()
            .take(MAX_LINE_CHARS)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let line = format!(
            "{} {} {} {}\n",
            jiff::Timestamp::now(),
            record.level(),
            std::process::id(),
            message
        );
        if let Ok(mut sink) = self.0.lock() {
            if let Err(err) = sink.append(&line) {
                eprintln!("NetFacet diagnostics write failed: {err}");
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut sink) = self.0.lock() {
            if let Some(file) = sink.file.as_mut() {
                let _ = file.flush();
            }
        }
    }
}

pub fn init(prefs_path: &Path) -> io::Result<()> {
    let directory = prefs_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("Logs");
    fs::create_dir_all(&directory)?;
    let logger = Box::new(DesktopLogger(Mutex::new(FileLog::open(
        directory.join("app.log"),
    )?)));
    log::set_logger(Box::leak(logger)).map_err(|e| io::Error::other(e.to_string()))?;
    log::set_max_level(log::LevelFilter::Info);
    let prior = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Panic payload may contain application paths or network facts; record source location only.
        if let Some(location) = info.location() {
            log::error!("panic source={}:{}", location.file(), location.line());
        } else {
            log::error!("panic source=unknown");
        }
        log::logger().flush();
        prior(info);
    }));
    Ok(())
}

/// Log operation names and typed error codes only, never paths, packet contents or wire replies.
pub fn record_pipe_event(event: &crate::pipe_client::PipeEvent) {
    use crate::pipe_client::PipeEvent::*;
    let failure = match event {
        Connecting => {
            log::info!("service_connecting");
            None
        }
        Connected(_) => {
            log::info!("service_connected");
            None
        }
        Disconnected { reason, .. } => {
            log::warn!("service_disconnected reason={reason:?}");
            None
        }
        LiveGap {
            first_missing,
            last_missing,
            ..
        } => {
            log::warn!("live_gap first={first_missing} last={last_missing}");
            None
        }
        LiveError(e) => Some(("live", e)),
        NetworksLoaded(Err(e)) => Some(("networks", e)),
        AppsLoaded { result: Err(e), .. } => Some(("apps", e)),
        ConnectionsLoaded { result: Err(e), .. } => Some(("connections", e)),
        HostsLoaded { result: Err(e), .. } => Some(("hosts", e)),
        PortsLoaded { result: Err(e), .. } => Some(("ports", e)),
        FirewallLoaded { result: Err(e), .. } => Some(("firewall", e)),
        DevicesLoaded { result: Err(e), .. } => Some(("devices", e)),
        NotificationsLoaded { result: Err(e), .. } => Some(("notifications", e)),
        RulesLoaded(Err(e)) | RulePreviewLoaded(Err(e)) | RulesPatched(Err(e)) => {
            Some(("rules", e))
        }
        DiagnosticsLoaded(Err(e)) => Some(("diagnostics", e)),
        SettingsLoaded(Err(e)) | SettingsUpdated(Err(e)) => Some(("settings", e)),
        SrumStatusLoaded(Err(e)) => Some(("srum", e)),
        HistoryPartLoaded { result: Err(e), .. } => Some(("history", e)),
        MutationFinished { result: Err(e), .. } => Some(("mutation", e)),
        DeviceActionFinished { result: Err(e), .. } => Some(("device_action", e)),
        NotificationActionFinished { result: Err(e), .. } => Some(("notification_action", e)),
        StorageRetried(Err(e)) => Some(("storage_retry", e)),
        JobAccepted { result: Err(e), .. } => Some(("job_start", e)),
        JobCancelled { result: Err(e), .. } => Some(("job_cancel", e)),
        JobStatusLoaded { result: Err(e), .. } => Some(("job_status", e)),
        JobStatusLoaded {
            result: Ok(status), ..
        } => status.error.as_ref().map(|e| ("job_failed", e)),
        ArtifactDownloadFinished { result: Err(_), .. } => {
            log::warn!("artifact_download_failed");
            None
        }
        RestoreCommitted(Err(_)) => {
            log::warn!("restore_upload_failed");
            None
        }
        _ => None,
    };
    if let Some((operation, error)) = failure {
        log::warn!(
            "operation_failed operation={operation} code={:?}",
            error.code
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_only_current_and_previous_log_on_rotation() {
        let directory = std::env::temp_dir().join(format!(
            "netfacet-log-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("app.log");
        let mut sink = FileLog::open(path.clone()).unwrap();
        sink.append(&"a".repeat(MAX_FILE_BYTES as usize)).unwrap();
        sink.append("second\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second\n");
        assert_eq!(
            fs::metadata(directory.join("app.previous.log"))
                .unwrap()
                .len(),
            MAX_FILE_BYTES
        );
        sink.append(&"b".repeat(MAX_FILE_BYTES as usize - 7))
            .unwrap();
        sink.append("third\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "third\n");
        assert!(
            fs::read_to_string(directory.join("app.previous.log"))
                .unwrap()
                .starts_with("second\n")
        );
        drop(sink);
        fs::remove_file(path).unwrap();
        fs::remove_file(directory.join("app.previous.log")).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
