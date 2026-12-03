//! Transcripción local con whisper.cpp.

use crate::storage::{self, Segment};
use anyhow::{anyhow, Result};
use std::path::Path;

/// Frases que Whisper suele inventarse en silencios o con música.
const HALLUCINATIONS: &[&str] = &[
    "amara.org",
    "subtitulos realizados por",
    "subtitulado por",
    "subtitulos por la comunidad",
    "suscribete",
    "gracias por ver el video",
    "gracias por ver",
];

pub fn is_hallucination(text: &str) -> bool {
    let t = storage::normalize(text);
    let t = t.trim().trim_matches(|c: char| !c.is_alphanumeric());
    t.is_empty() || HALLUCINATIONS.iter().any(|h| t.contains(h))
}

fn words(s: &str) -> std::collections::HashSet<String> {
    storage::normalize(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(String::from)
        .collect()
}

/// Sin auriculares, el micrófono también recoge a los demás por los altavoces
/// y sus frases salen dos veces. Se quitan las de "yo" que coinciden en tiempo
/// y en palabras con una de "otros".
pub fn remove_echo(segments: Vec<Segment>) -> Vec<Segment> {
    let others: Vec<&Segment> = segments.iter().filter(|s| s.speaker == "otros").collect();
    let keep: Vec<bool> = segments
        .iter()
        .map(|s| {
            if s.speaker != "yo" {
                return true;
            }
            let mine = words(&s.text);
            if mine.is_empty() {
                return true;
            }
            !others.iter().any(|o| {
                let overlap = s.start < o.end + 1.0 && o.start < s.end + 1.0;
                if !overlap {
                    return false;
                }
                let theirs = words(&o.text);
                let common = mine.intersection(&theirs).count() as f32;
                common / mine.len() as f32 >= 0.6
            })
        })
        .collect();
    segments
        .into_iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(s, _)| s)
        .collect()
}

/// Une frases seguidas del mismo hablante en párrafos más legibles.
pub fn merge_consecutive(mut segments: Vec<Segment>) -> Vec<Segment> {
    segments.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
    let mut out: Vec<Segment> = Vec::new();
    for s in segments {
        match out.last_mut() {
            Some(last)
                if last.speaker == s.speaker
                    && s.start - last.end < 1.5
                    && last.text.len() + s.text.len() < 400 =>
            {
                last.end = s.end.max(last.end);
                last.text.push(' ');
                last.text.push_str(&s.text);
            }
            _ => out.push(s),
        }
    }
    out
}

pub type ProgressFn = std::sync::Arc<dyn Fn(f32) + Send + Sync>;

/// Silencio entre tramos al juntarlos en el audio compacto (0,4 s).
const JOIN_GAP: usize = 16_000 * 4 / 10;
const RATE: usize = 16_000;

/// Pistas de una reunión: fichero y hablante.
const TRACKS: [(&str, &str); 2] = [(storage::MIC, "yo"), (storage::SYSTEM, "otros")];

/// Lo que ya se ha transcrito de una reunión (durante la grabación, o antes
/// de que se cerrara la app a medias). Se guarda en `parcial.json`.
#[derive(serde::Serialize, serde::Deserialize, Default, Debug)]
pub struct Partial {
    /// Fichero del modelo con el que se transcribió: si se cambia de modelo,
    /// se empieza de cero para que toda la reunión salga igual.
    pub model: String,
    /// Muestras ya transcritas de cada pista (micrófono, sistema).
    pub done: [usize; 2],
    /// Frases tal cual salen de Whisper (sin quitar ecos ni unir).
    pub segments: Vec<Segment>,
    /// Segundos de voz ya transcritos (para el registro).
    pub speech_s: f64,
}

impl Partial {
    pub fn load(dir: &Path, model: &Path) -> Self {
        let name = model_name(model);
        std::fs::read(dir.join(storage::PARTIAL))
            .ok()
            .and_then(|b| serde_json::from_slice::<Partial>(&b).ok())
            .filter(|p| p.model == name)
            .unwrap_or(Partial {
                model: name,
                ..Default::default()
            })
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::write(dir.join(storage::PARTIAL), serde_json::to_vec(self)?)?;
        Ok(())
    }
}

fn model_name(model: &Path) -> String {
    model
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Hasta dónde se puede transcribir ya un trozo de audio que sigue
/// grabándose: el final de una frase que ya ha terminado, para no cortar a
/// nadie a media palabra. `None` si aún no merece la pena (poca voz).
pub fn live_cut(samples: &[f32]) -> Option<usize> {
    let regions = crate::vad::speech_regions(samples);
    let len = samples.len();
    // Frases ya cerradas: acaban al menos 1 s antes de lo grabado.
    let closed: Vec<&(usize, usize)> = regions.iter().filter(|r| r.1 + RATE <= len).collect();
    let speech: usize = closed.iter().map(|r| r.1 - r.0).sum();
    let cut = closed.last().map(|r| (r.1 + RATE / 4).min(len));
    // Se espera a tener unos 25 s de voz: Whisper trabaja en ventanas de 30 s
    // y con trozos más cortos gasta lo mismo para menos texto.
    if speech >= 25 * RATE {
        return cut;
    }
    // Si alguien habla sin pausas mucho rato, se corta igualmente.
    if len >= 120 * RATE {
        return cut.or(Some(len - RATE));
    }
    None
}

/// Transcribe `samples` (que empiezan en la muestra `offset` de la pista).
fn transcribe_samples(
    engine: &mut Engine,
    samples: &[f32],
    offset: usize,
    speaker: &str,
    on_pct: Box<dyn FnMut(i32)>,
) -> Result<(Vec<Segment>, f64)> {
    let regions = crate::vad::speech_regions(samples);
    let (compact, pieces) = crate::vad::compact(samples, &regions, JOIN_GAP);
    if compact.is_empty() {
        return Ok((Vec::new(), 0.0));
    }
    let mut out = Vec::new();
    for (start, end, text) in engine.run(&compact, on_pct)? {
        if is_hallucination(&text) {
            continue;
        }
        let to_orig = |secs: f64| {
            let pos = ((secs * RATE as f64) as usize).min(compact.len().saturating_sub(1));
            (offset + crate::vad::to_original(&pieces, pos)) as f64 / RATE as f64
        };
        let (a, b) = (to_orig(start), to_orig(end.max(start)));
        out.push(Segment {
            start: a,
            end: b.max(a),
            speaker: speaker.to_string(),
            text: text.trim().to_string(),
        });
    }
    Ok((out, compact.len() as f64 / RATE as f64))
}

/// Un paso de la transcripción durante la grabación: transcribe lo que ya
/// se puede de cada pista y lo guarda en `parcial.json`. Devuelve los
/// segundos de voz transcritos en este paso.
pub fn live_step(engine: &mut Engine, dir: &Path) -> Result<f64> {
    let mut partial = Partial::load(dir, &engine.model);
    let mut transcribed = 0.0;
    for (i, (file, speaker)) in TRACKS.iter().enumerate() {
        let path = dir.join(file);
        if !path.exists() {
            continue;
        }
        let samples = crate::audio::read_growing_wav(&path, partial.done[i])?;
        let Some(cut) = live_cut(&samples) else {
            continue;
        };
        let (segs, speech) = transcribe_samples(
            engine,
            &samples[..cut],
            partial.done[i],
            speaker,
            Box::new(|_| {}),
        )?;
        partial.segments.extend(segs);
        partial.done[i] += cut;
        partial.speech_s += speech;
        transcribed += speech;
        partial.save(dir)?;
    }
    Ok(transcribed)
}

/// Transcribe las dos pistas de una reunión. `progress` recibe 0.0–1.0.
/// Si ya se transcribió una parte durante la grabación, solo hace el resto.
/// El motor se pasa desde fuera para reutilizar el modelo ya cargado.
pub fn transcribe_meeting(
    engine: &mut Engine,
    dir: &Path,
    progress: ProgressFn,
) -> Result<Vec<Segment>> {
    let started = std::time::Instant::now();
    let mut partial = Partial::load(dir, &engine.model);
    let mut tracks = Vec::new();
    for (i, (file, speaker)) in TRACKS.iter().enumerate() {
        let path = dir.join(file);
        if path.exists() {
            let samples = crate::audio::read_growing_wav(&path, partial.done[i])?;
            tracks.push((i, *speaker, samples));
        }
    }
    if tracks.is_empty() && partial.segments.is_empty() {
        return Err(anyhow!("No hay audio grabado"));
    }
    let total: usize = tracks.iter().map(|t| t.2.len()).sum::<usize>().max(1);
    progress(0.0);

    let mut done = 0usize;
    let mut speech = 0.0;
    for (i, speaker, samples) in &tracks {
        let (base, len) = (done, samples.len());
        let p = progress.clone();
        let on_pct = Box::new(move |pct: i32| {
            p((base as f32 + len as f32 * pct.clamp(0, 100) as f32 / 100.0) / total as f32)
        });
        let (segs, s) = transcribe_samples(engine, samples, partial.done[*i], speaker, on_pct)?;
        partial.segments.extend(segs);
        partial.done[*i] += len;
        speech += s;
        done += len;
        progress(done as f32 / total as f32);
    }
    progress(1.0);
    crate::applog::write(&format!(
        "Transcripción: {:.0} s de voz en {:.1} s ({}, {} hilos){}",
        speech,
        started.elapsed().as_secs_f64(),
        engine.device(),
        engine.threads,
        if partial.speech_s > 0.0 {
            format!(
                " · {:.0} s ya transcritos durante la reunión",
                partial.speech_s
            )
        } else {
            String::new()
        }
    ));
    let _ = std::fs::remove_file(dir.join(storage::PARTIAL));
    Ok(merge_consecutive(remove_echo(partial.segments)))
}

#[cfg(feature = "whisper")]
pub use engine::Engine;

#[cfg(feature = "whisper")]
mod engine {
    use anyhow::{anyhow, Result};
    use std::path::{Path, PathBuf};
    use whisper_rs::{
        FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    };

    pub struct Engine {
        _ctx: WhisperContext,
        state: WhisperState,
        /// Hilos de CPU (los núcleos físicos; los lógicos no aceleran whisper.cpp).
        pub threads: i32,
        device: String,
        pub model: PathBuf,
    }

    /// GPU que se usará, si la hay.
    ///
    /// Se pregunta al registro de dispositivos de ggml y no a las funciones de
    /// Vulkan directamente: si el equipo no tiene drivers de Vulkan, el registro
    /// captura el error y simplemente no aparece ninguna GPU (las funciones
    /// directas lanzan una excepción de C++ que cierra la app).
    pub fn gpu_info() -> Option<super::GpuInfo> {
        #[cfg(feature = "gpu")]
        unsafe {
            use super::GpuInfo;
            use whisper_rs::whisper_rs_sys as sys;
            let mut integrated = None;
            for i in 0..sys::ggml_backend_dev_count() {
                let dev = sys::ggml_backend_dev_get(i);
                let kind = sys::ggml_backend_dev_type(dev);
                let desc = sys::ggml_backend_dev_description(dev);
                if desc.is_null() {
                    continue;
                }
                let name = std::ffi::CStr::from_ptr(desc)
                    .to_string_lossy()
                    .trim()
                    .to_string();
                let (mut free, mut total) = (0usize, 0usize);
                sys::ggml_backend_dev_memory(dev, &mut free, &mut total);
                let vram_gb = (total > 0).then(|| total as f64 / 1024f64.powi(3));
                if kind == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU {
                    return Some(GpuInfo {
                        name,
                        dedicated: true,
                        vram_gb,
                    });
                }
                if kind == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU
                    && integrated.is_none()
                {
                    integrated = Some(GpuInfo {
                        name,
                        dedicated: false,
                        // La «memoria» de una integrada es la RAM compartida.
                        vram_gb: None,
                    });
                }
            }
            integrated
        }
        #[cfg(not(feature = "gpu"))]
        {
            None
        }
    }

    impl Engine {
        pub fn load(model: &Path) -> Result<Self> {
            if !crate::perf::cpu_supported() {
                return Err(anyhow!(super::CPU_UNSUPPORTED));
            }
            whisper_rs::install_logging_hooks();
            let started = std::time::Instant::now();
            let gpu = crate::perf::hardware().gpu.clone();
            let mut params = WhisperContextParameters::default();
            params.use_gpu(gpu.is_some()).flash_attn(gpu.is_some());
            let (ctx, device) = match WhisperContext::new_with_params(model, params) {
                Ok(ctx) => (
                    ctx,
                    gpu.map(|g| format!("GPU {g}"))
                        .unwrap_or_else(|| "CPU".into()),
                ),
                Err(e) if gpu.is_some() => {
                    // Si la GPU da problemas, se sigue con la CPU.
                    crate::applog::write(&format!(
                        "La GPU falló al cargar Whisper ({e}); se usa la CPU"
                    ));
                    let mut cpu = WhisperContextParameters::default();
                    cpu.use_gpu(false);
                    let ctx = WhisperContext::new_with_params(model, cpu)
                        .map_err(|e| anyhow!("No se pudo cargar el modelo: {e}"))?;
                    (ctx, "CPU".to_string())
                }
                Err(e) => return Err(anyhow!("No se pudo cargar el modelo: {e}")),
            };
            let state = ctx.create_state().map_err(|e| anyhow!("{e}"))?;
            let threads = crate::perf::whisper_threads(false);
            crate::applog::write(&format!(
                "Whisper cargado en {:.1} s · {device} · {threads} hilos · {}",
                started.elapsed().as_secs_f64(),
                whisper_rs::print_system_info().trim()
            ));
            Ok(Self {
                _ctx: ctx,
                state,
                threads,
                device,
                model: model.to_path_buf(),
            })
        }

        pub fn device(&self) -> &str {
            &self.device
        }

        /// Devuelve (inicio s, fin s, texto). `on_pct` recibe el progreso 0–100.
        pub fn run(
            &mut self,
            samples: &[f32],
            on_pct: Box<dyn FnMut(i32)>,
        ) -> Result<Vec<(f64, f64, String)>> {
            if samples.len() < 16_000 / 2 {
                return Ok(Vec::new());
            }
            // Voraz: mucho más rápido que la búsqueda en haz y casi igual de preciso
            // con large-v3-turbo. Si una ventana sale mal, whisper.cpp reintenta
            // subiendo la temperatura.
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 2 });
            params.set_language(Some("es"));
            params.set_n_threads(self.threads);
            params.set_translate(false);
            params.set_no_context(true);
            params.set_suppress_blank(true);
            params.set_suppress_nst(true);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_special(false);
            params.set_print_timestamps(false);
            params.set_progress_callback_safe(on_pct);
            self.state
                .full(params, samples)
                .map_err(|e| anyhow!("Error al transcribir: {e}"))?;

            let mut out = Vec::new();
            for seg in self.state.as_iter() {
                if seg.no_speech_probability() > 0.8 {
                    continue;
                }
                let text = seg.to_str_lossy().map_err(|e| anyhow!("{e}"))?.to_string();
                // Los tiempos de whisper.cpp vienen en centésimas de segundo.
                out.push((
                    seg.start_timestamp() as f64 / 100.0,
                    seg.end_timestamp() as f64 / 100.0,
                    text,
                ));
            }
            Ok(out)
        }
    }
}

#[cfg(feature = "whisper")]
pub use engine::gpu_info;

#[cfg(not(feature = "whisper"))]
pub use stub::{gpu_info, Engine};

/// GPU que puede usar whisper.cpp.
#[derive(Clone, Debug)]
pub struct GpuInfo {
    pub name: String,
    pub dedicated: bool,
    pub vram_gb: Option<f64>,
}

#[cfg_attr(not(feature = "whisper"), allow(dead_code))]
pub const CPU_UNSUPPORTED: &str = "Este procesador no es compatible con el motor de transcripción \
    (le faltan las instrucciones AVX2, que tienen los procesadores Intel desde 2013 y AMD desde 2015). \
    Minuta puede grabar, pero no transcribir en este equipo.";

#[cfg(not(feature = "whisper"))]
mod stub {
    use anyhow::{anyhow, Result};
    use std::path::{Path, PathBuf};

    pub struct Engine {
        pub model: PathBuf,
        pub threads: i32,
    }

    pub fn gpu_info() -> Option<super::GpuInfo> {
        None
    }

    impl Engine {
        pub fn load(_model: &Path) -> Result<Self> {
            Err(anyhow!(
                "Esta compilación no incluye el motor de transcripción"
            ))
        }
        pub fn device(&self) -> &str {
            "CPU"
        }
        pub fn run(
            &mut self,
            _samples: &[f32],
            _on_pct: Box<dyn FnMut(i32)>,
        ) -> Result<Vec<(f64, f64, String)>> {
            unreachable!()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: f64, end: f64, speaker: &str, text: &str) -> Segment {
        Segment {
            start,
            end,
            speaker: speaker.into(),
            text: text.into(),
        }
    }

    /// Audio de prueba: `speech` segundos de «voz» (ruido fuerte) seguidos de
    /// `pause` segundos de silencio, repetido `n` veces.
    fn talk(n: usize, speech: usize, pause: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut x: u32 = 1;
        for _ in 0..n {
            for _ in 0..speech * RATE {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                out.push(((x >> 16) as f32 / 65_536.0 - 0.5) * 0.4);
            }
            out.extend(std::iter::repeat_n(0.0, pause * RATE));
        }
        out
    }

    #[test]
    fn live_cut_waits_for_enough_finished_speech() {
        // Poca voz: se espera.
        assert_eq!(live_cut(&talk(2, 5, 2)), None);
        assert_eq!(live_cut(&vec![0.0; 60 * RATE]), None);
        // Seis frases de 5 s y alguien que sigue hablando: se corta al final
        // de la última frase terminada, no en medio de la que está en curso.
        let mut a = talk(6, 5, 2);
        let ended = a.len() - 2 * RATE;
        a.extend(talk(1, 3, 0));
        let cut = live_cut(&a).expect("ya hay voz suficiente");
        assert!(
            cut > ended && cut <= ended + RATE,
            "cut={cut} ended={ended}"
        );
    }

    #[test]
    fn filters_typical_hallucinations() {
        assert!(is_hallucination(
            "Subtítulos realizados por la comunidad de Amara.org"
        ));
        assert!(is_hallucination(" ... "));
        assert!(!is_hallucination("Vale, pídelas hoy."));
    }

    #[test]
    fn removes_mic_echo_of_others() {
        let s = vec![
            seg(
                10.0,
                14.0,
                "otros",
                "El formulario está terminado, falta revisarlo",
            ),
            seg(
                10.2,
                14.1,
                "yo",
                "el formulario está terminado falta revisarlo",
            ),
            seg(20.0, 22.0, "yo", "Vale, lo reviso yo esta tarde"),
        ];
        let out = remove_echo(s);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].text, "Vale, lo reviso yo esta tarde");
    }

    #[test]
    fn merges_same_speaker_runs() {
        let s = vec![
            seg(5.0, 6.0, "yo", "Hola."),
            seg(0.0, 2.0, "otros", "Buenas."),
            seg(6.5, 8.0, "yo", "Empezamos."),
            seg(12.0, 13.0, "yo", "Otra cosa."),
        ];
        let out = merge_consecutive(s);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1].text, "Hola. Empezamos.");
    }
}

#[cfg(all(test, feature = "gpu"))]
mod gpu_tests {
    #[test]
    fn gpu_detection_never_panics() {
        let gpu = super::gpu_info();
        println!("GPU detectada: {gpu:?}");
    }
}
