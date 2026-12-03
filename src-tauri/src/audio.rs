//! Grabación del micrófono y del audio del sistema.
//!
//! En Windows, cpal usa WASAPI. Si se abre el dispositivo de *salida* como
//! entrada, WASAPI activa el modo loopback y entrega lo que suena por los
//! altavoces o auriculares: eso es la pista "Otros". El micrófono es la pista "Yo".
//!
//! Cada pista se convierte a mono, se remuestrea a 16 kHz (lo que espera
//! Whisper) y se escribe en un WAV mientras se graba, así la memoria no crece
//! con la duración de la reunión.

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use rubato::{FftFixedIn, Resampler};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: u32 = 16_000;
/// Huecos más largos que esto se rellenan con silencio (el loopback no
/// entrega datos mientras no suena nada).
const GAP_FILL_SECS: f64 = 0.3;

// ------------------------------------------------------------------ WAV 16 kHz

/// Recibe audio mono a la frecuencia del dispositivo y lo guarda a 16 kHz.
pub struct WavSink16k {
    writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    resampler: Option<FftFixedIn<f32>>,
    pending: Vec<f32>,
    skip: usize,
    pub written_in: u64,
}

impl WavSink16k {
    pub fn create(path: &Path, input_rate: u32) -> Result<Self> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(path, spec)
            .with_context(|| format!("No se pudo crear {}", path.display()))?;
        let resampler = if input_rate == SAMPLE_RATE {
            None
        } else {
            Some(FftFixedIn::<f32>::new(
                input_rate as usize,
                SAMPLE_RATE as usize,
                1024,
                2,
                1,
            )?)
        };
        let skip = resampler.as_ref().map(|r| r.output_delay()).unwrap_or(0);
        Ok(Self {
            writer,
            resampler,
            pending: Vec::new(),
            skip,
            written_in: 0,
        })
    }

    fn write_out(&mut self, samples: &[f32]) -> Result<()> {
        let mut s = samples;
        if self.skip > 0 {
            let n = self.skip.min(s.len());
            self.skip -= n;
            s = &s[n..];
        }
        for &x in s {
            self.writer
                .write_sample((x.clamp(-1.0, 1.0) * 32767.0) as i16)?;
        }
        Ok(())
    }

    pub fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.written_in += samples.len() as u64;
        match self.resampler.as_mut() {
            None => self.write_out(samples),
            Some(_) => {
                self.pending.extend_from_slice(samples);
                loop {
                    let r = self.resampler.as_mut().unwrap();
                    let need = r.input_frames_next();
                    if self.pending.len() < need {
                        break;
                    }
                    let chunk: Vec<f32> = self.pending.drain(..need).collect();
                    let out = r.process(&[chunk], None)?;
                    self.write_out(&out[0])?;
                }
                Ok(())
            }
        }
    }

    pub fn push_silence(&mut self, n: u64) -> Result<()> {
        // En bloques para no reservar de golpe horas de silencio.
        let block = vec![0.0f32; 4096];
        let mut left = n;
        while left > 0 {
            let k = left.min(block.len() as u64) as usize;
            self.push(&block[..k])?;
            left -= k as u64;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        if let Some(r) = self.resampler.as_mut() {
            let rest: Vec<f32> = std::mem::take(&mut self.pending);
            let out = r.process_partial(Some(&[rest]), None)?;
            let flushed = out[0].clone();
            self.write_out(&flushed)?;
            // Vacía el retardo interno del remuestreador.
            let r = self.resampler.as_mut().unwrap();
            let out = r.process_partial(None::<&[Vec<f32>]>, None)?;
            let flushed = out[0].clone();
            self.write_out(&flushed)?;
        }
        self.writer.finalize()?;
        Ok(())
    }
}

// ------------------------------------------------------------------ línea temporal

/// Tiempo "activo" de la grabación, descontando las pausas.
#[derive(Debug)]
pub struct Timeline {
    t0: Instant,
    paused_since: Option<Instant>,
    paused_total: Duration,
}

impl Timeline {
    pub fn new(t0: Instant) -> Self {
        Self {
            t0,
            paused_since: None,
            paused_total: Duration::ZERO,
        }
    }
    pub fn active_at(&self, now: Instant) -> Duration {
        let mut paused = self.paused_total;
        if let Some(p) = self.paused_since {
            paused += now.saturating_duration_since(p);
        }
        now.saturating_duration_since(self.t0)
            .saturating_sub(paused)
    }
    pub fn set_paused(&mut self, paused: bool, now: Instant) {
        match (paused, self.paused_since) {
            (true, None) => self.paused_since = Some(now),
            (false, Some(p)) => {
                self.paused_total += now.saturating_duration_since(p);
                self.paused_since = None;
            }
            _ => {}
        }
    }
}

// ------------------------------------------------------------------ pistas

enum TrackMsg {
    Data(Instant, Vec<f32>),
    /// Fin de la grabación, con la duración activa total.
    Finish(Duration),
}

struct Shared {
    timeline: Mutex<Timeline>,
    paused: AtomicBool,
    mic_level: AtomicU32,
    sys_level: AtomicU32,
    mic_seen: AtomicBool,
    sys_seen: AtomicBool,
}

/// Silencio que hay que insertar antes de un bloque que empieza en
/// `expected_start` (muestras) cuando ya se han escrito `written`.
pub fn gap_to_fill(expected_start: f64, written: u64, rate: u32) -> u64 {
    let gap = expected_start - written as f64;
    if gap > GAP_FILL_SECS * rate as f64 {
        gap as u64
    } else {
        0
    }
}

fn track_writer(
    path: PathBuf,
    rate: u32,
    rx: Receiver<TrackMsg>,
    shared: Arc<Shared>,
) -> Result<()> {
    let mut sink = WavSink16k::create(&path, rate)?;
    for msg in rx {
        match msg {
            TrackMsg::Data(at, samples) => {
                let active = shared.timeline.lock().unwrap().active_at(at).as_secs_f64();
                let expected_start = active * rate as f64 - samples.len() as f64;
                let gap = gap_to_fill(expected_start, sink.written_in, rate);
                if gap > 0 {
                    sink.push_silence(gap)?;
                }
                sink.push(&samples)?;
            }
            TrackMsg::Finish(total) => {
                let target = (total.as_secs_f64() * rate as f64) as u64;
                if target > sink.written_in {
                    sink.push_silence(target - sink.written_in)?;
                }
                break;
            }
        }
    }
    sink.finish()
}

fn level_of(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let rms = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt();
    let db = 20.0 * rms.max(1e-9).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    tx: Sender<TrackMsg>,
    shared: Arc<Shared>,
    is_mic: bool,
) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let stream = device.build_input_stream::<T, _, _>(
        *config,
        move |data: &[T], _| {
            let mono: Vec<f32> = data
                .chunks(channels)
                .map(|frame| {
                    frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32
                })
                .collect();
            let level = level_of(&mono);
            let (lvl, seen) = if is_mic {
                (&shared.mic_level, &shared.mic_seen)
            } else {
                (&shared.sys_level, &shared.sys_seen)
            };
            lvl.store(level.to_bits(), Ordering::Relaxed);
            seen.store(true, Ordering::Relaxed);
            if shared.paused.load(Ordering::Relaxed) {
                return;
            }
            let _ = tx.send(TrackMsg::Data(Instant::now(), mono));
        },
        move |err| {
            eprintln!(
                "Error de audio ({}): {err}",
                if is_mic { "micrófono" } else { "sistema" }
            )
        },
        None,
    )?;
    Ok(stream)
}

fn open_track(
    device: &cpal::Device,
    is_mic: bool,
    path: PathBuf,
    shared: Arc<Shared>,
) -> Result<(cpal::Stream, Sender<TrackMsg>, JoinHandle<Result<()>>)> {
    let supported = if is_mic {
        device.default_input_config()
    } else {
        device.default_output_config()
    }
    .map_err(|e| anyhow!("{e}"))?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.config();
    let rate = config.sample_rate;

    let (tx, rx) = mpsc::channel();
    let writer_shared = shared.clone();
    let writer = std::thread::spawn(move || track_writer(path, rate, rx, writer_shared));

    let stream = match format {
        SampleFormat::F32 => build_stream::<f32>(device, &config, tx.clone(), shared, is_mic),
        SampleFormat::I16 => build_stream::<i16>(device, &config, tx.clone(), shared, is_mic),
        SampleFormat::I32 => build_stream::<i32>(device, &config, tx.clone(), shared, is_mic),
        SampleFormat::U16 => build_stream::<u16>(device, &config, tx.clone(), shared, is_mic),
        SampleFormat::U8 => build_stream::<u8>(device, &config, tx.clone(), shared, is_mic),
        SampleFormat::F64 => build_stream::<f64>(device, &config, tx.clone(), shared, is_mic),
        other => Err(anyhow!("Formato de audio no soportado: {other:?}")),
    };
    match stream {
        Ok(s) => {
            s.play().map_err(|e| anyhow!("{e}"))?;
            Ok((s, tx, writer))
        }
        Err(e) => {
            let _ = tx.send(TrackMsg::Finish(Duration::ZERO));
            let _ = writer.join();
            Err(e)
        }
    }
}

/// El dispositivo con ese nombre o, si no está, el predeterminado.
fn pick_device(host: &cpal::Host, input: bool, name: Option<&str>) -> Option<cpal::Device> {
    if let Some(name) = name {
        let found = if input {
            host.input_devices()
                .ok()
                .and_then(|mut it| it.find(|d| device_name(d) == name))
        } else {
            host.output_devices()
                .ok()
                .and_then(|mut it| it.find(|d| device_name(d) == name))
        };
        if found.is_some() {
            return found;
        }
    }
    if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    }
}

#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct DeviceList {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// Nombres de los micrófonos y salidas de audio disponibles.
pub fn list_devices() -> DeviceList {
    let host = cpal::default_host();
    let names = |it: Option<Vec<cpal::Device>>| {
        let mut v: Vec<String> = it.unwrap_or_default().iter().map(device_name).collect();
        v.sort();
        v.dedup();
        v
    };
    DeviceList {
        inputs: names(host.input_devices().ok().map(|i| i.collect())),
        outputs: names(host.output_devices().ok().map(|i| i.collect())),
    }
}

fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|x| x.name().to_string())
        .unwrap_or_else(|_| "Desconocido".into())
}

// ------------------------------------------------------------------ grabadora

#[derive(serde::Serialize, Clone, Debug)]
pub struct Devices {
    pub mic: Option<String>,
    pub system: Option<String>,
    pub warning: Option<String>,
}

pub struct Recorder {
    shared: Arc<Shared>,
    stop_tx: Sender<()>,
    handle: Option<JoinHandle<Result<Duration>>>,
    pub devices: Devices,
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct Levels {
    pub elapsed_s: f64,
    pub paused: bool,
    pub mic: f32,
    pub system: f32,
    pub mic_receiving: bool,
    pub system_receiving: bool,
}

impl Recorder {
    /// Empieza a grabar en `dir`. Falla solo si no se puede abrir ninguna pista.
    /// Empieza a grabar en `dir` con el micrófono y la salida indicados
    /// (por nombre; None o uno que ya no existe = el predeterminado de Windows).
    pub fn start(dir: &Path, mic: Option<String>, output: Option<String>) -> Result<Self> {
        let shared = Arc::new(Shared {
            timeline: Mutex::new(Timeline::new(Instant::now())),
            paused: AtomicBool::new(false),
            mic_level: AtomicU32::new(0),
            sys_level: AtomicU32::new(0),
            mic_seen: AtomicBool::new(false),
            sys_seen: AtomicBool::new(false),
        });
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<Devices>>();
        let mic_path = dir.join(crate::storage::MIC);
        let sys_path = dir.join(crate::storage::SYSTEM);
        let thread_shared = shared.clone();

        // Los streams de cpal no siempre se pueden mover entre hilos, así que
        // viven todos en este hilo hasta que se para la grabación.
        let handle = std::thread::spawn(move || -> Result<Duration> {
            let host = cpal::default_host();
            let mut tracks = Vec::new();
            let mut warnings = Vec::new();
            let mut names = Devices {
                mic: None,
                system: None,
                warning: None,
            };

            match pick_device(&host, true, mic.as_deref()) {
                Some(d) => match open_track(&d, true, mic_path.clone(), thread_shared.clone()) {
                    Ok(t) => {
                        names.mic = Some(device_name(&d));
                        tracks.push(t);
                    }
                    Err(e) => warnings.push(format!("No se pudo abrir el micrófono: {e}")),
                },
                None => warnings.push("No hay micrófono".into()),
            }
            match pick_device(&host, false, output.as_deref()) {
                Some(d) => match open_track(&d, false, sys_path.clone(), thread_shared.clone()) {
                    Ok(t) => {
                        names.system = Some(device_name(&d));
                        tracks.push(t);
                    }
                    Err(e) => {
                        warnings.push(format!("No se pudo capturar el audio del sistema: {e}"))
                    }
                },
                None => warnings.push("No hay dispositivo de salida de audio".into()),
            }

            if tracks.is_empty() {
                let msg = warnings.join(". ");
                let _ = ready_tx.send(Err(anyhow!(msg.clone())));
                return Err(anyhow!(msg));
            }
            if !warnings.is_empty() {
                names.warning = Some(warnings.join(". "));
            }
            // El reloj empieza cuando las pistas ya están abiertas.
            *thread_shared.timeline.lock().unwrap() = Timeline::new(Instant::now());
            let _ = ready_tx.send(Ok(names));

            let _ = stop_rx.recv();
            let total = thread_shared
                .timeline
                .lock()
                .unwrap()
                .active_at(Instant::now());
            let mut writers = Vec::new();
            for (stream, tx, writer) in tracks {
                drop(stream);
                let _ = tx.send(TrackMsg::Finish(total));
                writers.push(writer);
            }
            for w in writers {
                w.join()
                    .map_err(|_| anyhow!("Fallo al cerrar una pista"))??;
            }
            Ok(total)
        });

        let devices = ready_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| anyhow!("Los dispositivos de audio no responden"))??;
        Ok(Self {
            shared,
            stop_tx,
            handle: Some(handle),
            devices,
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared
            .timeline
            .lock()
            .unwrap()
            .set_paused(paused, Instant::now());
        self.shared.paused.store(paused, Ordering::Relaxed);
    }

    pub fn levels(&self) -> Levels {
        let s = &self.shared;
        Levels {
            elapsed_s: s
                .timeline
                .lock()
                .unwrap()
                .active_at(Instant::now())
                .as_secs_f64(),
            paused: s.paused.load(Ordering::Relaxed),
            mic: f32::from_bits(s.mic_level.load(Ordering::Relaxed)),
            system: f32::from_bits(s.sys_level.load(Ordering::Relaxed)),
            mic_receiving: s.mic_seen.load(Ordering::Relaxed),
            system_receiving: s.sys_seen.load(Ordering::Relaxed),
        }
    }

    /// Para la grabación, cierra los WAV y devuelve la duración grabada.
    pub fn stop(mut self) -> Result<Duration> {
        // Si estaba en pausa, el tiempo pausado no cuenta.
        self.set_paused(false);
        let _ = self.stop_tx.send(());
        self.handle
            .take()
            .unwrap()
            .join()
            .map_err(|_| anyhow!("El hilo de grabación terminó de forma inesperada"))?
    }
}

// ------------------------------------------------------------------ utilidades WAV

pub fn read_wav_16k(path: &Path) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE || spec.channels != 1 {
        return Err(anyhow!("{} no es mono a 16 kHz", path.display()));
    }
    Ok(reader
        .samples::<i16>()
        .filter_map(|s| s.ok())
        .map(|s| s as f32 / 32768.0)
        .collect())
}

/// Lee las muestras de un WAV de 16 kHz que todavía se está grabando, a
/// partir de la muestra `from`. La cabecera de un WAV a medio escribir aún no
/// dice cuánto mide, así que se mira el tamaño del fichero.
pub fn read_growing_wav(path: &Path, from: usize) -> Result<Vec<f32>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let mut head = vec![0u8; 4096];
    let n = f.read(&mut head)?;
    head.truncate(n);
    let data = head
        .windows(4)
        .position(|w| w == b"data")
        .ok_or_else(|| anyhow!("{} no tiene datos de audio", path.display()))?
        + 8;
    let len = f.metadata()?.len() as usize;
    let available = len.saturating_sub(data) / 2;
    if from >= available {
        return Ok(Vec::new());
    }
    f.seek(SeekFrom::Start((data + from * 2) as u64))?;
    let mut bytes = vec![0u8; (available - from) * 2];
    f.read_exact(&mut bytes)?;
    Ok(bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect())
}

/// Junta las dos pistas en un solo WAV para el reproductor.
pub fn write_mix(dir: &Path) -> Result<()> {
    let tracks: Vec<Vec<f32>> = [crate::storage::MIC, crate::storage::SYSTEM]
        .iter()
        .map(|f| dir.join(f))
        .filter(|p| p.exists())
        .filter_map(|p| read_wav_16k(&p).ok())
        .collect();
    let len = tracks.iter().map(|t| t.len()).max().unwrap_or(0);
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(dir.join(crate::storage::MIX), spec)?;
    for i in 0..len {
        let v: f32 = tracks
            .iter()
            .map(|t| t.get(i).copied().unwrap_or(0.0))
            .sum();
        w.write_sample((v.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_a_wav_that_is_still_being_written() {
        let path = std::env::temp_dir().join(format!("minuta-growing-{}.wav", std::process::id()));
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..1_000i16 {
            w.write_sample(i).unwrap();
        }
        w.flush().unwrap();
        let all = read_growing_wav(&path, 0).unwrap();
        assert_eq!(all.len(), 1_000);
        let tail = read_growing_wav(&path, 990).unwrap();
        assert_eq!(tail.len(), 10);
        assert!((tail[0] - 990.0 / 32_768.0).abs() < 1e-6);
        assert!(read_growing_wav(&path, 5_000).unwrap().is_empty());
        for _ in 0..500 {
            w.write_sample(0i16).unwrap();
        }
        w.finalize().unwrap();
        assert_eq!(read_growing_wav(&path, 1_000).unwrap().len(), 500);
        let _ = std::fs::remove_file(&path);
    }

    use super::*;

    #[test]
    fn timeline_discounts_pauses() {
        let t0 = Instant::now();
        let mut tl = Timeline::new(t0);
        tl.set_paused(true, t0 + Duration::from_secs(10));
        assert_eq!(
            tl.active_at(t0 + Duration::from_secs(15)),
            Duration::from_secs(10)
        );
        tl.set_paused(false, t0 + Duration::from_secs(20));
        assert_eq!(
            tl.active_at(t0 + Duration::from_secs(25)),
            Duration::from_secs(15)
        );
    }

    #[test]
    fn gap_only_when_large() {
        assert_eq!(gap_to_fill(48_000.0, 47_000, 48_000), 0);
        assert_eq!(gap_to_fill(96_000.0, 48_000, 48_000), 48_000);
    }

    #[test]
    fn resampler_keeps_duration() {
        let dir = std::env::temp_dir().join(format!("minuta-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.wav");
        let mut sink = WavSink16k::create(&path, 48_000).unwrap();
        // 2,5 s de un tono de 440 Hz, en bloques irregulares como los de un dispositivo.
        let tone: Vec<f32> = (0..120_000)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        for chunk in tone.chunks(733) {
            sink.push(chunk).unwrap();
        }
        sink.push_silence(48_000).unwrap();
        sink.finish().unwrap();
        let out = read_wav_16k(&path).unwrap();
        let secs = out.len() as f64 / 16_000.0;
        assert!((secs - 3.5).abs() < 0.1, "duración {secs}");
        let peak = out[..32_000].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.4 && peak < 0.6, "pico {peak}");
        std::fs::remove_dir_all(dir).ok();
    }
}
