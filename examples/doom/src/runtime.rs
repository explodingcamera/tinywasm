use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use tinywasm::{ModuleInstance, Store};
use tinywasm_wasi::p1::{self, DirAccess, WasiCtx};

use crate::audio::{self, Audio, MUSIC_FRAMES};

const GUEST_MODULE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/doomgeneric.wasm"));
pub const SCREEN_WIDTH: usize = 320;
pub const SCREEN_HEIGHT: usize = 200;

pub struct Runtime {
    store: Store,
    update: tinywasm::FunctionTyped<(), i32>,
    framebuffer: tinywasm::FunctionTyped<(), i32>,
    render_music: tinywasm::FunctionTyped<i32, i32>,
    key: tinywasm::FunctionTyped<(i32, i32), ()>,
    quit: tinywasm::FunctionTyped<(), ()>,
    memory: tinywasm::Memory,
}

impl Runtime {
    pub fn new(wad_path: &Path, soundfont: Option<&Path>) -> Result<Self> {
        let wad_path = wad_path.canonicalize().context("resolve WAD path")?;
        let wad_dir = wad_path.parent().context("WAD path has no parent directory")?;
        let wad_file = wad_path.file_name().and_then(|name| name.to_str()).context("invalid WAD filename")?;
        let guest_wad_path = format!("/wad/{wad_file}");
        let config_dir =
            dirs::config_dir().context("could not locate the user configuration directory")?.join("tinywasm-doom");
        fs::create_dir_all(&config_dir).with_context(|| format!("create {}", config_dir.display()))?;
        let audio = Audio::open();
        let mut args = vec!["doomgeneric", "-iwad", &guest_wad_path, "-nogui", "-nowipe"];
        if audio.is_none() {
            args.push("-nosound");
        }
        let mut wasi = WasiCtx::new()
            .inherit_stdout()
            .inherit_stderr()
            .preopen_dir(&config_dir, b".")?
            .preopen_dir_with_access(wad_dir, b"/wad", DirAccess::ReadOnly)?;
        let guest_soundfont;
        if let Some(path) = soundfont {
            anyhow::ensure!(path.is_file(), "SoundFont is missing or not a regular file: {}", path.display());
            let path = path.canonicalize().context("resolve SoundFont path")?;
            let parent = path.parent().context("SoundFont path has no parent directory")?;
            let name = path.file_name().and_then(|name| name.to_str()).context("invalid SoundFont filename")?;
            guest_soundfont = format!("/soundfont/{name}");
            args.extend(["-soundfont", &guest_soundfont]);
            wasi = wasi.preopen_dir_with_access(parent, b"/soundfont", DirAccess::ReadOnly)?;
        }
        let wasi = wasi.with_args(args)?;

        let module = tinywasm::parse_bytes(GUEST_MODULE)?;
        let mut store = Store::default().with_state(wasi);
        if let Some(audio) = audio {
            store = store.with_state(audio);
        }
        let mut imports = p1::imports();
        audio::register(&mut imports);
        let instance = ModuleInstance::instantiate(&mut store, &module, Some(&imports))?;
        instance.func::<(), ()>(&store, "_initialize")?.call(&mut store, ())?;
        let init = instance.func::<(), ()>(&store, "tinywasm_doom_init")?;
        let update = instance.func::<(), i32>(&store, "tinywasm_doom_update")?;
        let framebuffer = instance.func::<(), i32>(&store, "tinywasm_doom_framebuffer")?;
        let render_music = instance.func::<i32, i32>(&store, "tinywasm_doom_render_music")?;
        let key = instance.func::<(i32, i32), ()>(&store, "tinywasm_doom_key")?;
        let quit = instance.func::<(), ()>(&store, "I_Quit")?;
        let memory = instance.memory("memory")?;

        if let Err(error) = init.call(&mut store, ()) {
            if let Some(status) = store.state::<WasiCtx>().and_then(WasiCtx::exit_status) {
                bail!("Doom exited during initialization with status {}", status as i32);
            }
            return Err(error.into());
        }
        Ok(Self { store, update, framebuffer, render_music, key, quit, memory })
    }

    pub fn tick(&mut self) -> Result<bool> {
        match self.update.call(&mut self.store, ()) {
            Ok(frame_ready) => {
                self.queue_music()?;
                Ok(frame_ready != 0)
            }
            Err(error) => match self.exit_status() {
                Some(0) => Ok(false),
                Some(status) => bail!("Doom exited with status {}", status as i32),
                None => Err(error.into()),
            },
        }
    }

    fn queue_music(&mut self) -> Result<()> {
        let Some(audio) = self.store.state::<Audio>() else { return Ok(()) };
        for _ in 0..audio.music_blocks_needed() {
            let ptr = self.render_music.call(&mut self.store, MUSIC_FRAMES as i32)? as u32 as usize;
            if ptr == 0 {
                break;
            }
            let bytes = self
                .memory
                .data(&self.store)?
                .get(ptr..)
                .and_then(|bytes| bytes.get(..MUSIC_FRAMES * 2 * size_of::<f32>()))
                .context("music buffer is outside guest memory")?;
            let pcm = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|sample| {
                    let sample = f32::from_le_bytes(*sample);
                    if sample.is_finite() { sample } else { 0.0 }
                })
                .collect();
            self.store.state_mut::<Audio>().unwrap().queue_music(pcm);
        }
        Ok(())
    }

    pub fn write_framebuffer(&mut self, dst: &mut [u32]) -> Result<()> {
        let ptr = self.framebuffer.call(&mut self.store, ())? as u32 as usize;
        let framebuffer = self
            .memory
            .data(&self.store)?
            .get(ptr..)
            .and_then(|data| data.get(..SCREEN_WIDTH * SCREEN_HEIGHT * 4))
            .context("framebuffer is outside guest memory")?;
        anyhow::ensure!(dst.len() <= SCREEN_WIDTH * SCREEN_HEIGHT, "framebuffer destination is too large");
        for (pixel, chunk) in dst.iter_mut().zip(framebuffer.as_chunks::<4>().0) {
            *pixel = u32::from_le_bytes(*chunk) & 0x00ff_ffff;
        }
        Ok(())
    }

    pub fn key(&mut self, key: u8, pressed: bool) -> Result<()> {
        self.key.call(&mut self.store, (i32::from(key), i32::from(pressed)))?;
        Ok(())
    }

    pub fn quit(&mut self) -> Result<()> {
        let result = self.quit.call(&mut self.store, ());
        if self.exit_status() != Some(0) {
            result?;
        }
        Ok(())
    }

    pub fn exit_status(&self) -> Option<u32> {
        self.store.state::<WasiCtx>().and_then(WasiCtx::exit_status)
    }
}
