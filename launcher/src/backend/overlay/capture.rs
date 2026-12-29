// ------------ Screenshot Capture ------------
// Takes screenshots of the game window (Windows only, through Windows Graphics Capture), saves them into a per-game folder and keeps small thumbnails for the gallery.
// It also lists, shows, copies and deletes captures for the gallery and the overlay; clips from the recorder show up in the same list.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use windows::core::{w, Interface, Ref, HRESULT, PCWSTR, PWSTR};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, GENERIC_READ, GENERIC_WRITE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat24bppRGB,
    IWICBitmapDecoder, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICJpegYCrCbSubsampling444,
};
use windows::Win32::System::Com::StructuredStorage::PROPBAG2;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Shell::{IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem};
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

use crate::backend::system::fs_util;
use crate::backend::system::host::{self, App, TypedEvent};

const FRAME_POOL_DEPTH: i32 = 3;

const FRAME_TIMEOUT_MS: u64 = 1500;

// Tells whether this Windows can capture a window, answering no when it cannot ask.
pub fn is_supported() -> bool {
    windows::Graphics::Capture::GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

// ------------ Capture Replies And Events ------------
// What the gallery and the overlay read: one capture, the whole listing, whether captures work, and the events that
// tell the views and the readout a capture was saved, cut, deleted or failed, or how a recording went.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    #[default]
    Screenshot,
    Clip,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaItem {
    pub path: String,
    pub kind: MediaKind,
    pub game_id: Option<String>,
    pub name: String,
    pub size_bytes: f64,
    pub taken_at: f64,
    pub thumb_path: Option<String>,
    pub favourite: bool,
    pub duration_ms: Option<f64>,
    pub read_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureList {
    pub items: Vec<MediaItem>,
    pub folder: String,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSupport {
    pub supported: bool,
    pub recording_supported: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    Saved { path: String, item: Option<MediaItem> },
    Failed(String),
    Busy,
    Added(Option<MediaItem>),
    Deleted(String),
    ThumbsReady,
    RecordStarting,
    RecordStarted { warnings: Vec<String> },
    RecordStopped { path: String, duration_ms: u64, reason: Option<String>, item: Option<MediaItem> },
    RecordFailed(String),
    RecordCancelled,
    ReplaySaved { path: String, duration_ms: u64, item: Option<MediaItem> },
    ReplayFailed(String),
}

// Sends a capture event to the views and the readout.
pub(crate) fn tell(app: &App, event: CaptureEvent) {
    app.emit_typed(TypedEvent::Capture(std::sync::Arc::new(event)));
}

// Tells whether screenshots and recording work here.
pub(crate) fn capture_support() -> CaptureSupport {
    CaptureSupport { supported: is_supported(), recording_supported: super::recorder::recording_supported() }
}

// ------------ Saving Screenshots ------------
// Writes the frame out as PNG or JPEG. The overlay hotkey calls this, and a press is skipped while the last one is still being saved.

pub(in crate::backend::overlay) struct Rgb {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

// Saves the image to a partial file first and only then puts it in place.
fn encode(image: &Rgb, path: &Path, format: &str, quality: u8) -> Result<(), String> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    let partial = path.with_file_name(name);
    let written = encode_to(image, &partial, format, quality)
        .and_then(|()| crate::backend::system::fs_util::finalize_replace(&partial, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

// Encodes the image as JPEG at the given quality or as a fast PNG into the file.
fn encode_to(image: &Rgb, path: &Path, format: &str, quality: u8) -> Result<(), String> {
    let file = std::fs::File::create(path)
        .map_err(|e| save_error("Could not save the screenshot", path.parent().unwrap_or(path), &e))?;
    if format == "jpeg" {
        drop(file);
        return write_jpeg(image, path, quality).map_err(|e| format!("Could not save the screenshot: {e}"));
    }
    let mut writer = std::io::BufWriter::new(file);
    write_png(image, &mut writer).map_err(|e| format!("Could not save the screenshot: {e}"))?;
    writer
        .into_inner()
        .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not save the screenshot", e.error()))?;
    Ok(())
}

// ------------ Picture Files ------------
// PNG goes through the png crate with fast compression and the Up filter; JPEG through Windows Imaging at 4:4:4, the
// quality out of 100 mapped onto its 0 to 1 scale. Both carry no colour profile, so pixels stay as captured (sRGB).

const JPEG_STRIP_ROWS: usize = 64;

const LARGEST_PICTURE: u64 = 512 * 1024 * 1024;

// Writes the image as an 8-bit RGB PNG with fast compression and the Up filter on every row.
fn write_png(image: &Rgb, out: impl std::io::Write) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Up);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&image.pixels)?;
    writer.finish()
}

// Runs the work with COM joined on this thread, leaving it again afterwards when this call was the one that joined.
fn with_com<T>(work: impl FnOnce() -> T) -> T {
    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let done = work();
    if joined {
        unsafe { CoUninitialize() };
    }
    done
}

// Makes a Windows Imaging factory for the calling thread.
fn imaging() -> windows::core::Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

// Writes the image into the file as a JPEG at the quality out of 100, keeping every pixel's colour detail (4:4:4).
fn write_jpeg(image: &Rgb, path: &Path, quality: u8) -> windows::core::Result<()> {
    with_com(|| unsafe {
        let factory = imaging()?;
        let stream = factory.CreateStream()?;
        let wide = crate::backend::system::process::wide_path(path);
        stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let (frame, options) = (frame.ok_or(E_POINTER)?, options.ok_or(E_POINTER)?);
        let names = [w!("ImageQuality"), w!("JpegYCrCbSubsampling")];
        let bag = names.map(|name| PROPBAG2 { pstrName: PWSTR(name.as_ptr().cast_mut()), ..Default::default() });
        let values = [VARIANT::from(f32::from(quality) / 100.0), VARIANT::from(WICJpegYCrCbSubsampling444.0 as u8)];
        options.Write(2, bag.as_ptr(), values.as_ptr())?;
        frame.Initialize(&options)?;
        frame.SetSize(image.width, image.height)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        if format != GUID_WICPixelFormat24bppBGR {
            return Err(E_NOTIMPL.into());
        }
        let row = (image.width as usize * 3).max(1);
        let mut strip = Vec::with_capacity(row * JPEG_STRIP_ROWS);
        for rows in image.pixels.chunks(row * JPEG_STRIP_ROWS) {
            strip.clear();
            strip.extend(rows.as_chunks::<3>().0.iter().flat_map(|pixel| [pixel[2], pixel[1], pixel[0]]));
            frame.WritePixels((rows.len() / row) as u32, row as u32, &strip)?;
        }
        frame.Commit()?;
        encoder.Commit()
    })
}

// Decodes a picture's first frame from Windows Imaging into RGB, dropping any alpha as it is.
unsafe fn decoded_rgb(factory: &IWICImagingFactory, decoder: &IWICBitmapDecoder) -> windows::core::Result<Rgb> {
    let frame: IWICBitmapSource = decoder.GetFrame(0)?.cast()?;
    let (mut width, mut height) = (0, 0);
    frame.GetSize(&mut width, &mut height)?;
    if u64::from(width) * u64::from(height) * 3 > LARGEST_PICTURE {
        return Err(E_OUTOFMEMORY.into());
    }
    let converter = factory.CreateFormatConverter()?;
    let format = &GUID_WICPixelFormat24bppRGB;
    converter.Initialize(&frame, format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
    let mut pixels = vec![0u8; width as usize * height as usize * 3];
    converter.CopyPixels(std::ptr::null(), width * 3, &mut pixels)?;
    Ok(Rgb { width, height, pixels })
}

// Tells from a file's first bytes whether it is a WebP, which Windows only reads with an optional Store codec.
fn is_webp(head: &[u8]) -> bool {
    head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP"
}

// Decodes a WebP's first frame into RGB, dropping any alpha as it is.
fn webp_rgb(reader: impl std::io::BufRead + Seek) -> Result<Rgb, String> {
    let mut decoder = image_webp::WebPDecoder::new(reader).map_err(|e| e.to_string())?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) * 3 > LARGEST_PICTURE {
        return Err(format!("a WebP of {width} x {height} is too large"));
    }
    let size = decoder.output_buffer_size().ok_or("the WebP's size overflows")?;
    let mut pixels = vec![0u8; size];
    decoder.read_image(&mut pixels).map_err(|e| e.to_string())?;
    let pixels = if decoder.has_alpha() { into_rgb(pixels, [0, 1, 2]) } else { pixels };
    Ok(Rgb { width, height, pixels })
}

static SHOOTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Takes a screenshot, skipping the press while one is still saving, and announces a failure.
pub(crate) async fn take_screenshot(app: &App, game_id: Option<&str>) -> Result<(), String> {
    if SHOOTING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        log::debug!("capture: a screenshot is already being saved, so this press was skipped");
        tell(app, CaptureEvent::Busy);
        return Ok(());
    }
    let outcome = take_screenshot_inner(app, game_id).await;
    SHOOTING.store(false, std::sync::atomic::Ordering::Release);
    if let Err(error) = &outcome {
        tell(app, CaptureEvent::Failed(error.clone()));
    }
    outcome
}

// Captures the game window and saves it with its thumbnail into the game's capture folder.
async fn take_screenshot_inner(app: &App, game_id: Option<&str>) -> Result<(), String> {
    let Some(raw_hwnd) = super::windows::game_hwnd().map(|h| h as i64) else {
        return Err("No game is running.".into());
    };

    let state = app.backend();
    let game_id = game_id
        .filter(|id| crate::backend::library::game_profiles::is_known_game_id(id))
        .map(str::to_string)
        .unwrap_or_else(|| state.overlay.capture_game_id());
    let format = state.config.get("behavior.overlayShotFormat").as_str().unwrap_or("png").to_string();
    let quality = state
        .config
        .get("behavior.overlayShotQuality")
        .as_str()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(90)
        .clamp(40, 100);

    let root = super::capture_dir(app);
    let directory = root.join(game_folder(&game_id));
    if let Err(e) = std::fs::create_dir_all(&directory) {
        return Err(save_error("Could not create the captures folder", &directory, &e));
    }

    let extension = if format == "jpeg" { "jpg" } else { "png" };
    let path: PathBuf = capture_path(&directory, &game_id, extension);

    let thumb = thumb_path(&root, &path);
    let outcome = host::spawn_blocking({
        let path = path.clone();
        move || -> Result<(), String> {
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED)
            };
            let frame = capture_window(HWND(raw_hwnd as *mut core::ffi::c_void))?;
            let image = frame_to_rgb(frame)?;
            encode(&image, &path, &format, quality)?;
            if let Err(e) = write_thumbnail(&image, &thumb) {
                log::debug!("capture: no screenshot thumbnail: {e}");
            }
            Ok(())
        }
    })
    .await
    .map_err(|e| format!("the screenshot task failed: {e}"))?;

    match outcome {
        Ok(()) => {
            log::info!("capture: saved {}", path.display());
            let item = capture_entry(&root, &path, None);
            tell(app, CaptureEvent::Saved { path: path.to_string_lossy().to_string(), item });
            Ok(())
        }
        Err(e) => {
            log::warn!("capture: {e}");
            Err(e)
        }
    }
}

// ------------ Copying Captures ------------
// Puts captures on the Windows clipboard as files, which Explorer and chat apps paste. A lone screenshot also goes on
// as a picture, and as its own PNG bytes when it is a PNG, for apps that paste images.

const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const DROP_HEADER: u32 = 20;
const OPEN_TRIES: usize = 10;
const OPEN_PAUSE: Duration = Duration::from_millis(20);

// ------------ The Formats ------------
// The file list is a DROPFILES header and the wide paths, each ending in a zero, with one more zero after the last.
// The picture is a bottom-up 24-bit DIB, each row padded to four bytes.

// Builds the clipboard file list Explorer pastes from the given paths.
fn drop_list(names: &[String]) -> Vec<u8> {
    let mut out = DROP_HEADER.to_le_bytes().to_vec();
    for field in [0i32, 0, 0, 1] {
        out.extend(field.to_le_bytes());
    }
    for unit in names.iter().flat_map(|name| name.encode_utf16().chain([0])).chain([0]) {
        out.extend(unit.to_le_bytes());
    }
    out
}

// Encodes the image as a bottom-up 24-bit DIB with rows padded to four bytes.
fn dib(image: &Rgb) -> Vec<u8> {
    let (width, height) = (image.width, image.height);
    let row = width as usize * 3;
    let stride = (row + 3) & !3;
    let mut out = Vec::with_capacity(40 + stride * height as usize);
    out.extend(40u32.to_le_bytes());
    out.extend((width as i32).to_le_bytes());
    out.extend((height as i32).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(24u16.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(((stride * height as usize) as u32).to_le_bytes());
    out.extend([0u8; 16]);
    for line in image.pixels.chunks_exact(row.max(1)).rev() {
        for pixel in line.as_chunks::<3>().0 {
            out.extend([pixel[2], pixel[1], pixel[0]]);
        }
        out.resize(out.len() + stride - row, 0);
    }
    out
}

// Returns the id Windows gives a named clipboard format, or zero when it refuses.
fn registered(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

// Reads a screenshot as a DIB picture, adding its own bytes too when it is a PNG.
fn picture(path: &Path) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let bytes = std::fs::read(path).map_err(|e| fs_util::fmt_io("Could not read the screenshot", &e))?;
    let image = rgb_of_bytes(&bytes).map_err(|e| format!("Could not read the screenshot: {e}"))?;
    let mut formats = vec![(CF_DIB, dib(&image))];
    let png = registered("PNG");
    if png != 0 && bytes.starts_with(b"\x89PNG") {
        formats.push((png, bytes));
    }
    Ok(formats)
}

// ------------ The Clipboard ------------
// The clipboard is opened with a few short retries while another app holds it, emptied, and given every format; a
// block Windows does not take is freed again.

// Hands one format's bytes to the open clipboard, freeing the block if Windows refuses it.
fn give(format: u32, bytes: &[u8]) -> bool {
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) };
    if global.is_null() {
        return false;
    }
    let held = unsafe { GlobalLock(global) } as *mut u8;
    if held.is_null() {
        unsafe { GlobalFree(global) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), held, bytes.len());
        GlobalUnlock(global);
    }
    let given = !unsafe { SetClipboardData(format, global) }.is_null();
    if !given {
        unsafe { GlobalFree(global) };
    }
    given
}

// Opens the clipboard with a few short retries, empties it and puts every format on it.
fn hand_over(formats: &[(u32, Vec<u8>)]) -> Result<(), String> {
    let opened = (0..OPEN_TRIES).any(|attempt| {
        if attempt > 0 {
            std::thread::sleep(OPEN_PAUSE);
        }
        unsafe { OpenClipboard(std::ptr::null_mut()) != 0 }
    });
    if !opened {
        return Err("Another app is using the clipboard. Try again in a moment.".to_string());
    }
    let placed = unsafe { EmptyClipboard() != 0 } && formats.iter().all(|(format, bytes)| give(*format, bytes));
    unsafe { CloseClipboard() };
    placed.then_some(()).ok_or_else(|| "Windows would not take the copy.".to_string())
}

// Puts the files on the clipboard, adding the picture when it is a single screenshot.
fn place(files: &[PathBuf]) -> Result<(), String> {
    let names: Vec<String> = files.iter().map(|path| fs_util::plain_path(path)).collect();
    let mut formats = vec![(CF_HDROP, drop_list(&names))];
    if let [one] = files {
        if capture_kind(one) == Some("screenshot") {
            match picture(one) {
                Ok(picture) => formats.extend(picture),
                Err(e) => log::debug!("capture: copied {} as a file only: {e}", one.display()),
            }
        }
    }
    hand_over(&formats)
}

// Copies the given captures to the clipboard, refusing paths outside the captures folder.
pub(crate) async fn copy_captures(app: &App, given: Vec<String>) -> Result<(), String> {
    if given.is_empty() {
        return Err("No file was given.".into());
    }
    let mut files = Vec::with_capacity(given.len());
    for raw in &given {
        match inside_capture_dir(app, raw) {
            Some(Located::Present(path)) => files.push(path),
            Some(Located::Missing(_)) => return Err(missing(app, raw)),
            None => return Err("That file is not in the captures folder.".into()),
        }
    }
    host::spawn_blocking(move || place(&files)).await.map_err(|e| format!("the copy task failed: {e}"))?
}

// ------------ Window Frame Grab ------------
// Sets up Direct3D and grabs a single frame from the game window, cropped to the visible game area. The recorder
// uses the same device and capture item setup.

pub(in crate::backend::overlay) struct Device {
    pub(in crate::backend::overlay) device: ID3D11Device,
    pub(in crate::backend::overlay) context: ID3D11DeviceContext,
    pub(in crate::backend::overlay) winrt: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
}

// Creates a hardware Direct3D device and its WinRT wrapper for capturing frames.
pub(in crate::backend::overlay) fn create_device(flags: D3D11_CREATE_DEVICE_FLAG) -> Result<Device, String> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;

    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| format!("could not create a Direct3D device: {e}"))?;

    let device = device.ok_or("Direct3D returned no device")?;
    let context = context.ok_or("Direct3D returned no context")?;

    let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("could not get the DXGI device: {e}"))?;
    let winrt = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|e| format!("could not wrap the Direct3D device: {e}"))?
        .cast()
        .map_err(|e| format!("could not cast the Direct3D device: {e}"))?;

    Ok(Device { device, context, winrt })
}

// Makes the capture item for a window and returns its size, refusing a window with no size.
pub(in crate::backend::overlay) fn window_item(
    hwnd: HWND,
    recording: bool,
) -> Result<(GraphicsCaptureItem, SizeInt32), String> {
    let (done, what) = if recording { ("recorded", "record") } else { ("captured", "capture") };
    let interop: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| format!("Windows would not provide the capture factory. {e}"))?;
    let item: GraphicsCaptureItem =
        unsafe { interop.CreateForWindow(hwnd) }.map_err(|e| format!("That window cannot be {done}. {e}"))?;
    let size = item.Size().map_err(|e| format!("could not read the window size: {e}"))?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(format!("The window has no size to {what}."));
    }
    Ok((item, size))
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend::overlay) struct Region {
    pub(in crate::backend::overlay) x: u32,
    pub(in crate::backend::overlay) y: u32,
    pub(in crate::backend::overlay) width: u32,
    pub(in crate::backend::overlay) height: u32,
}

// Finds where the client area sits inside the captured frame, or nothing when DWM cannot say.
pub(in crate::backend::overlay) fn client_region(hwnd: HWND) -> Option<Region> {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    let client = super::windows::client_rect(hwnd.0)?;
    let mut bounds = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let code = unsafe {
        DwmGetWindowAttribute(
            hwnd.0,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut bounds as *mut windows_sys::Win32::Foundation::RECT).cast(),
            std::mem::size_of::<windows_sys::Win32::Foundation::RECT>() as u32,
        )
    };
    if code < 0 {
        return None;
    }
    Some(Region {
        x: u32::try_from(client.x.checked_sub(bounds.left)?).ok()?,
        y: u32::try_from(client.y.checked_sub(bounds.top)?).ok()?,
        width: u32::try_from(client.width).ok()?,
        height: u32::try_from(client.height).ok()?,
    })
}

// Clips the wanted region to the frame, falling back to the whole frame when it falls outside.
pub(in crate::backend::overlay) fn visible_region(wanted: Option<Region>, width: u32, height: u32) -> Region {
    let full = Region { x: 0, y: 0, width, height };
    let Some(wanted) = wanted else {
        return full;
    };
    if wanted.x >= width || wanted.y >= height {
        return full;
    }
    let region = Region {
        x: wanted.x,
        y: wanted.y,
        width: wanted.width.min(width - wanted.x),
        height: wanted.height.min(height - wanted.y),
    };
    if region.width == 0 || region.height == 0 {
        full
    } else {
        region
    }
}

// Grabs one frame of the game window cropped to its client area, refusing exclusive fullscreen.
pub fn capture_window(hwnd: HWND) -> Result<Frame, String> {
    if !is_supported() {
        return Err("This version of Windows cannot capture a window.".to_string());
    }
    if super::windows::is_exclusive_fullscreen(hwnd.0) {
        return Err(
            "The game is in exclusive fullscreen, which Windows cannot capture. Switch it to Borderless or Windowed."
                .to_string(),
        );
    }

    let device = create_device(D3D11_CREATE_DEVICE_BGRA_SUPPORT)?;
    let (item, size) = window_item(hwnd, false)?;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device.winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        FRAME_POOL_DEPTH,
        size,
    )
    .map_err(|e| format!("could not create the capture pool: {e}"))?;

    let session = pool.CreateCaptureSession(&item).map_err(|e| format!("could not start capturing: {e}"))?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(false);
    let region = client_region(hwnd);
    session.StartCapture().map_err(|e| format!("could not start capturing: {e}"))?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(FRAME_TIMEOUT_MS);
    let frame = loop {
        if let Ok(frame) = pool.TryGetNextFrame() {
            break Some(frame);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    };

    let result = match frame {
        Some(frame) => read_frame(&device, &frame, region),
        None => Err("The game did not draw a frame in time. It may be paused or minimised.".to_string()),
    };

    let _ = session.Close();
    let _ = pool.Close();
    result
}

// Reaches the texture behind a captured frame and reads it back with its content size.
fn read_frame(
    device: &Device,
    frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    wanted: Option<Region>,
) -> Result<Frame, String> {
    let surface = frame.Surface().map_err(|e| format!("the frame had no surface: {e}"))?;
    let access: IDirect3DDxgiInterfaceAccess =
        surface.cast().map_err(|e| format!("could not reach the frame's texture: {e}"))?;
    let texture: ID3D11Texture2D =
        unsafe { access.GetInterface() }.map_err(|e| format!("could not reach the frame's texture: {e}"))?;
    let content = frame
        .ContentSize()
        .ok()
        .and_then(|size| Some((u32::try_from(size.Width).ok()?, u32::try_from(size.Height).ok()?)));
    read_texture(&device.device, &device.context, &texture, wanted, content)
}

// Copies a GPU texture back to memory and returns the visible region's BGRA pixels.
pub(in crate::backend::overlay) fn read_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    wanted: Option<Region>,
    content: Option<(u32, u32)>,
) -> Result<Frame, String> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        BindFlags: 0,
        MiscFlags: 0,
        ..desc
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
        .map_err(|e| format!("could not allocate a readback texture: {e}"))?;
    let staging = staging.ok_or("Direct3D returned no readback texture")?;

    unsafe { context.CopyResource(&staging, texture) };

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| format!("could not read the captured frame: {e}"))?;
    if mapped.pData.is_null() {
        unsafe { context.Unmap(&staging, 0) };
        return Err("Direct3D mapped no frame data".to_string());
    }

    let (content_width, content_height) =
        content.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((desc.Width, desc.Height));
    let region = visible_region(wanted, content_width.min(desc.Width), content_height.min(desc.Height));
    let width = region.width;
    let height = region.height;
    let row_bytes = (width * 4) as usize;
    let column_offset = (region.x * 4) as usize;
    let mut bgra = vec![0u8; row_bytes * height as usize];

    for row in 0..height as usize {
        let source = unsafe {
            std::slice::from_raw_parts(
                (mapped.pData as *const u8).add((region.y as usize + row) * mapped.RowPitch as usize + column_offset),
                row_bytes,
            )
        };
        bgra[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(source);
    }

    unsafe { context.Unmap(&staging, 0) };

    Ok(Frame { width, height, bgra })
}

// Packs four-byte pixels into three-byte RGB in place, taking the channels in the given order and dropping the fourth.
fn into_rgb(mut pixels: Vec<u8>, order: [usize; 3]) -> Vec<u8> {
    let count = pixels.len() / 4;
    for i in 0..count {
        let channels = order.map(|channel| pixels[i * 4 + channel]);
        pixels[i * 3..i * 3 + 3].copy_from_slice(&channels);
    }
    pixels.truncate(count * 3);
    pixels
}

// Turns a captured frame into an RGB image ready to encode.
pub(in crate::backend::overlay) fn frame_to_rgb(frame: Frame) -> Result<Rgb, String> {
    let Frame { width, height, bgra } = frame;
    let mut pixels = into_rgb(bgra, [2, 1, 0]);
    let wanted = width as usize * height as usize * 3;
    if pixels.len() < wanted {
        return Err("the captured frame was the wrong size".to_string());
    }
    pixels.truncate(wanted);
    Ok(Rgb { width, height, pixels })
}

// ------------ Capture Files And Gallery ------------
// How capture files are named and where they live, their preview images, the gallery's list newest first with its
// notes, and deleting a capture through the Recycle Bin.

// ------------ Names and Thumbnails ------------
// How capture files are named and where they live, plus the small preview images, including the background pass that fills in missing ones.

// Builds a capture file name from the game's prefix and the local date and time.
pub fn timestamped_name(game_id: &str, extension: &str) -> String {
    let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H-%M-%S").to_string();
    format!("{} {now}.{extension}", name_prefix(game_id))
}

// Gives the name prefix for a game, a safe slug for unknown ids or the default game id.
fn name_prefix(game_id: &str) -> String {
    if crate::backend::library::game_profiles::is_known_game_id(game_id) {
        return game_id.to_string();
    }
    let slug = crate::backend::system::fs_util::sanitize_folder_name(game_id).replace(' ', "_");
    if slug.is_empty() {
        crate::backend::library::game_profiles::DEFAULT_GAME_ID.to_string()
    } else {
        slug
    }
}

// Returns a free path in the folder for a new capture of the game.
pub(in crate::backend::overlay) fn capture_path(directory: &Path, game_id: &str, extension: &str) -> PathBuf {
    unique_path(directory, &timestamped_name(game_id, extension))
}

// Returns the path for the file name, adding a number in brackets when the name is taken.
pub(in crate::backend::overlay) fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (file_name.to_string(), String::new()),
    };
    for n in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", jiff::Timestamp::now().as_second()))
}

// Reads the moment a capture was taken from its file name, or nothing for other names.
fn taken_at_from_name(name: &str) -> Option<i64> {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let (_, rest) = stem.split_once(' ')?;
    let stamp = rest.get(..19)?;
    let naive = jiff::civil::DateTime::strptime("%Y-%m-%d %H-%M-%S", stamp).ok()?;
    crate::backend::local_timestamp(naive).map(|t| t.as_millisecond())
}

// Tells whether a file is a screenshot or a clip by its extension, or nothing otherwise.
fn capture_kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => "screenshot",
        "mp4" | "mkv" | "webm" => "clip",
        _ => return None,
    })
}

pub(in crate::backend::overlay) const THUMB_DIR: &str = ".thumbs";

// Returns a capture's thumbnail path, named from a hash of its path under the captures folder or else its full path.
pub(in crate::backend::overlay) fn thumb_path(root: &Path, capture: &Path) -> PathBuf {
    let named = key(root, capture).unwrap_or_else(|| capture.to_string_lossy().to_string());
    let hash = named
        .to_lowercase()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    root.join(THUMB_DIR).join(format!("{THUMB_PREFIX}{hash:016x}.jpg"))
}

const THUMB_PREFIX: &str = "t-";

// Returns a capture's thumbnail path, or nothing for files that are not captures.
fn capture_thumb(root: &Path, capture: &Path) -> Option<PathBuf> {
    capture_kind(capture).map(|_| thumb_path(root, capture))
}

const THUMB_WIDTH: u32 = 480;
const THUMB_QUALITY: u8 = 80;

// Marks the folder hidden in Explorer, leaving it alone when it already is.
pub(in crate::backend) fn hide_dir(dir: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES,
    };
    let wide = crate::backend::system::process::wide_path(dir);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_HIDDEN != 0 {
        return;
    }
    if unsafe { SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN) } == 0 {
        log::debug!("capture: could not hide {}", dir.display());
    }
}

// Scales a size down to the thumbnail width, keeping small images as they are.
fn thumb_size(width: u32, height: u32) -> (u32, u32) {
    if width <= THUMB_WIDTH {
        return (width, height);
    }
    let scaled = (height as u64 * THUMB_WIDTH as u64 / width as u64).max(1) as u32;
    (THUMB_WIDTH, scaled)
}

// Writes a small JPEG thumbnail of the image, replacing the old one only once it is whole.
pub(in crate::backend::overlay) fn write_thumbnail(image: &Rgb, dest: &Path) -> Result<(), String> {
    let (thumb_width, thumb_height) = thumb_size(image.width, image.height);
    let scaled;
    let small = if thumb_width < image.width {
        scaled = shrink(image, thumb_width, thumb_height);
        &scaled
    } else {
        image
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not create the thumbnail folder", &e))?;
        hide_dir(parent);
    }
    let tmp = PathBuf::from(format!("{}.tmp", dest.display()));
    let written = (|| {
        std::fs::File::create(&tmp)
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not write the thumbnail", &e))?;
        write_jpeg(small, &tmp, THUMB_QUALITY).map_err(|e| format!("Could not encode the thumbnail: {e}"))?;
        crate::backend::system::fs_util::finalize_replace(&tmp, dest)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

const BACKFILL_BATCH: usize = 200;
const BACKFILL_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);

static BACKFILLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static BACKFILL_FAILED: parking_lot::Mutex<Option<std::collections::HashSet<PathBuf>>> = parking_lot::Mutex::new(None);

// Tells whether a thumbnail can be made for the capture and has not failed before.
fn can_backfill(capture: &Path) -> bool {
    capture_kind(capture).is_some() && !BACKFILL_FAILED.lock().as_ref().is_some_and(|failed| failed.contains(capture))
}

// Returns where a missing thumbnail should be made, or nothing when none is needed.
fn backfill_target(root: &Path, capture: &Path, has_thumb: bool) -> Option<PathBuf> {
    (!has_thumb && can_backfill(capture)).then(|| capture_thumb(root, capture)).flatten()
}

// Makes one missing thumbnail from a screenshot or a clip's frame, doing nothing if it exists.
fn backfill_one(capture: &Path, thumb: &Path) -> Result<(), String> {
    if thumb.is_file() || !capture.is_file() {
        return Ok(());
    }
    if capture_kind(capture) == Some("clip") {
        let frame = super::recorder::clip_frame(capture)?;
        return write_thumbnail(&frame_to_rgb(frame)?, thumb);
    }
    write_thumbnail(&read_rgb(capture)?, thumb)
}

// Shrinks an RGB image by averaging, for each output pixel, the whole block of source pixels it covers.
fn shrink(image: &Rgb, width: u32, height: u32) -> Rgb {
    let span = |at: u32, ratio: f32, size: u32| {
        let from = at as f32 * ratio;
        let start = (from.ceil() as u32).min(size - 1);
        (start, ((from + ratio).ceil() as u32).clamp(start + 1, size))
    };
    let x_ratio = image.width as f32 / width as f32;
    let y_ratio = image.height as f32 / height as f32;
    let columns: Vec<(u32, u32)> = (0..width).map(|x| span(x, x_ratio, image.width)).collect();
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        let (top, bottom) = span(y, y_ratio, image.height);
        for &(left, right) in &columns {
            let mut sum = [0u64; 3];
            for row in top..bottom {
                let start = (row as usize * image.width as usize + left as usize) * 3;
                let end = start + (right - left) as usize * 3;
                for pixel in image.pixels[start..end].as_chunks::<3>().0 {
                    (0..3).for_each(|channel| sum[channel] += u64::from(pixel[channel]));
                }
            }
            let count = u64::from(right - left) * u64::from(bottom - top);
            pixels.extend(sum.map(|total| ((total + count / 2) / count).min(255) as u8));
        }
    }
    Rgb { width, height, pixels }
}

// Reads a picture file as RGB by its content, a WebP in Rust and anything else through Windows Imaging.
fn read_rgb(path: &Path) -> Result<Rgb, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut head = Vec::with_capacity(12);
    (&mut file).take(12).read_to_end(&mut head).map_err(|e| e.to_string())?;
    if is_webp(&head) {
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        return webp_rgb(std::io::BufReader::new(file));
    }
    drop(file);
    let wide = crate::backend::system::process::wide_path(path);
    with_com(|| unsafe {
        let factory = imaging()?;
        let name = PCWSTR(wide.as_ptr());
        let decoder = factory.CreateDecoderFromFilename(name, None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        decoded_rgb(&factory, &decoder)
    })
    .map_err(|e| e.to_string())
}

// Reads a picture held in memory as RGB by its content, a WebP in Rust and anything else through Windows Imaging.
fn rgb_of_bytes(bytes: &[u8]) -> Result<Rgb, String> {
    if is_webp(bytes) {
        return webp_rgb(std::io::Cursor::new(bytes));
    }
    with_com(|| unsafe {
        let factory = imaging()?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        decoded_rgb(&factory, &decoder)
    })
    .map_err(|e| e.to_string())
}

// Makes the thumbnail of a capture saved outside the recorder, such as a saved replay or a trimmed clip.
pub(in crate::backend::overlay) fn make_thumbnail(root: &Path, capture: &Path) -> Result<(), String> {
    let thumb = capture_thumb(root, capture).ok_or("not a capture")?;
    backfill_one(capture, &thumb)
}

// Makes every missing thumbnail on a low-priority thread in batches, telling the gallery after each batch.
fn backfill_thumbs(app: App, missing: Vec<(PathBuf, PathBuf)>) {
    use std::sync::atomic::Ordering;
    if missing.is_empty() || BACKFILLING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("capture-thumbs".into()).spawn(move || {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        let mut made = 0usize;
        for batch in missing.chunks(BACKFILL_BATCH) {
            let mut batch_made = 0usize;
            for (capture, thumb) in batch {
                if capture_kind(capture) == Some("clip") && recording_path(&app).is_some() {
                    continue;
                }
                match backfill_one(capture, thumb) {
                    Ok(()) => batch_made += 1,
                    Err(e) => {
                        log::debug!("capture: no thumbnail for {}: {e}", capture.display());
                        BACKFILL_FAILED.lock().get_or_insert_with(Default::default).insert(capture.clone());
                    }
                }
                std::thread::sleep(BACKFILL_PAUSE);
            }
            made += batch_made;
            if batch_made > 0 {
                tell(&app, CaptureEvent::ThumbsReady);
            }
        }
        log::debug!("capture: made {made} capture thumbnail(s)");
        BACKFILLING.store(false, Ordering::Release);
    });
    if let Err(e) = spawned {
        log::warn!("capture: could not start making thumbnails: {e}");
        BACKFILLING.store(false, Ordering::Release);
    }
}

// Returns the folder name for a game's captures, its display name when known.
pub(in crate::backend) fn game_folder(game_id: &str) -> String {
    if crate::backend::library::game_profiles::is_known_game_id(game_id) {
        let pretty = crate::backend::system::fs_util::sanitize_folder_name(
            crate::backend::library::game_profiles::display_name(crate::backend::library::game_profiles::profile(
                game_id,
            )),
        );
        if !pretty.is_empty() {
            return pretty;
        }
    }
    let slug = crate::backend::system::fs_util::sanitize_folder_name(game_id);
    if slug.is_empty() {
        crate::backend::library::game_profiles::DEFAULT_GAME_ID.to_string()
    } else {
        slug
    }
}

// Reads the game id from a capture's file name, when it starts with a known one.
fn game_id_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let slug = name.split(' ').next()?;
    crate::backend::library::game_profiles::is_known_game_id(slug).then(|| slug.to_string())
}

// Builds the message shown when Windows blocks saving to the capture folder.
pub(in crate::backend::overlay) fn blocked_message(folder: &Path) -> String {
    format!(
        "Windows blocked Peebify from saving to {}. If Controlled folder access is on, check its settings or choose \
         another captures folder in Peebify",
        folder.display()
    )
}

// Builds a save error, naming Controlled folder access when Windows denied access.
pub(in crate::backend::overlay) fn save_error(context: &str, folder: &Path, e: &std::io::Error) -> String {
    if crate::backend::system::fs_util::is_access_denied(e) {
        blocked_message(folder)
    } else {
        crate::backend::system::fs_util::fmt_io(context, e)
    }
}

// ------------ Capture Gallery ------------
// Lists everything in the captures folder newest first with its notes (favourite, clip length), finds a capture again
// safely when you show, copy or delete it, and opens a game's screenshot folder.

// Adds every non-empty screenshot and clip in one folder to the list.
fn collect_captures(dir: &Path, out: &mut Vec<(std::time::SystemTime, PathBuf, u64, bool)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(kind) = capture_kind(&path) else {
            continue;
        };
        let clip = kind == "clip";
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        out.push((modified, path, meta.len(), clip));
    }
}

// Gathers captures from the root folder and its game folders, skipping hidden dot folders.
fn walk_captures(root: &Path) -> Vec<(std::time::SystemTime, PathBuf, u64, bool)> {
    let mut entries: Vec<(std::time::SystemTime, PathBuf, u64, bool)> = Vec::new();
    collect_captures(root, &mut entries);
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        collect_captures(&entry.path(), &mut entries);
    }
    entries
}

// Returns when a capture was taken, from its name or else its modified time.
fn taken_at_ms(path: &Path, modified: std::time::SystemTime) -> i64 {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(taken_at_from_name)
        .unwrap_or_else(|| jiff::Timestamp::try_from(modified).map_or(0, |t| t.as_millisecond()))
}

// Sorts captures by when they were taken, newest first, and keeps at most the given number.
fn newest_first(
    entries: Vec<(std::time::SystemTime, PathBuf, u64, bool)>,
    max: usize,
) -> Vec<(i64, PathBuf, u64, bool)> {
    let mut dated: Vec<(i64, PathBuf, u64, bool)> = entries
        .into_iter()
        .map(|(modified, path, size, clip)| (taken_at_ms(&path, modified), path, size, clip))
        .collect();
    dated.sort_by_key(|(taken, _, _, _)| std::cmp::Reverse(*taken));
    dated.truncate(max);
    dated
}

const MAX_LISTED: usize = 5000;
const GAME_FOLDERS_FOR: std::time::Duration = std::time::Duration::from_secs(600);
const PRUNE_AFTER: std::time::Duration = std::time::Duration::from_secs(3600);

type GameFolders = (std::time::Instant, Vec<(String, PathBuf)>);

static GAME_FOLDERS: parking_lot::Mutex<Option<GameFolders>> = parking_lot::Mutex::new(None);

// Returns the screenshot folders the installed games keep in their own folders, found again every ten minutes.
fn game_screenshot_folders(app: &App) -> Vec<(String, PathBuf)> {
    let mut held = GAME_FOLDERS.lock();
    if let Some((_, folders)) = held.as_ref().filter(|(at, _)| at.elapsed() < GAME_FOLDERS_FOR) {
        return folders.clone();
    }
    let config = &app.backend().config;
    let mut folders = Vec::new();
    for id in crate::backend::library::game_profiles::GAME_IDS {
        let Some(game_path) = config.get(&format!("games.{id}.gamePath")).as_str().map(str::to_string) else {
            continue;
        };
        if game_path.is_empty() {
            continue;
        }
        for folder in crate::backend::library::file_ops::player_folders(Path::new(&game_path)) {
            folders.push((id.to_string(), folder));
        }
    }
    *held = Some((std::time::Instant::now(), folders.clone()));
    folders
}

// Gathers the screenshots the games saved in their own folders, with the game each belongs to.
fn walk_game_folders(folders: &[(String, PathBuf)]) -> Vec<(std::time::SystemTime, PathBuf, u64, bool, String)> {
    let mut found = Vec::new();
    for (game_id, folder) in folders {
        let mut entries = Vec::new();
        collect_captures(folder, &mut entries);
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir() && !kind.is_symlink()) {
                collect_captures(&entry.path(), &mut entries);
            }
        }
        found.extend(
            entries
                .into_iter()
                .filter(|(_, _, _, clip)| !clip)
                .map(|(modified, path, size, clip)| (modified, path, size, clip, game_id.clone())),
        );
    }
    found
}

// Deletes unused thumbnails from the hidden folder, sparing any made in the last hour for a capture still saving.
fn prune_thumbs(root: &Path, wanted: &std::collections::HashSet<std::ffi::OsString>) {
    for entry in std::fs::read_dir(root.join(THUMB_DIR)).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if wanted.contains(&name) || !is_thumb_name(&name.to_string_lossy()) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age >= PRUNE_AFTER));
        if old && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => log::debug!("capture: removed the unused thumbnail {}", name.to_string_lossy()),
                Err(e) => log::debug!("capture: could not remove the unused thumbnail: {e}"),
            }
        }
    }
}

// Tells whether a file in the hidden folder is a thumbnail Peebify made, now or under an older naming.
fn is_thumb_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let made = lower.starts_with(THUMB_PREFIX) || lower.starts_with("pending-") || lower.starts_with("shot-");
    made && (lower.ends_with(".jpg") || lower.ends_with(".jpg.tmp"))
}

// Builds the listing entry of one capture, the shape the gallery reads.
fn entry(
    taken: i64,
    path: &Path,
    size: u64,
    clip: bool,
    thumb: Option<PathBuf>,
    notes: (bool, Option<u64>),
    (game, read_only): (Option<String>, bool),
) -> MediaItem {
    MediaItem {
        path: path.to_string_lossy().to_string(),
        kind: if clip { MediaKind::Clip } else { MediaKind::Screenshot },
        game_id: game.filter(|game| !game.is_empty()),
        name: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        size_bytes: size as f64,
        taken_at: jiff::Timestamp::from_millisecond(taken).map_or(0.0, |at| at.as_millisecond() as f64),
        thumb_path: thumb.map(|t| t.to_string_lossy().to_string()),
        favourite: notes.0,
        duration_ms: notes.1.filter(|ms| *ms > 0).map(|ms| ms as f64),
        read_only,
    }
}

// Builds the listing entry of a capture just saved, so the gallery can add it without reading the folder again.
pub(in crate::backend::overlay) fn capture_entry(
    root: &Path,
    path: &Path,
    duration_ms: Option<u64>,
) -> Option<MediaItem> {
    let meta = std::fs::metadata(path).ok()?;
    let clip = capture_kind(path)? == "clip";
    let taken = taken_at_ms(path, meta.modified().ok()?);
    let thumb = capture_thumb(root, path).filter(|thumb| thumb.is_file());
    let notes = (false, duration_ms.filter(|ms| *ms > 0));
    Some(entry(taken, path, meta.len(), clip, thumb, notes, (game_id_of(path), false)))
}

// Lists captures and the games' own screenshots newest first, tidies unused thumbnails and makes missing ones.
pub(crate) async fn list_captures(app: &App) -> Result<CaptureList, String> {
    let directory = super::capture_dir(app);

    let root = directory.clone();
    let app = app.clone();
    let listing = host::spawn_blocking(move || {
        let mut found = walk_captures(&root);
        let total = found.len();
        let theirs = walk_game_folders(&game_screenshot_folders(&app));
        let owners: std::collections::HashMap<PathBuf, String> =
            theirs.iter().map(|(_, path, _, _, game)| (path.clone(), game.clone())).collect();
        found.extend(theirs.into_iter().map(|(modified, path, size, clip, _)| (modified, path, size, clip)));
        let listed = newest_first(found, MAX_LISTED);
        let whole = total + owners.len() <= MAX_LISTED;
        let thumbs: std::collections::HashSet<std::ffi::OsString> = std::fs::read_dir(root.join(THUMB_DIR))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        let keys: Vec<Option<String>> = listed.iter().map(|(_, path, _, _)| key(&root, path)).collect();
        let clips: Vec<(&str, &Path)> = listed
            .iter()
            .zip(&keys)
            .filter(|((_, _, _, clip), _)| *clip)
            .filter_map(|((_, path, _, _), key)| Some((key.as_deref()?, path.as_path())))
            .collect();
        let notes = Notes::listed(&root, &clips, whole);
        let mut missing = Vec::new();
        let mut wanted = std::collections::HashSet::new();
        let captures = listed
            .iter()
            .zip(&keys)
            .map(|((taken, path, size, clip), key)| {
                let thumb_name = capture_thumb(&root, path);
                if let Some(name) = thumb_name.as_deref().and_then(Path::file_name) {
                    wanted.insert(name.to_os_string());
                }
                let has_thumb =
                    thumb_name.as_deref().and_then(Path::file_name).is_some_and(|name| thumbs.contains(name));
                let thumb = thumb_name.filter(|_| has_thumb);
                if let Some(dest) = backfill_target(&root, path, has_thumb) {
                    missing.push((path.clone(), dest));
                }
                let owner = owners.get(path);
                let noted = (
                    key.as_deref().is_some_and(|key| notes.favourite(key)),
                    key.as_deref().and_then(|key| notes.length(key)),
                );
                let game = owner.cloned().or_else(|| game_id_of(path));
                entry(*taken, path, *size, *clip, thumb, noted, (game, owner.is_some()))
            })
            .collect::<Vec<MediaItem>>();
        if whole {
            prune_thumbs(&root, &wanted);
        }
        backfill_thumbs(app, missing);
        (captures, !whole)
    })
    .await
    .map_err(|e| format!("the capture listing failed: {e}"))?;

    Ok(CaptureList { items: listing.0, folder: directory.to_string_lossy().to_string(), truncated: listing.1 })
}

#[derive(Debug, PartialEq, Eq)]
enum Located {
    Present(PathBuf),
    Missing(PathBuf),
}

// Finds a given path inside the captures folder, or nothing when it points elsewhere.
fn inside_capture_dir(app: &App, raw: &str) -> Option<Located> {
    let configured = super::capture_dir(app);
    if !lexically_local_to(&configured, raw) {
        return None;
    }
    let directory = configured.canonicalize().ok()?;
    locate_capture(&directory, Path::new(raw))
}

// Tells whether a network path stays under the configured captures folder before touching it.
fn lexically_local_to(configured: &Path, raw: &str) -> bool {
    let raw = fs_util::normalize_path(raw);
    if !raw.starts_with(r"\\") {
        return true;
    }
    let dir = fs_util::normalize_path(&configured.to_string_lossy());
    !dir.is_empty() && raw.starts_with(&format!("{dir}\\"))
}

// Resolves a capture path under the root, telling a present file from one already gone.
fn locate_capture(root: &Path, raw: &Path) -> Option<Located> {
    use std::path::Component;
    if !raw.is_absolute()
        || capture_kind(raw).is_none()
        || raw.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    match raw.canonicalize() {
        Ok(path) => (path.starts_with(root) && capture_kind(&path).is_some()).then_some(Located::Present(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut tail = Vec::new();
            let mut base = raw;
            let resolved = loop {
                tail.push(base.file_name()?);
                base = base.parent()?;
                if let Ok(dir) = base.canonicalize() {
                    break dir;
                }
            };
            let path = tail.iter().rev().fold(resolved, |path, part| path.join(part));
            path.starts_with(root).then_some(Located::Missing(path))
        }
        Err(_) => None,
    }
}

const MISSING_MSG: &str = "That capture no longer exists. It may have been moved or deleted.";

// Announces that a capture is gone so the gallery and overlay drop it.
fn emit_deleted(app: &App, raw: &str) {
    tell(app, CaptureEvent::Deleted(raw.to_string()));
}

// Announces a vanished capture and returns the missing error for it.
fn missing(app: &App, raw: &str) -> String {
    emit_deleted(app, raw);
    MISSING_MSG.to_string()
}

// Cuts a saved clip between two times into a new file beside it, without re-encoding, and announces the new clip.
pub(crate) async fn trim_capture(app: &App, raw: String, start: u64, end: u64) -> Result<(), String> {
    if raw.is_empty() {
        return Err("No file was given.".into());
    }
    let path = match inside_capture_dir(app, &raw) {
        Some(Located::Present(path)) if capture_kind(&path) == Some("clip") => path,
        _ => return Err("That clip is not in the captures folder.".into()),
    };
    let root = super::capture_dir(app);
    let cut = host::spawn_blocking(move || {
        let made = super::recorder::trim_clip(&path, start, end)?;
        if let Err(e) = make_thumbnail(&root, &made) {
            log::debug!("capture: no thumbnail for the cut clip: {e}");
        }
        Ok::<PathBuf, String>(made)
    })
    .await
    .map_err(|e| format!("the cut stopped: {e}"))?;
    match cut {
        Ok(made) => {
            log::info!("capture: cut {} into {}", raw, made.display());
            let item = capture_entry(&super::capture_dir(app), &made, Some(end.saturating_sub(start)));
            tell(app, CaptureEvent::Added(item));
            Ok(())
        }
        Err(e) => {
            log::warn!("capture: {e}");
            Err(e)
        }
    }
}

// Sends a capture to the Recycle Bin with its thumbnail and notes, never deleting it for good.
pub(crate) async fn delete_capture(app: &App, raw: String) -> Result<(), String> {
    if raw.is_empty() {
        return Err("No file was given.".into());
    }
    let raw = raw.as_str();
    let root = super::capture_dir(app);
    let path = match inside_capture_dir(app, raw) {
        Some(Located::Present(path)) => path,
        Some(Located::Missing(path)) => {
            if let Some(thumb) = capture_thumb(&root, &path) {
                let _ = std::fs::remove_file(thumb);
            }
            forget(&root, Path::new(raw));
            log::info!("capture: {} was already gone", path.display());
            emit_deleted(app, raw);
            return Ok(());
        }
        None => return Err("That file is not in the captures folder.".into()),
    };
    let thumb = capture_thumb(&root, &path);
    let target = path.clone();
    let stopped = || RecycleError::Io(std::io::Error::other("the delete task stopped"));
    let recycled = host::spawn_blocking(move || {
        std::thread::spawn(move || recycle_file(&target)).join().unwrap_or_else(|_| Err(stopped()))
    })
    .await
    .unwrap_or_else(|_| Err(stopped()));
    match recycled {
        Ok(()) => {
            if let Some(thumb) = thumb {
                let _ = std::fs::remove_file(thumb);
            }
            forget(&root, Path::new(raw));
            log::info!("capture: moved {} to the Recycle Bin", path.display());
            emit_deleted(app, raw);
            Ok(())
        }
        Err(RecycleError::NotRecyclable) => {
            log::warn!("capture: kept {}, it cannot go to the Recycle Bin", path.display());
            Err(NOT_RECYCLABLE_MSG.to_string())
        }
        Err(RecycleError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(thumb) = thumb {
                let _ = std::fs::remove_file(thumb);
            }
            forget(&root, Path::new(raw));
            emit_deleted(app, raw);
            Ok(())
        }
        Err(RecycleError::Io(e)) => Err(crate::backend::system::fs_util::fmt_io("Could not delete that capture", &e)),
    }
}

// Opens the game's capture folder, or the captures root when the game has none yet.
pub(crate) fn open_screenshot_folder(app: &App, game_id: &str) -> Result<(), String> {
    let game_id = Some(game_id)
        .filter(|id| crate::backend::library::game_profiles::is_known_game_id(id))
        .map(str::to_string)
        .unwrap_or_else(|| crate::backend::active_game_id(app));
    let root = super::capture_dir(app);
    let per_game = root.join(game_folder(&game_id));
    let dir = if per_game.is_dir() { per_game } else { root };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Err(format!("Could not open that folder: {e}"));
    }
    crate::backend::system::fs_util::dialog::open_folder(&dir)
}

// ------------ Recycle Bin Delete ------------
// Deleting a capture or a mod sends it to the Recycle Bin through the Windows shell, and refuses to delete it for good
// if the bin cannot take it.
const NOT_RECYCLABLE_MSG: &str = "This capture can't go to the Recycle Bin (it may be too large for it, or this drive has none), so it was not deleted.";

pub(in crate::backend) enum RecycleError {
    NotRecyclable,
    Io(std::io::Error),
}

#[windows_core::implement(IFileOperationProgressSink)]
struct RecycleOnly {
    refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

macro_rules! accept_all {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(fn $name(&self, $($arg: $ty),*) -> windows::core::Result<()> {
            Ok(())
        })*
    };
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for RecycleOnly_Impl {
    accept_all! {
        StartOperations();
        FinishOperations(_hr: HRESULT);
        PreRenameItem(_flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostRenameItem(_flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreMoveItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostMoveItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreCopyItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostCopyItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PostDeleteItem(_flags: u32, _item: Ref<'_, IShellItem>, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreNewItem(_flags: u32, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostNewItem(_flags: u32, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _template: &PCWSTR, _attributes: u32, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        UpdateProgress(_total: u32, _done: u32);
        ResetTimer();
        PauseTimer();
        ResumeTimer();
    }
    // Stops the delete when the shell would remove the file for good instead of recycling it.
    fn PreDeleteItem(&self, flags: u32, _item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        use windows::Win32::UI::Shell::TSF_DELETE_RECYCLE_IF_POSSIBLE;
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.refused.store(true, std::sync::atomic::Ordering::Relaxed);
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        Ok(())
    }
}

// Turns a shell error into an IO error, keeping the Windows error code when it has one.
fn shell_io_error(e: windows::core::Error) -> std::io::Error {
    let code = e.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        return std::io::Error::from_raw_os_error((code & 0xFFFF) as i32);
    }
    std::io::Error::other(e)
}

// Moves a file to the Recycle Bin, refusing anything that is not a file.
fn recycle_file(path: &Path) -> Result<(), RecycleError> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(RecycleError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "That path is not a file.",
            )))
        }
        Err(e) => return Err(RecycleError::Io(e)),
    }
    recycle_item(path)
}

// Moves a plain folder to the Recycle Bin on its own thread, refusing links, junctions and anything else.
pub(in crate::backend) async fn recycle_folder(path: PathBuf) -> Result<(), RecycleError> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let stopped = || RecycleError::Io(std::io::Error::other("the delete task stopped"));
    host::spawn_blocking(move || {
        std::thread::spawn(move || {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
                Ok(_) => {
                    return Err(RecycleError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "That path is not a plain folder.",
                    )))
                }
                Err(e) => return Err(RecycleError::Io(e)),
            }
            recycle_item(&path)
        })
        .join()
        .unwrap_or_else(|_| Err(stopped()))
    })
    .await
    .unwrap_or_else(|_| Err(stopped()))
}

// Starts COM on this thread for one shell recycle of an already checked path.
fn recycle_item(path: &Path) -> Result<(), RecycleError> {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if let Err(e) = init.ok() {
        return Err(RecycleError::Io(shell_io_error(e)));
    }
    let result = recycle_with_shell(path);
    unsafe { CoUninitialize() };
    result
}

// Asks the Windows shell to recycle the file and reports when the bin refused it.
fn recycle_with_shell(path: &Path) -> Result<(), RecycleError> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    use windows::Win32::UI::Shell::{
        FileOperation, IFileOperation, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
        FOF_ALLOWUNDO, FOF_NO_UI,
    };
    let io = |e: windows::core::Error| RecycleError::Io(shell_io_error(e));
    let wide = peebify_helpers::common::wide(&crate::backend::system::fs_util::plain_path(path));
    let refused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).map_err(io)?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(io)?;
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE).map_err(io)?;
        let sink: IFileOperationProgressSink = RecycleOnly { refused: refused.clone() }.into();
        op.DeleteItem(&item, &sink).map_err(io)?;
        let performed = op.PerformOperations();
        if refused.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(RecycleError::NotRecyclable);
        }
        performed.map_err(io)?;
        if op.GetAnyOperationsAborted().is_ok_and(|aborted| aborted.as_bool()) {
            return Err(RecycleError::Io(std::io::Error::other("The Recycle Bin move was cancelled")));
        }
    }
    Ok(())
}

// Shows a capture selected in Explorer, or reports it missing when it is gone.
pub(crate) fn reveal_capture(app: &App, raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("No file was given.".into());
    }
    let path = match inside_capture_dir(app, raw) {
        Some(Located::Present(path)) => path,
        Some(Located::Missing(_)) => return Err(missing(app, raw)),
        None => return Err("That file is not in the captures folder.".into()),
    };
    crate::backend::system::process::reveal(&path).map_err(|e| format!("Could not show that file: {e}"))
}

// ------------ Keeping Clips ------------
// "Keep clips" sends older clips to the Recycle Bin: those past 30 days, or the oldest beyond 50 GB of clips. It only
// takes clips Peebify named, in the captures folder or its game folders, never favourites or the games' folders.

const KEEP_DAYS: u64 = 30;
const KEEP_BYTES: u64 = 50 * 1024 * 1024 * 1024;
const KEEP_FRESH: Duration = Duration::from_secs(600);
const KEEP_MAX_PER_RUN: usize = 200;
const REPARSE_POINT: u32 = 0x400;

static KEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    Forever,
    Days(u64),
    Bytes(u64),
}

struct KeepingRun;

impl Drop for KeepingRun {
    // Lets the next run start once this one ends, even when it ended early.
    fn drop(&mut self) {
        KEEPING.store(false, std::sync::atomic::Ordering::Release);
    }
}

// Reads the "Keep clips" choice, keeping every clip for a value it does not know.
fn keep_rule(value: &Value) -> Keep {
    match value.as_str() {
        Some("month") => Keep::Days(KEEP_DAYS),
        Some("size") => Keep::Bytes(KEEP_BYTES),
        _ => Keep::Forever,
    }
}

// Picks which clips the rule lets go, oldest first, from clips given as (taken ms, path, size) and the time now.
fn clips_to_let_go(rule: Keep, mut clips: Vec<(i64, PathBuf, u64)>, now_ms: i64) -> Vec<PathBuf> {
    clips.sort_by_key(|(taken, _, _)| std::cmp::Reverse(*taken));
    let gone: Vec<PathBuf> = match rule {
        Keep::Forever => Vec::new(),
        Keep::Days(days) => {
            let oldest = now_ms.saturating_sub((days * 24 * 3600 * 1000) as i64);
            clips.into_iter().filter(|(taken, _, _)| *taken < oldest).map(|(_, path, _)| path).collect()
        }
        Keep::Bytes(cap) => {
            let mut used = 0u64;
            let mut gone = Vec::new();
            for (_, path, size) in clips {
                used = used.saturating_add(size);
                if used > cap {
                    gone.push(path);
                }
            }
            gone
        }
    };
    gone.into_iter().rev().collect()
}

// Tells whether a clip carries a name Peebify gave it and sits in the captures folder or that game's folder in it.
fn peebify_clip(root: &Path, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let (Some(game_id), Some(parent)) = (game_id_of(path), path.parent()) else {
        return false;
    };
    let folder_ok = parent == root
        || parent.parent() == Some(root)
            && parent.file_name().is_some_and(|folder| folder.eq_ignore_ascii_case(game_folder(&game_id)));
    folder_ok && capture_kind(path) == Some("clip") && taken_at_from_name(name).is_some()
}

// Tells whether a listed clip may be let go: a plain file, not a link, under the captures folder and settled.
fn may_let_go(canonical_root: &Path, path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return false;
    }
    let settled = meta.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age >= KEEP_FRESH);
    settled && path.canonicalize().is_ok_and(|real| real.starts_with(canonical_root))
}

// Tells whether the captures folder is a drive root or shares a folder with a game's install, where nothing is let go.
fn unsafe_root(app: &App, canonical_root: &Path) -> bool {
    if canonical_root.parent().is_none() {
        return true;
    }
    let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
    let root = lower(canonical_root);
    let config = &app.backend().config;
    crate::backend::library::game_profiles::GAME_IDS.iter().any(|id| {
        let raw = config.get(&format!("games.{id}.gamePath"));
        let game = raw.as_str().filter(|path| !path.trim().is_empty()).map(|path| Path::new(path).canonicalize());
        let game = game.and_then(Result::ok).map(|game| lower(&game));
        game.is_some_and(|game| root.starts_with(&game) || game.starts_with(&root))
    })
}

// Reads the favourite keys in lower case, or nothing when the note exists but cannot be read, so nothing is let go.
fn favourites_for_keeping(root: &Path) -> Option<BTreeSet<String>> {
    let _held = WRITING.lock();
    let bytes = match std::fs::read(root.join(THUMB_DIR).join(FAVOURITES)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(BTreeSet::new()),
        Err(_) => return None,
    };
    let list: Vec<String> = serde_json::from_slice(&bytes).ok()?;
    Some(list.into_iter().map(|key| key.to_lowercase()).collect())
}

// Returns when a clip was made at the latest, from its name, modified and created times.
fn clip_time(path: &Path, meta: &std::fs::Metadata) -> i64 {
    let ms = |at: std::io::Result<std::time::SystemTime>| {
        at.ok().and_then(|at| jiff::Timestamp::try_from(at).ok()).map_or(i64::MIN, |t| t.as_millisecond())
    };
    let named = path.file_name().and_then(|name| name.to_str()).and_then(taken_at_from_name).unwrap_or(i64::MIN);
    named.max(ms(meta.modified())).max(ms(meta.created()))
}

// Sends the clips "Keep clips" lets go to the Recycle Bin on a low-priority thread, one run at a time.
pub(in crate::backend) fn keep_clips(app: &App) {
    use std::sync::atomic::Ordering;
    let rule = keep_rule(&app.backend().config.get("behavior.overlayKeepClips"));
    if rule == Keep::Forever || KEEPING.swap(true, Ordering::AcqRel) {
        return;
    }
    let run = KeepingRun;
    let (app, root) = (app.clone(), super::capture_dir(app));
    let started = std::thread::Builder::new().name("peebify-keep-clips".into()).spawn(move || {
        let _run = run;
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
            };
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        }
        let let_go = let_go_clips(&app, &root, rule);
        if let_go > 0 {
            log::info!("capture: keep clips sent {let_go} old clip(s) to the Recycle Bin");
        }
    });
    if let Err(e) = started {
        log::warn!("capture: keep clips could not start: {e}");
    }
}

// Recycles the clips the rule lets go, skipping favourites, and returns how many went.
fn let_go_clips(app: &App, root: &Path, rule: Keep) -> usize {
    let Ok(canonical_root) = root.canonicalize() else {
        return 0;
    };
    if unsafe_root(app, &canonical_root) {
        log::warn!("capture: keep clips skipped, the captures folder is a drive root or holds a game");
        return 0;
    }
    let Some(favourites) = favourites_for_keeping(root) else {
        log::warn!("capture: keep clips skipped, the favourites could not be read");
        return 0;
    };
    let now_ms = crate::backend::now_ms();
    let clips: Vec<(i64, PathBuf, u64)> = walk_captures(root)
        .into_iter()
        .filter(|(_, path, _, clip)| *clip && peebify_clip(root, path))
        .filter(|(_, path, _, _)| key(root, path).is_some_and(|key| !favourites.contains(&key.to_lowercase())))
        .filter_map(|(_, path, size, _)| Some((clip_time(&path, &std::fs::metadata(&path).ok()?), path, size)))
        .collect();
    let mut gone = 0;
    let candidates = clips_to_let_go(rule, clips, now_ms).into_iter();
    let ready = candidates.filter(|path| may_let_go(&canonical_root, path));
    for path in ready.filter(|path| recording_path(app).as_deref() != Some(path.as_path())).take(KEEP_MAX_PER_RUN) {
        let thumb = capture_thumb(root, &path);
        match recycle_file(&path) {
            Ok(()) => {
                if let Some(thumb) = thumb {
                    let _ = std::fs::remove_file(thumb);
                }
                forget(root, &path);
                emit_deleted(app, &path.to_string_lossy());
                gone += 1;
            }
            Err(RecycleError::NotRecyclable) => log::warn!("capture: kept {}, the bin refused it", path.display()),
            Err(RecycleError::Io(e)) => log::warn!("capture: could not recycle {}: {e}", path.display()),
        }
    }
    gone
}

// Returns the clip the overlay is recording into right now, if any.
fn recording_path(app: &App) -> Option<PathBuf> {
    app.try_backend().and_then(|state| state.overlay.active_recording_path())
}

// ------------ Capture Notes ------------
// What the gallery keeps about its captures beside their thumbnails: which are favourites and how long each clip runs,
// keyed by the path under the captures folder so both move with it. Deleting a capture forgets it.

const FAVOURITES: &str = "favourites.json";
const LENGTHS: &str = "lengths.json";
const MEASURED_PER_LISTING: usize = 64;
const BOX_STEPS: usize = 64;

static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// ------------ Keys And Files ------------
// A capture's key is its path under the captures folder, parts joined by backslashes; a path outside it has none.
// Each note file is plain JSON in the hidden thumbnail folder, read as empty when missing or unreadable.

// Returns the capture's key, its path under the captures folder, or nothing for a path outside it.
fn key(root: &Path, path: &Path) -> Option<String> {
    let under = path.strip_prefix(root).ok()?;
    let parts = under
        .components()
        .map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Option<Vec<String>>>()?;
    (!parts.is_empty()).then(|| parts.join("\\"))
}

// Reads a note file from the thumbnail folder, giving null when it is missing or unreadable.
fn read_note(root: &Path, name: &str) -> Value {
    let bytes = std::fs::read(root.join(THUMB_DIR).join(name)).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

// Saves a note file atomically into the thumbnail folder and keeps that folder hidden.
fn write_note(root: &Path, name: &str, value: &Value) -> Result<(), String> {
    let folder = root.join(THUMB_DIR);
    let bytes = serde_json::to_vec(value).map_err(|e| format!("Could not save the capture notes: {e}"))?;
    fs_util::write_atomic(&folder.join(name), &bytes)?;
    hide_dir(&folder);
    Ok(())
}

// Reads the set of favourite capture keys, empty when there is none.
fn read_favourites(root: &Path) -> BTreeSet<String> {
    match read_note(root, FAVOURITES) {
        Value::Array(list) => list.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => BTreeSet::new(),
    }
}

// Reads each clip's saved length in milliseconds by key, empty when there is none.
fn read_lengths(root: &Path) -> BTreeMap<String, u64> {
    match read_note(root, LENGTHS) {
        Value::Object(map) => map.iter().filter_map(|(key, ms)| Some((key.clone(), ms.as_u64()?))).collect(),
        _ => BTreeMap::new(),
    }
}

// ------------ The Notes Of A Listing ------------
// A listing drops favourites whose file is gone and, when whole, lengths of clips no longer listed.
// It measures at most 64 new clips each time, and one it cannot measure is noted as 0 and never retried.

#[derive(Debug, Default)]
struct Notes {
    favourites: BTreeSet<String>,
    lengths: BTreeMap<String, u64>,
}

impl Notes {
    // Loads the notes for a listing, prunes stale ones, measures new clips and saves what changed.
    fn listed(root: &Path, clips: &[(&str, &Path)], whole: bool) -> Notes {
        let _held = WRITING.lock();
        let mut notes = Notes { favourites: read_favourites(root), lengths: read_lengths(root) };
        let (favourites, lengths) = (notes.favourites.len(), notes.lengths.clone());
        if root.is_dir() {
            notes.favourites.retain(|key| root.join(key).is_file());
        }
        if whole {
            notes.lengths.retain(|key, _| clips.iter().any(|(listed, _)| *listed == key.as_str()));
        }
        let unmeasured = clips.iter().filter(|(key, _)| !lengths.contains_key(*key));
        for (key, path) in unmeasured.take(MEASURED_PER_LISTING) {
            notes.lengths.insert(key.to_string(), clip_length(path).unwrap_or(0));
        }
        let saved = [
            (notes.favourites.len() != favourites).then(|| write_note(root, FAVOURITES, &json!(notes.favourites))),
            (notes.lengths != lengths).then(|| write_note(root, LENGTHS, &json!(notes.lengths))),
        ];
        for failed in saved.into_iter().flatten().filter_map(Result::err) {
            log::warn!("capture: {failed}");
        }
        notes
    }

    // Tells whether the capture with this key is a favourite.
    fn favourite(&self, key: &str) -> bool {
        self.favourites.contains(key)
    }

    // Returns the clip's length in milliseconds, or nothing when it is unknown or unmeasurable.
    fn length(&self, key: &str) -> Option<u64> {
        self.lengths.get(key).copied().filter(|ms| *ms > 0)
    }
}

// ------------ Favourites ------------
// Marking or unmarking captures as favourites, by the paths the listing gave, and forgetting a deleted capture.

// Adds or removes the keys from the favourites, writing only when something changed.
fn mark(root: &Path, keys: &[String], on: bool) -> Result<(), String> {
    let _held = WRITING.lock();
    let mut favourites = read_favourites(root);
    let before = favourites.clone();
    for key in keys {
        if on {
            favourites.insert(key.clone());
        } else {
            favourites.remove(key);
        }
    }
    if favourites == before {
        return Ok(());
    }
    write_note(root, FAVOURITES, &json!(favourites))
}

// Marks or unmarks the given captures as favourites, ignoring paths outside the captures folder.
pub(crate) async fn set_favourite(app: &App, given: Vec<String>, on: bool) -> Result<(), String> {
    let root = crate::backend::overlay::capture_dir(app);
    let keys: Vec<String> = given
        .iter()
        .filter(|path| capture_kind(Path::new(path)).is_some())
        .filter_map(|path| key(&root, Path::new(path)))
        .collect();
    if keys.is_empty() {
        return Err("Those captures are not in the captures folder.".into());
    }
    host::spawn_blocking(move || mark(&root, &keys, on)).await.map_err(|e| format!("the favourite task failed: {e}"))?
}

// Forgets a deleted capture's favourite mark and clip length.
fn forget(root: &Path, path: &Path) {
    let Some(key) = key(root, path) else {
        return;
    };
    let _held = WRITING.lock();
    let mut favourites = read_favourites(root);
    let mut lengths = read_lengths(root);
    let saved = [
        favourites.remove(&key).then(|| write_note(root, FAVOURITES, &json!(favourites))),
        lengths.remove(&key).is_some().then(|| write_note(root, LENGTHS, &json!(lengths))),
    ];
    for failed in saved.into_iter().flatten().filter_map(Result::err) {
        log::warn!("capture: {failed}");
    }
}

// ------------ Clip Lengths ------------
// A clip's length is read from its MP4 movie header: the top-level boxes are walked to `moov`, then its children to
// `mvhd`, whose duration over its timescale gives the milliseconds (in either header version).

// Finds the MP4 box of the given kind between two offsets and returns where its body starts and ends.
pub(super) fn find_box(file: &mut std::fs::File, mut at: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    for _ in 0..BOX_STEPS {
        if at.checked_add(8)? > end {
            return None;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head).ok()?;
        let (size, header) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (end - at, 8),
            1 => {
                let mut large = [0u8; 8];
                file.read_exact(&mut large).ok()?;
                (u64::from_be_bytes(large), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header {
            return None;
        }
        if &head[4..] == kind {
            return Some((at + header, at.saturating_add(size).min(end)));
        }
        at = at.checked_add(size)?;
    }
    None
}

// Reads the duration in milliseconds from a movie header in either version, or nothing on a zero scale.
fn movie_length(header: &[u8]) -> Option<u64> {
    let word = |at: usize| header.get(at..at + 4).and_then(|bytes| bytes.try_into().ok()).map(u32::from_be_bytes);
    let (scale, duration) = match header.first()? {
        1 => {
            let long = header.get(24..32).and_then(|bytes| bytes.try_into().ok()).map(u64::from_be_bytes)?;
            (word(20)?, long)
        }
        _ => (word(12)?, u64::from(word(16)?)),
    };
    (scale > 0).then(|| duration.saturating_mul(1000) / u64::from(scale))
}

// Reads a clip's length in milliseconds from its MP4 movie header, or nothing when it has none.
fn clip_length(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let (moov, moov_end) = find_box(&mut file, 0, end, b"moov")?;
    let (mvhd, mvhd_end) = find_box(&mut file, moov, moov_end, b"mvhd")?;
    file.seek(SeekFrom::Start(mvhd)).ok()?;
    let mut header = vec![0u8; (mvhd_end - mvhd).min(32) as usize];
    file.read_exact(&mut header).ok()?;
    movie_length(&header)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Copying Captures Tests ------------
    // The file list's header and double ending, and a picture's rows bottom-up in BGR and padded. The real clipboard is
    // the user's, so no test touches it.

    #[test]
    fn the_file_list_is_wide_and_ends_twice() {
        let list = drop_list(&[r"C:\a.png".to_string(), "b".to_string()]);
        assert_eq!(&list[..4], &20u32.to_le_bytes());
        assert_eq!(&list[16..20], &1i32.to_le_bytes());
        let units: Vec<u16> = list[20..].as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        let want: Vec<u16> = r"C:\a.png".encode_utf16().chain([0]).chain("b".encode_utf16()).chain([0, 0]).collect();
        assert_eq!(units, want);
    }

    #[test]
    fn a_picture_is_bottom_up_bgr_with_padded_rows() {
        let out = dib(&Rgb { width: 1, height: 2, pixels: vec![1, 2, 3, 4, 5, 6] });
        assert_eq!(&out[..4], &40u32.to_le_bytes());
        assert_eq!((&out[4..8], &out[8..12]), (&1i32.to_le_bytes()[..], &2i32.to_le_bytes()[..]));
        assert_eq!(&out[14..16], &24u16.to_le_bytes());
        assert_eq!(&out[40..], &[6, 5, 4, 0, 3, 2, 1, 0]);
    }

    // ------------ Capture Notes Tests ------------
    // Keys under the folder, the movie header in both versions and inside a written clip, and favourites and lengths
    // saved, pruned and forgotten.

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn header_v0(scale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0u8; 12];
        body.extend(scale.to_be_bytes());
        body.extend(duration.to_be_bytes());
        body.resize(100, 0);
        body
    }

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-notes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Game")).unwrap();
        dir
    }

    #[test]
    fn a_key_is_the_path_under_the_folder_and_nothing_outside_it() {
        let root = Path::new(r"C:\caps");
        assert_eq!(key(root, Path::new(r"C:\caps\Wuthering Waves\a.png")).as_deref(), Some(r"Wuthering Waves\a.png"));
        assert_eq!(key(root, Path::new(r"C:\caps/b.mp4")).as_deref(), Some("b.mp4"));
        assert_eq!(key(root, Path::new(r"C:\other\a.png")), None);
        assert_eq!(key(root, Path::new(r"C:\caps\..\a.png")), None);
        assert_eq!(key(root, root), None);
    }

    #[test]
    fn the_movie_header_gives_milliseconds_in_either_version() {
        assert_eq!(movie_length(&header_v0(1000, 42_500)), Some(42_500));
        assert_eq!(movie_length(&header_v0(90_000, 90_000 * 78)), Some(78_000));
        assert_eq!(movie_length(&header_v0(0, 10)), None);
        let mut long = vec![1u8, 0, 0, 0];
        long.extend([0u8; 16]);
        long.extend(600u32.to_be_bytes());
        long.extend((600u64 * 27).to_be_bytes());
        assert_eq!(movie_length(&long), Some(27_000));
        assert_eq!(movie_length(&[0u8; 8]), None);
    }

    #[test]
    fn a_clip_is_measured_past_its_media_data() {
        let dir = temp();
        let clip = dir.join("Game").join("a.mp4");
        let mut bytes = boxed(b"ftyp", b"isom");
        bytes.extend(boxed(b"mdat", &[7u8; 4096]));
        bytes.extend(boxed(b"moov", &boxed(b"mvhd", &header_v0(1000, 61_000))));
        std::fs::write(&clip, bytes).unwrap();
        let bare = dir.join("Game").join("b.mp4");
        std::fs::write(&bare, boxed(b"mdat", b"no movie")).unwrap();
        let (measured, missing) = (clip_length(&clip), clip_length(&bare));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((measured, missing), (Some(61_000), None));
    }

    #[test]
    fn favourites_and_lengths_are_saved_pruned_and_forgotten() {
        let dir = temp();
        let (shot, clip) = (dir.join("Game").join("a.png"), dir.join("Game").join("b.mp4"));
        std::fs::write(&shot, b"x").unwrap();
        std::fs::write(&clip, b"x").unwrap();
        let (shot_key, clip_key) = (key(&dir, &shot).unwrap(), key(&dir, &clip).unwrap());
        mark(&dir, &[shot_key.clone(), clip_key.clone(), r"Game\gone.png".to_string()], true).unwrap();
        let listed = Notes::listed(&dir, &[(clip_key.as_str(), clip.as_path())], true);
        let (kept, measured) = (listed.favourite(&shot_key) && listed.favourite(&clip_key), listed.lengths.clone());
        let pruned = !listed.favourite(r"Game\gone.png");
        mark(&dir, std::slice::from_ref(&clip_key), false).unwrap();
        forget(&dir, &shot);
        let after = Notes::listed(&dir, &[], true);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(kept && pruned);
        assert_eq!(measured, BTreeMap::from([(clip_key.clone(), 0)]));
        assert!(after.favourites.is_empty() && after.lengths.is_empty());
        assert_eq!(listed.length(&clip_key), None);
    }
}

#[cfg(test)]
mod capture_tests {
    use super::{
        backfill_target, capture_thumb, game_id_of, lexically_local_to, locate_capture, name_prefix, newest_first,
        taken_at_from_name, taken_at_ms, thumb_size, walk_captures, THUMB_WIDTH, *,
    };

    // ------------ Capture Tests ------------
    // Covers capture names, thumbnails, sorting and what counts as a missing capture.

    #[test]
    fn share_paths_are_refused_unless_the_capture_folder_is_on_that_share() {
        let local = Path::new(r"C:\Users\me\Pictures\Peebify");
        assert!(lexically_local_to(local, r"C:\Users\me\Pictures\Peebify\a.png"));
        assert!(!lexically_local_to(local, r"\\attacker\share\Peebify\a.png"));
        assert!(!lexically_local_to(local, r"//attacker/share/a.png"));
        let share = Path::new(r"\\nas\captures");
        assert!(lexically_local_to(share, r"\\NAS\captures\wuwa\a.png"));
        assert!(!lexically_local_to(share, r"\\nas\capturesX\a.png"));
        assert!(!lexically_local_to(share, r"\\other\captures\a.png"));
    }

    fn region(x: u32, y: u32, width: u32, height: u32) -> Region {
        Region { x, y, width, height }
    }

    #[test]
    fn visible_region_crops_to_the_client_area() {
        assert_eq!(visible_region(Some(region(8, 31, 1280, 720)), 1296, 759), region(8, 31, 1280, 720));
    }

    #[test]
    fn visible_region_clamps_to_the_frame() {
        assert_eq!(visible_region(Some(region(8, 31, 1920, 1080)), 1296, 759), region(8, 31, 1288, 728));
    }

    #[test]
    fn visible_region_falls_back_to_the_whole_frame() {
        assert_eq!(visible_region(None, 1920, 1080), region(0, 0, 1920, 1080));
        assert_eq!(visible_region(Some(region(2000, 0, 100, 100)), 1920, 1080), region(0, 0, 1920, 1080));
        assert_eq!(visible_region(Some(region(0, 0, 0, 1080)), 1920, 1080), region(0, 0, 1920, 1080));
    }

    #[test]
    fn name_prefix_never_leaves_the_folder() {
        assert_eq!(name_prefix("wuwa"), "wuwa");
        assert_eq!(name_prefix(r"..\..\x"), ".._.._x");
        assert_eq!(name_prefix(r"C:\Windows\evil"), "C__Windows_evil");
        assert_eq!(name_prefix(""), crate::backend::library::game_profiles::DEFAULT_GAME_ID);
        assert!(!name_prefix("my game").contains(' '));
    }

    #[test]
    fn capture_paths_never_overwrite_and_still_parse() {
        let dir = std::env::temp_dir().join(format!("peebify-capture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = capture_path(&dir, "wuwa", "png");
        std::fs::write(&first, b"x").unwrap();
        let second = capture_path(&dir, "wuwa", "png");
        std::fs::write(&second, b"x").unwrap();
        let third = capture_path(&dir, "wuwa", "png");
        let _ = std::fs::remove_dir_all(&dir);
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_ne!(first, third);
        for path in [&first, &second, &third] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(taken_at_from_name(name).is_some(), "{}", path.display());
            assert_eq!(game_id_of(path).as_deref(), Some("wuwa"));
        }
    }

    #[test]
    fn taken_at_parses_the_capture_filename_as_local_time() {
        let stamped = jiff::civil::datetime(2026, 9, 17, 14, 3, 22, 0);
        let expected = crate::backend::local_timestamp(stamped).unwrap().as_millisecond();
        assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22.png"), Some(expected));
        assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22.mp4"), Some(expected));
        assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22 (2).png"), Some(expected));
        assert_eq!(taken_at_from_name("holiday.png"), None);
        assert_eq!(taken_at_from_name("wuwa notadate.png"), None);
    }

    #[test]
    fn thumbnails_sit_in_the_hidden_folder_keyed_by_the_whole_path() {
        let root = Path::new(r"C:\caps");
        let clip = thumb_path(root, Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4"));
        assert_eq!(clip.parent(), Some(root.join(THUMB_DIR).as_path()));
        assert!(clip.file_name().unwrap().to_string_lossy().starts_with(THUMB_PREFIX));
        let same_name = thumb_path(root, Path::new(r"C:\caps\Genshin Impact\wuwa 2026-01-01 10-00-00.mp4"));
        assert_ne!(clip, same_name, "the same name in another folder gets its own thumbnail");
        let cased = thumb_path(root, Path::new(r"C:\caps\wuthering waves\WUWA 2026-01-01 10-00-00.mp4"));
        assert_eq!(clip, cased, "Windows paths ignore case");
    }

    #[test]
    fn screenshots_never_share_a_clip_thumbnail() {
        let root = Path::new(r"C:\caps");
        let clip = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4");
        let shot = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.png");
        let jpeg = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.jpg");
        assert_eq!(capture_thumb(root, clip), Some(thumb_path(root, clip)));
        let shot_thumb = capture_thumb(root, shot).unwrap();
        assert_ne!(Some(shot_thumb.clone()), capture_thumb(root, clip));
        assert_ne!(Some(shot_thumb), capture_thumb(root, jpeg));
        assert_eq!(capture_thumb(root, Path::new(r"C:\caps\notes.txt")), None);
    }

    #[test]
    fn the_backfill_picks_up_captures_without_a_thumbnail() {
        let root = Path::new(r"C:\caps");
        let clip = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4");
        let shot = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.png");
        assert_eq!(backfill_target(root, clip, false), Some(thumb_path(root, clip)));
        assert_eq!(backfill_target(root, clip, true), None);
        assert_eq!(backfill_target(root, shot, false), Some(thumb_path(root, shot)));
        assert_eq!(backfill_target(root, shot, true), None);
        assert!(backfill_target(root, Path::new(r"C:\caps\a.webp"), false).is_some());
        assert_eq!(backfill_target(root, Path::new(r"C:\caps\a.gif"), false), None);
        assert_eq!(backfill_target(root, Path::new(r"C:\caps\notes.txt"), false), None);
    }

    #[test]
    fn a_frame_with_too_few_pixels_is_refused() {
        let short = Frame { width: 2, height: 2, bgra: vec![0; 8] };
        assert!(frame_to_rgb(short).is_err());
    }

    #[test]
    fn thumbnails_shrink_to_the_tile_width_and_keep_the_shape() {
        assert_eq!(thumb_size(3840, 2160), (THUMB_WIDTH, 270));
        assert_eq!(thumb_size(200, 100), (200, 100));
        assert_eq!(thumb_size(100_000, 1), (THUMB_WIDTH, 1));

        let dir = std::env::temp_dir().join(format!("peebify-thumb-{}", uuid::Uuid::new_v4()));
        let dest = dir.join(THUMB_DIR).join("shot-a.png.jpg");
        let image = Rgb { width: 640, height: 360, pixels: [200, 10, 10].repeat(640 * 360) };
        write_thumbnail(&image, &dest).unwrap();
        let written = read_rgb(&dest).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((written.width, written.height), (THUMB_WIDTH, 270));
    }

    #[test]
    fn keep_clips_lets_go_only_of_the_oldest_past_the_rule() {
        assert_eq!(keep_rule(&json!("month")), Keep::Days(KEEP_DAYS));
        assert_eq!(keep_rule(&json!("size")), Keep::Bytes(KEEP_BYTES));
        assert_eq!(keep_rule(&json!("weekly")), Keep::Forever);
        assert_eq!(keep_rule(&Value::Null), Keep::Forever);
        let day = 24 * 3600 * 1000;
        let now = 100 * day;
        let clips = || {
            vec![
                (now - 40 * day, PathBuf::from("old.mp4"), 6),
                (now - day, PathBuf::from("new.mp4"), 5),
                (now - 31 * day, PathBuf::from("older.mp4"), 4),
            ]
        };
        assert!(clips_to_let_go(Keep::Forever, clips(), now).is_empty());
        let month = clips_to_let_go(Keep::Days(30), clips(), now);
        assert_eq!(month, vec![PathBuf::from("old.mp4"), PathBuf::from("older.mp4")]);
        assert_eq!(clips_to_let_go(Keep::Bytes(9), clips(), now), vec![PathBuf::from("old.mp4")]);
        assert_eq!(clips_to_let_go(Keep::Bytes(100), clips(), now), Vec::<PathBuf>::new());
        let many: Vec<(i64, PathBuf, u64)> = (0..5).map(|i| (i, PathBuf::from(format!("{i}.mp4")), 1)).collect();
        assert_eq!(clips_to_let_go(Keep::Bytes(0), many, now)[0], PathBuf::from("0.mp4"));
    }

    #[test]
    fn keep_clips_takes_only_clips_peebify_named_in_its_own_folders() {
        let root = Path::new("C:/Caps");
        let game = root.join(game_folder("wuwa"));
        assert!(peebify_clip(root, &root.join("wuwa 2026-01-02 03-04-05.mp4")));
        assert!(peebify_clip(root, &game.join("wuwa 2026-01-02 03-04-05 (trimmed).mp4")));
        assert!(!peebify_clip(root, &game.join("wuwa 2026-01-02 03-04-05.png")));
        assert!(!peebify_clip(root, &game.join("Holiday.mp4")));
        assert!(!peebify_clip(root, &root.join("Exports").join("wuwa 2026-01-02 03-04-05.mp4")));
        assert!(!peebify_clip(root, &game.join("Old").join("wuwa 2026-01-02 03-04-05.mp4")));
        assert!(!peebify_clip(root, &root.join("nope 2026-01-02 03-04-05.mp4")));
    }

    #[test]
    fn captures_removed_outside_peebify_are_missing_not_outside() {
        let base = std::env::temp_dir().join(format!("peebify-locate-{}", uuid::Uuid::new_v4()));
        let root = base.join("caps");
        std::fs::create_dir_all(root.join("Game")).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        let present = root.join("Game").join("a.png");
        std::fs::write(&present, b"x").unwrap();
        let canonical_root = root.canonicalize().unwrap();
        let canonical_present = present.canonicalize().unwrap();

        let here = locate_capture(&canonical_root, &present);
        let gone = locate_capture(&canonical_root, &root.join("Game").join("b.png"));
        let gone_folder = locate_capture(&canonical_root, &root.join("Old").join("c.mp4"));
        let outside = locate_capture(&canonical_root, &base.join("elsewhere").join("d.png"));
        let escaping =
            locate_capture(&canonical_root, &root.join("Game").join("..").join("..").join("elsewhere").join("e.png"));
        let not_capture = locate_capture(&canonical_root, &root.join("Game").join("notes.txt"));
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(here, Some(Located::Present(canonical_present)));
        assert!(matches!(gone, Some(Located::Missing(p)) if p.ends_with(r"Game\b.png")));
        assert!(matches!(gone_folder, Some(Located::Missing(p)) if p.ends_with(r"Old\c.mp4")));
        assert_eq!(outside, None);
        assert_eq!(escaping, None);
        assert_eq!(not_capture, None);
    }

    #[test]
    fn access_denied_saves_explain_the_blocked_folder() {
        let folder = Path::new(r"C:\Users\me\Videos\Peebify\Wuthering Waves");
        let denied = std::io::Error::from_raw_os_error(5);
        let message = save_error("Could not create the captures folder", folder, &denied);
        assert!(message.contains(r"C:\Users\me\Videos\Peebify\Wuthering Waves"));
        assert!(message.contains("Controlled folder access"));

        let full = std::io::Error::from_raw_os_error(112);
        let other = save_error("Could not create the captures folder", folder, &full);
        assert!(other.starts_with("Could not create the captures folder"));
        assert!(!other.contains("Controlled folder access"));
    }

    #[test]
    fn listing_sorts_by_the_name_stamp_before_the_modified_time() {
        let restored = std::time::SystemTime::now();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let named = PathBuf::from(r"C:\caps\wuwa 2026-01-01 10-00-00.png");
        let newer_name = PathBuf::from(r"C:\caps\wuwa 2026-02-01 10-00-00.png");
        let unnamed = PathBuf::from(r"C:\caps\holiday.png");
        let listed = newest_first(
            vec![
                (restored, named.clone(), 1, false),
                (old, unnamed.clone(), 1, false),
                (old, newer_name.clone(), 1, false),
            ],
            2,
        );
        let order: Vec<&PathBuf> = listed.iter().map(|(_, path, _, _)| path).collect();
        assert_eq!(order, vec![&newer_name, &named]);
        assert_eq!(listed[1].0, taken_at_from_name("wuwa 2026-01-01 10-00-00.png").unwrap());
        assert_eq!(taken_at_ms(&unnamed, old), 1_000_000);
    }

    #[test]
    fn walking_uses_the_capture_extension_table() {
        let dir = std::env::temp_dir().join(format!("peebify-walk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Game")).unwrap();
        for name in ["a.webp", "b.webm", "c.png", "d.txt"] {
            std::fs::write(dir.join("Game").join(name), b"x").unwrap();
        }
        let mut found: Vec<(String, bool)> = walk_captures(&dir)
            .into_iter()
            .map(|(_, path, _, clip)| (path.file_name().unwrap().to_string_lossy().to_string(), clip))
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        found.sort();
        assert_eq!(
            found,
            vec![("a.webp".to_string(), false), ("b.webm".to_string(), true), ("c.png".to_string(), false),]
        );
    }

    // ------------ Picture Files Tests ------------
    // Screenshots in each format read back at their size, PNG without loss or a colour profile, JPEG close at full
    // colour detail with the quality's own tables, thumbnails, the backfill, the copied picture and broken files.

    const LUMA: [u32; 64] = [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29,
        51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121,
        120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ];

    const CHROMA_HEAD: [u32; 32] = [
        17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99,
        99, 99, 99, 99,
    ];

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn noisy(width: u32, height: u32) -> Rgb {
        let mut seed = 0x2545_f491u32;
        let pixels = (0..width * height * 3)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        Rgb { width, height, pixels }
    }

    fn smooth(width: u32, height: u32) -> Rgb {
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                pixels.extend([(x * 255 / width) as u8, (y * 255 / height) as u8, ((x + y) * 2 % 256) as u8]);
            }
        }
        Rgb { width, height, pixels }
    }

    fn halves(width: u32, height: u32) -> Rgb {
        let row: Vec<u8> = (0..width).flat_map(|x| if x < width / 2 { [200, 10, 10] } else { [10, 10, 200] }).collect();
        Rgb { width, height, pixels: row.repeat(height as usize) }
    }

    fn chunks(png: &[u8]) -> Vec<String> {
        let mut names = Vec::new();
        let mut at = 8;
        while at + 8 <= png.len() {
            let length = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            names.push(String::from_utf8_lossy(&png[at + 4..at + 8]).to_string());
            at += length + 12;
        }
        names
    }

    fn segments(jpeg: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut found = Vec::new();
        let mut at = 2;
        while at + 4 <= jpeg.len() && jpeg[at] == 0xFF {
            let marker = jpeg[at + 1];
            let length = u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
            found.push((marker, jpeg[at + 4..at + 2 + length].to_vec()));
            if marker == 0xDA {
                break;
            }
            at += 2 + length;
        }
        found
    }

    fn tables(jpeg: &[u8]) -> Vec<Vec<u32>> {
        let mut tables = BTreeMap::new();
        for (_, body) in segments(jpeg).into_iter().filter(|(marker, _)| *marker == 0xDB) {
            let mut at = 0;
            while at < body.len() {
                let wide = body[at] >> 4 == 1;
                let values: Vec<u32> = match wide {
                    true => body[at + 1..at + 129].chunks(2).map(|v| u32::from(v[0]) << 8 | u32::from(v[1])).collect(),
                    false => body[at + 1..at + 65].iter().map(|v| u32::from(*v)).collect(),
                };
                tables.insert(body[at] & 15, values);
                at += if wide { 129 } else { 65 };
            }
        }
        tables
            .into_values()
            .map(|mut values| {
                values.sort();
                values
            })
            .collect()
    }

    fn scaled(table: &[u32], quality: u32) -> Vec<u32> {
        let scale = if quality < 50 { 5000 / quality } else { 200 - quality * 2 };
        let mut values: Vec<u32> = table.iter().map(|v| ((v * scale + 50) / 100).clamp(1, 255)).collect();
        values.sort();
        values
    }

    fn error(a: &Rgb, b: &Rgb) -> (f64, u8) {
        let gaps: Vec<u8> = a.pixels.iter().zip(&b.pixels).map(|(x, y)| x.abs_diff(*y)).collect();
        let mean = gaps.iter().map(|gap| f64::from(*gap)).sum::<f64>() / gaps.len() as f64;
        (mean, gaps.into_iter().max().unwrap_or(0))
    }

    fn near(pixel: &[u8], want: [u8; 3], by: u8) -> bool {
        pixel.iter().zip(want).all(|(have, want)| have.abs_diff(want) <= by)
    }

    #[test]
    fn a_png_screenshot_keeps_every_pixel_and_carries_no_colour_profile() {
        let dir = folder("png");
        let path = dir.join("shot.png");
        let image = noisy(37, 23);
        encode(&image, &path, "png", 90).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let back = read_rgb(&path).unwrap();
        let leftovers = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(leftovers, 1, "no partial file is left");
        assert_eq!(&bytes[16..24], &[0, 0, 0, 37, 0, 0, 0, 23]);
        assert_eq!((bytes[24], bytes[25]), (8, 2), "8-bit RGB, no alpha");
        assert!(chunks(&bytes).iter().all(|name| ["IHDR", "IDAT", "IEND"].contains(&name.as_str())));
        assert_eq!((back.width, back.height), (37, 23));
        assert!(back.pixels == image.pixels);
    }

    #[test]
    fn a_jpeg_screenshot_stays_close_at_full_colour_detail_with_its_quality_tables() {
        let chroma: Vec<u32> = CHROMA_HEAD.iter().copied().chain([99; 32]).collect();
        let dir = folder("jpeg");
        for (quality, worst_mean) in [(40u8, 6.0), (90, 3.0), (100, 2.0)] {
            let path = dir.join(format!("shot-{quality}.jpg"));
            let image = smooth(64, 48);
            encode(&image, &path, "jpeg", quality).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let back = read_rgb(&path).unwrap();
            assert_eq!((back.width, back.height), (64, 48));
            let (mean, max) = error(&image, &back);
            assert!(mean <= worst_mean && max <= 16, "quality {quality}: mean error {mean}, largest {max}");
            assert_eq!(tables(&bytes), vec![scaled(&LUMA, quality.into()), scaled(&chroma, quality.into())]);
            let found = segments(&bytes);
            let frame = &found.iter().find(|(marker, _)| *marker == 0xC0).unwrap().1;
            assert_eq!(&frame[1..6], &[0, 48, 0, 64, 3]);
            assert!([frame[7], frame[10], frame[13]].iter().all(|sampling| *sampling == 0x11), "4:4:4");
            assert!(found.iter().all(|(marker, _)| *marker != 0xE2), "no colour profile");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_opaque_capture_stays_opaque_and_a_picture_s_alpha_is_dropped_as_is() {
        let frame = Frame { width: 2, height: 1, bgra: vec![3, 2, 1, 0, 6, 5, 4, 128] };
        assert_eq!(frame_to_rgb(frame).unwrap().pixels, vec![1, 2, 3, 4, 5, 6]);
        let dir = folder("alpha");
        let path = dir.join("see-through.png");
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[200, 100, 50, 0, 10, 20, 30, 255]).unwrap();
        writer.finish().unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let back = read_rgb(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.pixels, vec![200, 100, 50, 10, 20, 30]);
        assert_eq!(rgb_of_bytes(&bytes).unwrap().pixels, vec![200, 100, 50, 10, 20, 30]);
    }

    #[test]
    fn a_thumbnail_keeps_the_pattern_and_the_shrink_keeps_its_pixels() {
        let dir = folder("pattern");
        let dest = dir.join(THUMB_DIR).join("t-pattern.jpg");
        write_thumbnail(&halves(960, 540), &dest).unwrap();
        let bytes = std::fs::read(&dest).unwrap();
        let back = read_rgb(&dest).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((back.width, back.height), (480, 270));
        let at = |x: usize, y: usize| &back.pixels[(y * 480 + x) * 3..(y * 480 + x) * 3 + 3];
        assert!(near(at(100, 135), [200, 10, 10], 8) && near(at(380, 135), [10, 10, 200], 8));
        assert!(near(at(236, 10), [200, 10, 10], 8) && near(at(244, 260), [10, 10, 200], 8));
        let chroma: Vec<u32> = CHROMA_HEAD.iter().copied().chain([99; 32]).collect();
        assert_eq!(tables(&bytes), vec![scaled(&LUMA, 80), scaled(&chroma, 80)]);

        let small = shrink(&noisy(1001, 333), 480, 159);
        assert_eq!((small.width, small.height, small.pixels.len()), (480, 159, 480 * 159 * 3));
        let hash = small
            .pixels
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
        assert_eq!(hash, 0x0ae7_68a5_42ca_c5dd, "the block average the image crate's thumbnail gave");
        let stripes = Rgb { width: 4, height: 2, pixels: [[0u8, 0, 0], [255, 255, 255]].concat().repeat(4) };
        assert_eq!(shrink(&stripes, 2, 1).pixels, vec![128, 128, 128, 128, 128, 128]);
    }

    #[test]
    fn broken_pictures_give_an_error_and_never_a_panic() {
        let dir = folder("broken");
        let good_png = dir.join("good.png");
        let good_jpeg = dir.join("good.jpg");
        encode(&smooth(64, 48), &good_png, "png", 90).unwrap();
        encode(&smooth(64, 48), &good_jpeg, "jpeg", 90).unwrap();
        let png = std::fs::read(&good_png).unwrap();
        let jpeg = std::fs::read(&good_jpeg).unwrap();
        let cases: [(&str, &[u8]); 5] = [
            ("garbage.png", b"this is not a picture at all"),
            ("empty.png", b""),
            ("signature.png", &png[..8]),
            ("header.jpg", &jpeg[..20]),
            ("riff.webp", b"RIFF\x10\0\0\0WEBPVP8 "),
        ];
        for (name, bytes) in cases {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert!(read_rgb(&path).is_err(), "{name}");
            assert!(rgb_of_bytes(bytes).is_err(), "{name}");
            let thumb = dir.join(format!("{name}.jpg"));
            assert!(backfill_one(&path, &thumb).is_err(), "{name}");
            assert!(!thumb.exists() && !dir.join(format!("{name}.jpg.tmp")).exists(), "{name}");
        }
        for (name, bytes) in [("half.png", &png[..png.len() / 2]), ("half.jpg", &jpeg[..jpeg.len() / 2])] {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            if let Ok(read) = read_rgb(&path) {
                assert_eq!((read.width, read.height), (64, 48), "{name}");
            }
            let _ = rgb_of_bytes(bytes);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_backfill_makes_thumbnails_for_each_picture_format_and_keeps_existing_ones() {
        let root = folder("backfill");
        std::fs::create_dir_all(root.join("Game")).unwrap();
        let big = smooth(960, 540);
        let png = root.join("Game").join("wuwa 2026-01-01 10-00-00.png");
        let jpeg = root.join("Game").join("wuwa 2026-01-01 10-00-01.jpg");
        let webp = root.join("Game").join("wuwa 2026-01-01 10-00-02.webp");
        let small = root.join("Game").join("wuwa 2026-01-01 10-00-03.png");
        encode(&big, &png, "png", 90).unwrap();
        encode(&big, &jpeg, "jpeg", 90).unwrap();
        let mut lossless = Vec::new();
        image_webp::WebPEncoder::new(&mut lossless).encode(&big.pixels, 960, 540, image_webp::ColorType::Rgb8).unwrap();
        std::fs::write(&webp, &lossless).unwrap();
        encode(&smooth(200, 100), &small, "png", 90).unwrap();
        for (capture, size) in [(&png, (480, 270)), (&jpeg, (480, 270)), (&webp, (480, 270)), (&small, (200, 100))] {
            let thumb = thumb_path(&root, capture);
            assert_eq!(backfill_target(&root, capture, false).as_ref(), Some(&thumb));
            make_thumbnail(&root, capture).unwrap();
            let read = read_rgb(&thumb).unwrap();
            assert_eq!((read.width, read.height), size, "{}", capture.display());
            let corner = &read.pixels[..3];
            assert!(near(corner, [0, 0, 0], 10), "{}: {corner:?}", capture.display());
        }
        assert_eq!(read_rgb(&webp).unwrap().pixels, big.pixels, "a lossless WebP reads back whole");
        let kept = thumb_path(&root, &png);
        std::fs::write(&kept, b"kept").unwrap();
        backfill_one(&png, &kept).unwrap();
        let after = std::fs::read(&kept).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(after, b"kept");
    }

    #[test]
    fn a_copied_screenshot_gives_its_picture_and_a_png_its_own_bytes() {
        let dir = folder("copy");
        let png = dir.join("shot.png");
        let jpeg = dir.join("shot.jpg");
        encode(&smooth(5, 3), &png, "png", 90).unwrap();
        encode(&smooth(5, 3), &jpeg, "jpeg", 90).unwrap();
        let from_png = picture(&png).unwrap();
        let from_jpeg = picture(&jpeg).unwrap();
        let png_bytes = std::fs::read(&png).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_png[0].0, CF_DIB);
        assert_eq!(from_png[0].1, dib(&smooth(5, 3)));
        assert!(from_png.len() == 1 || from_png[1].1 == png_bytes);
        assert_eq!(from_jpeg.len(), 1);
        assert_eq!(&from_jpeg[0].1[4..12], &[5, 0, 0, 0, 3, 0, 0, 0]);
    }
}
