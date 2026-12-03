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

/// Transcribe las dos pistas de una reunión. `progress` recibe 0.0–1.0.
/// El motor se pasa desde fuera para reutilizar el modelo ya cargado.
pub fn transcribe_meeting(
    engine: &mut Engine,
    dir: &Path,
    progress: ProgressFn,
) -> Result<Vec<Segment>> {
    let started = std::time::Instant::now();
    let mut tracks = Vec::new();
    for (file, speaker) in [(storage::MIC, "yo"), (storage::SYSTEM, "otros")] {
        let path = dir.join(file);
        if path.exists() {
            let samples = crate::audio::read_wav_16k(&path)?;
            let regions = crate::vad::speech_regions(&samples);
            let (compact, pieces) = crate::vad::compact(&samples, &regions, JOIN_GAP);
            tracks.push((speaker, compact, pieces));
        }
    }
    if tracks.is_empty() {
        return Err(anyhow!("No hay audio grabado"));
    }
    let total: usize = tracks.iter().map(|t| t.1.len()).sum();
    progress(0.0);

    let mut segments = Vec::new();
    let mut done = 0usize;
    for (speaker, compact, pieces) in &tracks {
        if compact.is_empty() {
            continue;
        }
        let (base, len) = (done, compact.len());
        let p = progress.clone();
        let on_pct = Box::new(move |pct: i32| {
            p((base as f32 + len as f32 * pct.clamp(0, 100) as f32 / 100.0) / total as f32)
        });
        for (start, end, text) in engine.run(compact, on_pct)? {
            if is_hallucination(&text) {
                continue;
            }
            let to_orig = |secs: f64| {
                let pos = ((secs * 16_000.0) as usize).min(compact.len().saturating_sub(1));
                crate::vad::to_original(pieces, pos) as f64 / 16_000.0
            };
            let (a, b) = (to_orig(start), to_orig(end.max(start)));
            segments.push(Segment {
                start: a,
                end: b.max(a),
                speaker: speaker.to_string(),
                text: text.trim().to_string(),
            });
        }
        done += len;
        progress(done as f32 / total as f32);
    }
    progress(1.0);
    crate::applog::write(&format!(
        "Transcripción: {:.0} s de voz en {:.1} s ({})",
        total as f64 / 16_000.0,
        started.elapsed().as_secs_f64(),
        engine.device()
    ));
    Ok(merge_consecutive(remove_echo(segments)))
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
        threads: i32,
        device: String,
        pub model: PathBuf,
    }

    /// Hilos para la CPU: los núcleos físicos (los lógicos no aceleran whisper.cpp).
    pub fn cpu_threads() -> i32 {
        let cores = sysinfo::System::physical_core_count()
            .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
            .unwrap_or(4);
        cores.clamp(1, 16) as i32
    }

    /// Nombre de la GPU que se usará, si la hay.
    ///
    /// Se pregunta al registro de dispositivos de ggml y no a las funciones de
    /// Vulkan directamente: si el equipo no tiene drivers de Vulkan, el registro
    /// captura el error y simplemente no aparece ninguna GPU (las funciones
    /// directas lanzan una excepción de C++ que cierra la app).
    pub fn gpu_name() -> Option<String> {
        #[cfg(feature = "gpu")]
        unsafe {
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
                if kind == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU {
                    return Some(name);
                }
                if kind == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU
                    && integrated.is_none()
                {
                    integrated = Some(name);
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
            whisper_rs::install_logging_hooks();
            let started = std::time::Instant::now();
            let gpu = gpu_name();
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
            let threads = cpu_threads();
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
pub use engine::gpu_name;

#[cfg(not(feature = "whisper"))]
pub use stub::{gpu_name, Engine};

#[cfg(not(feature = "whisper"))]
mod stub {
    use anyhow::{anyhow, Result};
    use std::path::{Path, PathBuf};

    pub struct Engine {
        pub model: PathBuf,
    }

    pub fn gpu_name() -> Option<String> {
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
        let name = super::gpu_name();
        println!("GPU detectada: {name:?}");
    }
}
