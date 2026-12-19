//! Rendering and text search on a worker thread.
//!
//! A hostile PDF can keep Poppler busy for seconds on a single page (a
//! content stream inflating to gigabytes, a huge image). Doing that on the UI
//! thread would freeze the window, so a worker thread opens its own Poppler
//! instance of the document (and of files imported into it) and does the
//! work there.
//!
//! Poppler objects never cross threads: requests are plain values, and the
//! results come back as plain pixel buffers and rectangles.
//!
//! # Threading and channel model
//!
//! `Worker::spawn` starts one OS thread that owns a `Vec<Option<Document>>`
//! (its own index 0 and one entry per imported file, in the order `open` is
//! called) and loops over an `mpsc::Receiver<Job>`. `Worker` itself is just a
//! cheap-to-clone `Sender<Job>` handle: `document.rs` keeps two clones per
//! open document (`view` for the on-screen page, `background` for thumbnails
//! and search), both feeding the same thread. The thread exits on its own
//! once every `Worker` handle (and so the sender) is dropped and its current
//! job is finished — there is no explicit shutdown.
//!
//! Each request (`render`, `find`) sends a `Job` down that channel together
//! with a fresh one-shot reply channel, and returns a `Pending` wrapping the
//! receiving end immediately; the caller polls it later instead of blocking.
//! If the worker thread is gone, sending the job is a silent no-op and the
//! `Pending` simply resolves to `Poll::Failed` once polled. `document.rs`
//! and `sidebar.rs` are the callers: the former drives the on-screen page
//! from `viewer/draw.rs`, the latter drives thumbnails from idle callbacks.

use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use gtk::{cairo, glib};

use crate::page::PageRef;
use crate::render::render_area;
use crate::rotation::Rotation;
use crate::search::{self, Match};

/// The part `(x, y, width, height)` of page `page` to render, in device
/// pixels of the rotated page at `scale` device pixels per point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderRequest {
    pub page: PageRef,
    pub rotation: Rotation,
    pub scale: f64,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Rendered pixels (cairo ARGB32), ready to become an image surface.
///
/// Plain bytes rather than a `cairo::ImageSurface`, because a surface
/// borrows thread-unsafe cairo/poppler internals and cannot be sent across
/// the channel back to the UI thread.
pub struct Bitmap {
    width: i32,
    height: i32,
    stride: i32,
    data: Vec<u8>,
}

impl Bitmap {
    /// Rebuild the surface on the receiving (UI) thread.
    pub fn into_surface(self) -> Option<cairo::ImageSurface> {
        cairo::ImageSurface::create_for_data(
            self.data,
            cairo::Format::ARgb32,
            self.width,
            self.height,
            self.stride,
        )
        .ok()
    }
}

/// One unit of work sent down the channel to the worker thread, paired with
/// a one-shot reply sender where that makes sense.
enum Job {
    /// Open the next file: imported files are numbered from 1 in the order
    /// they are opened.
    Open {
        bytes: Arc<[u8]>,
        password: Option<String>,
    },
    Render(RenderRequest, mpsc::Sender<Option<Bitmap>>),
    /// Search the pages in `pages` in `bytes` instead: their recognized
    /// text, not yet saved. `None` to search them as they are again.
    Twin {
        bytes: Option<Arc<[u8]>>,
        pages: Vec<(PageRef, i32)>,
    },
    Find {
        page: PageRef,
        query: String,
        reply: mpsc::Sender<Vec<Match>>,
    },
    /// Give a form field on page `index` of the own file a value.
    Field {
        index: i32,
        id: i32,
        value: crate::forms::Value,
    },
}

/// Handle to a worker thread for one document and its imported files. Cheap to clone; the thread
/// ends when the last handle is dropped and its current job is finished.
///
/// Sending a job never blocks and never fails loudly: if the thread panicked
/// or already exited, the send is dropped and the matching `Pending` later
/// reports `Poll::Failed` instead of hanging.
#[derive(Clone)]
pub struct Worker {
    jobs: mpsc::Sender<Job>,
}

impl Worker {
    /// Start a worker for the document at `uri`.
    pub fn spawn(uri: String, password: Option<String>) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        // If the thread cannot start, every request simply fails.
        let _ = thread::Builder::new()
            .name("makula-worker".into())
            .spawn(move || {
                let open = |uri: &str, password: Option<&str>| {
                    poppler::Document::from_file(uri, password).ok()
                };
                let mut files = vec![open(&uri, password.as_deref())];
                // Recognized text to search instead, and its pages.
                let mut twin: Option<(poppler::Document, Vec<(PageRef, i32)>)> = None;
                let page = |files: &[Option<poppler::Document>], page: PageRef| {
                    crate::page::poppler_page(files.get(page.file)?.as_ref()?, page.index)
                };
                for job in queue {
                    // A dropped reply means nobody waits for the result any more.
                    match job {
                        Job::Open { bytes, password } => {
                            let bytes = glib::Bytes::from_owned(bytes);
                            let document =
                                poppler::Document::from_bytes(&bytes, password.as_deref()).ok();
                            files.push(document);
                        }
                        Job::Field { index, id, value } => {
                            if let Some(p) = page(&files, PageRef::own(index)) {
                                crate::forms::set(&p, id, &value);
                            }
                        }
                        Job::Twin { bytes, pages } => {
                            twin = bytes.and_then(|bytes| {
                                let bytes = glib::Bytes::from(&bytes[..]);
                                let document = poppler::Document::from_bytes(&bytes, None).ok()?;
                                Some((document, pages))
                            });
                        }
                        Job::Render(request, reply) => {
                            let bitmap =
                                page(&files, request.page).and_then(|p| render(&p, request));
                            let _ = reply.send(bitmap);
                        }
                        Job::Find {
                            page: target,
                            query,
                            reply,
                        } => {
                            let in_twin = twin.as_ref().and_then(|(document, pages)| {
                                let (_, index) = pages.iter().find(|(p, _)| *p == target)?;
                                crate::page::poppler_page(document, *index)
                            });
                            let matches = in_twin
                                .or_else(|| page(&files, target))
                                .map(|p| search::find_on_page(&p, &query))
                                .unwrap_or_default();
                            let _ = reply.send(matches);
                        }
                    }
                }
            });
        Self { jobs }
    }

    /// Open an imported file, read into `bytes`; it becomes file 1, 2, …
    /// in `PageRef`s.
    pub fn open(&self, bytes: Arc<[u8]>, password: Option<String>) {
        let _ = self.jobs.send(Job::Open { bytes, password });
    }

    /// Search `pages` (each with its index in `bytes`) in the PDF `bytes`
    /// instead of their files: their recognized text, not yet saved. `None`
    /// to search them in their files again.
    pub fn twin(&self, bytes: Option<Arc<[u8]>>, pages: Vec<(PageRef, i32)>) {
        let _ = self.jobs.send(Job::Twin { bytes, pages });
    }

    /// Give field `id` on page `index` of the own file `value`; what is
    /// rendered afterwards shows it.
    pub fn fill_field(&self, index: i32, id: i32, value: crate::forms::Value) {
        let _ = self.jobs.send(Job::Field { index, id, value });
    }

    /// Render `request` in the background; `None` once ready if the page or
    /// file does not exist, or rendering failed.
    pub fn render(&self, request: RenderRequest) -> Pending<Option<Bitmap>> {
        let (reply, result) = mpsc::channel();
        let _ = self.jobs.send(Job::Render(request, reply));
        Pending(result)
    }

    /// Search `page` for `query` in the background; empty once ready if the
    /// page or file does not exist.
    pub fn find(&self, page: PageRef, query: &str) -> Pending<Vec<Match>> {
        let (reply, result) = mpsc::channel();
        let _ = self.jobs.send(Job::Find {
            page,
            query: query.to_owned(),
            reply,
        });
        Pending(result)
    }
}

fn render(page: &poppler::Page, r: RenderRequest) -> Option<Bitmap> {
    let surface = render_area(page, r.rotation, r.scale, r.x, r.y, r.width, r.height).ok()?;
    let (width, height, stride) = (surface.width(), surface.height(), surface.stride());
    let data = surface.take_data().ok()?.to_vec();
    Some(Bitmap {
        width,
        height,
        stride,
        data,
    })
}

/// A result the worker is still working on; the receiving half of a job's
/// one-shot reply channel.
pub struct Pending<T>(mpsc::Receiver<T>);

/// Outcome of polling a `Pending` result.
pub enum Poll<T> {
    Ready(T),
    /// Not ready within the timeout; poll again later.
    Waiting,
    /// The worker is gone; the result will never come.
    Failed,
}

impl<T> Pending<T> {
    /// The result, if it is there within `timeout` (zero: don't wait).
    pub fn poll(&self, timeout: Duration) -> Poll<T> {
        match self.0.recv_timeout(timeout) {
            Ok(value) => Poll::Ready(value),
            Err(mpsc::RecvTimeoutError::Timeout) => Poll::Waiting,
            Err(mpsc::RecvTimeoutError::Disconnected) => Poll::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("makula-worker-{}.pdf", std::process::id()));
        let surface = cairo::PdfSurface::new(300.0, 400.0, &path).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        cr.move_to(40.0, 60.0);
        cr.show_text("hello worker").unwrap();
        cr.show_page().unwrap();
        surface.finish();
        path
    }

    fn ready<T>(pending: Pending<T>) -> T {
        match pending.poll(Duration::from_secs(10)) {
            Poll::Ready(value) => value,
            Poll::Waiting => panic!("timed out"),
            Poll::Failed => panic!("worker gone"),
        }
    }

    #[test]
    fn renders_and_finds_on_its_own_thread() {
        let path = sample();
        let uri = gtk::glib::filename_to_uri(&path, None).unwrap().to_string();
        let worker = Worker::spawn(uri.clone(), None);

        let request = RenderRequest {
            page: PageRef::own(0),
            rotation: Rotation::default().turned(true),
            scale: 1.0,
            x: 0,
            y: 0,
            width: 400,
            height: 300,
        };
        let surface = ready(worker.render(request))
            .unwrap()
            .into_surface()
            .unwrap();
        assert_eq!((surface.width(), surface.height()), (400, 300));

        assert_eq!(ready(worker.find(PageRef::own(0), "worker")).len(), 1);
        // Out-of-range pages and files fail quietly instead of panicking
        // the worker.
        let missing = PageRef::own(7);
        assert!(
            ready(worker.render(RenderRequest {
                page: missing,
                ..request
            }))
            .is_none()
        );
        assert!(ready(worker.find(missing, "worker")).is_empty());
        assert!(ready(worker.find(PageRef { file: 1, index: 0 }, "worker")).is_empty());

        // An imported file becomes file 1.
        worker.open(std::fs::read(&path).unwrap().into(), None);
        let imported = PageRef { file: 1, index: 0 };
        assert_eq!(ready(worker.find(imported, "hello")).len(), 1);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_missing_document_fails_every_request() {
        let worker = Worker::spawn("file:///nonexistent/makula.pdf".into(), None);
        assert!(ready(worker.find(PageRef::own(0), "x")).is_empty());
    }
}
