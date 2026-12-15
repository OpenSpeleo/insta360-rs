//! The muxer owns its seekable writer until FFmpeg releases the last reference.
use std::io::{self, Seek, SeekFrom, Write};
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use ffmpeg_next as ffmpeg;

use crate::error::io_error;
use crate::staging::{SealedFile, WritableFile};

// StreamIo requires a 'static writer and transfers ownership into the format
// context. Only this adapter can write. The second reference lets finish()
// recover the unique owner after all stream-derived objects have been dropped.
struct Writer(Arc<Mutex<WritableFile>>);

impl Writer {
    fn file(&self) -> io::Result<MutexGuard<'_, WritableFile>> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("mux writer poisoned"))
    }
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file()?.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file()?.flush()
    }
}

impl Seek for Writer {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file()?.seek(position)
    }
}

/// A custom-IO muxer for stitched movies and original-stream copies.
pub(crate) struct MuxOutput {
    context: ffmpeg::format::context::Output,
    original_io: usize,
    writer: Arc<Mutex<WritableFile>>,
    path: PathBuf,
}

impl MuxOutput {
    pub(crate) fn new(file: WritableFile, format: &str) -> Result<Self, ffmpeg::Error> {
        let path = file.path().to_owned();
        let writer = Arc::new(Mutex::new(file));
        let io = ffmpeg::format::context::StreamIo::from_write_seek(Writer(writer.clone()))?;
        let context = ffmpeg::format::output_to_stream(io, None, Some(format))?;
        // SAFETY: the newly created output owns a live AVFormatContext.
        let original_io = unsafe { (*context.as_ptr()).pb as usize };
        Ok(Self {
            original_io,
            context,
            writer,
            path,
        })
    }

    pub(crate) fn finish(mut self) -> crate::Result<SealedFile> {
        // A borrowed Output may be swapped by a safe FFmpeg caller. Require
        // the original AVIO context and its live writer before finalizing it.
        // SAFETY: self owns this still-live AVFormatContext.
        let io = unsafe { (*self.context.as_ptr()).pb };
        if io.is_null() || io as usize != self.original_io || Arc::strong_count(&self.writer) != 2 {
            return Err(io_error(
                &self.path,
                io::Error::other("mux writer was displaced"),
            ));
        }
        self.context
            .write_trailer()
            .map_err(|e| crate::Error::Media(format!("writing muxer trailer failed: {e}")))?;
        // SAFETY: this context owns the live writable AVIOContext. A destructor
        // flush cannot report delayed failures, so check AVIO before closing.
        unsafe {
            let io = (*self.context.as_mut_ptr()).pb;
            if io.is_null() {
                return Err(crate::Error::Media("missing output stream".into()));
            }
            ffmpeg::ffi::avio_flush(io);
            if (*io).error < 0 {
                let error = ffmpeg::Error::from((*io).error);
                return Err(crate::Error::Media(format!(
                    "flushing muxer output failed: {error}"
                )));
            }
        }
        drop(self.context);
        let file = Arc::try_unwrap(self.writer)
            .map_err(|_| io_error(&self.path, io::Error::other("mux writer is still in use")))?
            .into_inner()
            .map_err(|_| io_error(&self.path, io::Error::other("mux writer poisoned")))?;
        file.finish().map_err(|error| io_error(self.path, error))
    }
}

impl Deref for MuxOutput {
    type Target = ffmpeg::format::context::Output;

    fn deref(&self) -> &Self::Target {
        &self.context
    }
}

impl DerefMut for MuxOutput {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.context
    }
}

#[cfg(test)]
#[test]
fn swapped_muxers_cannot_finish_the_wrong_writer() {
    use crate::staging::OutputDirectory;
    ffmpeg::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let directory = OutputDirectory::open(root.path()).unwrap();
    let mux = |name: &str| {
        MuxOutput::new(
            WritableFile::create(&directory, name.as_ref()).unwrap(),
            "mp4",
        )
        .unwrap()
    };
    let mut first = mux("a");
    let mut second = mux("b");
    std::mem::swap(&mut *first, &mut *second);
    drop(second);
    assert!(first.finish().is_err());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}
