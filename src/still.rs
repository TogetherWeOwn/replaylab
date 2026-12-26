//! Single-window RGB capture for offline replay verification. Never queries the
//! clipboard or desktop. The client must be an unminimized 16:9 Deadlock window.
use anyhow::{Context as _, Result, bail, ensure};
use image::RgbImage;
use std::{
    path::PathBuf,
    sync::mpsc::{self, SyncSender},
    time::Duration,
};
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, RECT},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::{GetClientRect, IsIconic},
};

#[derive(Clone, Copy)]
pub struct Game {
    window: Window,
    pub pid: u32,
    pub dimensions: (u32, u32),
}
fn executable(pid: u32) -> Result<PathBuf> {
    // Querying an executable path does not require PROCESS_VM_READ.
    // SAFETY: the handle is closed once and the path buffer owns all n code units.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        ensure!(!h.is_null(), "Cannot identify the game process");
        let mut path = vec![0u16; 32768];
        let mut n = path.len() as u32;
        let found = QueryFullProcessImageNameW(h, 0, path.as_mut_ptr(), &mut n);
        CloseHandle(h);
        ensure!(found != 0, "Game executable unavailable");
        Ok(PathBuf::from(String::from_utf16(&path[..n as usize])?))
    }
}
impl Game {
    pub fn open() -> Result<Self> {
        let window = Window::from_name("Deadlock")?;
        let pid = window.process_id()?;
        let path = executable(pid)?;
        ensure!(
            path.to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(r"\game\bin\win64\deadlock.exe"),
            "Unexpected target process"
        );
        let game = Self {
            window,
            pid,
            dimensions: Self::size(window)?,
        };
        game.verify()?;
        Ok(game)
    }
    fn size(window: Window) -> Result<(u32, u32)> {
        let mut r = RECT::default();
        // SAFETY: both calls accept the borrowed HWND and GetClientRect receives
        // a writable RECT. Failure, closure and minimization all reject the frame.
        unsafe {
            ensure!(
                IsIconic(window.as_raw_hwnd()) == 0
                    && GetClientRect(window.as_raw_hwnd(), &mut r) != 0,
                "Restore the game window"
            );
        }
        let (w, h) = (
            u32::try_from(r.right - r.left)?,
            u32::try_from(r.bottom - r.top)?,
        );
        ensure!(
            (640..=8192).contains(&w) && h > 0 && (w as f64 / h as f64 - 16. / 9.).abs() < 0.01,
            "Uncalibrated game dimensions {w}x{h}"
        );
        Ok((w, h))
    }
    pub fn verify(&self) -> Result<()> {
        ensure!(
            self.window.process_id()? == self.pid
                && self.window.title()? == "Deadlock"
                && Self::size(self.window)? == self.dimensions,
            "Game window changed"
        );
        Ok(())
    }
    pub fn snap(&self) -> Result<RgbImage> {
        self.verify()?;
        let (tx, rx) = mpsc::sync_channel(1);
        let settings = Settings::new(
            self.window,
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Rgba8,
            tx,
        );
        let control = Still::start_free_threaded(settings)
            .map_err(|e| anyhow::anyhow!("Window capture failed: {e}"))?;
        let res = rx.recv_timeout(Duration::from_secs(8));
        if res.is_err() {
            let _ = control.stop();
            bail!(
                "No usable window frame. Check for minimized game or unavailable Windows Graphics Capture"
            );
        }
        control
            .wait()
            .map_err(|e| anyhow::anyhow!("Window capture ended early: {e}"))?;
        self.verify()?;
        let (w, h, bytes) = res?;
        ensure!(
            (w, h) == self.dimensions,
            "Client is {:?}, captured {w}x{h}. Use a borderless 16:9 game window",
            self.dimensions
        );
        ensure!(bytes.len() == (w * h * 4) as usize, "Wrong pitch");
        let mut out = RgbImage::new(w, h);
        let mut range = (u8::MAX, u8::MIN);
        for (src, dst) in bytes.chunks_exact(4).zip(out.as_mut().chunks_exact_mut(3)) {
            dst.copy_from_slice(&src[..3]);
            range = (range.0.min(src[1]), range.1.max(src[1]));
        }
        ensure!(range.1 - range.0 >= 16, "Empty or blank frame");
        Ok(out)
    }
}
type Pixels = (u32, u32, Vec<u8>);
struct Still(SyncSender<Pixels>);
impl GraphicsCaptureApiHandler for Still {
    type Flags = SyncSender<Pixels>;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    fn new(ctx: Context<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        Ok(Self(ctx.flags))
    }
    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        let (w, h) = (frame.width(), frame.height());
        let data = frame.buffer()?;
        let mut storage = vec![];
        let raw = data.as_nopadding_buffer(&mut storage);
        self.0.try_send((w, h, raw.to_vec()))?;
        control.stop();
        Ok(())
    }
}
pub fn save_local(game: &Game, root: &std::path::Path) -> Result<PathBuf> {
    let out = root.join("stills");
    std::fs::create_dir_all(&out)?;
    let file = tempfile::Builder::new()
        .prefix("replay-")
        .suffix(".png")
        .tempfile_in(out)?;
    let picture = game.snap()?;
    picture.write_to(&mut file.as_file(), image::ImageFormat::Png)?;
    file.as_file().sync_all()?;
    Ok(file.keep().context("Failed to save local frame")?.1)
}
