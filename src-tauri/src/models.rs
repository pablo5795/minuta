//! Modelos locales: Whisper (transcripción) y el LLM (acta y resumen), y su descarga.

use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;

#[derive(Serialize, Clone, Debug)]
pub struct ModelInfo {
    pub id: &'static str,
    /// "whisper" o "llm"
    pub kind: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub approx_mb: u64,
    /// Solo modelos de IA: contexto en tokens con el que se arranca.
    pub context: usize,
    /// Solo modelos de IA: modelo que «piensa» antes de responder si no se
    /// le dice lo contrario (se le pide que no lo haga: aquí no aporta).
    pub no_think: bool,
}

pub const MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "turbo",
        kind: "whisper",
        name: "Whisper large-v3-turbo",
        description: "El más preciso. Ideal con GPU o con un procesador potente.",
        file: "ggml-large-v3-turbo-q5_0.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        approx_mb: 547,
        context: 0,
        no_think: false,
    },
    ModelInfo {
        id: "small",
        kind: "whisper",
        name: "Whisper small",
        description: "Equilibrado: rápido y bastante preciso. Para la mayoría de equipos.",
        file: "ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        approx_mb: 181,
        context: 0,
        no_think: false,
    },
    ModelInfo {
        id: "base",
        kind: "whisper",
        name: "Whisper base",
        description: "El más rápido y ligero, para equipos justos. Comete más errores.",
        file: "ggml-base-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
        approx_mb: 57,
        context: 0,
        no_think: false,
    },
    ModelInfo {
        id: "qwen3-4b",
        kind: "llm",
        name: "Qwen3 4B Instruct",
        description: "Actas y resúmenes de más calidad. Necesita unos 4 GB de memoria libres mientras trabaja.",
        file: "Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        url: "https://huggingface.co/lmstudio-community/Qwen3-4B-Instruct-2507-GGUF/resolve/main/Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        approx_mb: 2384,
        context: 10_240,
        no_think: false,
    },
    ModelInfo {
        id: "qwen3-1.7b",
        kind: "llm",
        name: "Qwen3 1.7B",
        description: "Más rápido y ligero (unos 2 GB de memoria), para equipos justos. Actas algo más simples.",
        file: "Qwen3-1.7B-Q4_K_M.gguf",
        url: "https://huggingface.co/ggml-org/Qwen3-1.7B-GGUF/resolve/main/Qwen3-1.7B-Q4_K_M.gguf",
        approx_mb: 1220,
        context: 8_192,
        no_think: true,
    },
];

pub const LLM_DEFAULT: &str = "qwen3-4b";

pub fn find(id: &str) -> Result<&'static ModelInfo> {
    MODELS
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| anyhow!("Modelo desconocido: {id}"))
}

pub fn models_dir() -> PathBuf {
    crate::storage::app_data_dir().join("modelos")
}

pub fn model_path(m: &ModelInfo) -> PathBuf {
    models_dir().join(m.file)
}

pub fn is_installed(m: &ModelInfo) -> bool {
    std::fs::metadata(model_path(m))
        .map(|md| md.len() > m.approx_mb * 1024 * 1024 * 8 / 10)
        .unwrap_or(false)
}

pub fn ram_gb() -> f64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory() as f64 / 1024f64.powi(3)
}

/// Modelo de IA que corresponde a un fichero (para saber su contexto).
pub fn by_path(path: &std::path::Path) -> Option<&'static ModelInfo> {
    let name = path.file_name()?.to_str()?;
    MODELS.iter().find(|m| m.file == name)
}

// ------------------------------------------------------------------ ajustes

/// Ajustes de la app (`%LOCALAPPDATA%\Minuta\ajustes.json`). Todos los campos
/// tienen valor por defecto, así que los ficheros de versiones anteriores sirven.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Modelo de Whisper elegido (en la fase 1 se llamaba "model").
    #[serde(alias = "model")]
    pub whisper: Option<String>,
    pub llm: Option<String>,
    /// Micrófono y salida de audio a capturar (None = los predeterminados de Windows).
    pub mic_device: Option<String>,
    pub output_device: Option<String>,
    /// Detectar reuniones y preguntar si grabar.
    pub detect: bool,
    /// Apps vigiladas: "teams", "zoom", "browser", "webex", "slack".
    pub detect_apps: Vec<String>,
    /// Atajo global para empezar o parar ("Ctrl+Alt+R"); None = desactivado.
    pub shortcut: Option<String>,
    /// "system", "light" o "dark".
    pub theme: String,
    pub autostart: bool,
    /// Al cerrar la ventana, seguir en la bandeja para detectar reuniones.
    pub background: bool,
    /// Carpeta de reuniones (None = Documentos\Minuta\Reuniones).
    pub meetings_dir: Option<String>,
    /// Borrar el audio de las reuniones pasados estos días (0 = nunca).
    pub audio_retention_days: u32,
    /// Rendimiento: "auto", "quality" (máxima calidad) o "fast" (más rápido).
    pub performance: String,
    /// Transcribir durante la reunión: "auto", "on" u "off".
    pub live_transcription: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            whisper: None,
            llm: None,
            mic_device: None,
            output_device: None,
            detect: true,
            detect_apps: vec!["teams".into(), "zoom".into(), "browser".into()],
            shortcut: Some("Ctrl+Alt+R".into()),
            theme: "system".into(),
            autostart: false,
            background: true,
            meetings_dir: None,
            audio_retention_days: 0,
            performance: "auto".into(),
            live_transcription: "auto".into(),
        }
    }
}

impl Config {
    pub fn set(&mut self, m: &ModelInfo) {
        match m.kind {
            "llm" => self.llm = Some(m.id.to_string()),
            _ => self.whisper = Some(m.id.to_string()),
        }
    }
}

fn config_path() -> PathBuf {
    crate::storage::app_data_dir().join("ajustes.json")
}

pub fn load_config() -> Config {
    std::fs::read(config_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_config(c: &Config) -> Result<()> {
    std::fs::create_dir_all(crate::storage::app_data_dir())?;
    std::fs::write(config_path(), serde_json::to_vec_pretty(c)?)?;
    Ok(())
}

fn active(id: Option<&str>) -> Option<&'static ModelInfo> {
    let m = find(id?).ok()?;
    is_installed(m).then_some(m)
}

/// Modelo de Whisper elegido y ya descargado, si lo hay.
pub fn active_whisper() -> Option<&'static ModelInfo> {
    active(load_config().whisper.as_deref())
}

/// Modelo de lenguaje elegido y ya descargado, si lo hay.
pub fn active_llm() -> Option<&'static ModelInfo> {
    let cfg = load_config();
    // Si se descargó a mano o se perdió el ajuste, se usa el predeterminado.
    active(cfg.llm.as_deref()).or_else(|| active(Some(LLM_DEFAULT)))
}

// ------------------------------------------------------------------ descarga

#[derive(Default)]
pub struct Download {
    pub running: AtomicBool,
    pub cancel: AtomicBool,
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    pub error: Mutex<Option<String>>,
    pub model: Mutex<Option<String>>,
}

#[derive(Serialize)]
pub struct DownloadStatus {
    pub running: bool,
    pub model: Option<String>,
    pub downloaded: u64,
    pub total: u64,
    pub error: Option<String>,
}

impl Download {
    pub fn status(&self) -> DownloadStatus {
        DownloadStatus {
            running: self.running.load(Ordering::Relaxed),
            model: self.model.lock().unwrap().clone(),
            downloaded: self.downloaded.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            error: self.error.lock().unwrap().clone(),
        }
    }

    pub async fn run(&self, m: &'static ModelInfo) -> Result<()> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(anyhow!("Ya hay una descarga en curso"));
        }
        self.cancel.store(false, Ordering::SeqCst);
        self.downloaded.store(0, Ordering::Relaxed);
        self.total
            .store(m.approx_mb * 1024 * 1024, Ordering::Relaxed);
        *self.error.lock().unwrap() = None;
        *self.model.lock().unwrap() = Some(m.id.to_string());

        let result = self.fetch(m).await;
        if let Err(e) = &result {
            *self.error.lock().unwrap() = Some(e.to_string());
        }
        self.running.store(false, Ordering::SeqCst);
        result
    }

    async fn fetch(&self, m: &'static ModelInfo) -> Result<()> {
        tokio::fs::create_dir_all(models_dir()).await?;
        let final_path = model_path(m);
        let part = final_path.with_extension("bin.part");

        let resp = reqwest::Client::new()
            .get(m.url)
            .send()
            .await
            .map_err(|e| anyhow!("No se pudo conectar para descargar el modelo: {e}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("La descarga falló ({})", resp.status()));
        }
        if let Some(len) = resp.content_length() {
            self.total.store(len, Ordering::Relaxed);
        }
        let mut file = tokio::fs::File::create(&part).await?;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            if self.cancel.load(Ordering::Relaxed) {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(anyhow!("Descarga cancelada"));
            }
            let chunk = chunk.map_err(|e| anyhow!("Se cortó la descarga: {e}"))?;
            file.write_all(&chunk).await?;
            self.downloaded
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        file.flush().await?;
        drop(file);

        let expected = self.total.load(Ordering::Relaxed);
        let got = self.downloaded.load(Ordering::Relaxed);
        if got < expected {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(anyhow!(
                "La descarga quedó incompleta. Vuelve a intentarlo."
            ));
        }
        tokio::fs::rename(&part, &final_path).await?;

        let mut cfg = load_config();
        cfg.set(m);
        save_config(&cfg)?;
        Ok(())
    }
}
