//! Problem reports: when something in Livre panics, a text file about it is
//! kept in `<data>/crashes`. Nothing is ever sent; Settings shows the reports
//! so the reader can copy one into a bug report if they want to.

use std::path::{Path, PathBuf};

/// Reports kept; older ones are removed.
const KEEP: usize = 10;

pub fn dir(root: &Path) -> PathBuf {
    root.join("crashes")
}

/// Marks the newest report already mentioned at start.
fn seen_file(root: &Path) -> PathBuf {
    dir(root).join("seen")
}

/// `text` without the home folder's path (it usually has the user's name).
fn without_home(text: &str, home: Option<&Path>) -> String {
    match home.and_then(Path::to_str) {
        Some(home) if home.len() > 3 => text.replace(home, "~"),
        _ => text.to_string(),
    }
}

fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from)
}

/// Write a report. Called from the panic hook, so failures are ignored.
pub fn write(root: &Path, thread: &str, what: &str, backtrace: &str) {
    let now = chrono::Local::now();
    let text = format!(
        "Livre {} · {} {}\nWhen: {}\nThread: {thread}\n\n{what}\n\n{backtrace}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        now.format("%Y-%m-%d %H:%M:%S"),
    );
    let _ = std::fs::create_dir_all(dir(root));
    // Milliseconds: one panic can set off another.
    let file = dir(root).join(format!("livre-{}.txt", now.format("%Y%m%d-%H%M%S-%3f")));
    let _ = std::fs::write(file, without_home(&text, home().as_deref()));
    for old in reports(root).iter().skip(KEEP) {
        let _ = std::fs::remove_file(old);
    }
}

/// The reports, newest first.
pub fn reports(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir(root))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("livre-") && n.ends_with(".txt"))
        })
        .collect();
    // The names sort by time.
    out.sort_by(|a, b| b.cmp(a));
    out
}

/// Whether there is a report the reader hasn't been told about; tells once.
pub fn take_unseen(root: &Path) -> bool {
    let Some(newest) = reports(root)
        .first()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    else {
        return false;
    };
    let seen = std::fs::read_to_string(seen_file(root)).unwrap_or_default();
    if seen.trim() >= newest.as_str() {
        return false;
    }
    let _ = std::fs::write(seen_file(root), newest);
    true
}

/// Delete every report.
pub fn clear(root: &Path) {
    for file in reports(root) {
        if let Err(err) = std::fs::remove_file(&file) {
            tracing::warn!(%err, "could not delete a problem report");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_and_tells_once() {
        let tmp = std::env::temp_dir().join(format!("livre-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(!take_unseen(&tmp));
        for i in 0..KEEP + 3 {
            write(&tmp, "main", &format!("problem {i}"), "at nowhere");
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        let all = reports(&tmp);
        assert_eq!(all.len(), KEEP);
        let newest = std::fs::read_to_string(&all[0]).unwrap();
        assert!(newest.contains(&format!("problem {}", KEEP + 2)));
        assert!(newest.starts_with("Livre "));
        assert!(take_unseen(&tmp));
        assert!(!take_unseen(&tmp));
        clear(&tmp);
        assert!(reports(&tmp).is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn leaves_the_home_folder_out() {
        let home = Path::new("/home/someone");
        assert_eq!(
            without_home("at /home/someone/books/x.epub", Some(home)),
            "at ~/books/x.epub"
        );
        assert_eq!(without_home("at /", Some(Path::new("/"))), "at /");
    }
}
