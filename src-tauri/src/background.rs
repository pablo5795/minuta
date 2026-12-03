//! Todo lo que funciona con la ventana cerrada: icono en la bandeja, atajo
//! global, inicio con Windows, avisos y la vigilancia de reuniones.

use crate::detect::{self, Event, Tracker};
use crate::models;
use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// Aviso que muestra la ventanita de la esquina.
#[derive(Serialize, Clone, Debug)]
pub struct Notice {
    /// "start" (reunión detectada), "end" (reunión terminada) o "info".
    pub kind: String,
    pub title: String,
    pub text: String,
    /// Nombre de la app de la reunión, para el título de la grabación.
    pub label: String,
}

#[derive(Default)]
pub struct NoticeState(pub Mutex<Option<Notice>>);

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

// ------------------------------------------------------------------ avisos

const NOTICE_W: f64 = 380.0;
const NOTICE_H: f64 = 172.0;

pub fn show_notice(app: &AppHandle, notice: Notice) {
    *app.state::<NoticeState>().0.lock().unwrap() = Some(notice);
    if let Some(w) = app.get_webview_window("aviso") {
        let _ = w.emit("aviso-update", ());
        let _ = w.show();
        return;
    }
    let mut builder = WebviewWindowBuilder::new(app, "aviso", WebviewUrl::App("aviso.html".into()))
        .title("Minuta")
        .inner_size(NOTICE_W, NOTICE_H)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false);
    // Esquina inferior derecha, por encima de la barra de tareas.
    if let Ok(Some(m)) = app.primary_monitor() {
        let s = m.scale_factor();
        let wa = m.work_area();
        let x = (wa.position.x as f64 + wa.size.width as f64) / s - NOTICE_W - 16.0;
        let y = (wa.position.y as f64 + wa.size.height as f64) / s - NOTICE_H - 16.0;
        builder = builder.position(x, y);
    }
    match builder.build() {
        Ok(_) => crate::applog::write("Aviso mostrado"),
        Err(e) => crate::applog::write(&format!("No se pudo mostrar el aviso: {e}")),
    }
}

pub fn close_notice(app: &AppHandle) {
    *app.state::<NoticeState>().0.lock().unwrap() = None;
    if let Some(w) = app.get_webview_window("aviso") {
        let _ = w.close();
    }
}

#[tauri::command]
pub fn notice_info(state: tauri::State<'_, NoticeState>) -> Option<Notice> {
    state.0.lock().unwrap().clone()
}

/// Botones del aviso: "record", "stop" o "dismiss".
#[tauri::command]
pub fn notice_action(app: AppHandle, action: String) {
    let notice = app.state::<NoticeState>().0.lock().unwrap().clone();
    close_notice(&app);
    match action.as_str() {
        "record" => {
            let label = notice.map(|n| n.label).unwrap_or_default();
            let title = if label.is_empty() || label == "el navegador" {
                String::new()
            } else {
                format!("Reunión de {label}")
            };
            let _ = app.emit_to("main", "ui-start-recording", title);
            show_main(&app);
        }
        "stop" => {
            let _ = app.emit_to("main", "ui-stop-recording", ());
            show_main(&app);
        }
        _ => {}
    }
}

/// Aviso breve (por ejemplo, al empezar a grabar con el atajo y la ventana oculta).
/// Asíncrono: crear una ventana desde un comando síncrono bloquea Tauri en Windows.
#[tauri::command]
pub async fn notify_info(app: AppHandle, title: String, text: String) {
    show_notice(
        &app,
        Notice {
            kind: "info".into(),
            title,
            text,
            label: String::new(),
        },
    );
}

// ------------------------------------------------------------------ vigilancia de reuniones

#[derive(Serialize)]
pub struct DetectionCheck {
    pub snapshot: detect::Snapshot,
    pub found: Option<detect::Detected>,
    pub enabled: bool,
}

/// Botón «Comprobar ahora» de Ajustes: qué ve Minuta en este momento.
#[tauri::command]
pub async fn detection_check() -> DetectionCheck {
    let cfg = models::load_config();
    let (snapshot, found) = detect::detect_now(&cfg.detect_apps);
    DetectionCheck {
        snapshot,
        found,
        enabled: cfg.detect,
    }
}

/// Cada 3 s mira si hay una reunión (programa de reuniones usando el
/// micrófono) y avisa al empezar y al terminar.
pub fn start_monitor(app: AppHandle, is_recording: impl Fn(&AppHandle) -> bool + Send + 'static) {
    std::thread::spawn(move || {
        let mut tracker = Tracker::default();
        let mut last_seen = String::new();
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let cfg = models::load_config();
            let now = if cfg.detect {
                let (snap, found) = detect::detect_now(&cfg.detect_apps);
                // Se anota cada cambio para poder ver luego por qué saltó o no el aviso.
                let seen = snap.describe();
                if seen != last_seen {
                    let extra = snap
                        .error
                        .as_deref()
                        .map(|e| format!(" (la consulta de audio falló: {e})"))
                        .unwrap_or_default();
                    let verdict = match &found {
                        Some(d) => format!(" → reunión en {}", d.label),
                        None if snap.users.is_empty() => String::new(),
                        None => " → ninguna app de reuniones activada en Ajustes".into(),
                    };
                    crate::applog::write(&format!("Detección: {seen}{verdict}{extra}"));
                    last_seen = seen;
                }
                found
            } else {
                None
            };
            let recording = is_recording(&app);
            match tracker.update(now, recording, 3) {
                Some(Event::Started(d)) => {
                    crate::applog::write(&format!("Reunión detectada: {} ({})", d.label, d.key));
                    let place = if d.app == "browser" && d.label == "el navegador" {
                        "Tu navegador está usando el micrófono".to_string()
                    } else {
                        format!("Reunión detectada en {}", d.label)
                    };
                    show_notice(
                        &app,
                        Notice {
                            kind: "start".into(),
                            title: place,
                            text: "¿Quieres grabarla y generar el acta?".into(),
                            label: d.label,
                        },
                    );
                }
                Some(Event::Ended(d)) => {
                    crate::applog::write(&format!("Reunión terminada: {}", d.label));
                    let pending = app.state::<NoticeState>().0.lock().unwrap().clone();
                    if recording {
                        show_notice(
                            &app,
                            Notice {
                                kind: "end".into(),
                                title: format!("Parece que la reunión de {} ha terminado", d.label),
                                text: "¿Detener la grabación y generar el acta?".into(),
                                label: d.label,
                            },
                        );
                    } else if pending.map(|n| n.kind == "start").unwrap_or(false) {
                        // Nadie contestó al aviso y la reunión ya acabó.
                        close_notice(&app);
                    }
                }
                None => {}
            }
        }
    });
}

// ------------------------------------------------------------------ bandeja

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Abrir Minuta", true, None::<&str>)?;
    let toggle = MenuItem::with_id(
        app,
        "toggle",
        "Empezar o detener la grabación",
        true,
        None::<&str>,
    )?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Salir de Minuta", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &toggle, &sep, &quit])?;
    let mut tray = TrayIconBuilder::with_id("minuta")
        .tooltip("Minuta")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id.as_ref() {
            "open" => show_main(app),
            "toggle" => {
                let _ = app.emit_to("main", "ui-toggle-recording", ());
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = e
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

// ------------------------------------------------------------------ atajo global

pub fn apply_shortcut(app: &AppHandle, shortcut: Option<&str>) -> anyhow::Result<()> {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;
    let gs = app.global_shortcut();
    gs.unregister_all()?;
    if let Some(s) = shortcut.filter(|s| !s.trim().is_empty()) {
        gs.register(s).map_err(|e| {
            anyhow::anyhow!(
                "No se pudo usar el atajo «{s}»: {e}. Puede que otro programa lo esté usando."
            )
        })?;
    }
    Ok(())
}

pub fn shortcut_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    use tauri_plugin_global_shortcut::ShortcutState;
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                let _ = app.emit_to("main", "ui-toggle-recording", ());
            }
        })
        .build()
}

// ------------------------------------------------------------------ inicio con Windows

#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> anyhow::Result<()> {
    use winreg::HKCU;
    let (run, _) = HKCU.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        let exe = std::env::current_exe()?;
        run.set_value("Minuta", &format!("\"{}\" --minimized", exe.display()))?;
    } else {
        let _ = run.delete_value("Minuta");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_autostart(_enabled: bool) -> anyhow::Result<()> {
    Ok(())
}
