//! Files the core keeps in the app's folder.

use std::io::Write;
use std::path::Path;

/// Write `data` to `path` whole, readable by its owner only: written beside
/// it under a name of its own and moved over it, so a reader never sees half
/// of it, and two writes at once never write into one file. A write that
/// fails leaves no part behind.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(format!(".{}.part", crate::edits::new_id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let written = options
        .open(&part)
        .and_then(|mut file| file.write_all(data))
        .and_then(|()| std::fs::rename(&part, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}
