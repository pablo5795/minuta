//! Qué puede hacer este equipo y cómo repartir el trabajo para que vaya
//! rápido sin molestar: qué modelos usar, cuántos hilos, si se transcribe
//! durante la reunión y con qué prioridad.

use crate::models::Config;
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    /// Equipo justo: 2 núcleos o menos de 8 GB de RAM.
    Low,
    /// Portátil u ordenador de oficina normal.
    Medium,
    /// GPU dedicada, o CPU potente con mucha RAM.
    High,
}

#[derive(Serialize, Clone, Debug)]
pub struct Hardware {
    /// El procesador tiene AVX2/FMA/F16C (lo necesita el motor de transcripción).
    pub cpu_ok: bool,
    pub cores: usize,
    pub ram_gb: f64,
    pub gpu: Option<String>,
    /// GPU dedicada (no integrada en el procesador).
    pub gpu_dedicated: bool,
    /// Memoria de la GPU en GB, si se conoce.
    pub vram_gb: Option<f64>,
    pub tier: Tier,
}

/// Instrucciones que usa la versión compilada de whisper.cpp.
pub fn cpu_supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx")
            && std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
            && std::arch::is_x86_feature_detected!("f16c")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

pub fn physical_cores() -> usize {
    sysinfo::System::physical_core_count()
        .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
        .unwrap_or(4)
        .max(1)
}

pub fn classify(cores: usize, ram_gb: f64, dedicated_gpu: bool, vram_gb: Option<f64>) -> Tier {
    let big_gpu = dedicated_gpu && vram_gb.map(|v| v >= 3.5).unwrap_or(true);
    if ram_gb < 7.5 || cores <= 2 {
        Tier::Low
    } else if big_gpu || (cores >= 8 && ram_gb >= 15.0) {
        Tier::High
    } else {
        Tier::Medium
    }
}

/// Se calcula una vez: consultar la GPU inicializa Vulkan.
pub fn hardware() -> &'static Hardware {
    static HW: OnceLock<Hardware> = OnceLock::new();
    HW.get_or_init(|| {
        let cpu_ok = cpu_supported();
        // Sin AVX2 no se puede tocar whisper.cpp ni para preguntar por la GPU:
        // está compilado con esas instrucciones y cerraría la app.
        let gpu = if cpu_ok {
            crate::transcribe::gpu_info()
        } else {
            None
        };
        let cores = physical_cores();
        let ram_gb = crate::models::ram_gb();
        let (name, dedicated, vram) = match gpu {
            Some(g) => (Some(g.name), g.dedicated, g.vram_gb),
            None => (None, false, None),
        };
        let hw = Hardware {
            cpu_ok,
            cores,
            ram_gb,
            tier: classify(cores, ram_gb, dedicated, vram),
            gpu: name,
            gpu_dedicated: dedicated,
            vram_gb: vram,
        };
        crate::applog::write(&format!(
            "Equipo: {} núcleos · {:.0} GB RAM · {} · AVX2 {} · nivel {:?}",
            hw.cores,
            hw.ram_gb,
            hw.gpu
                .as_deref()
                .map(|g| format!(
                    "GPU {g}{}{}",
                    if hw.gpu_dedicated {
                        " (dedicada)"
                    } else {
                        " (integrada)"
                    },
                    hw.vram_gb
                        .map(|v| format!(", {v:.1} GB"))
                        .unwrap_or_default()
                ))
                .unwrap_or_else(|| "sin GPU".into()),
            if hw.cpu_ok { "sí" } else { "no" },
            hw.tier
        ));
        hw
    })
}

/// Nivel con el que se eligen los modelos según el ajuste de Rendimiento.
pub fn effective_tier(performance: &str, hw_tier: Tier) -> Tier {
    match performance {
        "quality" => Tier::High,
        // «Más rápido» baja un escalón, salvo con GPU dedicada, donde los
        // modelos grandes ya van rápidos.
        "fast" => match hw_tier {
            Tier::High => Tier::Medium,
            _ => Tier::Low,
        },
        _ => hw_tier,
    }
}

/// Modelos recomendados (Whisper, IA) para un nivel.
pub fn models_for(tier: Tier, gpu_dedicated: bool) -> (&'static str, &'static str) {
    match tier {
        Tier::High => ("turbo", "qwen3-4b"),
        // Con GPU dedicada el modelo grande de IA sigue yendo bien.
        Tier::Medium => ("small", "qwen3-4b"),
        Tier::Low if gpu_dedicated => ("small", "qwen3-4b"),
        Tier::Low => ("base", "qwen3-1.7b"),
    }
}

pub fn recommended(cfg: &Config) -> (&'static str, &'static str) {
    let hw = hardware();
    let tier = effective_tier(&cfg.performance, hw.tier);
    // «Máxima calidad» no puede pedir más memoria de la que hay.
    let tier = if hw.ram_gb < 7.5 {
        tier.min(Tier::Medium)
    } else {
        tier
    };
    models_for(tier, hw.gpu_dedicated)
}

/// ¿Se transcribe mientras dura la reunión?
pub fn live_transcription(cfg: &Config) -> bool {
    let hw = hardware();
    if !hw.cpu_ok {
        return false;
    }
    match cfg.live_transcription.as_str() {
        "on" => true,
        "off" => false,
        _ => live_auto(),
    }
}

/// Lo que decide «Automático»: con GPU no carga la CPU; sin ella, solo si
/// sobran núcleos para no notar nada en la llamada.
pub fn live_auto() -> bool {
    let hw = hardware();
    hw.cpu_ok && (hw.gpu.is_some() || (hw.cores >= 6 && hw.ram_gb >= 11.5))
}

/// Hilos para whisper.cpp. Durante una reunión se deja la mitad del
/// procesador libre para Teams, Meet o lo que se esté usando.
pub fn whisper_threads(during_meeting: bool) -> i32 {
    let cores = physical_cores();
    let n = if during_meeting {
        (cores / 2).clamp(1, 4)
    } else {
        cores.clamp(1, 16)
    };
    n as i32
}

/// ¿Conviene liberar Whisper antes de arrancar el modelo de IA?
pub fn free_whisper_before_llm() -> bool {
    let hw = hardware();
    hw.ram_gb < 15.0 && !hw.gpu_dedicated
}

/// Mientras Minuta procesa con la ventana en segundo plano baja su prioridad
/// para que el resto del equipo siga fluido. Devuelve un guardián que la
/// restaura al soltarse.
pub struct LowPriority(());

impl LowPriority {
    pub fn begin() -> Self {
        set_process_priority(true);
        LowPriority(())
    }
}

impl Drop for LowPriority {
    fn drop(&mut self) {
        set_process_priority(false);
    }
}

#[cfg(windows)]
fn set_process_priority(low: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    };
    unsafe {
        SetPriorityClass(
            GetCurrentProcess(),
            if low {
                BELOW_NORMAL_PRIORITY_CLASS
            } else {
                NORMAL_PRIORITY_CLASS
            },
        );
    }
}

#[cfg(not(windows))]
fn set_process_priority(_low: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_follow_the_hardware() {
        assert_eq!(classify(2, 16.0, false, None), Tier::Low);
        assert_eq!(classify(4, 6.0, false, None), Tier::Low);
        assert_eq!(classify(4, 8.0, false, None), Tier::Medium);
        assert_eq!(classify(8, 16.0, false, None), Tier::High);
        assert_eq!(classify(4, 16.0, true, Some(8.0)), Tier::High);
        // Una GPU dedicada pequeña no basta.
        assert_eq!(classify(4, 16.0, true, Some(2.0)), Tier::Medium);
    }

    #[test]
    fn performance_setting_moves_the_tier() {
        assert_eq!(effective_tier("auto", Tier::Medium), Tier::Medium);
        assert_eq!(effective_tier("quality", Tier::Low), Tier::High);
        assert_eq!(effective_tier("fast", Tier::High), Tier::Medium);
        assert_eq!(effective_tier("fast", Tier::Medium), Tier::Low);
        assert_eq!(models_for(Tier::High, true), ("turbo", "qwen3-4b"));
        assert_eq!(models_for(Tier::Low, false), ("base", "qwen3-1.7b"));
    }

    #[test]
    fn leaves_cores_free_during_meetings() {
        assert!(whisper_threads(true) <= 4);
        assert!(whisper_threads(true) <= whisper_threads(false));
    }
}
