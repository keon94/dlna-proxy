//! Logs to a file and keeps the latest lines for the window.

use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::{sync::Notify, time::sleep};

const MAX_LINES: usize = 500;

/// Start a new file beyond this size. The old one is kept until the next time.
const MAX_FILE_SIZE: u64 = 5 * 1024 * 1024;

#[derive(Default)]
pub struct LogView {
    lines: Mutex<VecDeque<String>>,
    added: Notify,
}

impl LogView {
    fn add(&self, line: String) {
        let mut lines = self.lines.lock().unwrap();
        lines.truncate(MAX_LINES - 1);
        lines.push_front(line);
        drop(lines);
        self.added.notify_one();
    }

    pub fn newest_first(&self) -> String {
        let lines = self.lines.lock().unwrap();
        lines.iter().fold(String::new(), |text, line| text + line + "\n")
    }

    /// Wait for new lines. Lines often come in bursts, so give them a moment.
    pub async fn changed(&self) {
        self.added.notified().await;
        sleep(Duration::from_millis(250)).await;
    }
}

/// The level can be changed later with [`log::set_max_level`].
pub fn init(path: &Path, level: log::LevelFilter) -> Result<Arc<LogView>> {
    let view = Arc::new(LogView::default());

    let mut dispatcher = fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "{} {:5} {}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                record.level(),
                message
            ))
        })
        // Only problems from libraries, everything from us
        .level(log::LevelFilter::Warn)
        .level_for("dlnaproxy", log::LevelFilter::Trace);

    let lines = view.clone();
    dispatcher = dispatcher.chain(fern::Output::call(move |record| lines.add(record.args().to_string())));

    // The log in the window has to do if the file can't be written
    let problem = match open(path) {
        Ok(file) => {
            dispatcher = dispatcher.chain(file);
            None
        }
        Err(e) => Some(e),
    };

    dispatcher.apply().context("Failed to configure logging")?;
    log::set_max_level(level);
    if let Some(e) = problem {
        log::warn!(target: "dlnaproxy", "Couldn't open the log file {}: {}", path.display(), e);
    }
    Ok(view)
}

fn open(path: &Path) -> std::io::Result<fs::File> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    if fs::metadata(path).is_ok_and(|file| file.len() > MAX_FILE_SIZE) {
        fs::rename(path, path.with_extension("old.log"))?;
    }
    fern::log_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_newest_lines() {
        let view = LogView::default();
        for n in 0..MAX_LINES + 10 {
            view.add(n.to_string());
        }
        let text = view.newest_first();
        assert_eq!(text.lines().count(), MAX_LINES);
        assert_eq!(text.lines().next(), Some((MAX_LINES + 9).to_string().as_str()));
        assert_eq!(text.lines().last(), Some("10"));
    }
}
