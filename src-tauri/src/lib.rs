mod applog;
mod audio;
mod background;
mod detect;
mod docs;
mod export;
mod llm;
mod models;
mod perf;
mod storage;
mod templates;
mod transcribe;
mod vad;

use serde::Serialize;
use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use storage::{Meta, Segment, Status};
use tauri::{Manager, State};
use templates::Template;

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

#[derive(Serialize, Clone, Debug)]
struct Progress {
    /// "transcribe" mientras se transcribe; "docs" mientras se generan acta y resumen
    kind: String,
    stage: String,
    progress: f32,
}

#[derive(Clone, Debug)]
enum Job {
    /// Transcribir y, si hay modelo de IA, generar acta y resumen.
    Transcribe(String),
    /// Solo regenerar el acta, el resumen o ambos.
    Docs {
        id: String,
        acta: bool,
        resumen: bool,
    },
    /// Ir transcribiendo una reunión mientras se graba (hasta que se pare).
    Live(String),
}

impl Job {
    fn id(&self) -> &str {
        match self {
            Job::Transcribe(id) | Job::Docs { id, .. } | Job::Live(id) => id,
        }
    }
}

type ProcMap = Arc<Mutex<HashMap<String, Progress>>>;

/// Reunión que se está grabando y transcribiendo a la vez, si la hay.
type LiveId = Arc<Mutex<Option<String>>>;

struct AppState {
    recorder: Mutex<Option<(String, audio::Recorder)>>,
    processing: ProcMap,
    queue: Mutex<Sender<Job>>,
    download: Arc<models::Download>,
    llm_child: llm::ChildHandle,
    live: LiveId,
}

impl AppState {
    fn enqueue(&self, job: Job) {
        let kind = if matches!(job, Job::Transcribe(_)) {
            "transcribe"
        } else {
            "docs"
        };
        self.processing.lock().unwrap().insert(
            job.id().to_string(),
            Progress {
                kind: kind.into(),
                stage: "En cola".into(),
                progress: 0.0,
            },
        );
        let _ = self.queue.lock().unwrap().send(job);
    }

    fn busy(&self, id: &str) -> bool {
        self.processing.lock().unwrap().contains_key(id)
    }
}

fn llm_ready() -> bool {
    models::active_llm().is_some() && llm::runtime_available()
}

fn template_for(meta: &Meta) -> Template {
    meta.template_id
        .as_deref()
        .and_then(templates::find)
        .unwrap_or_else(|| templates::for_title(&meta.title))
}

fn run_docs(
    llm: &Arc<Mutex<llm::Llm>>,
    id: &str,
    acta: bool,
    resumen: bool,
    set: &dyn Fn(&str, &str, f32),
) -> anyhow::Result<()> {
    let model =
        models::active_llm().ok_or_else(|| anyhow::anyhow!("Falta descargar el modelo de IA"))?;
    let meta = storage::load_meta(id)?;
    let template = template_for(&meta);
    let req = docs::Request { acta, resumen };
    let mut engine = llm.lock().unwrap();
    let started = std::time::Instant::now();
    let result = docs::generate(
        &mut engine,
        &models::model_path(model),
        &meta,
        &template,
        &req,
        &|stage, p| set("docs", stage, p),
    );
    applog::write(&format!(
        "Acta/resumen de {id}: {:.1} s{}",
        started.elapsed().as_secs_f64(),
        result
            .as_ref()
            .err()
            .map(|e| format!(" · error: {e}"))
            .unwrap_or_default()
    ));
    result?;
    storage::update_meta(id, |m| {
        m.docs_error = None;
        if m.template_id.is_none() {
            m.template_id = Some(template.id.clone());
        }
        if acta && resumen {
            m.docs_stale = false;
        }
    })?;
    Ok(())
}

/// Hilo que procesa los trabajos de uno en uno.
/// Carga Whisper si no está ya cargado con el modelo elegido.
fn ensure_whisper(
    whisper: &mut Option<transcribe::Engine>,
) -> anyhow::Result<&mut transcribe::Engine> {
    let model = models::active_whisper()
        .ok_or_else(|| anyhow::anyhow!("Falta descargar el modelo de transcripción"))?;
    let path = models::model_path(model);
    if whisper.as_ref().map(|e| e.model != path).unwrap_or(true) {
        *whisper = None;
        *whisper = Some(transcribe::Engine::load(&path)?);
    }
    Ok(whisper.as_mut().unwrap())
}

/// Transcribe por tramos mientras dure la grabación de `id`.
fn live_loop(whisper: &mut Option<transcribe::Engine>, live: &LiveId, id: &str) {
    let recording = || live.lock().unwrap().as_deref() == Some(id);
    let Ok(dir) = storage::meeting_dir(id) else {
        return;
    };
    let engine = match ensure_whisper(whisper) {
        Ok(e) => e,
        Err(e) => {
            applog::write(&format!("Sin transcripción durante la reunión: {e}"));
            return;
        }
    };
    // Durante la llamada se deja libre la mitad del procesador.
    let full_threads = engine.threads;
    engine.threads = perf::whisper_threads(true);
    applog::write(&format!(
        "Transcribiendo durante la reunión ({}, {} hilos)",
        engine.device(),
        engine.threads
    ));
    let mut total = 0.0;
    let mut spent = Duration::ZERO;
    while recording() {
        // Cada 10 s se mira si hay frases terminadas que transcribir.
        for _ in 0..20 {
            if !recording() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if !recording() {
            break;
        }
        let t = std::time::Instant::now();
        match transcribe::live_step(engine, &dir) {
            Ok(s) => {
                total += s;
                spent += t.elapsed();
            }
            Err(e) => {
                applog::write(&format!("Se deja de transcribir durante la reunión: {e}"));
                break;
            }
        }
    }
    engine.threads = full_threads;
    if total > 0.0 {
        applog::write(&format!(
            "Durante la reunión: {total:.0} s de voz transcritos en {:.1} s",
            spent.as_secs_f64()
        ));
    }
}

fn worker(processing: ProcMap, llm: Arc<Mutex<llm::Llm>>, live: LiveId) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        // Whisper se queda cargado entre reuniones; cargarlo cuesta unos segundos.
        let mut whisper: Option<transcribe::Engine> = None;
        let mut last_job = std::time::Instant::now();
        loop {
            let job = match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    // Libera la memoria de los modelos si llevan un rato parados.
                    llm.lock()
                        .unwrap()
                        .shutdown_if_idle(Duration::from_secs(180));
                    if last_job.elapsed() > Duration::from_secs(180) {
                        whisper = None;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            last_job = std::time::Instant::now();
            let id = job.id().to_string();
            // Mientras procesa, Minuta cede el paso al resto de programas.
            let _priority = perf::LowPriority::begin();
            if let Job::Live(_) = job {
                live_loop(&mut whisper, &live, &id);
                last_job = std::time::Instant::now();
                continue;
            }
            let set = |kind: &str, stage: &str, progress: f32| {
                processing.lock().unwrap().insert(
                    id.clone(),
                    Progress {
                        kind: kind.into(),
                        stage: stage.into(),
                        progress,
                    },
                );
            };

            match job {
                Job::Transcribe(_) => {
                    let result = (|| -> anyhow::Result<()> {
                        let dir = storage::meeting_dir(&id)?;
                        set("transcribe", "Preparando el audio", 0.0);
                        if !dir.join(storage::MIX).exists() {
                            audio::write_mix(&dir)?;
                        }
                        if whisper.is_none() {
                            set("transcribe", "Cargando el modelo de transcripción", 0.0);
                        }
                        let engine = ensure_whisper(&mut whisper)?;
                        // Con GPU dedicada y memoria de sobra, el modelo de IA
                        // va cargando mientras se transcribe.
                        let hw = perf::hardware();
                        if hw.tier == perf::Tier::High && hw.gpu_dedicated && llm_ready() {
                            if let Some(m) = models::active_llm() {
                                let (llm2, path) = (llm.clone(), models::model_path(m));
                                std::thread::spawn(move || {
                                    let _ = llm2.lock().unwrap().warm(&path);
                                });
                            }
                        }
                        set("transcribe", "Transcribiendo", 0.0);
                        let (proc2, id2) = (processing.clone(), id.clone());
                        let on_progress: transcribe::ProgressFn = Arc::new(move |p| {
                            proc2.lock().unwrap().insert(
                                id2.clone(),
                                Progress {
                                    kind: "transcribe".into(),
                                    stage: "Transcribiendo".into(),
                                    progress: p,
                                },
                            );
                        });
                        let segments = transcribe::transcribe_meeting(engine, &dir, on_progress)?;
                        storage::save_transcript(&id, &segments)?;
                        storage::update_meta(&id, |m| {
                            m.status = Status::Ready;
                            m.error = None;
                            m.edited = false;
                        })?;
                        Ok(())
                    })();
                    match result {
                        Err(e) => {
                            applog::write(&format!("Error al transcribir {id}: {e}"));
                            let _ = storage::update_meta(&id, |m| {
                                m.status = Status::Error;
                                m.error = Some(e.to_string());
                            });
                        }
                        Ok(()) if llm_ready() => {
                            // En equipos con poca memoria no caben los dos modelos a la vez.
                            if perf::free_whisper_before_llm() {
                                whisper = None;
                            }
                            if let Err(e) = run_docs(&llm, &id, true, true, &set) {
                                let _ = storage::update_meta(&id, |m| {
                                    m.docs_error = Some(e.to_string())
                                });
                            }
                        }
                        Ok(()) => {}
                    }
                }
                Job::Live(_) => unreachable!(),
                Job::Docs { acta, resumen, .. } => {
                    if perf::free_whisper_before_llm() {
                        whisper = None;
                    }
                    set("docs", "Preparando el modelo de IA", 0.0);
                    if let Err(e) = run_docs(&llm, &id, acta, resumen, &set) {
                        let _ = storage::update_meta(&id, |m| m.docs_error = Some(e.to_string()));
                    }
                }
            }
            processing.lock().unwrap().remove(&id);
        }
    });
    tx
}

// ------------------------------------------------------------------ comandos: arranque y modelos

#[derive(Serialize)]
struct AppInfo {
    whisper_ready: bool,
    active_whisper: Option<&'static str>,
    active_llm: Option<&'static str>,
    recommended_whisper: &'static str,
    recommended_llm: &'static str,
    llm_ready: bool,
    llm_installed: bool,
    llm_runtime: bool,
    ram_gb: f64,
    gpu: Option<String>,
    hardware: perf::Hardware,
    /// Se transcribe durante las reuniones con los ajustes actuales.
    live: bool,
    /// Lo que haría la opción «Automático» en este equipo.
    live_auto: bool,
    models: Vec<ModelView>,
    meetings_dir: String,
}

#[derive(Serialize)]
struct ModelView {
    #[serde(flatten)]
    info: models::ModelInfo,
    installed: bool,
}

#[tauri::command]
async fn app_info() -> AppInfo {
    let whisper = models::active_whisper();
    let cfg = models::load_config();
    let (rec_whisper, rec_llm) = perf::recommended(&cfg);
    let hw = perf::hardware().clone();
    AppInfo {
        whisper_ready: whisper.is_some(),
        active_whisper: whisper.map(|m| m.id),
        active_llm: models::active_llm().map(|m| m.id),
        recommended_whisper: rec_whisper,
        recommended_llm: rec_llm,
        llm_ready: llm_ready(),
        llm_installed: models::active_llm().is_some(),
        llm_runtime: llm::runtime_available(),
        ram_gb: hw.ram_gb,
        gpu: hw.gpu.clone(),
        live: perf::live_transcription(&cfg),
        live_auto: perf::live_auto(),
        hardware: hw,
        models: models::MODELS
            .iter()
            .map(|m| ModelView {
                info: m.clone(),
                installed: models::is_installed(m),
            })
            .collect(),
        meetings_dir: storage::meetings_root().display().to_string(),
    }
}

#[tauri::command]
async fn download_model(state: State<'_, AppState>, model: String) -> CmdResult<()> {
    let m = models::find(&model).map_err(err)?;
    if models::is_installed(m) {
        let mut cfg = models::load_config();
        cfg.set(m);
        return models::save_config(&cfg).map_err(err);
    }
    let dl = state.download.clone();
    dl.run(m).await.map_err(err)
}

#[tauri::command]
fn download_status(state: State<'_, AppState>) -> models::DownloadStatus {
    state.download.status()
}

#[tauri::command]
fn cancel_download(state: State<'_, AppState>) {
    state
        .download
        .cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

// ------------------------------------------------------------------ comandos: reuniones

#[derive(Serialize)]
struct MeetingView {
    meta: Meta,
    transcript: Vec<Segment>,
    notes: String,
    acta: String,
    resumen: String,
    template: Template,
    audio_path: Option<String>,
    has_audio: bool,
}

#[tauri::command]
fn list_meetings(query: Option<String>) -> Vec<Meta> {
    let q = query.unwrap_or_default();
    storage::list_meetings()
        .into_iter()
        .filter(|m| storage::matches(m, &q))
        .collect()
}

#[tauri::command]
fn get_meeting(id: String) -> CmdResult<MeetingView> {
    let meta = storage::load_meta(&id).map_err(err)?;
    let dir = storage::meeting_dir(&id).map_err(err)?;
    let mix = dir.join(storage::MIX);
    Ok(MeetingView {
        transcript: storage::load_transcript(&id).map_err(err)?,
        notes: storage::load_notes(&id).map_err(err)?,
        acta: storage::load_doc(&id, "acta").map_err(err)?,
        resumen: storage::load_doc(&id, "resumen").map_err(err)?,
        template: template_for(&meta),
        audio_path: mix.exists().then(|| mix.display().to_string()),
        has_audio: dir.join(storage::MIC).exists() || dir.join(storage::SYSTEM).exists(),
        meta,
    })
}

#[tauri::command]
fn processing_status(state: State<'_, AppState>) -> HashMap<String, Progress> {
    state.processing.lock().unwrap().clone()
}

#[tauri::command]
fn rename_meeting(id: String, title: String) -> CmdResult<Meta> {
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("El título no puede estar vacío".into());
    }
    storage::update_meta(&id, |m| m.title = title).map_err(err)
}

#[tauri::command]
fn rename_speaker(id: String, speaker: String, name: String) -> CmdResult<Meta> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("El nombre no puede estar vacío".into());
    }
    storage::update_meta(&id, |m| match speaker.as_str() {
        "yo" => m.speakers.yo = name,
        _ => m.speakers.otros = name,
    })
    .map_err(err)
}

#[tauri::command]
fn save_transcript(id: String, segments: Vec<Segment>) -> CmdResult<Meta> {
    storage::save_transcript(&id, &segments).map_err(err)?;
    let has_docs = ["acta", "resumen"].iter().any(|k| {
        storage::load_doc(&id, k)
            .map(|d| !d.is_empty())
            .unwrap_or(false)
    });
    storage::update_meta(&id, |m| {
        m.edited = true;
        if has_docs {
            m.docs_stale = true;
        }
    })
    .map_err(err)
}

#[tauri::command]
fn save_notes(id: String, notes: String) -> CmdResult<()> {
    storage::save_notes(&id, &notes).map_err(err)
}

#[tauri::command]
fn save_doc(id: String, kind: String, text: String) -> CmdResult<()> {
    storage::save_doc(&id, &kind, &text).map_err(err)
}

#[tauri::command]
fn delete_meeting(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    if state.busy(&id) {
        return Err("No se puede borrar mientras se está procesando".into());
    }
    storage::delete_meeting(&id).map_err(err)
}

#[tauri::command]
fn retranscribe(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    if state.busy(&id) {
        return Ok(());
    }
    storage::update_meta(&id, |m| {
        m.status = Status::Processing;
        m.error = None;
        m.docs_error = None;
    })
    .map_err(err)?;
    state.enqueue(Job::Transcribe(id));
    Ok(())
}

#[tauri::command]
fn generate_docs(
    state: State<'_, AppState>,
    id: String,
    acta: bool,
    resumen: bool,
) -> CmdResult<()> {
    if !llm::runtime_available() {
        return Err("Falta el motor de IA (carpeta «llama» junto a Minuta.exe)".into());
    }
    if models::active_llm().is_none() {
        return Err("Falta descargar el modelo de IA".into());
    }
    if state.busy(&id) {
        return Err("Esta reunión ya se está procesando".into());
    }
    storage::update_meta(&id, |m| m.docs_error = None).map_err(err)?;
    state.enqueue(Job::Docs { id, acta, resumen });
    Ok(())
}

#[tauri::command]
fn set_meeting_template(id: String, template_id: String) -> CmdResult<Meta> {
    templates::find(&template_id).ok_or("No existe la plantilla")?;
    storage::update_meta(&id, |m| m.template_id = Some(template_id)).map_err(err)
}

#[tauri::command]
fn set_summary_length(id: String, length: String) -> CmdResult<Meta> {
    if !["breve", "completo", "detallado"].contains(&length.as_str()) {
        return Err("Extensión no válida".into());
    }
    storage::update_meta(&id, |m| m.summary_length = length).map_err(err)
}

#[tauri::command]
fn open_meeting_folder(id: String) -> CmdResult<()> {
    let dir = storage::meeting_dir(&id).map_err(err)?;
    #[cfg(target_os = "windows")]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let cmd = "xdg-open";
    std::process::Command::new(cmd)
        .arg(dir)
        .spawn()
        .map_err(err)?;
    Ok(())
}

// ------------------------------------------------------------------ comandos: plantillas

#[tauri::command]
fn list_templates() -> Vec<Template> {
    templates::load()
}

#[tauri::command]
fn save_template(template: Template) -> CmdResult<Template> {
    templates::upsert(template).map_err(err)
}

#[tauri::command]
fn delete_template(id: String) -> CmdResult<()> {
    templates::delete(&id).map_err(err)
}

#[tauri::command]
fn template_for_title(title: String) -> Template {
    templates::for_title(&title)
}

// ------------------------------------------------------------------ comandos: ajustes

#[derive(Serialize)]
struct SettingsView {
    settings: models::Config,
    devices: audio::DeviceList,
    meetings_dir: String,
    default_meetings_dir: String,
}

#[tauri::command]
fn get_settings() -> SettingsView {
    SettingsView {
        settings: models::load_config(),
        devices: audio::list_devices(),
        meetings_dir: storage::meetings_root().display().to_string(),
        default_meetings_dir: storage::default_meetings_root().display().to_string(),
    }
}

#[tauri::command]
fn save_settings(app: tauri::AppHandle, settings: models::Config) -> CmdResult<models::Config> {
    let old = models::load_config();
    let mut new = settings;
    // Estos se cambian con sus propios comandos (descarga de modelos, carpeta).
    new.whisper = old.whisper.clone();
    new.llm = old.llm.clone();
    new.meetings_dir = old.meetings_dir.clone();
    new.detect_apps
        .retain(|a| ["teams", "zoom", "browser", "webex", "slack"].contains(&a.as_str()));
    if !["system", "light", "dark"].contains(&new.theme.as_str()) {
        new.theme = "system".into();
    }
    if !["auto", "quality", "fast"].contains(&new.performance.as_str()) {
        new.performance = "auto".into();
    }
    if !["auto", "on", "off"].contains(&new.live_transcription.as_str()) {
        new.live_transcription = "auto".into();
    }
    if new.shortcut != old.shortcut {
        if let Err(e) = background::apply_shortcut(&app, new.shortcut.as_deref()) {
            let _ = background::apply_shortcut(&app, old.shortcut.as_deref());
            return Err(e.to_string());
        }
    }
    if new.autostart != old.autostart {
        background::set_autostart(new.autostart).map_err(err)?;
    }
    models::save_config(&new).map_err(err)?;
    if new.audio_retention_days != 0 && new.audio_retention_days != old.audio_retention_days {
        let days = new.audio_retention_days;
        std::thread::spawn(move || storage::prune_audio(days));
    }
    Ok(new)
}

/// Elige otra carpeta para las reuniones y lleva allí las que ya hay.
#[tauri::command]
async fn choose_meetings_dir(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    if state.recorder.lock().unwrap().is_some() || !state.processing.lock().unwrap().is_empty() {
        return Err(
            "Espera a que termine la grabación o el procesado antes de cambiar la carpeta".into(),
        );
    }
    let picked = app
        .dialog()
        .file()
        .set_title("Carpeta para las reuniones")
        .set_directory(storage::meetings_root())
        .blocking_pick_folder();
    let Some(dir) = picked.and_then(|p| p.as_path().map(|p| p.to_path_buf())) else {
        return Ok(None);
    };
    let moved = storage::move_meetings(&dir).map_err(err)?;
    let mut cfg = models::load_config();
    cfg.meetings_dir = Some(dir.display().to_string());
    models::save_config(&cfg).map_err(err)?;
    let _ = app.asset_protocol_scope().allow_directory(&dir, true);
    applog::write(&format!(
        "Carpeta de reuniones cambiada a {} ({moved} movidas)",
        dir.display()
    ));
    Ok(Some(dir.display().to_string()))
}

// ------------------------------------------------------------------ comandos: exportar

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn export_meeting(
    app: tauri::AppHandle,
    id: String,
    format: String,
    acta: bool,
    resumen: bool,
    transcript: bool,
    notes: bool,
    open: bool,
) -> CmdResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let meta = storage::load_meta(&id).map_err(err)?;
    let (ext, filter) = match format.as_str() {
        "md" => ("md", "Markdown"),
        "docx" => ("docx", "Documento de Word"),
        "pdf" => ("pdf", "PDF"),
        _ => return Err("Formato no válido".into()),
    };
    let dir = storage::default_meetings_root()
        .parent()
        .map(|p| p.join("Exportaciones"))
        .unwrap_or_else(storage::default_meetings_root);
    let _ = std::fs::create_dir_all(&dir);
    let picked = app
        .dialog()
        .file()
        .set_title("Exportar reunión")
        .set_directory(&dir)
        .set_file_name(format!("{}.{ext}", export::file_stem(&meta)))
        .add_filter(filter, &[ext])
        .blocking_save_file();
    let Some(mut path) = picked.and_then(|p| p.as_path().map(|p| p.to_path_buf())) else {
        return Ok(None);
    };
    if path.extension().is_none() {
        path.set_extension(ext);
    }
    let template = template_for(&meta);
    let acta_text = storage::load_doc(&id, "acta").map_err(err)?;
    let resumen_text = storage::load_doc(&id, "resumen").map_err(err)?;
    let segments = storage::load_transcript(&id).map_err(err)?;
    let notes_text = storage::load_notes(&id).map_err(err)?;
    let src = export::Source {
        meta: &meta,
        template_name: &template.name,
        acta: &acta_text,
        resumen: &resumen_text,
        transcript: &segments,
        notes: &notes_text,
    };
    let inc = export::Include {
        acta,
        resumen,
        transcript,
        notes,
    };
    export::export(&src, &inc, ext, &path).map_err(err)?;
    if open {
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("explorer").arg(&path).spawn();
        #[cfg(not(target_os = "windows"))]
        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
    }
    Ok(Some(path.display().to_string()))
}

// ------------------------------------------------------------------ comandos: grabación

#[derive(Serialize)]
struct RecordingView {
    id: String,
    title: String,
    template_id: Option<String>,
    devices: audio::Devices,
    levels: audio::Levels,
}

#[tauri::command]
fn start_recording(state: State<'_, AppState>, title: Option<String>) -> CmdResult<String> {
    let mut slot = state.recorder.lock().unwrap();
    if slot.is_some() {
        return Err("Ya hay una grabación en curso".into());
    }
    let meta = storage::create_meeting(title.as_deref().unwrap_or("")).map_err(err)?;
    let dir = storage::meeting_dir(&meta.id).map_err(err)?;
    let cfg = models::load_config();
    let live = perf::live_transcription(&cfg) && models::active_whisper().is_some();
    match audio::Recorder::start(&dir, cfg.mic_device, cfg.output_device) {
        Ok(rec) => {
            *slot = Some((meta.id.clone(), rec));
            if live {
                *state.live.lock().unwrap() = Some(meta.id.clone());
                let _ = state.queue.lock().unwrap().send(Job::Live(meta.id.clone()));
            }
            Ok(meta.id)
        }
        Err(e) => {
            let _ = storage::delete_meeting(&meta.id);
            Err(e.to_string())
        }
    }
}

#[tauri::command]
fn recording_status(state: State<'_, AppState>) -> Option<RecordingView> {
    let slot = state.recorder.lock().unwrap();
    let (id, rec) = slot.as_ref()?;
    let meta = storage::load_meta(id).ok();
    Some(RecordingView {
        id: id.clone(),
        title: meta.as_ref().map(|m| m.title.clone()).unwrap_or_default(),
        template_id: meta.and_then(|m| m.template_id),
        devices: rec.devices.clone(),
        levels: rec.levels(),
    })
}

#[tauri::command]
fn pause_recording(state: State<'_, AppState>, paused: bool) -> CmdResult<()> {
    let slot = state.recorder.lock().unwrap();
    let (_, rec) = slot.as_ref().ok_or("No hay ninguna grabación en curso")?;
    rec.set_paused(paused);
    Ok(())
}

#[tauri::command]
fn stop_recording(
    state: State<'_, AppState>,
    title: String,
    notes: String,
    template_id: Option<String>,
) -> CmdResult<String> {
    let (id, rec) = state
        .recorder
        .lock()
        .unwrap()
        .take()
        .ok_or("No hay ninguna grabación en curso")?;
    let duration = rec.stop();
    *state.live.lock().unwrap() = None;
    let title = title.trim().to_string();
    storage::update_meta(&id, |m| {
        if !title.is_empty() {
            m.title = title;
        }
        if let Ok(d) = &duration {
            m.duration_s = d.as_secs_f64();
        }
        m.template_id = template_id.filter(|t| templates::find(t).is_some());
        m.status = Status::Processing;
    })
    .map_err(err)?;
    if !notes.trim().is_empty() {
        storage::save_notes(&id, &notes).map_err(err)?;
    }
    if let Err(e) = duration {
        let msg = format!("La grabación no se guardó bien: {e}");
        let _ = storage::update_meta(&id, |m| {
            m.status = Status::Error;
            m.error = Some(msg.clone());
        });
        return Err(msg);
    }
    state.enqueue(Job::Transcribe(id.clone()));
    Ok(id)
}

#[tauri::command]
fn discard_recording(state: State<'_, AppState>) -> CmdResult<()> {
    if let Some((id, rec)) = state.recorder.lock().unwrap().take() {
        let _ = rec.stop();
        *state.live.lock().unwrap() = None;
        storage::delete_meeting(&id).map_err(err)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ arranque

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    storage::recover_interrupted();
    let processing: ProcMap = Arc::new(Mutex::new(HashMap::new()));
    let engine = llm::Llm::default();
    let llm_child = engine.child_handle();
    let live: LiveId = Arc::new(Mutex::new(None));
    let queue = worker(
        processing.clone(),
        Arc::new(Mutex::new(engine)),
        live.clone(),
    );

    tauri::Builder::default()
        // Si ya está abierta (por ejemplo, arrancó con Windows), se muestra esa.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            background::show_main(app)
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(background::shortcut_plugin())
        .manage(AppState {
            recorder: Mutex::new(None),
            processing,
            queue: Mutex::new(queue),
            download: Arc::new(models::Download::default()),
            llm_child,
            live,
        })
        .manage(background::NoticeState::default())
        .setup(|app| {
            let handle = app.handle().clone();
            let cfg = models::load_config();
            let _ = app
                .asset_protocol_scope()
                .allow_directory(storage::meetings_root(), true);
            if let Err(e) = background::setup_tray(&handle) {
                applog::write(&format!("No se pudo crear el icono de la bandeja: {e}"));
            }
            if let Err(e) = background::apply_shortcut(&handle, cfg.shortcut.as_deref()) {
                applog::write(&e.to_string());
            }
            // Al arrancar con Windows se queda en la bandeja.
            if !std::env::args().any(|a| a == "--minimized") {
                background::show_main(&handle);
            }
            background::start_monitor(handle.clone(), |app| {
                app.state::<AppState>().recorder.lock().unwrap().is_some()
            });
            let days = cfg.audio_retention_days;
            std::thread::spawn(move || {
                let n = storage::prune_audio(days);
                if n > 0 {
                    applog::write(&format!("Audio borrado de {n} reuniones antiguas"));
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    if models::load_config().background {
                        // Sigue en la bandeja para detectar reuniones.
                        api.prevent_close();
                        let _ = window.hide();
                    } else {
                        window.app_handle().exit(0);
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            download_model,
            download_status,
            cancel_download,
            list_meetings,
            get_meeting,
            processing_status,
            rename_meeting,
            rename_speaker,
            save_transcript,
            save_notes,
            save_doc,
            delete_meeting,
            retranscribe,
            generate_docs,
            set_meeting_template,
            set_summary_length,
            open_meeting_folder,
            list_templates,
            save_template,
            delete_template,
            template_for_title,
            get_settings,
            save_settings,
            choose_meetings_dir,
            export_meeting,
            background::notice_info,
            background::notice_action,
            background::notify_info,
            background::detection_check,
            start_recording,
            recording_status,
            pause_recording,
            stop_recording,
            discard_recording,
        ])
        .build(tauri::generate_context!())
        .expect("no se pudo iniciar Minuta")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                let state = app.state::<AppState>();
                // Cierra bien los WAV si se sale con una grabación en marcha.
                let taken = state.recorder.lock().unwrap().take();
                if let Some((_, rec)) = taken {
                    let _ = rec.stop();
                }
                // Y para el motor de IA, aunque esté generando.
                llm::kill(&state.llm_child);
            }
        });
}
