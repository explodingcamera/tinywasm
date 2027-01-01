mod audio;
mod runtime;

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use runtime::{Runtime, SCREEN_HEIGHT, SCREEN_WIDTH};
use softbuffer::{Context as SoftbufferContext, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, Size};
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowLevel};

const DEFAULT_IWAD: &str = "doom1.wad";
const DEFAULT_SOUNDFONT: &str = "gm.sf2";
const DEFAULT_TITLE: &str = "tinywasm doom";
const TICK_POLL_INTERVAL: Duration = Duration::from_millis(2);

fn main() -> Result<()> {
    pretty_env_logger::init();

    let mut args = std::env::args_os().skip(1);
    let wad_path = args.next().map(PathBuf::from);
    let default_soundfont = Path::new(DEFAULT_SOUNDFONT);
    let soundfont =
        args.next().map(PathBuf::from).or_else(|| default_soundfont.is_file().then(|| default_soundfont.to_path_buf()));
    anyhow::ensure!(args.next().is_none(), "usage: cargo doom [iwad] [soundfont.sf2]");
    let wad_path = wad_path.unwrap_or_else(|| {
        let default_path = PathBuf::from(DEFAULT_IWAD);
        if default_path.is_file() {
            return default_path;
        }
        std::fs::read_dir(".")
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().eq_ignore_ascii_case(DEFAULT_IWAD))
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .min()
            .unwrap_or(default_path)
    });
    if !wad_path.is_file() {
        bail!(
            "WAD is missing or not a regular file: {}. Run cargo doom <path/to/iwad> or put your IWAD at {DEFAULT_IWAD}",
            wad_path.display()
        );
    }

    let event_loop = EventLoop::new()?;
    let mut app = DoomApp { runtime: Runtime::new(&wad_path, soundfont.as_deref())?, surface: None };
    event_loop.run_app(&mut app)?;
    Ok(())
}

struct DoomApp {
    runtime: Runtime,
    surface: Option<Surface<Rc<Window>, Rc<Window>>>,
}

impl DoomApp {
    fn present(&mut self) -> Result<()> {
        let Some(surface) = self.surface.as_mut() else {
            return Ok(());
        };

        surface
            .resize(NonZeroU32::new(SCREEN_WIDTH as u32).unwrap(), NonZeroU32::new(SCREEN_HEIGHT as u32).unwrap())
            .map_err(|err| anyhow!(err.to_string()))?;
        let mut buffer = surface.buffer_mut().map_err(|err| anyhow!(err.to_string()))?;
        self.runtime.write_framebuffer(&mut buffer)?;
        buffer.present().map_err(|err| anyhow!(err.to_string()))?;
        Ok(())
    }
}

impl ApplicationHandler for DoomApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let size = LogicalSize::new((SCREEN_WIDTH * 2) as f64, (SCREEN_HEIGHT * 2) as f64);

        let attributes = WindowAttributes::default()
            .with_title(DEFAULT_TITLE)
            .with_inner_size(Size::Logical(size))
            .with_resizable(false)
            .with_window_level(if cfg!(target_os = "linux") { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });

        let window = Rc::new(event_loop.create_window(attributes).expect("create window"));
        let context = SoftbufferContext::new(window.clone()).expect("create softbuffer context");
        let surface = Surface::new(&context, window.clone()).expect("create softbuffer surface");

        self.surface = Some(surface);
        window.set_cursor_visible(false);
        window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _window_id: winit::window::WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                if let Err(err) = self.runtime.quit() {
                    log::error!("doom quit failed: {err:?}");
                }
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => {
                if let Err(err) = self.present() {
                    log::error!("present failed: {err:?}");
                    event_loop.exit();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                if let Some(key) = doom_key(&event.physical_key) {
                    let result = self.runtime.key(key, event.state == ElementState::Pressed);

                    if let Err(err) = result {
                        log::error!("keyboard event failed: {err:?}");
                        event_loop.exit();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if event_loop.exiting() {
            return;
        }
        let frame_ready = match self.runtime.tick() {
            Ok(frame_ready) => frame_ready,
            Err(err) => {
                log::error!("doom tick failed: {err:?}");
                event_loop.exit();
                return;
            }
        };

        if self.runtime.exit_status().is_some() {
            event_loop.exit();
            return;
        }
        if frame_ready && let Some(surface) = &self.surface {
            surface.window().request_redraw();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TICK_POLL_INTERVAL));
    }
}

fn doom_key(key: &PhysicalKey) -> Option<u8> {
    let code = match key {
        PhysicalKey::Code(KeyCode::Enter) => 13,
        PhysicalKey::Code(KeyCode::Escape) => 27,
        PhysicalKey::Code(KeyCode::ArrowLeft) => 0xac,
        PhysicalKey::Code(KeyCode::ArrowRight) => 0xae,
        PhysicalKey::Code(KeyCode::ArrowUp) => 0xad,
        PhysicalKey::Code(KeyCode::ArrowDown) => 0xaf,
        PhysicalKey::Code(KeyCode::ControlLeft | KeyCode::ControlRight) => 0xa3,
        PhysicalKey::Code(KeyCode::ShiftLeft | KeyCode::ShiftRight) => 0xb6,
        PhysicalKey::Code(KeyCode::AltLeft | KeyCode::AltRight) => 0xb8,
        PhysicalKey::Code(KeyCode::Space) => 0xa2,
        PhysicalKey::Code(KeyCode::Tab) => b'\t',
        PhysicalKey::Code(KeyCode::Backspace) => 0x7f,
        PhysicalKey::Code(KeyCode::Pause) => 0xff,
        PhysicalKey::Code(KeyCode::F1) => 0x80 + 0x3b,
        PhysicalKey::Code(KeyCode::F2) => 0x80 + 0x3c,
        PhysicalKey::Code(KeyCode::F3) => 0x80 + 0x3d,
        PhysicalKey::Code(KeyCode::F4) => 0x80 + 0x3e,
        PhysicalKey::Code(KeyCode::F5) => 0x80 + 0x3f,
        PhysicalKey::Code(KeyCode::F6) => 0x80 + 0x40,
        PhysicalKey::Code(KeyCode::F7) => 0x80 + 0x41,
        PhysicalKey::Code(KeyCode::F8) => 0x80 + 0x42,
        PhysicalKey::Code(KeyCode::F9) => 0x80 + 0x43,
        PhysicalKey::Code(KeyCode::F10) => 0x80 + 0x44,
        PhysicalKey::Code(KeyCode::F11) => 0x80 + 0x57,
        PhysicalKey::Code(KeyCode::F12) => 0x80 + 0x58,
        PhysicalKey::Code(KeyCode::Equal) => b'=',
        PhysicalKey::Code(KeyCode::Minus) => b'-',
        PhysicalKey::Code(KeyCode::KeyA) => b'a',
        PhysicalKey::Code(KeyCode::KeyB) => b'b',
        PhysicalKey::Code(KeyCode::KeyC) => b'c',
        PhysicalKey::Code(KeyCode::KeyD) => b'd',
        PhysicalKey::Code(KeyCode::KeyE) => b'e',
        PhysicalKey::Code(KeyCode::KeyF) => b'f',
        PhysicalKey::Code(KeyCode::KeyG) => b'g',
        PhysicalKey::Code(KeyCode::KeyH) => b'h',
        PhysicalKey::Code(KeyCode::KeyI) => b'i',
        PhysicalKey::Code(KeyCode::KeyJ) => b'j',
        PhysicalKey::Code(KeyCode::KeyK) => b'k',
        PhysicalKey::Code(KeyCode::KeyL) => b'l',
        PhysicalKey::Code(KeyCode::KeyM) => b'm',
        PhysicalKey::Code(KeyCode::KeyN) => b'n',
        PhysicalKey::Code(KeyCode::KeyO) => b'o',
        PhysicalKey::Code(KeyCode::KeyP) => b'p',
        PhysicalKey::Code(KeyCode::KeyQ) => b'q',
        PhysicalKey::Code(KeyCode::KeyR) => b'r',
        PhysicalKey::Code(KeyCode::KeyS) => b's',
        PhysicalKey::Code(KeyCode::KeyT) => b't',
        PhysicalKey::Code(KeyCode::KeyU) => b'u',
        PhysicalKey::Code(KeyCode::KeyV) => b'v',
        PhysicalKey::Code(KeyCode::KeyW) => b'w',
        PhysicalKey::Code(KeyCode::KeyX) => b'x',
        PhysicalKey::Code(KeyCode::KeyY) => b'y',
        PhysicalKey::Code(KeyCode::KeyZ) => b'z',
        PhysicalKey::Code(KeyCode::Digit0) => b'0',
        PhysicalKey::Code(KeyCode::Digit1) => b'1',
        PhysicalKey::Code(KeyCode::Digit2) => b'2',
        PhysicalKey::Code(KeyCode::Digit3) => b'3',
        PhysicalKey::Code(KeyCode::Digit4) => b'4',
        PhysicalKey::Code(KeyCode::Digit5) => b'5',
        PhysicalKey::Code(KeyCode::Digit6) => b'6',
        PhysicalKey::Code(KeyCode::Digit7) => b'7',
        PhysicalKey::Code(KeyCode::Digit8) => b'8',
        PhysicalKey::Code(KeyCode::Digit9) => b'9',
        _ => return None,
    };

    Some(code)
}
