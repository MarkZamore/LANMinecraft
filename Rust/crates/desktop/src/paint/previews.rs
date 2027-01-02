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

pub(super) struct Pixels {
    data: Vec<u8>,
    width: u32,
    height: u32,
    reduced: bool,
}
// WIC can decode JPEGs directly at 1/2, 1/4 or 1/8 resolution.
// Round partial JPEG blocks up. Keep enough pixels on both tile axes.
fn tile_divisor(w: u32, h: u32, scale: f32) -> u32 {
    if scale <= 0. {
        return 1;
    }
    [8, 4, 2]
        .into_iter()
        .find(|&d| (w / d) as f32 >= 238. * scale && (h / d) as f32 >= 134. * scale)
        .unwrap_or(1)
}
fn decode(factory: &IWICImagingFactory, bytes: &[u8], scale: f32) -> Result<Pixels> {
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
        let divisor = if bytes.starts_with(&[0xff, 0xd8]) {
            tile_divisor(width, height, scale)
        } else {
            1
        };
        if divisor > 1 {
            let small = (|| -> Result<Pixels> {
                let scaler = factory.CreateBitmapScaler()?;
                let (width, height) = (width.div_ceil(divisor), height.div_ceil(divisor));
                scaler.Initialize(&source, width, height, WICBitmapInterpolationModeFant)?;
                let converter = factory.CreateFormatConverter()?;
                converter.Initialize(
                    &scaler,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.,
                    WICBitmapPaletteTypeCustom,
                )?;
                let mut data = vec![0; (width * height * 4) as usize];
                converter.CopyPixels(std::ptr::null(), width * 4, &mut data)?;
                Ok(Pixels {
                    data,
                    width,
                    height,
                    reduced: true,
                })
            })();
            if let Ok(pixels) = small {
                return Ok(pixels);
            }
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
            reduced: false,
        })
    }
}
pub(super) fn background(bytes: &[u8]) -> Option<Pixels> {
    // SAFETY: this short-lived worker owns the apartment. Only pixel bytes
    // leave it, after the decoder and WIC factory have been released.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let result = CoCreateInstance::<_, IWICImagingFactory>(
            &CLSID_WICImagingFactory,
            None,
            CLSCTX_INPROC_SERVER,
        )
        .and_then(|factory| decode(&factory, bytes, 0.))
        .ok();
        CoUninitialize();
        result
    }
}
impl Pixels {
    pub(super) fn upload(&self, target: &ID2D1RenderTarget) -> Result<ID2D1Bitmap> {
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
    scale: f32,
    id: String,
    bytes: Arc<[u8]>,
}
struct Entry {
    reduced: bool,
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
    fn start(notify: Option<isize>) -> std::io::Result<Self> {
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
                        let pixels = decode(&factory, &job.bytes, job.scale).ok();
                        if tx.send((job, pixels)).is_err() {
                            break;
                        }
                        // No pointers cross the window boundary. A stale wake
                        // can only poll the current generation's bounded inbox.
                        if let Some(raw) = notify {
                            use windows::Win32::{
                                Foundation::{LPARAM, WPARAM},
                                UI::WindowsAndMessaging::PostMessageW,
                            };
                            let _ = PostMessageW(
                                Some(HWND(raw as *mut _)),
                                crate::host::PREVIEW_READY,
                                WPARAM(0),
                                LPARAM(0),
                            );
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
    scale: f32,
    worker: Option<Worker>,
    entries: HashMap<String, Entry>,
    // The most recent detail can be revisited immediately. Keep the grid
    // tiles at their normal resolution, under the same total pixel budget.
    original: Option<(String, Entry)>,
    outstanding: RefCell<HashMap<String, Arc<[u8]>>>,
    tick: Cell<u64>,
    pixels: u64,
    waiting: Cell<bool>,
}
impl Previews {
    fn prime(&mut self, cards: &[Card], count: usize, notify: Option<isize>) {
        let revisions: HashMap<_, _> = cards.iter().map(|c| (c.id.as_str(), &c.preview)).collect();
        let matches = |id: &String, bytes: &Arc<[u8]>| {
            revisions
                .get(id.as_str())
                .is_some_and(|rev| Arc::ptr_eq(rev, bytes))
        };
        if self
            .original
            .as_ref()
            .is_some_and(|(id, e)| !matches(id, &e.bytes))
        {
            self.drop_original();
        }
        self.entries.retain(|id, entry| {
            let current = matches(id, &entry.bytes);
            if !current {
                self.pixels -= entry.pixels;
            }
            current
        });
        self.outstanding
            .get_mut()
            .retain(|id, bytes| matches(id, bytes));
        if cards.is_empty() {
            self.worker = None;
            return;
        }
        if self.worker.is_none() {
            self.worker = Worker::start(notify).ok();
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
        for card in cards.iter().take(count) {
            if !self.entries.contains_key(&card.id)
                && !self.outstanding.get_mut().contains_key(&card.id)
            {
                self.outstanding
                    .get_mut()
                    .insert(card.id.clone(), card.preview.clone());
                queue.pending.push_back(Job {
                    scale: self.scale,
                    id: card.id.clone(),
                    bytes: card.preview.clone(),
                });
            }
        }
        drop(queue);
        wake.notify_one();
    }
    fn prefetch(&self, card: &Card) {
        if self.entries.contains_key(&card.id) || self.outstanding.borrow().contains_key(&card.id) {
            return;
        }
        let Some(worker) = &self.worker else { return };
        let (state, wake) = &*worker.queue;
        if let Ok(mut queue) = state.lock() {
            self.outstanding
                .borrow_mut()
                .insert(card.id.clone(), card.preview.clone());
            queue.pending.push_back(Job {
                scale: self.scale,
                id: card.id.clone(),
                bytes: card.preview.clone(),
            });
            drop(queue);
            wake.notify_one();
        }
    }
    fn drop_original(&mut self) {
        if let Some((_, entry)) = self.original.take() {
            self.pixels -= entry.pixels;
        }
    }
    pub(super) fn original(&self, id: &str, bytes: &Arc<[u8]>) -> Option<&ID2D1Bitmap> {
        self.original
            .as_ref()
            .filter(|(key, e)| key == id && Arc::ptr_eq(&e.bytes, bytes))?
            .1
            .bitmap
            .as_ref()
    }

    pub(super) fn request_original(&self, id: &str, bytes: &Arc<[u8]>) {
        if self.original(id, bytes).is_some() {
            return;
        }
        if !self.entries.get(id).is_some_and(|e| e.reduced) {
            return;
        }
        self.waiting.set(true);
        let Some(worker) = &self.worker else { return };
        let mut current = self.outstanding.borrow_mut();
        if current.contains_key(id) {
            return;
        }
        let (state, wake) = &*worker.queue;
        if let Ok(mut queue) = state.lock() {
            current.insert(id.into(), bytes.clone());
            queue.pending.push_front(Job {
                scale: 0.,
                id: id.into(),
                bytes: bytes.clone(),
            });
            drop(queue);
            wake.notify_one();
        }
    }
    pub(super) fn get(&self, id: &str, bytes: &Arc<[u8]>) -> Option<&ID2D1Bitmap> {
        if let Some(entry) = self.entries.get(id) {
            self.tick.set(self.tick.get().wrapping_add(1));
            entry.used.set(self.tick.get());
            return entry.bitmap.as_ref();
        }
        self.waiting.set(true);
        let worker = self.worker.as_ref()?;
        let (state, wake) = &*worker.queue;
        if let Ok(mut queue) = state.lock() {
            let mut current = self.outstanding.borrow_mut();
            if !current.contains_key(id) {
                current.insert(id.into(), bytes.clone());
                queue.pending.push_front(Job {
                    scale: self.scale,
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
        let start = Instant::now();
        let mut changed = false;
        while start.elapsed() < SLICE {
            let Some(worker) = &self.worker else { break };
            let (job, pixels) = match worker.ready.as_ref().unwrap().try_recv() {
                Ok(pair) => pair,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.outstanding.get_mut().clear();
                    self.worker = None;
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
            let reduced = pixels.as_ref().is_some_and(|p| p.reduced);
            let size = pixels
                .as_ref()
                .map_or(0, |p| u64::from(p.width) * u64::from(p.height));
            let detail = job.scale == 0. && self.entries.contains_key(&job.id);
            if detail && pixels.is_none() {
                // Do not retry a failed upgrade on every frame.
                self.entries.get_mut(&job.id).unwrap().reduced = false;
                continue;
            }
            if detail || self.pixels + size > MAX_PIXELS {
                self.drop_original();
            }
            while self.pixels + size > MAX_PIXELS || (!detail && self.entries.len() >= 64) {
                let Some(id) = self
                    .entries
                    .iter()
                    .min_by_key(|(id, e)| (*id == &job.id, e.used.get()))
                    .map(|(id, _)| id.clone())
                else {
                    break;
                };
                self.pixels -= self.entries.remove(&id).unwrap().pixels;
            }
            let bitmap = pixels.map(|p| p.upload(target)).transpose()?;
            self.pixels += size;
            self.tick.set(self.tick.get().wrapping_add(1));
            let entry = Entry {
                reduced,
                bitmap,
                bytes: job.bytes,
                pixels: size,
                used: Cell::new(self.tick.get()),
            };
            if detail && self.entries.contains_key(&job.id) {
                self.original = Some((job.id, entry));
            } else {
                self.entries.insert(job.id, entry);
            }
            changed = true;
        }
        Ok(changed)
    }
}
impl Canvas {
    #[cfg(test)]
    pub fn prime(&mut self, cards: &[Card]) {
        self.previews.prime(cards, cards.len(), None);
    }
    pub fn prime_window(&mut self, cards: &[Card], width: f32, height: f32) {
        let columns = crate::scene::library_columns(width);
        let rows = ((height - 150.) / 410.).ceil().max(1.) as usize;
        let notify = self
            .hwnd_target
            .as_ref()
            .map(|target| unsafe { target.GetHwnd().0 as isize });
        let scale = self.scale.max(2.);
        if self.previews.scale != scale {
            self.previews = Previews {
                scale,
                ..Default::default()
            };
        }
        self.previews.prime(cards, columns * rows, notify);
    }
    pub fn anticipate(&self, card: &Card) {
        self.previews.prefetch(card);
    }
    pub fn waiting_for_visible(&self) -> bool {
        self.previews.waiting.get()
    }
    pub fn reset_waiting(&self) {
        self.previews.waiting.set(false);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Read, path::Path};
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

    fn data() -> Arc<[u8]> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../Program/LibrarySeed/all-the-mods-10.zip");
        let mut archive = zip::ZipArchive::new(File::open(src).unwrap()).unwrap();
        let mut bytes = Vec::new();
        archive
            .by_name("preview.jpg")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes.into()
    }
    fn frame() -> Canvas {
        Canvas::offscreen(820, 560, 1., &[]).unwrap().0
    }
    #[test]
    fn every_offline_seed_provides_metadata_and_a_decodable_image() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Program/LibrarySeed");
        let catalog = lm_packs::Catalog::seed().unwrap();
        assert!(!catalog.packs.is_empty());
        for entry in catalog.packs {
            let path = root.join(format!("{}.zip", entry.storage_id()));
            let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
            let _: serde_json::Value =
                serde_json::from_reader(zip.by_name("library.json").unwrap()).unwrap();
            let mut jpeg = Vec::new();
            zip.by_name("preview.jpg")
                .unwrap()
                .read_to_end(&mut jpeg)
                .unwrap();
            let pixels = background(&jpeg).unwrap();
            assert!(pixels.width > 0 && pixels.height > 0);
        }
    }
    #[test]
    fn transparent_preview_is_premultiplied_and_bad_input_does_not_poison_the_worker() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 128, 0, 255, 255, 0])
                .unwrap();
        }
        thread::spawn(move || {
            assert!(background(b"broken PNG").is_none());
            let pixels = background(&bytes).unwrap();
            assert_eq!((pixels.width, pixels.height), (2, 1));
            assert_eq!(pixels.data, [0, 0, 128, 128, 0, 0, 0, 0]);
        })
        .join()
        .unwrap();
    }
    #[test]
    fn embedded_background_preload_and_fallback_render_the_same_pixels() {
        static PNG: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let png = PNG.get_or_init(|| {
            let mut bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(&[23, 57, 89])
                    .unwrap();
            }
            bytes
        });
        assert!(Background::start(&[]).is_none());
        let pixels = Background::start(png).unwrap().0.join().unwrap().unwrap();
        assert_eq!(pixels.data, [89, 57, 23, 255]);
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        for scale in [1., 1.25, 1.5, 2.] {
            let (mut canvas, bitmap) = Canvas::offscreen(16, 16, scale, png).unwrap();
            let render = |canvas: &Canvas| {
                canvas.begin(rect(0., 0., 16. / scale, 16. / scale));
                canvas.end().unwrap();
                let mut bytes = [0; 16 * 16 * 4];
                unsafe {
                    bitmap
                        .CopyPixels(std::ptr::null(), 16 * 4, &mut bytes)
                        .unwrap();
                }
                bytes
            };
            let fallback = render(&canvas);
            canvas.background = Some(pixels.upload(&canvas.target).unwrap());
            assert_eq!(fallback, render(&canvas));
        }
        unsafe {
            CoUninitialize();
        }
    }
    #[test]
    fn centered_backdrop_shade_and_preview_revisions_survive_target_cycles() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        // Coordinate ramp: at 1:1 the first two BGRA channels encode x/y.
        // A non-centred crop, stretch or missing 0x42 shade changes the sample.
        let pattern = Pixels {
            reduced: false,
            width: 80,
            height: 80,
            data: (0..80u8)
                .flat_map(|y| (0..80u8).flat_map(move |x| [3 * x, 3 * y, 255, 255]))
                .collect(),
        };
        let image = data();
        for scale in [1., 1.25, 1.5, 2.] {
            for (width, height) in [(80, 40), (40, 80)] {
                let (mut canvas, bitmap) = Canvas::offscreen(width, height, scale, &[]).unwrap();
                let screen = rect(0., 0., width as f32 / scale, height as f32 / scale);
                let mut buffer = vec![0; (width * height * 4) as usize];
                let read = |buffer: &mut [u8]| unsafe {
                    bitmap
                        .CopyPixels(std::ptr::null(), width * 4, buffer)
                        .unwrap()
                };
                canvas.begin(screen);
                canvas.end().unwrap();
                read(&mut buffer);
                assert!(
                    buffer
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pixel| *pixel == [32, 32, 32, 255])
                );
                canvas.background = Some(pattern.upload(&canvas.target).unwrap());
                canvas.library_frames(true);
                canvas.begin(screen);
                canvas.end().unwrap();
                read(&mut buffer);
                let expected_frame = buffer.clone();
                assert!(canvas.backdrop.borrow().is_none());
                canvas.begin(screen);
                canvas.end().unwrap();
                canvas.begin(screen);
                canvas.end().unwrap();
                read(&mut buffer);
                assert_eq!(buffer, expected_frame);
                canvas.library_frames(false);
                assert!(canvas.backdrop.borrow().is_none());
                for (x, y) in [(4, 4), (width - 5, height - 5)] {
                    let offset = ((y * width + x) * 4) as usize;
                    let dark = |p: u32| ((p * 3 * 189 + 127) / 255) as u8;
                    let expected = [
                        dark(x + (80 - width) / 2),
                        dark(y + (80 - height) / 2),
                        189,
                        255,
                    ];
                    assert!(
                        buffer[offset..offset + 4]
                            .iter()
                            .zip(expected)
                            .all(|(&actual, expected)| actual.abs_diff(expected) <= 1),
                        "scale {scale}, {width}×{height} at ({x},{y}): {:?} vs {expected:?}",
                        &buffer[offset..offset + 4]
                    );
                }
                let mut cards = [Card {
                    id: "source".into(),
                    preview: image.clone(),
                    ..Default::default()
                }];
                for generation in 0..3 {
                    cards[0].preview = if generation == 1 {
                        Arc::from([0_u8; 4])
                    } else {
                        image.clone()
                    };
                    canvas.prime(&cards);
                    canvas.settle();
                    assert_eq!(canvas.previews.entries.len(), 1);
                    let entry = &canvas.previews.entries["source"];
                    assert!(Arc::ptr_eq(&entry.bytes, &cards[0].preview));
                    assert_eq!(entry.bitmap.is_some(), generation != 1);
                    assert_eq!(canvas.previews.pixels, entry.pixels);
                    assert!(canvas.previews.pixels <= MAX_PIXELS);
                }
                canvas.prime(&[]);
                assert!(canvas.previews.entries.is_empty());
                assert_eq!(canvas.previews.pixels, 0);
            }
            assert_eq!(Arc::strong_count(&image), 1);
        }
        unsafe {
            CoUninitialize();
        }
    }

    #[test]
    fn incremental_revisions_and_target_recreation() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        {
            let image = data();
            let mut cards = vec![Card {
                id: "changing".into(),
                preview: Arc::from([1u8, 2, 3]),
                ..Card::default()
            }];
            let mut canvas = frame();
            canvas.prime(&cards);
            let w = canvas.previews.worker.as_ref().unwrap();
            assert_ne!(
                w.thread.as_ref().unwrap().thread().id(),
                thread::current().id()
            );
            cards[0].preview = image.clone();
            canvas.prime(&cards);
            canvas.settle();
            let cache = &canvas.previews.entries["changing"];
            assert!(cache.bitmap.is_some());
            assert!(Arc::ptr_eq(&cache.bytes, &image));
            cards.push(Card {
                id: "invalid".into(),
                preview: Arc::from([0u8; 4]),
                ..Card::default()
            });
            canvas.prime(&cards);
            assert_eq!(canvas.previews.outstanding.borrow().len(), 1);
            canvas.settle();
            assert!(canvas.previews.entries["invalid"].bitmap.is_none());

            // A recreated target owns a fresh cache, including for unchanged sources.
            drop(canvas);
            let mut canvas = frame();
            assert!(canvas.previews.entries.is_empty());
            canvas.prime(&cards);
            canvas.settle();
            assert!(canvas.previews.entries["changing"].bitmap.is_some());
            canvas.prime(&[]);
            assert!(canvas.previews.worker.is_none());
            assert_eq!(canvas.previews.pixels, 0);
            assert!(!canvas.publishing());
        }
        unsafe {
            CoUninitialize();
        }
    }

    #[test]
    fn tile_promotes_to_original_once_and_preserves_pixel_budget() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        {
            let card = Card {
                id: "tile".into(),
                preview: data(),
                ..Default::default()
            };
            let mut canvas = frame();
            canvas.prime_window(std::slice::from_ref(&card), 820., 560.);
            canvas.settle();
            let previews = &canvas.previews;
            let before = previews.pixels;
            assert!(previews.entries["tile"].reduced);
            previews.request_original("tile", &card.preview);
            previews.request_original("tile", &card.preview);
            assert_eq!(previews.outstanding.borrow().len(), 1);
            assert!(previews.get("tile", &card.preview).is_some());
            canvas.settle();
            let previews = &canvas.previews;
            assert!(previews.entries["tile"].reduced);
            assert!(previews.original("tile", &card.preview).is_some());
            assert_eq!(
                previews.pixels,
                before + previews.original.as_ref().unwrap().1.pixels
            );
            previews.request_original("tile", &card.preview);
            assert!(!canvas.publishing());
            let second = Card {
                id: "second".into(),
                preview: card.preview.clone(),
                ..Default::default()
            };
            canvas.prime_window(&[card.clone(), second.clone()], 820., 560.);
            canvas.settle();
            canvas.previews.request_original("second", &second.preview);
            canvas.settle();
            assert!(canvas.previews.original("tile", &card.preview).is_none());
            assert!(
                canvas
                    .previews
                    .original("second", &second.preview)
                    .is_some()
            );
            assert_eq!(canvas.previews.entries.len(), 2);
            assert_eq!(
                canvas.previews.pixels,
                2 * before + canvas.previews.original.as_ref().unwrap().1.pixels
            );
            let revised = Card {
                preview: data(),
                ..second.clone()
            };
            canvas.prime_window(&[revised], 820., 560.);
            canvas.settle();
            assert!(canvas.previews.original.is_none());
            assert_eq!(canvas.previews.pixels, before);
            canvas.prime(&[]);
            assert_eq!(canvas.previews.pixels, 0);
        }
        unsafe {
            CoUninitialize();
        }
    }

    #[test]
    fn tile_respects_physical_size_and_aspect_ratio() {
        assert_eq!(tile_divisor(1280, 720, 2.), 2);
        assert_eq!(tile_divisor(960, 540, 2.), 2);
        assert_eq!(tile_divisor(960, 540, 2.5), 1);
        assert_eq!(tile_divisor(2560, 1440, 2.), 4);
        assert_eq!(tile_divisor(2560, 1369, 2.), 4);
        assert_eq!(tile_divisor(2560, 1440, 0.), 1);
    }

    #[test]
    fn initial_previews_are_bounded_and_visible_misses_are_prioritised() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        {
            let bytes = data();
            let mut cards = (0..23)
                .map(|i| Card {
                    id: i.to_string(),
                    preview: bytes.clone(),
                    ..Default::default()
                })
                .collect::<Vec<_>>();
            let mut canvas = frame();
            canvas.prime_window(&cards, 820., 560.);
            canvas.settle();
            assert_eq!(canvas.previews.entries.len(), 3);
            assert!(canvas.previews.entries.contains_key("0"));
            assert!(!canvas.previews.entries.contains_key("22"));
            canvas.anticipate(&cards[5]);
            canvas.anticipate(&cards[5]);
            assert_eq!(canvas.previews.outstanding.borrow().len(), 1);
            assert!(canvas.previews.get("22", &bytes).is_none());
            assert!(canvas.waiting_for_visible());
            canvas.settle();
            canvas.reset_waiting();
            assert!(canvas.previews.get("22", &bytes).is_some());
            assert!(!canvas.waiting_for_visible());
            cards[22].preview = Arc::from([0; 4]);
            cards.remove(5);
            canvas.prime_window(&cards, 820., 560.);
            assert!(!canvas.previews.entries.contains_key("22"));
            assert!(!canvas.previews.entries.contains_key("5"));
            canvas.prime_window(&[], 820., 560.);
            assert_eq!(canvas.previews.pixels, 0);
            assert!(canvas.previews.worker.is_none());
        }
        unsafe {
            CoUninitialize();
        }
    }

    #[test]
    fn bounded_publication_and_shutdown_with_full_inbox() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        let image = data();
        {
            let cards = (0..25)
                .map(|id| Card {
                    id: id.to_string(),
                    preview: image.clone(),
                    ..Card::default()
                })
                .collect::<Vec<_>>();
            let mut canvas = frame();
            canvas.prime(&cards);
            let mut peak = Duration::ZERO;
            let mut batches = 0;
            let start = Instant::now();
            while canvas.publishing() {
                assert!(start.elapsed() < Duration::from_secs(10));
                let slice = Instant::now();
                if canvas.publish().unwrap() {
                    batches += 1;
                    peak = peak.max(slice.elapsed());
                }
                thread::sleep(Duration::from_millis(1));
            }
            eprintln!(
                "25 JPEG previews, {batches} publication slices, longest {peak:?}, elapsed {:?}",
                start.elapsed()
            );
            assert!(batches > 1);
            assert!(canvas.previews.pixels <= MAX_PIXELS);
            assert!(canvas.previews.entries.values().all(|e| e.bitmap.is_some()));
            drop(canvas);
            let mut canvas = frame();
            canvas.prime(&cards);
            // Two jobs dequeued without publication leave one completed image
            // and one being decoded or blocked inside sync_channel::send.
            let worker = canvas.previews.worker.as_ref().unwrap();
            let start = Instant::now();
            while worker.queue.0.lock().unwrap().pending.len() > cards.len() - 2 {
                assert!(start.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(1));
            }
            drop(canvas);
        }
        assert_eq!(Arc::strong_count(&image), 1);
        unsafe {
            CoUninitialize();
        }
    }
}
