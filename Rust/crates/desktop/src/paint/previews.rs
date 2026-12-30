//! WIC lives in a separate apartment. Only owned bytes cross to the D2D
//! thread. The channel is bounded even when the receiving window is minimized.
use super::*;
use crate::Card;
use std::{
    cell::Cell,
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
};

const MAX_PIXELS: u64 = 16_777_216;
const SLICE: Duration = Duration::from_millis(4);

struct Pixels {
    data: Vec<u8>,
    width: u32,
    height: u32,
}
fn decode(factory: &IWICImagingFactory, bytes: &[u8]) -> Result<Pixels> {
    unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnLoad,
        )?;
        let source = decoder.GetFrame(0)?;
        let (mut width, mut height) = (0, 0);
        source.GetSize(&mut width, &mut height)?;
        let count = u64::from(width) * u64::from(height);
        if count == 0 || count > MAX_PIXELS {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut data = vec![0; (count * 4) as usize];
        converter.CopyPixels(std::ptr::null(), width * 4, &mut data)?;
        Ok(Pixels {
            data,
            width,
            height,
        })
    }
}
impl Pixels {
    fn upload(&self, target: &ID2D1RenderTarget) -> Result<ID2D1Bitmap> {
        unsafe {
            target.CreateBitmap(
                D2D_SIZE_U {
                    width: self.width,
                    height: self.height,
                },
                Some(self.data.as_ptr().cast()),
                self.width * 4,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.,
                    dpiY: 96.,
                },
            )
        }
    }
}
struct Job {
    id: String,
    bytes: Arc<[u8]>,
}
struct Entry {
    bytes: Arc<[u8]>,
    bitmap: Option<ID2D1Bitmap>,
    pixels: u64,
    used: Cell<u64>,
}
#[derive(Default)]
struct Queue {
    pending: VecDeque<Job>,
    closed: bool,
}
struct Worker {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    ready: Option<Receiver<(Job, Option<Pixels>)>>,
    thread: Option<JoinHandle<()>>,
}
impl Worker {
    fn start() -> std::io::Result<Self> {
        let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let control = queue.clone();
        let (tx, ready) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("launcher-previews".into())
            .spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    return;
                }
                if let Ok(factory) = CoCreateInstance::<_, IWICImagingFactory>(
                    &CLSID_WICImagingFactory,
                    None,
                    CLSCTX_INPROC_SERVER,
                ) {
                    let (state, wake) = &*control;
                    loop {
                        let job = {
                            let Ok(guard) = state.lock() else { break };
                            let Ok(mut guard) =
                                wake.wait_while(guard, |q| !q.closed && q.pending.is_empty())
                            else {
                                break;
                            };
                            if guard.closed {
                                break;
                            }
                            let Some(job) = guard.pending.pop_front() else {
                                continue;
                            };
                            job
                        };
                        let pixels = decode(&factory, &job.bytes).ok();
                        if tx.send((job, pixels)).is_err() {
                            break;
                        }
                    }
                }
                CoUninitialize();
            })?;
        Ok(Self {
            queue,
            ready: Some(ready),
            thread: Some(thread),
        })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        // Closing the receiver also unblocks a send waiting for a full inbox.
        self.ready.take();
        let (state, wake) = &*self.queue;
        if let Ok(mut queue) = state.lock() {
            queue.closed = true;
            queue.pending.clear();
        }
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(super) struct Previews {
    worker: Option<Worker>,
    entries: HashMap<String, Entry>,
    outstanding: RefCell<HashMap<String, Arc<[u8]>>>,
    tick: Cell<u64>,
    pixels: u64,
}
impl Previews {
    fn prime(&mut self, cards: &[Card]) {
        self.entries.retain(|id, entry| {
            let current = cards
                .iter()
                .any(|c| c.id == *id && Arc::ptr_eq(&c.preview, &entry.bytes));
            if !current {
                self.pixels -= entry.pixels;
            }
            current
        });
        self.outstanding.get_mut().retain(|id, bytes| {
            cards
                .iter()
                .any(|c| c.id == *id && Arc::ptr_eq(bytes, &c.preview))
        });
        if cards.is_empty() {
            self.worker = None;
            return;
        }
        if self.worker.is_none() {
            self.worker = Worker::start().ok();
        }
        let Some(worker) = &self.worker else { return };
        let (state, wake) = &*worker.queue;
        let Ok(mut queue) = state.lock() else { return };
        queue.pending.retain(|job| {
            self.outstanding
                .get_mut()
                .get(&job.id)
                .is_some_and(|bytes| Arc::ptr_eq(bytes, &job.bytes))
        });
        for card in cards {
            if !self.entries.contains_key(&card.id)
                && !self.outstanding.get_mut().contains_key(&card.id)
            {
                self.outstanding
                    .get_mut()
                    .insert(card.id.clone(), card.preview.clone());
                queue.pending.push_back(Job {
                    id: card.id.clone(),
                    bytes: card.preview.clone(),
                });
            }
        }
        drop(queue);
        wake.notify_one();
    }
    pub(super) fn get(&self, id: &str, bytes: &Arc<[u8]>) -> Option<&ID2D1Bitmap> {
        if let Some(entry) = self.entries.get(id) {
            self.tick.set(self.tick.get().wrapping_add(1));
            entry.used.set(self.tick.get());
            return entry.bitmap.as_ref();
        }
        let worker = self.worker.as_ref()?;
        let (state, wake) = &*worker.queue;
        if let Ok(mut queue) = state.lock() {
            let mut current = self.outstanding.borrow_mut();
            if !current.contains_key(id) {
                current.insert(id.into(), bytes.clone());
                queue.pending.push_front(Job {
                    id: id.into(),
                    bytes: bytes.clone(),
                });
            } else if let Some(i) = queue.pending.iter().position(|j| j.id == id)
                && let Some(job) = queue.pending.remove(i)
            {
                queue.pending.push_front(job);
            }
            drop(queue);
            wake.notify_one();
        }
        None
    }
    fn publish(&mut self, target: &ID2D1RenderTarget) -> Result<bool> {
        let Some(worker) = &self.worker else {
            return Ok(false);
        };
        let start = Instant::now();
        let mut changed = false;
        while start.elapsed() < SLICE {
            let (job, pixels) = match worker.ready.as_ref().unwrap().try_recv() {
                Ok(pair) => pair,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.outstanding.get_mut().clear();
                    break;
                }
            };
            // Arc identity is the generation. A late result for a replaced
            // revision must neither overwrite it nor cancel its pending load.
            if !self
                .outstanding
                .get_mut()
                .get(&job.id)
                .is_some_and(|b| Arc::ptr_eq(b, &job.bytes))
            {
                continue;
            }
            self.outstanding.get_mut().remove(&job.id);
            let size = pixels
                .as_ref()
                .map_or(0, |p| u64::from(p.width) * u64::from(p.height));
            while self.pixels + size > MAX_PIXELS || self.entries.len() >= 64 {
                let Some(id) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.used.get())
                    .map(|(id, _)| id.clone())
                else {
                    break;
                };
                self.pixels -= self.entries.remove(&id).unwrap().pixels;
            }
            let bitmap = pixels.map(|p| p.upload(target)).transpose()?;
            self.pixels += size;
            self.tick.set(self.tick.get().wrapping_add(1));
            self.entries.insert(
                job.id,
                Entry {
                    bitmap,
                    bytes: job.bytes,
                    pixels: size,
                    used: Cell::new(self.tick.get()),
                },
            );
            changed = true;
        }
        Ok(changed)
    }
}
impl Canvas {
    pub fn prime(&mut self, cards: &[Card]) {
        self.previews.prime(cards);
    }
    pub fn publishing(&self) -> bool {
        !self.previews.outstanding.borrow().is_empty()
    }
    pub fn publish(&mut self) -> Result<bool> {
        self.previews.publish(&self.target)
    }
    #[cfg(test)]
    pub fn settle(&mut self) {
        let start = Instant::now();
        while self.publishing() {
            self.publish().unwrap();
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(1));
        }
    }
}
