//! Detección de reuniones.
//!
//! Se pregunta a Windows qué programas están capturando audio de algún
//! micrófono ahora mismo (sesiones activas de WASAPI, al instante y sin
//! depender de permisos). Si eso falla, se usa el registro que alimenta el
//! icono de privacidad de la barra de tareas:
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone`
//! (un programa con `LastUsedTimeStop = 0` lo está usando).
//! Si es Teams, Zoom, Webex, Slack o un navegador, hay una reunión. Para el
//! navegador se mira además el título de sus ventanas (Meet, Zoom, Teams…).
//!
//! Sin micrófono (o con él silenciado en Windows) se mira quién está
//! reproduciendo sonido: una app de reuniones, o un navegador con una
//! reunión abierta, que suenan un rato seguido también son una reunión.

use serde::Serialize;

/// Programa que está usando el micrófono: ruta del ejecutable (con «\» o,
/// si viene del registro, con «#») o el nombre de una app de la Store.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct MicUser {
    pub key: String,
}

/// Ventana visible: ejecutable (en minúsculas) y título.
#[derive(Serialize, Debug, Clone)]
pub struct WindowInfo {
    pub exe: String,
    pub title: String,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Detected {
    /// "teams", "zoom", "webex", "slack" o "browser" (como en Ajustes).
    pub app: String,
    /// Nombre para mostrar: «Microsoft Teams», «Google Meet»…
    pub label: String,
    /// Identifica el programa, para no preguntar dos veces por la misma reunión.
    pub key: String,
    /// Detectada por el sonido que reproduce, no por el micrófono.
    pub by_sound: bool,
}

const BROWSERS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
];

fn exe_of(key: &str) -> String {
    key.rsplit(['#', '\\', '/'])
        .next()
        .unwrap_or(key)
        .to_lowercase()
}

fn app_of(key: &str) -> Option<(&'static str, &'static str)> {
    let k = key.to_lowercase();
    let exe = exe_of(key);
    if exe == "minuta.exe" {
        return None;
    }
    if k.contains("msteams") || exe == "ms-teams.exe" || exe == "teams.exe" {
        return Some(("teams", "Microsoft Teams"));
    }
    if exe == "zoom.exe" || k.contains("zoom.us") {
        return Some(("zoom", "Zoom"));
    }
    if exe.contains("webex") || exe == "ciscocollabhost.exe" || exe == "atmgr.exe" {
        return Some(("webex", "Webex"));
    }
    if exe == "slack.exe" || k.contains("slack") {
        return Some(("slack", "Slack"));
    }
    if BROWSERS.contains(&exe.as_str()) {
        return Some(("browser", "el navegador"));
    }
    None
}

/// Qué reunión hay en marcha según quién usa el micrófono (`users`), quién
/// reproduce sonido (`players`) y qué ventanas hay. Solo se tienen en cuenta
/// las apps activadas en Ajustes (`enabled`).
pub fn classify(
    users: &[MicUser],
    players: &[MicUser],
    windows: &[WindowInfo],
    enabled: &[String],
) -> Option<Detected> {
    classify_list(users, windows, enabled, false).or_else(|| {
        // Por el sonido solo cuenta un navegador si tiene una reunión abierta:
        // si no, cualquier vídeo de YouTube parecería una reunión.
        classify_list(players, windows, enabled, true)
            .filter(|d| d.app != "browser" || d.label != "el navegador")
    })
}

fn classify_list(
    users: &[MicUser],
    windows: &[WindowInfo],
    enabled: &[String],
    by_sound: bool,
) -> Option<Detected> {
    let order = ["teams", "zoom", "webex", "slack", "browser"];
    let mut found: Vec<(usize, Detected)> = Vec::new();
    for u in users {
        let Some((app, label)) = app_of(&u.key) else {
            continue;
        };
        if !enabled.iter().any(|e| e == app) {
            continue;
        }
        let label = if app == "browser" {
            browser_label(&exe_of(&u.key), windows)
        } else {
            label.to_string()
        };
        let rank = order.iter().position(|a| *a == app).unwrap_or(order.len());
        found.push((
            rank,
            Detected {
                app: app.into(),
                label,
                // Solo el ejecutable: la misma app llega con «\\» o con «#»
                // según de dónde salga, y no se debe preguntar dos veces.
                key: exe_of(&u.key),
                by_sound,
            },
        ));
    }
    found.sort_by_key(|(r, _)| *r);
    found.into_iter().next().map(|(_, d)| d)
}

/// En el navegador, el título de la pestaña activa dice qué reunión es.
fn browser_label(exe: &str, windows: &[WindowInfo]) -> String {
    let titles: Vec<String> = windows
        .iter()
        .filter(|w| w.exe == exe)
        .map(|w| w.title.to_lowercase())
        .collect();
    let has = |needle: &str| titles.iter().any(|t| t.contains(needle));
    if has("meet -") || has("meet –") || has("google meet") || has("meet.google.com") {
        "Google Meet".into()
    } else if has("zoom") {
        "Zoom (navegador)".into()
    } else if has("teams") {
        "Microsoft Teams (navegador)".into()
    } else if has("webex") {
        "Webex (navegador)".into()
    } else {
        "el navegador".into()
    }
}

/// Estado del detector entre una comprobación y la siguiente.
#[derive(Default, Debug)]
pub struct Tracker {
    /// Reunión vista en la última comprobación.
    pub current: Option<Detected>,
    /// Programa por el que ya se ha preguntado (no se vuelve a preguntar hasta
    /// que deje de usar el micrófono).
    asked: Option<String>,
    /// Segundos seguidos sin reunión, para no dar por terminada una llamada
    /// por un corte de un momento.
    gone_for: u32,
    /// Segundos seguidos que lleva sonando una app (detección por sonido): un
    /// aviso de chat suena un instante; una llamada, de forma continuada.
    sound_for: u32,
}

/// Segundos que tiene que sonar una app para tomarlo por una reunión.
pub const SOUND_CONFIRM_S: u32 = 9;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Empieza una reunión y no se está grabando: preguntar.
    Started(Detected),
    /// Ha terminado la reunión que había.
    Ended(Detected),
}

impl Tracker {
    /// `elapsed`: segundos desde la comprobación anterior.
    pub fn update(
        &mut self,
        now: Option<Detected>,
        recording: bool,
        elapsed: u32,
    ) -> Option<Event> {
        match now {
            Some(d) => {
                self.gone_for = 0;
                if d.by_sound && self.current.is_none() {
                    self.sound_for += elapsed;
                    if self.sound_for < SOUND_CONFIRM_S {
                        return None;
                    }
                }
                self.sound_for = 0;
                self.current = Some(d.clone());
                if !recording && self.asked.as_deref() != Some(d.key.as_str()) {
                    self.asked = Some(d.key.clone());
                    return Some(Event::Started(d));
                }
                None
            }
            None => {
                self.sound_for = 0;
                let prev = self.current.clone()?;
                self.gone_for += elapsed;
                if self.gone_for < 15 {
                    return None;
                }
                self.current = None;
                self.asked = None;
                self.gone_for = 0;
                Some(Event::Ended(prev))
            }
        }
    }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
pub fn mic_users() -> Vec<MicUser> {
    use winreg::HKCU;
    const BASE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
    let mut out = Vec::new();
    let in_use = |k: &winreg::RegKey| {
        k.get_value::<u64, _>("LastUsedTimeStop")
            .map(|v| v == 0)
            .unwrap_or(false)
            && k.get_value::<u64, _>("LastUsedTimeStart")
                .map(|v| v > 0)
                .unwrap_or(false)
    };
    let Ok(root) = HKCU.open_subkey(BASE) else {
        return out;
    };
    for name in root.enum_keys().flatten() {
        if name == "NonPackaged" {
            if let Ok(np) = root.open_subkey("NonPackaged") {
                for exe in np.enum_keys().flatten() {
                    if np.open_subkey(&exe).map(|k| in_use(&k)).unwrap_or(false) {
                        out.push(MicUser { key: exe });
                    }
                }
            }
        } else if root.open_subkey(&name).map(|k| in_use(&k)).unwrap_or(false) {
            out.push(MicUser { key: name });
        }
    }
    out
}

/// Ruta completa del ejecutable de un proceso.
#[cfg(windows)]
fn exe_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let ok =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut size);
        CloseHandle(process);
        (ok != 0).then(|| String::from_utf16_lossy(&path[..size as usize]))
    }
}

/// Programas con una sesión de captura activa en cualquier micrófono.
#[cfg(windows)]
pub fn capture_users() -> windows::core::Result<Vec<MicUser>> {
    active_sessions(windows::Win32::Media::Audio::eCapture)
}

/// Programas que están reproduciendo sonido en cualquier salida.
#[cfg(windows)]
pub fn sound_users() -> windows::core::Result<Vec<MicUser>> {
    active_sessions(windows::Win32::Media::Audio::eRender)
}

#[cfg(windows)]
fn active_sessions(
    flow: windows::Win32::Media::Audio::EDataFlow,
) -> windows::core::Result<Vec<MicUser>> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
        MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    let me = std::process::id();
    let mut out: Vec<MicUser> = Vec::new();
    unsafe {
        // Hilo propio del vigilante: si COM ya estaba iniciado no pasa nada.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let Ok(device) = devices.Item(i) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else {
                continue;
            };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(j) else {
                    continue;
                };
                if session.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(session) = session.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                // S_OK (0) = sonidos del sistema.
                if session.IsSystemSoundsSession().0 == 0 {
                    continue;
                }
                let Ok(pid) = session.GetProcessId() else {
                    continue;
                };
                if pid == 0 || pid == me {
                    continue;
                }
                if let Some(path) = exe_path(pid) {
                    if !out.iter().any(|u| u.key == path) {
                        out.push(MicUser { key: path });
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(windows)]
pub fn windows() -> Vec<WindowInfo> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
        let out = &mut *(lparam as *mut Vec<WindowInfo>);
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if let Some(full) = exe_path(pid) {
            out.push(WindowInfo {
                exe: crate::detect::exe_of(&full),
                title,
            });
        }
        1
    }

    let mut out: Vec<WindowInfo> = Vec::new();
    unsafe {
        EnumWindows(Some(collect), &mut out as *mut Vec<WindowInfo> as LPARAM);
    }
    out
}

#[cfg(not(windows))]
pub fn mic_users() -> Vec<MicUser> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn capture_users() -> Result<Vec<MicUser>, String> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
pub fn sound_users() -> Result<Vec<MicUser>, String> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
pub fn windows() -> Vec<WindowInfo> {
    Vec::new()
}

/// Lo que se ve del equipo en una comprobación.
#[derive(Serialize, Debug, Clone)]
pub struct Snapshot {
    /// "audio" (sesiones de WASAPI) o "registro" (si lo anterior falló).
    pub source: String,
    /// Error de la consulta de audio, si lo hubo.
    pub error: Option<String>,
    pub users: Vec<MicUser>,
    /// Apps de reuniones y navegadores que están reproduciendo sonido.
    pub players: Vec<MicUser>,
    /// Ventanas de los navegadores implicados.
    pub windows: Vec<WindowInfo>,
}

impl Snapshot {
    /// Resumen de una línea para el registro de la app.
    pub fn describe(&self) -> String {
        let mic = if self.users.is_empty() {
            format!("nadie usa el micrófono (según {})", self.source)
        } else {
            format!(
                "usan el micrófono (según {}): {}",
                self.source,
                self.list(&self.users)
            )
        };
        if self.players.is_empty() {
            mic
        } else {
            format!("{mic}; suenan: {}", self.list(&self.players))
        }
    }

    fn list(&self, users: &[MicUser]) -> String {
        let list: Vec<String> = users
            .iter()
            .map(|u| {
                let exe = exe_of(&u.key);
                let titles: Vec<&str> = self
                    .windows
                    .iter()
                    .filter(|w| w.exe == exe)
                    .map(|w| w.title.as_str())
                    .collect();
                if titles.is_empty() {
                    u.key.clone()
                } else {
                    format!("{} [ventanas: {}]", u.key, titles.join(" | "))
                }
            })
            .collect();
        list.join(", ")
    }
}

pub fn snapshot() -> Snapshot {
    let (source, error, users) = match capture_users() {
        Ok(users) => ("audio", None, users),
        Err(e) => ("registro", Some(e.to_string()), mic_users()),
    };
    let users: Vec<MicUser> = users
        .into_iter()
        .filter(|u| exe_of(&u.key) != "minuta.exe")
        .collect();
    // De lo que suena solo interesan las apps de reuniones y los navegadores.
    let players: Vec<MicUser> = sound_users()
        .unwrap_or_default()
        .into_iter()
        .filter(|u| app_of(&u.key).is_some())
        .collect();
    // Las ventanas solo hacen falta si es un navegador.
    let mut browsers: Vec<String> = users
        .iter()
        .chain(players.iter())
        .map(|u| exe_of(&u.key))
        .filter(|e| BROWSERS.contains(&e.as_str()))
        .collect();
    browsers.sort();
    browsers.dedup();
    let windows = if browsers.is_empty() {
        Vec::new()
    } else {
        windows()
            .into_iter()
            .filter(|w| browsers.contains(&w.exe))
            .collect()
    };
    Snapshot {
        source: source.into(),
        error,
        users,
        players,
        windows,
    }
}

/// Comprobación completa con el estado actual del equipo.
pub fn detect_now(enabled: &[String]) -> (Snapshot, Option<Detected>) {
    let snap = snapshot();
    let found = classify(&snap.users, &snap.players, &snap.windows, enabled);
    (snap, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(k: &str) -> MicUser {
        MicUser { key: k.into() }
    }
    fn w(exe: &str, title: &str) -> WindowInfo {
        WindowInfo {
            exe: exe.into(),
            title: title.into(),
        }
    }
    fn all() -> Vec<String> {
        ["teams", "zoom", "browser", "webex", "slack"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn recognises_desktop_apps() {
        let d = classify(&[u("MSTeams_8wekyb3d8bbwe")], &[], &[], &all()).unwrap();
        assert_eq!(
            (d.app.as_str(), d.label.as_str()),
            ("teams", "Microsoft Teams")
        );
        let d = classify(
            &[u(r"C:#Users#pablo#AppData#Roaming#Zoom#bin#Zoom.exe")],
            &[],
            &[],
            &all(),
        )
        .unwrap();
        assert_eq!(d.app, "zoom");
        assert!(classify(
            &[u(r"C:#Program Files#Minuta#Minuta.exe")],
            &[],
            &[],
            &all()
        )
        .is_none());
        assert!(classify(
            &[u(r"C:#Windows#System32#SoundRecorder.exe")],
            &[],
            &[],
            &all()
        )
        .is_none());
    }

    #[test]
    fn browser_label_comes_from_window_titles() {
        let users = [u(r"C:#Program Files#Google#Chrome#Application#chrome.exe")];
        let wins = [
            w("chrome.exe", "Meet - abc-defg-hij - Google Chrome"),
            w("msedge.exe", "Zoom - otra cosa"),
        ];
        assert_eq!(
            classify(&users, &[], &wins, &all()).unwrap().label,
            "Google Meet"
        );
        let wins = [w("chrome.exe", "Bandeja de entrada - Gmail")];
        assert_eq!(
            classify(&users, &[], &wins, &all()).unwrap().label,
            "el navegador"
        );
    }

    #[test]
    fn same_app_has_same_key_from_audio_or_registry() {
        let audio = classify(
            &[u(r"C:\Program Files\Google\Chrome\Application\chrome.exe")],
            &[],
            &[],
            &all(),
        )
        .unwrap();
        let registry = classify(
            &[u(r"C:#Program Files#Google#Chrome#Application#chrome.exe")],
            &[],
            &[],
            &all(),
        )
        .unwrap();
        assert_eq!(audio.key, "chrome.exe");
        assert_eq!(audio, registry);
        let teams = classify(
            &[u(r"C:\Program Files\WindowsApps\MSTeams_25\ms-teams.exe")],
            &[],
            &[],
            &all(),
        )
        .unwrap();
        assert_eq!(teams.app, "teams");
    }

    #[test]
    fn respects_enabled_apps_and_priority() {
        let users = [u(r"C:#x#chrome.exe"), u("MSTeams_8wekyb3d8bbwe")];
        assert_eq!(classify(&users, &[], &[], &all()).unwrap().app, "teams");
        let only_browser = vec!["browser".to_string()];
        assert_eq!(
            classify(&users, &[], &[], &only_browser).unwrap().app,
            "browser"
        );
        assert!(classify(&users, &[], &[], &[]).is_none());
    }

    #[test]
    fn tracker_asks_once_and_detects_end() {
        let d = Detected {
            app: "teams".into(),
            label: "Microsoft Teams".into(),
            key: "MSTeams".into(),
            by_sound: false,
        };
        let mut t = Tracker::default();
        assert_eq!(
            t.update(Some(d.clone()), false, 3),
            Some(Event::Started(d.clone()))
        );
        assert_eq!(
            t.update(Some(d.clone()), false, 3),
            None,
            "no pregunta dos veces"
        );
        // Un corte breve no termina la reunión.
        assert_eq!(t.update(None, true, 3), None);
        assert_eq!(t.update(Some(d.clone()), true, 3), None);
        for _ in 0..4 {
            assert_eq!(t.update(None, true, 3), None);
        }
        assert_eq!(t.update(None, true, 3), Some(Event::Ended(d.clone())));
        // Después de terminar, una reunión nueva vuelve a preguntar.
        assert_eq!(t.update(Some(d.clone()), false, 3), Some(Event::Started(d)));
    }

    #[test]
    fn without_microphone_a_meeting_is_detected_by_its_sound() {
        let chrome = [u(r"C:\Program Files\Google\Chrome\Application\chrome.exe")];
        // YouTube sonando: no es una reunión.
        let yt = [w("chrome.exe", "Canción - YouTube - Google Chrome")];
        assert!(classify(&[], &chrome, &yt, &all()).is_none());
        // Meet sonando: sí, marcada como detectada por el sonido.
        let meet = [w("chrome.exe", "Meet - abc-defg-hij - Google Chrome")];
        let d = classify(&[], &chrome, &meet, &all()).unwrap();
        assert!(d.by_sound && d.label == "Google Meet");
        // Con micrófono manda el micrófono.
        assert!(!classify(&chrome, &chrome, &meet, &all()).unwrap().by_sound);

        // Hay que oírla un rato seguido: un sonido suelto no pregunta.
        let mut t = Tracker::default();
        assert_eq!(t.update(Some(d.clone()), false, 3), None);
        assert_eq!(t.update(None, false, 3), None);
        assert_eq!(t.update(Some(d.clone()), false, 3), None);
        assert_eq!(t.update(Some(d.clone()), false, 3), None);
        assert_eq!(t.update(Some(d.clone()), false, 3), Some(Event::Started(d)));
    }

    #[test]
    fn no_question_while_already_recording() {
        let d = Detected {
            app: "zoom".into(),
            label: "Zoom".into(),
            key: "zoom".into(),
            by_sound: false,
        };
        let mut t = Tracker::default();
        assert_eq!(t.update(Some(d), true, 3), None);
    }
}
