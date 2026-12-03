//! Reuniones guardadas en disco.
//!
//! Cada reunión es una carpeta dentro de `Documentos\Minuta\Reuniones`:
//!
//! ```text
//! 2026-11-28_0930_a1b2/
//!   reunion.json        metadatos (título, fecha, duración, estado...)
//!   mic.wav             pista del micrófono (Yo), 16 kHz mono
//!   sistema.wav         pista del audio del sistema (Otros), 16 kHz mono
//!   mezcla.wav          las dos pistas juntas, para escucharla
//!   transcripcion.json  segmentos con tiempo, hablante y texto
//!   notas.md            notas del usuario
//!   acta.md             acta generada (editable)
//!   resumen.md          resumen generado (editable)
//!   extracto.json       notas intermedias de reuniones largas (caché)
//! ```

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const META: &str = "reunion.json";
pub const MIC: &str = "mic.wav";
pub const SYSTEM: &str = "sistema.wav";
pub const MIX: &str = "mezcla.wav";
pub const TRANSCRIPT: &str = "transcripcion.json";
pub const NOTES: &str = "notas.md";
pub const ACTA: &str = "acta.md";
pub const SUMMARY: &str = "resumen.md";
pub const DIGEST: &str = "extracto.json";
/// Lo transcrito durante la grabación (se borra al terminar).
pub const PARTIAL: &str = "parcial.json";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Recording,
    Processing,
    Ready,
    Error,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Speakers {
    pub yo: String,
    pub otros: String,
}

impl Default for Speakers {
    fn default() -> Self {
        Self {
            yo: "Yo".into(),
            otros: "Otros".into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Meta {
    pub id: String,
    pub title: String,
    pub created_at: DateTime<Local>,
    #[serde(default)]
    pub duration_s: f64,
    pub status: Status,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub speakers: Speakers,
    /// La transcripción se ha editado a mano después de generarse.
    #[serde(default)]
    pub edited: bool,
    /// Plantilla del acta (si no hay, se elige por el título).
    #[serde(default)]
    pub template_id: Option<String>,
    /// Extensión del resumen: "breve", "completo" o "detallado".
    #[serde(default = "default_length")]
    pub summary_length: String,
    /// La transcripción cambió después de generar el acta y el resumen.
    #[serde(default)]
    pub docs_stale: bool,
    /// Error al generar el acta o el resumen (la transcripción sí está bien).
    #[serde(default)]
    pub docs_error: Option<String>,
}

fn default_length() -> String {
    "completo".into()
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    /// "yo" u "otros"
    pub speaker: String,
    pub text: String,
}

pub fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Minuta")
}

pub fn default_meetings_root() -> PathBuf {
    dirs::document_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("Minuta")
        .join("Reuniones")
}

/// Carpeta de reuniones: la elegida en Ajustes o la predeterminada.
pub fn meetings_root() -> PathBuf {
    crate::models::load_config()
        .meetings_dir
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(default_meetings_root)
}

/// Lleva todas las reuniones a `new_root`. Usa `rename` (instantáneo en el
/// mismo disco) y, si la carpeta está en otro disco, copia y borra.
pub fn move_meetings(new_root: &Path) -> Result<usize> {
    let old_root = meetings_root();
    fs::create_dir_all(new_root)?;
    if same_dir(&old_root, new_root) {
        return Ok(0);
    }
    let mut moved = 0;
    if let Ok(entries) = fs::read_dir(&old_root) {
        for e in entries.flatten() {
            let from = e.path();
            if !from.join(META).exists() {
                continue;
            }
            let to = new_root.join(e.file_name());
            if to.exists() {
                bail!("Ya existe {} en la carpeta nueva", to.display());
            }
            if fs::rename(&from, &to).is_err() {
                copy_dir(&from, &to)?;
                fs::remove_dir_all(&from)?;
            }
            moved += 1;
        }
    }
    Ok(moved)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)?.flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()))?;
        } else {
            fs::copy(&p, to.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// Borra el audio (no la transcripción, el acta ni el resumen) de las reuniones
/// más antiguas que `days` días. Devuelve cuántas se han limpiado.
pub fn prune_audio(days: u32) -> usize {
    if days == 0 {
        return 0;
    }
    let limit = Local::now() - chrono::Duration::days(days as i64);
    let mut n = 0;
    for meta in list_meetings() {
        if meta.created_at >= limit || meta.status != Status::Ready {
            continue;
        }
        let Ok(dir) = meeting_dir(&meta.id) else {
            continue;
        };
        let mut any = false;
        for f in [MIC, SYSTEM, MIX] {
            if fs::remove_file(dir.join(f)).is_ok() {
                any = true;
            }
        }
        if any {
            n += 1;
        }
    }
    n
}

/// Solo se aceptan ids generados por la app, para que nunca se salga de la carpeta.
fn check_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        bail!("Identificador de reunión no válido")
    }
}

pub fn meeting_dir(id: &str) -> Result<PathBuf> {
    check_id(id)?;
    Ok(meetings_root().join(id))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn create_meeting(title: &str) -> Result<Meta> {
    let now = Local::now();
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..4];
    let id = format!("{}_{}", now.format("%Y-%m-%d_%H%M%S"), suffix);
    let dir = meetings_root().join(&id);
    fs::create_dir_all(&dir).with_context(|| format!("No se pudo crear {}", dir.display()))?;
    let title = title.trim();
    let meta = Meta {
        id,
        title: if title.is_empty() {
            default_title(&now)
        } else {
            title.to_string()
        },
        created_at: now,
        duration_s: 0.0,
        status: Status::Recording,
        error: None,
        speakers: Speakers::default(),
        edited: false,
        template_id: None,
        summary_length: default_length(),
        docs_stale: false,
        docs_error: None,
    };
    save_meta(&meta)?;
    Ok(meta)
}

pub fn default_title(now: &DateTime<Local>) -> String {
    format!("Reunión del {}", now.format("%d/%m/%Y %H:%M"))
}

pub fn load_meta(id: &str) -> Result<Meta> {
    let path = meeting_dir(id)?.join(META);
    let bytes = fs::read(&path).with_context(|| format!("No existe la reunión {id}"))?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn save_meta(meta: &Meta) -> Result<()> {
    write_json(&meeting_dir(&meta.id)?.join(META), meta)
}

pub fn update_meta(id: &str, f: impl FnOnce(&mut Meta)) -> Result<Meta> {
    let mut meta = load_meta(id)?;
    f(&mut meta);
    save_meta(&meta)?;
    Ok(meta)
}

pub fn load_transcript(id: &str) -> Result<Vec<Segment>> {
    let path = meeting_dir(id)?.join(TRANSCRIPT);
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub fn save_transcript(id: &str, segments: &[Segment]) -> Result<()> {
    write_json(&meeting_dir(id)?.join(TRANSCRIPT), &segments)
}

pub fn load_notes(id: &str) -> Result<String> {
    let path = meeting_dir(id)?.join(NOTES);
    Ok(fs::read_to_string(path).unwrap_or_default())
}

pub fn save_notes(id: &str, notes: &str) -> Result<()> {
    fs::write(meeting_dir(id)?.join(NOTES), notes)?;
    Ok(())
}

/// Documento generado: "acta" o "resumen". Vacío si aún no existe.
pub fn doc_file(kind: &str) -> Result<&'static str> {
    match kind {
        "acta" => Ok(ACTA),
        "resumen" => Ok(SUMMARY),
        _ => bail!("Documento desconocido: {kind}"),
    }
}

pub fn load_doc(id: &str, kind: &str) -> Result<String> {
    Ok(fs::read_to_string(meeting_dir(id)?.join(doc_file(kind)?)).unwrap_or_default())
}

pub fn save_doc(id: &str, kind: &str, text: &str) -> Result<()> {
    fs::write(meeting_dir(id)?.join(doc_file(kind)?), text)?;
    Ok(())
}

pub fn delete_meeting(id: &str) -> Result<()> {
    let dir = meeting_dir(id)?;
    if dir.join(META).exists() {
        fs::remove_dir_all(dir)?;
        Ok(())
    } else {
        Err(anyhow!("No existe la reunión {id}"))
    }
}

/// Todas las reuniones, de la más reciente a la más antigua.
pub fn list_meetings() -> Vec<Meta> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(meetings_root()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Ok(meta) = load_meta(&name) {
                out.push(meta);
            }
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(m.created_at));
    out
}

/// Busca el texto (sin distinguir mayúsculas ni tildes) en título, transcripción, notas, acta y resumen.
pub fn matches(meta: &Meta, query: &str) -> bool {
    let q = normalize(query);
    if q.is_empty() {
        return true;
    }
    if normalize(&meta.title).contains(&q) {
        return true;
    }
    if let Ok(segments) = load_transcript(&meta.id) {
        if segments.iter().any(|s| normalize(&s.text).contains(&q)) {
            return true;
        }
    }
    if load_notes(&meta.id)
        .map(|n| normalize(&n).contains(&q))
        .unwrap_or(false)
    {
        return true;
    }
    ["acta", "resumen"].iter().any(|k| {
        load_doc(&meta.id, k)
            .map(|d| normalize(&d).contains(&q))
            .unwrap_or(false)
    })
}

pub fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            other => other,
        })
        .collect()
}

/// Al arrancar: las reuniones que se quedaron a medias (la app se cerró o falló)
/// se marcan con error para que el usuario pueda reintentar la transcripción.
pub fn recover_interrupted() {
    for meta in list_meetings() {
        if matches!(meta.status, Status::Recording | Status::Processing) {
            let _ = update_meta(&meta.id, |m| {
                m.status = Status::Error;
                m.error = Some(
                    "Se interrumpió antes de terminar. Puedes reintentar la transcripción.".into(),
                );
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_tricks() {
        assert!(check_id("2026-11-28_093000_ab12").is_ok());
        assert!(check_id("../etc").is_err());
        assert!(check_id("a/b").is_err());
        assert!(check_id("").is_err());
    }

    #[test]
    fn normalize_ignores_accents_and_case() {
        assert_eq!(normalize("Reunión CLIENTE"), "reunion cliente");
    }
}
