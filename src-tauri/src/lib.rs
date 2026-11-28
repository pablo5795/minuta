mod applog;
mod audio;
mod docs;
mod llm;
mod models;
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
}

impl Job {
    fn id(&self) -> &str {
        match self {
            Job::Transcribe(id) | Job::Docs { id, .. } => id,
        }
    }
}

type ProcMap = Arc<Mutex<HashMap<String, Progress>>>;

struct AppState {
    recorder: Mutex<Option<(String, audio::Recorder)>>,
    processing: ProcMap,
    queue: Mutex<Sender<Job>>,
    download: Arc<models::Download>,
    llm_child: llm::ChildHandle,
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
fn worker(processing: ProcMap, llm: Arc<Mutex<llm::Llm>>) -> Sender<Job> {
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
                        let model = models::active_whisper().ok_or_else(|| {
                            anyhow::anyhow!("Falta descargar el modelo de transcripción")
                        })?;
                        let model_path = models::model_path(model);
                        if whisper
                            .as_ref()
                            .map(|e| e.model != model_path)
                            .unwrap_or(true)
                        {
                            set("transcribe", "Cargando el modelo de transcripción", 0.0);
                            whisper = None;
                            whisper = Some(transcribe::Engine::load(&model_path)?);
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
                        let segments = transcribe::transcribe_meeting(
                            whisper.as_mut().unwrap(),
                            &dir,
                            on_progress,
                        )?;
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
                            if let Err(e) = run_docs(&llm, &id, true, true, &set) {
                                let _ = storage::update_meta(&id, |m| {
                                    m.docs_error = Some(e.to_string())
                                });
                            }
                        }
                        Ok(()) => {}
                    }
                }
                Job::Docs { acta, resumen, .. } => {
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
    recommended_whisper: &'static str,
    llm_ready: bool,
    llm_installed: bool,
    llm_runtime: bool,
    ram_gb: f64,
    gpu: Option<String>,
    models: Vec<ModelView>,
    meetings_dir: String,
}

#[derive(Serialize)]
struct ModelView {
    #[serde(flatten)]
    info: models::ModelInfo,
    installed: bool,
}

/// La GPU se consulta una vez (inicializar Vulkan cuesta un momento).
fn gpu_name() -> Option<String> {
    static GPU: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    GPU.get_or_init(transcribe::gpu_name).clone()
}

#[tauri::command]
fn app_info() -> AppInfo {
    let whisper = models::active_whisper();
    AppInfo {
        whisper_ready: whisper.is_some(),
        active_whisper: whisper.map(|m| m.id),
        recommended_whisper: models::recommended_whisper(),
        llm_ready: llm_ready(),
        llm_installed: models::active_llm().is_some(),
        llm_runtime: llm::runtime_available(),
        ram_gb: models::ram_gb(),
        gpu: gpu_name(),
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
    match audio::Recorder::start(&dir) {
        Ok(rec) => {
            *slot = Some((meta.id.clone(), rec));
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
    let queue = worker(processing.clone(), Arc::new(Mutex::new(engine)));

    tauri::Builder::default()
        .manage(AppState {
            recorder: Mutex::new(None),
            processing,
            queue: Mutex::new(queue),
            download: Arc::new(models::Download::default()),
            llm_child,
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
