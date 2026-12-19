//! The picture behind the pill and the card, when one is set: a link or a file, still or moving
//! (GIF, animated WebP and PNG). One thread loads it and decodes a moving one frame by frame, so
//! however long it is, only the file and one frame are in memory. While nothing should move it
//! sleeps.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eframe::egui::ColorImage;
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{AnimationDecoder, Frames, ImageFormat, ImageReader, RgbaImage};
use regex::Regex;

/// Kinds of files that can be picked.
pub const EXTENSIONS: &str = "*.gif;*.png;*.jpg;*.jpeg;*.jfif;*.webp;*.bmp";
/// Longest link or path kept.
pub const SOURCE_MAX: usize = 4000;

const MAX_BYTES: u64 = 60_000_000;
const MAX_PIXELS: u64 = 64_000_000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(40);
/// Frames are kept no larger than it takes to cover the card (320x470 points): at 200% for a
/// still picture, at 150% for a moving one.
const STILL: (f32, f32) = (640.0, 940.0);
const MOVING: (f32, f32) = (480.0, 705.0);
const SIDE_MAX: f32 = 4096.0;
/// Frames closer together than this are skipped: 25 a second look the same and cost less.
const MIN_GAP: Duration = Duration::from_millis(38);

/// Frames this late don't make the next ones come sooner.
const LATE: Duration = Duration::from_millis(150);

const NOT_A_PICTURE: &str = "That isn't a GIF, PNG, JPEG, WebP or BMP";

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    None,
    Loading,
    Ready,
    Failed(String),
}

#[derive(Default)]
struct State {
    source: String,
    /// Goes up with every new source, so the thread notices and old frames aren't shown.
    generation: u64,
    moving: bool,
    quit: bool,
    status: Status,
    frame: Option<ColorImage>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    repaint: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub struct Background {
    shared: Arc<Shared>,
}

impl Background {
    /// `repaint` is called for every new frame, and when the status changes.
    pub fn start(source: &str, repaint: impl Fn() + Send + Sync + 'static) -> Background {
        let shared = Arc::new(Shared { state: Mutex::default(), wake: Condvar::new(), repaint: Box::new(repaint) });
        let worker = shared.clone();
        let _ = std::thread::Builder::new().name("background".into()).spawn(move || run(&worker));
        let background = Background { shared };
        if !source.is_empty() {
            background.set_source(source);
        }
        background
    }

    /// Loads another link or file; empty for none.
    pub fn set_source(&self, source: &str) {
        let mut state = self.shared.lock();
        state.source = source.to_owned();
        state.generation += 1;
        state.frame = None;
        state.status = if source.is_empty() { Status::None } else { Status::Loading };
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Whether a moving picture moves now, or holds still.
    pub fn set_moving(&self, moving: bool) {
        let mut state = self.shared.lock();
        if state.moving != moving {
            state.moving = moving;
            drop(state);
            self.shared.wake.notify_all();
        }
    }

    pub fn status(&self) -> Status {
        self.shared.lock().status.clone()
    }

    /// The frame to show from now on, if there's a new one.
    pub fn take_frame(&self) -> Option<ColorImage> {
        self.shared.lock().frame.take()
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.wake.notify_all();
    }
}

/// A link or path as typed or pasted: without the quotes Explorer's "Copy as path" adds.
pub fn tidy(text: &str) -> String {
    text.trim().trim_matches('"').trim().chars().filter(|c| !c.is_control()).take(SOURCE_MAX).collect()
}

fn run(shared: &Shared) {
    let mut generation = 0;
    loop {
        let source = {
            let mut state = shared.lock();
            while !state.quit && state.generation == generation {
                state = shared.wake.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if state.quit {
                return;
            }
            generation = state.generation;
            state.source.clone()
        };
        if source.is_empty() {
            clean_cache(None);
            continue;
        }
        if let Err(error) = load(&source).and_then(|bytes| play(shared, generation, &bytes)) {
            crate::log::log("background", &error);
            let mut state = shared.lock();
            if state.generation == generation {
                state.status = Status::Failed(error);
                drop(state);
                (shared.repaint)();
            }
        }
    }
}

// --- Getting the file ----------------------------------------------------------------------------

fn load(source: &str) -> Result<Vec<u8>, String> {
    let lower = source.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let cache = cache_file(source);
        if let Some(bytes) = cache.as_ref().and_then(|path| std::fs::read(path).ok()) {
            return Ok(bytes);
        }
        let bytes = download(source)?;
        if let Some(path) = cache {
            let saved = path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && std::fs::write(&path, &bytes).is_ok();
            clean_cache(saved.then_some(path.as_path()));
        }
        return Ok(bytes);
    }
    if lower.contains("://") && !lower.starts_with("file://") {
        return Err("Links must start with http:// or https://".into());
    }
    read_file(&local_path(source))
}

/// The path in a file:// link, or the path itself.
fn local_path(source: &str) -> PathBuf {
    let Some(rest) = source.get(..7).filter(|start| start.eq_ignore_ascii_case("file://")).map(|_| &source[7..]) else {
        return PathBuf::from(source);
    };
    // "file:///C:/..." but "file://server/share".
    let path = rest.strip_prefix('/').map_or_else(|| format!("//{rest}"), str::to_owned);
    let bytes = path.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%').then(|| path.get(at + 1..at + 3)).flatten().and_then(|hex| u8::from_str_radix(hex, 16).ok());
        plain.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    PathBuf::from(String::from_utf8_lossy(&plain).into_owned())
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    if !path.is_absolute() {
        return Err("Use a link, or a full path like C:\\Pictures\\cat.gif".into());
    }
    let info = std::fs::metadata(path).map_err(|_| "There's no file at that path".to_string())?;
    if !info.is_file() {
        return Err("That's a folder, not a picture".into());
    }
    if info.len() > MAX_BYTES {
        return Err(format!("That file is too big (over {} MB)", MAX_BYTES / 1_000_000));
    }
    std::fs::read(path).map_err(|error| format!("Couldn't read that file: {error}"))
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .user_agent(crate::lyrics::http::USER_AGENT)
        .build()
        .into();
    let bytes = get(&agent, url)?;
    if image::guess_format(&bytes).is_ok() {
        return Ok(bytes);
    }
    // A page about a picture (Tenor, Giphy, Imgur...) names the picture itself.
    match picture_in_page(&String::from_utf8_lossy(&bytes)) {
        Some(picture) => get(&agent, &picture),
        None => Err(NOT_A_PICTURE.into()),
    }
}

fn get(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let mut response =
        agent.get(url).header("Accept", "image/*,*/*;q=0.8").call().map_err(|error| format!("Couldn't open that link: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("That link doesn't work (the site answered {})", status.as_u16()));
    }
    response.body_mut().with_config().limit(MAX_BYTES).read_to_vec().map_err(|error| match error {
        ureq::Error::BodyExceedsLimit(_) => format!("That picture is too big (over {} MB)", MAX_BYTES / 1_000_000),
        error => format!("The download stopped: {error}"),
    })
}

/// The picture a web page gives for itself (its og:image).
fn picture_in_page(page: &str) -> Option<String> {
    let tag = Regex::new(r#"(?i)<meta\s[^>]*["'](?:og:image|og:image:url|twitter:image)["'][^>]*>"#).ok()?;
    let content = Regex::new(r#"(?i)\scontent\s*=\s*["']([^"']+)["']"#).ok()?;
    tag.find_iter(page)
        .filter_map(|tag| Some(content.captures(tag.as_str())?[1].replace("&amp;", "&")))
        .find(|link| link.starts_with("https://") || link.starts_with("http://"))
}

/// Where a link's picture is kept, so it isn't downloaded again at every start.
fn cache_file(url: &str) -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    Some(cache_dir()?.join(format!("background-{:016x}.img", hasher.finish())))
}

fn cache_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Music Overlayer Native"))
}

/// Deletes the pictures of earlier links.
fn clean_cache(keep: Option<&Path>) {
    if cfg!(test) {
        return;
    }
    let Some(files) = cache_dir().and_then(|dir| std::fs::read_dir(dir).ok()) else { return };
    for path in files.flatten().map(|file| file.path()) {
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        if name.starts_with("background-") && name.ends_with(".img") && Some(path.as_path()) != keep {
            let _ = std::fs::remove_file(&path);
        }
    }
}

// --- Showing it ----------------------------------------------------------------------------------

/// The frames of a moving picture; None for a still one.
fn frames(bytes: &[u8], format: ImageFormat) -> image::ImageResult<Option<Frames<'_>>> {
    let data = Cursor::new(bytes);
    Ok(match format {
        ImageFormat::Gif => Some(GifDecoder::new(data)?.into_frames()),
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(data)?;
            decoder.has_animation().then(|| decoder.into_frames())
        }
        ImageFormat::Png => {
            let decoder = PngDecoder::new(data)?;
            if decoder.is_apng()? { Some(decoder.apng()?.into_frames()) } else { None }
        }
        _ => None,
    })
}

/// Shows the picture, over and over if it moves, until another source is set.
fn play(shared: &Shared, generation: u64, bytes: &[u8]) -> Result<(), String> {
    let format = image::guess_format(bytes).map_err(|_| NOT_A_PICTURE.to_string())?;
    let reader = || ImageReader::with_format(Cursor::new(bytes), format);
    let broken = |error: image::ImageError| match error {
        image::ImageError::Unsupported(_) => NOT_A_PICTURE.to_string(),
        error => format!("That picture can't be read: {error}"),
    };
    let (width, height) = reader().into_dimensions().map_err(broken)?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!("That picture is too large ({width}x{height})"));
    }

    let mut next = Instant::now();
    let mut owed = Duration::ZERO;
    let mut shown = 0u32;
    while let Some(frames) = frames(bytes, format).map_err(broken)? {
        let mut count = 0u32;
        for frame in frames {
            // A broken frame ends it there, as browsers do.
            let frame = match frame {
                Ok(frame) => frame,
                Err(error) if shown == 0 => return Err(broken(error)),
                Err(_) => break,
            };
            count += 1;
            owed += delay(&frame);
            if owed < MIN_GAP && shown > 0 {
                continue;
            }
            if !publish(shared, generation, &frame.into_buffer(), MOVING) {
                return Ok(());
            }
            shown += 1;
            // Far behind (it stood still for a while): go on from here, not faster to catch up.
            let now = Instant::now();
            if now.duration_since(next) > LATE {
                next = now;
            }
            next += std::mem::take(&mut owed);
            if !rest(shared, generation, next) {
                return Ok(());
            }
        }
        match count {
            0 => return Err(NOT_A_PICTURE.into()),
            // One frame: a still picture after all.
            1 => return Ok(()),
            _ => {}
        }
    }
    let image = reader().decode().map_err(broken)?.into_rgba8();
    publish(shared, generation, &image, STILL);
    Ok(())
}

/// How long a frame stays. Next to nothing means 0.1 s, as in browsers.
fn delay(frame: &image::Frame) -> Duration {
    let delay = Duration::from(frame.delay());
    if delay <= Duration::from_millis(10) { Duration::from_millis(100) } else { delay.min(Duration::from_secs(60)) }
}

/// Hands a frame to the UI. False when another source has been set meanwhile.
fn publish(shared: &Shared, generation: u64, image: &RgbaImage, cover: (f32, f32)) -> bool {
    let image = fit(image, cover);
    let image = ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw());
    let mut state = shared.lock();
    if state.quit || state.generation != generation {
        return false;
    }
    state.frame = Some(image);
    state.status = Status::Ready;
    drop(state);
    (shared.repaint)();
    true
}

/// The image no larger than it takes to cover this size.
fn fit(image: &RgbaImage, (width, height): (f32, f32)) -> Cow<'_, RgbaImage> {
    let (w, h) = (image.width() as f32, image.height() as f32);
    let scale = (width / w).max(height / h).min(SIDE_MAX / w.max(h));
    if scale >= 1.0 {
        return Cow::Borrowed(image);
    }
    let size = |side: f32| ((side * scale).round() as u32).max(1);
    Cow::Owned(image::imageops::thumbnail(image, size(w), size(h)))
}

/// Waits for the next frame's time, and for as long as nothing should move. False when there's
/// nothing to wait for any more: another source, or the end.
fn rest(shared: &Shared, generation: u64, until: Instant) -> bool {
    let mut state = shared.lock();
    loop {
        if state.quit || state.generation != generation {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        state = if !state.moving {
            shared.wake.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner())
        } else if left.is_zero() {
            return true;
        } else {
            shared.wake.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame, Rgba};

    fn gif(colors: &[[u8; 4]], size: (u32, u32), delay_ms: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        encoder.set_repeat(Repeat::Infinite).unwrap();
        for &color in colors {
            let image = RgbaImage::from_pixel(size.0, size.1, Rgba(color));
            encoder.encode_frame(Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1))).unwrap();
        }
        drop(encoder);
        bytes
    }

    fn temp(name: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("music-overlayer-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Waits up to 5 s for `ready` to give something.
    fn soon<T>(mut ready: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(value) = ready() {
                return value;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "nothing came");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_gif_moves_only_while_it_should() {
        let path = temp("moves.gif", &gif(&[[255, 0, 0, 255], [0, 0, 255, 255]], (40, 30), 120));
        let background = Background::start(&format!("file:///{}", path.display()), || {});
        // The first frame comes even when nothing should move, then no other.
        let first = soon(|| background.take_frame());
        assert_eq!(first.resolution(), [40, 30]);
        assert_eq!(background.status(), Status::Ready);
        assert!(first.pixels()[0].r() > 200 && first.pixels()[0].b() < 50);
        std::thread::sleep(Duration::from_millis(300));
        assert!(background.take_frame().is_none(), "it moved while it shouldn't");
        // Then it goes round: blue, red, blue.
        background.set_moving(true);
        for blue in [true, false, true] {
            let frame = soon(|| background.take_frame());
            assert_eq!(frame.pixels()[0].b() > 200, blue);
        }
        // None: no more frames.
        background.set_source("");
        std::thread::sleep(Duration::from_millis(250));
        assert!(background.take_frame().is_none());
        assert_eq!(background.status(), Status::None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn stills_are_shrunk_to_the_card() {
        let mut png = Vec::new();
        RgbaImage::from_pixel(4000, 2000, Rgba([10, 200, 30, 255])).write_to(&mut Cursor::new(&mut png), ImageFormat::Png).unwrap();
        let path = temp("big.png", &png);
        let background = Background::start(&path.display().to_string(), || {});
        assert_eq!(soon(|| background.take_frame()).resolution(), [1880, 940]);
        let _ = std::fs::remove_file(path);
        assert_eq!(fit(&RgbaImage::new(20_000, 10), STILL).dimensions(), (4096, 2));
        assert_eq!(fit(&RgbaImage::new(300, 200), STILL).dimensions(), (300, 200));
    }

    #[test]
    fn says_what_is_wrong() {
        let text = temp("text.png", b"hello, not a picture at all");
        let broken = temp("broken.gif", &gif(&[[255; 4]], (8, 8), 50)[..20]);
        let folder = std::env::temp_dir().display().to_string();
        for (source, expected) in [
            ("C:\\no\\such\\file.gif", "no file"),
            ("cat.gif", "full path"),
            ("ftp://example.com/cat.gif", "http"),
            (folder.as_str(), "folder"),
            (text.to_str().unwrap(), "isn't a GIF"),
            (broken.to_str().unwrap(), "can't be read"),
        ] {
            let background = Background::start(source, || {});
            let error = soon(|| match background.status() {
                Status::Failed(error) => Some(error),
                _ => None,
            });
            assert!(error.contains(expected), "{source}: {error}");
        }
        let _ = std::fs::remove_file(text);
        let _ = std::fs::remove_file(broken);
    }

    #[test]
    fn links_and_paths() {
        assert_eq!(tidy("  \"C:\\My Pictures\\a.gif\"\r\n"), "C:\\My Pictures\\a.gif");
        assert_eq!(local_path("file:///C:/My%20Pictures/caf%C3%A9.gif"), PathBuf::from("C:/My Pictures/café.gif"));
        assert_eq!(local_path("file://server/share/a.gif"), PathBuf::from("//server/share/a.gif"));
        assert_eq!(local_path("C:\\100%.gif"), PathBuf::from("C:\\100%.gif"));
        let page = r#"<html><meta property="og:title" content="Cat"/>
            <meta content="https://media.example.com/a.gif?x=1&amp;y=2" property="og:image"/>"#;
        assert_eq!(picture_in_page(page).as_deref(), Some("https://media.example.com/a.gif?x=1&y=2"));
        assert_eq!(picture_in_page("<html>nothing</html>"), None);
    }

    /// Loads a real link: BACKGROUND_LINK=https://... cargo test -- --ignored --nocapture background_link
    #[test]
    #[ignore]
    fn background_link() {
        let link = std::env::var("BACKGROUND_LINK").expect("BACKGROUND_LINK");
        let bytes = load(&link).unwrap();
        let format = image::guess_format(&bytes).unwrap();
        let start = Instant::now();
        let count = frames(&bytes, format).unwrap().map_or(1, |frames| frames.filter(Result::is_ok).count());
        println!("{format:?}, {} KB, {count} frames, decoded in {:?}", bytes.len() / 1000, start.elapsed());
    }
}
