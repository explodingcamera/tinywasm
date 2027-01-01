use std::collections::HashMap;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use rodio::buffer::SamplesBuffer;
use rodio::{ChannelCount, DeviceSinkBuilder, MixerDeviceSink, Player, SampleRate, Source};
use tinywasm::{FuncContext, HostFunction, Imports};

const STEREO: ChannelCount = NonZero::new(2).unwrap();
const MUSIC_RATE: SampleRate = NonZero::new(44100).unwrap();
pub(super) const MUSIC_FRAMES: usize = 882;
const MAX_EFFECT_CHANNELS: i32 = 32;
const MAX_EFFECT_SECONDS: usize = 10;

pub(super) struct Audio {
    sink: MixerDeviceSink,
    effects: HashMap<i32, (Player, Arc<AtomicU16>)>,
    music: Option<Player>,
    music_volume: f32,
}

impl Audio {
    pub(super) fn open() -> Option<Self> {
        let mut sink = match DeviceSinkBuilder::open_default_sink() {
            Ok(sink) => sink,
            Err(error) => {
                eprintln!("Audio unavailable: {error}");
                return None;
            }
        };
        sink.log_on_drop(false);
        Some(Self { sink, effects: HashMap::new(), music: None, music_volume: 1.0 })
    }

    pub(super) fn music_blocks_needed(&self) -> usize {
        // Keep up to three 20 ms blocks queued so music can play between guest ticks.
        3usize.saturating_sub(self.music.as_ref().map_or(0, Player::len))
    }

    pub(super) fn queue_music(&mut self, pcm: Vec<f32>) {
        let player = self.music.get_or_insert_with(|| {
            let player = Player::connect_new(self.sink.mixer());
            player.set_volume(self.music_volume);
            player
        });
        player.append(SamplesBuffer::new(STEREO, MUSIC_RATE, pcm));
    }
}

pub(super) fn register(imports: &mut Imports) {
    const MODULE: &str = "doom_audio";
    imports.define(MODULE, "start_sound", HostFunction::from(start_sound));
    imports.define(
        MODULE,
        "update_sound",
        HostFunction::from(|ctx, (channel, volume, separation): (i32, i32, i32)| {
            if let Some((_, gains)) = ctx.state::<Audio>().and_then(|audio| audio.effects.get(&channel)) {
                gains.store(stereo_gains(volume, separation), Ordering::Relaxed);
            }
            Ok(())
        }),
    );
    imports.define(
        MODULE,
        "stop_sound",
        HostFunction::from(|mut ctx, channel: i32| {
            if let Some(audio) = ctx.state_mut::<Audio>() {
                audio.effects.remove(&channel);
            }
            Ok(())
        }),
    );
    imports.define(
        MODULE,
        "sound_playing",
        HostFunction::from(|ctx, channel: i32| {
            let voice = ctx.state::<Audio>().and_then(|audio| audio.effects.get(&channel));
            Ok(i32::from(voice.is_some_and(|(player, _)| !player.empty())))
        }),
    );
    imports.define(
        MODULE,
        "stop_music",
        HostFunction::from(|mut ctx, ()| {
            if let Some(audio) = ctx.state_mut::<Audio>() {
                audio.music = None;
            }
            Ok(())
        }),
    );
    imports.define(
        MODULE,
        "pause_music",
        HostFunction::from(|ctx, paused: i32| {
            if let Some(music) = ctx.state::<Audio>().and_then(|audio| audio.music.as_ref()) {
                if paused != 0 {
                    music.pause();
                } else {
                    music.play();
                }
            }
            Ok(())
        }),
    );
    imports.define(
        MODULE,
        "music_volume",
        HostFunction::from(|mut ctx, volume: i32| {
            if let Some(audio) = ctx.state_mut::<Audio>() {
                audio.music_volume = volume.clamp(0, 127) as f32 / 127.0;
                if let Some(music) = &audio.music {
                    music.set_volume(audio.music_volume);
                }
            }
            Ok(())
        }),
    );
}

fn guest_bytes<'a>(ctx: &'a FuncContext<'_>, ptr: i32, len: i32) -> tinywasm::Result<&'a [u8]> {
    let start = ptr as u32 as usize;
    ctx.memory("memory")?
        .data(ctx.store())?
        .get(start..)
        .and_then(|bytes| bytes.get(..len as u32 as usize))
        .ok_or_else(|| tinywasm::Error::Other("audio lump is outside guest memory".into()))
}

fn stereo_gains(volume: i32, separation: i32) -> u16 {
    let volume = volume.clamp(0, 127);
    let separation = separation.clamp(0, 254);
    let left = ((254 - separation) * volume / 127) as u8;
    let right = (separation * volume / 127) as u8;
    u16::from_le_bytes([left, right])
}

fn start_sound(
    mut ctx: FuncContext<'_>,
    (channel, ptr, len, volume, separation): (i32, i32, i32, i32, i32),
) -> tinywasm::Result<i32> {
    if ctx.state::<Audio>().is_none() || !(0..MAX_EFFECT_CHANNELS).contains(&channel) {
        return Ok(0);
    }
    let bytes = guest_bytes(&ctx, ptr, len)?;
    let Some((&[3, 0, rate_lo, rate_hi, a, b, c, d], samples)) = bytes.split_first_chunk::<8>() else {
        return Ok(0);
    };
    let Some(rate) = NonZero::new(u32::from(u16::from_le_bytes([rate_lo, rate_hi]))) else {
        return Ok(0);
    };
    let count = u32::from_le_bytes([a, b, c, d]) as usize;
    // Bound the amount of guest data copied into each host audio channel.
    if count <= 48 || count > samples.len() || count - 32 > rate.get() as usize * MAX_EFFECT_SECONDS {
        return Ok(0);
    }
    // DMX pads each end of the lump with 16 samples.
    let samples = samples[16..count - 16].to_vec();
    log::trace!("Playing Doom effect on channel {channel}, {rate} Hz, volume {volume}");
    let audio = ctx.state_mut::<Audio>().unwrap();
    let player = Player::connect_new(audio.sink.mixer());
    let gains = Arc::new(AtomicU16::new(stereo_gains(volume, separation)));
    player.append(Effect { samples, rate, gains: Arc::clone(&gains), position: 0 });
    audio.effects.insert(channel, (player, gains));
    Ok(1)
}

struct Effect {
    samples: Vec<u8>,
    rate: SampleRate,
    gains: Arc<AtomicU16>,
    position: usize,
}

impl Iterator for Effect {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let channel = self.position % 2;
        let sample = *self.samples.get(self.position / 2)?;
        let gain = self.gains.load(Ordering::Relaxed).to_le_bytes()[channel];
        self.position += 1;
        Some((f32::from(sample) - 128.0) / 128.0 * (f32::from(gain) / 255.0))
    }
}

impl Source for Effect {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        STEREO
    }

    fn sample_rate(&self) -> SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f64(self.samples.len() as f64 / f64::from(self.rate.get())))
    }
}
