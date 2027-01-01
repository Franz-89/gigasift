//! A small picture of a copy, made on a thread of its own.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::{io, thread};

use super::DuplicatesId;

/// Where a copy is, and what the scan saw of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyFile {
    /// The names of its path, the root first.
    pub parts: Vec<Vec<u8>>,
    pub size: u64,
    /// In Unix seconds.
    pub modified: i64,
}

/// Rows from the top, each pixel as blue, green, red and alpha, the colors already multiplied.
#[derive(Debug, Eq, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Goes to the thread of the previews.
pub trait Previewer: Send {
    /// The image in `file`, made to fit `width` and `height`. `None` if it is not an image, if it
    /// is no longer what was scanned, or if it would have to come from a cloud.
    fn preview(&self, file: &CopyFile, width: u32, height: u32) -> Option<Picture>;
}

pub(crate) struct NoPreviewer;

impl Previewer for NoPreviewer {
    fn preview(&self, _: &CopyFile, _: u32, _: u32) -> Option<Picture> {
        None
    }
}

/// One copy, by its place in the list of a search.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopyId {
    pub found: DuplicatesId,
    pub group: u32,
    /// The first is the one proposed to stay.
    pub copy: u32,
}

pub(crate) struct Wanted {
    pub of: CopyId,
    pub file: CopyFile,
    pub width: u32,
    pub height: u32,
}

/// Dropping it ends the thread after the picture it is making.
pub(crate) struct Previews {
    asks: Sender<Wanted>,
    pub made: Receiver<(CopyId, Option<Arc<Picture>>)>,
}

impl Previews {
    pub fn start(
        previewer: Box<dyn Previewer>,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let (asks, asked) = mpsc::channel::<Wanted>();
        let (send, made) = mpsc::channel();
        thread::Builder::new()
            .name("gigasift-preview".into())
            .spawn(move || {
                while let Ok(mut ask) = asked.recv() {
                    // Only the last is still to be seen, as the list has moved on.
                    while let Ok(later) = asked.try_recv() {
                        ask = later;
                    }
                    let Wanted {
                        of,
                        file,
                        width,
                        height,
                    } = ask;
                    let make = AssertUnwindSafe(|| previewer.preview(&file, width, height));
                    let picture = catch_unwind(make).unwrap_or(None);
                    if send.send((of, picture.map(Arc::new))).is_err() {
                        return;
                    }
                    wake();
                }
            })?;
        Ok(Self { asks, made })
    }

    pub fn ask(&self, ask: Wanted) {
        let _ = self.asks.send(ask);
    }
}
