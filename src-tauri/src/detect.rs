//! Detección de reuniones.
//!
//! Windows anota en el registro qué programas están usando el micrófono en
//! cada momento (es lo que usa el icono de privacidad de la barra de tareas):
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone`.
//! Un programa con `LastUsedTimeStop = 0` lo está usando ahora. Si es Teams,
//! Zoom, Webex, Slack o un navegador, hay una reunión. Para el navegador se
//! mira además el título de sus ventanas (Meet, Zoom, Teams…).

use serde::Serialize;

/// Programa que está usando el micrófono (nombre de la clave del registro:
/// una ruta con «#» en vez de «\», o el nombre de una app de la Store).
#[derive(Debug, Clone)]
pub struct MicUser {
    pub key: String,
}

/// Ventana visible: ejecutable (en minúsculas) y título.
#[derive(Debug, Clone)]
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
}

const BROWSERS: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "arc.exe",
];

fn exe_of(key: &str) -> String {
    key.rsplit(['#', '\\', '/']).next().unwrap_or(key).to_lowercase()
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

/// Qué reunión hay en marcha según quién usa el micrófono y qué ventanas hay.
/// Solo se tienen en cuenta las apps activadas en Ajustes (`enabled`).
pub fn classify(users: &[MicUser], windows: &[WindowInfo], enabled: &[String]) -> Option<Detected> {
    let order = ["teams", "zoom", "webex", "slack", "browser"];
    let mut found: Vec<(usize, Detected)> = Vec::new();
    for u in users {
        let Some((app, label)) = app_of(&u.key) else { continue };
        if !enabled.iter().any(|e| e == app) {
            continue;
        }
        let label = if app == "browser" { browser_label(&exe_of(&u.key), windows) } else { label.to_string() };
        let rank = order.iter().position(|a| *a == app).unwrap_or(order.len());
        found.push((rank, Detected { app: app.into(), label, key: u.key.clone() }));
    }
    found.sort_by_key(|(r, _)| *r);
    found.into_iter().next().map(|(_, d)| d)
}

/// En el navegador, el título de la pestaña activa dice qué reunión es.
fn browser_label(exe: &str, windows: &[WindowInfo]) -> String {
    let titles: Vec<String> = windows.iter().filter(|w| w.exe == exe).map(|w| w.title.to_lowercase()).collect();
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
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Empieza una reunión y no se está grabando: preguntar.
    Started(Detected),
    /// Ha terminado la reunión que había.
    Ended(Detected),
}

impl Tracker {
    /// `elapsed`: segundos desde la comprobación anterior.
    pub fn update(&mut self, now: Option<Detected>, recording: bool, elapsed: u32) -> Option<Event> {
        match now {
            Some(d) => {
                self.gone_for = 0;
                self.current = Some(d.clone());
                if !recording && self.asked.as_deref() != Some(d.key.as_str()) {
                    self.asked = Some(d.key.clone());
                    return Some(Event::Started(d));
                }
                None
            }
            None => {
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
    let in_use = |k: &winreg::RegKey| k.get_value::<u64, _>("LastUsedTimeStop").map(|v| v == 0).unwrap_or(false)
        && k.get_value::<u64, _>("LastUsedTimeStart").map(|v| v > 0).unwrap_or(false);
    let Ok(root) = HKCU.open_subkey(BASE) else { return out };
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

#[cfg(windows)]
pub fn windows() -> Vec<WindowInfo> {
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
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
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return 1;
        }
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut size);
        CloseHandle(process);
        if ok != 0 {
            let full = String::from_utf16_lossy(&path[..size as usize]);
            out.push(WindowInfo { exe: crate::detect::exe_of(&full), title });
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
pub fn windows() -> Vec<WindowInfo> {
    Vec::new()
}

/// Comprobación completa con el estado actual del equipo.
pub fn detect_now(enabled: &[String]) -> Option<Detected> {
    let users = mic_users();
    if users.is_empty() {
        return None;
    }
    // Las ventanas solo hacen falta si es un navegador.
    let needs_windows = users.iter().any(|u| BROWSERS.contains(&exe_of(&u.key).as_str()));
    let wins = if needs_windows { windows() } else { Vec::new() };
    classify(&users, &wins, enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(k: &str) -> MicUser {
        MicUser { key: k.into() }
    }
    fn w(exe: &str, title: &str) -> WindowInfo {
        WindowInfo { exe: exe.into(), title: title.into() }
    }
    fn all() -> Vec<String> {
        ["teams", "zoom", "browser", "webex", "slack"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn recognises_desktop_apps() {
        let d = classify(&[u("MSTeams_8wekyb3d8bbwe")], &[], &all()).unwrap();
        assert_eq!((d.app.as_str(), d.label.as_str()), ("teams", "Microsoft Teams"));
        let d = classify(&[u(r"C:#Users#pablo#AppData#Roaming#Zoom#bin#Zoom.exe")], &[], &all()).unwrap();
        assert_eq!(d.app, "zoom");
        assert!(classify(&[u(r"C:#Program Files#Minuta#Minuta.exe")], &[], &all()).is_none());
        assert!(classify(&[u(r"C:#Windows#System32#SoundRecorder.exe")], &[], &all()).is_none());
    }

    #[test]
    fn browser_label_comes_from_window_titles() {
        let users = [u(r"C:#Program Files#Google#Chrome#Application#chrome.exe")];
        let wins = [w("chrome.exe", "Meet - abc-defg-hij - Google Chrome"), w("msedge.exe", "Zoom - otra cosa")];
        assert_eq!(classify(&users, &wins, &all()).unwrap().label, "Google Meet");
        let wins = [w("chrome.exe", "Bandeja de entrada - Gmail")];
        assert_eq!(classify(&users, &wins, &all()).unwrap().label, "el navegador");
    }

    #[test]
    fn respects_enabled_apps_and_priority() {
        let users = [u(r"C:#x#chrome.exe"), u("MSTeams_8wekyb3d8bbwe")];
        assert_eq!(classify(&users, &[], &all()).unwrap().app, "teams");
        let only_browser = vec!["browser".to_string()];
        assert_eq!(classify(&users, &[], &only_browser).unwrap().app, "browser");
        assert!(classify(&users, &[], &[]).is_none());
    }

    #[test]
    fn tracker_asks_once_and_detects_end() {
        let d = Detected { app: "teams".into(), label: "Microsoft Teams".into(), key: "MSTeams".into() };
        let mut t = Tracker::default();
        assert_eq!(t.update(Some(d.clone()), false, 3), Some(Event::Started(d.clone())));
        assert_eq!(t.update(Some(d.clone()), false, 3), None, "no pregunta dos veces");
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
    fn no_question_while_already_recording() {
        let d = Detected { app: "zoom".into(), label: "Zoom".into(), key: "zoom".into() };
        let mut t = Tracker::default();
        assert_eq!(t.update(Some(d), true, 3), None);
    }
}
