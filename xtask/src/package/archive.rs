//! Native containers with the same flat install layout on every host.
use super::{DOCS, EXE, NOTICES, SERIAL};
use anyhow::Result;
use std::{fs::File, path::Path};

pub(super) const EXTENSION: &str = if cfg!(windows) { "zip" } else { "tar.gz" };

fn entries() -> impl Iterator<Item = &'static str> {
    [EXE, SERIAL, NOTICES].into_iter().chain(DOCS)
}

#[cfg(windows)]
pub(super) fn pack(stage: &Path, path: &Path) -> Result<()> {
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
    let mut zip = ZipWriter::new(File::create(path)?);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for name in entries() {
        zip.start_file(name, options)?;
        std::io::copy(&mut File::open(stage.join(name))?, &mut zip)?;
    }
    zip.finish()?;
    Ok(())
}

#[cfg(windows)]
pub(super) fn extract(path: &Path, dest: &Path) -> Result<()> {
    zip::ZipArchive::new(File::open(path)?)?.extract(dest)?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn pack(stage: &Path, path: &Path) -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    let gzip = GzEncoder::new(File::create(path)?, Compression::default());
    let mut tar = tar::Builder::new(gzip);
    for name in entries() {
        let file = File::open(stage.join(name))?;
        // A Windows-mounted checkout in WSL can mark every file executable.
        let mut header = tar::Header::new_gnu();
        header.set_mode(if matches!(name, EXE | SERIAL) {
            0o755
        } else {
            0o644
        });
        header.set_size(file.metadata()?.len());
        tar.append_data(&mut header, name, file)?;
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn extract(path: &Path, dest: &Path) -> Result<()> {
    let gzip = flate2::read::GzDecoder::new(File::open(path)?);
    tar::Archive::new(gzip).unpack(dest)?;
    Ok(())
}
