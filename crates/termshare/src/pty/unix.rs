use std::path::{Path, PathBuf};

use rustix::fs::{Access, access};

pub fn executable(path: &Path) -> Option<PathBuf> {
    (path.is_file() && access(path, Access::EXEC_OK).is_ok()).then(|| path.to_owned())
}
