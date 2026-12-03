//! Modelo de lenguaje local.
//!
//! Se usa `llama-server.exe` (de las releases oficiales de llama.cpp), que va
//! en la carpeta `llama` junto a Minuta.exe. La app lo arranca solo cuando hay
//! que generar un acta o un resumen, habla con él por HTTP en 127.0.0.1 y lo
//! para cuando lleva un rato sin usarse.
//!
//! Para pruebas: `MINUTA_LLM_URL` apunta a un servidor ya arrancado y
//! `MINUTA_LLAMA_SERVER` a otro ejecutable de llama-server.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Contexto en tokens si el modelo no está en la lista (pruebas).
pub const DEFAULT_CONTEXT: usize = 10_240;

/// Contexto con el que se arranca un modelo. Con Qwen3 4B, 10 240 tokens son
/// ~1,5 GB de memoria además del propio modelo; el pequeño usa menos.
pub fn context_tokens(model: &Path) -> usize {
    crate::models::by_path(model)
        .map(|m| m.context)
        .filter(|c| *c > 0)
        .unwrap_or(DEFAULT_CONTEXT)
}

pub fn server_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MINUTA_LLAMA_SERVER") {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let path = exe.parent()?.join("llama").join(name);
    path.exists().then_some(path)
}

/// Hay motor de IA disponible (el ejecutable o un servidor externo de pruebas).
pub fn runtime_available() -> bool {
    std::env::var("MINUTA_LLM_URL").is_ok() || server_path().is_some()
}

fn log_path() -> PathBuf {
    crate::storage::app_data_dir().join("llama-server.log")
}

fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

/// Proceso de llama-server, compartido para poder pararlo al salir de la app
/// aunque en ese momento se esté generando algo.
pub type ChildHandle = Arc<Mutex<Option<Child>>>;

#[derive(Default)]
pub struct Llm {
    child: ChildHandle,
    url: Option<String>,
    model: Option<PathBuf>,
    last_used: Option<Instant>,
}

impl Llm {
    pub fn child_handle(&self) -> ChildHandle {
        self.child.clone()
    }

    fn alive(&mut self) -> bool {
        match self.child.lock().unwrap().as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Devuelve la URL de un servidor listo con `model` cargado.
    fn ensure(&mut self, model: &Path) -> Result<String> {
        if let Ok(url) = std::env::var("MINUTA_LLM_URL") {
            return Ok(url);
        }
        if self.alive() && self.model.as_deref() == Some(model) {
            return Ok(self.url.clone().unwrap());
        }
        self.shutdown();

        let exe = server_path().ok_or_else(|| {
            anyhow!("No se encuentra llama-server junto a Minuta.exe (carpeta «llama»)")
        })?;
        let port = free_port()?;
        let threads = crate::perf::physical_cores().clamp(1, 16);
        std::fs::create_dir_all(crate::storage::app_data_dir())?;
        let log = std::fs::File::create(log_path())?;

        let mut cmd = Command::new(&exe);
        cmd.arg("-m")
            .arg(model)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["-c", &context_tokens(model).to_string()])
            .args(["-t", &threads.to_string()])
            .args(["-np", "1", "--no-webui"])
            // Todas las capas en la GPU si la hay (la versión Vulkan de llama.cpp
            // usa la CPU sola cuando no encuentra ninguna).
            .args(["-ngl", "99"])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // Prioridad baja: el equipo sigue fluido mientras escribe el acta.
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        let child = cmd
            .spawn()
            .with_context(|| format!("No se pudo arrancar {}", exe.display()))?;
        *self.child.lock().unwrap() = Some(child);
        self.model = Some(model.to_path_buf());
        let url = format!("http://127.0.0.1:{port}");
        self.url = Some(url.clone());

        // Esperar a que cargue el modelo.
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?;
        let start = Instant::now();
        loop {
            if !self.alive() {
                *self.child.lock().unwrap() = None;
                bail!(
                    "El motor de IA se cerró al arrancar. Detalle: {}",
                    log_tail()
                );
            }
            if let Ok(r) = client.get(format!("{url}/health")).send() {
                if r.status().is_success() {
                    crate::applog::write(&format!(
                        "Motor de IA listo en {:.1} s",
                        start.elapsed().as_secs_f64()
                    ));
                    return Ok(url);
                }
            }
            if start.elapsed() > Duration::from_secs(240) {
                self.shutdown();
                bail!("El motor de IA tardó demasiado en arrancar");
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    /// Arranca el motor con `model` por adelantado (mientras se transcribe),
    /// para no esperar luego a que cargue.
    pub fn warm(&mut self, model: &Path) -> Result<()> {
        self.ensure(model)?;
        self.last_used = Some(Instant::now());
        Ok(())
    }

    /// Una petición de chat completa (sin streaming).
    pub fn chat(
        &mut self,
        model: &Path,
        system: &str,
        user: &str,
        max_tokens: usize,
    ) -> Result<String> {
        let url = self.ensure(model)?;
        self.last_used = Some(Instant::now());
        // Qwen3 1.7B piensa antes de responder salvo que se le diga.
        let no_think = crate::models::by_path(model)
            .map(|m| m.no_think)
            .unwrap_or(false);
        let user = if no_think {
            format!("{user} /no_think")
        } else {
            user.to_string()
        };
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60 * 30))
            .build()?;
        let body = json!({
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "temperature": 0.3,
            "top_p": 0.9,
            "max_tokens": max_tokens,
            "cache_prompt": true,
            "stream": false,
            "chat_template_kwargs": { "enable_thinking": false },
        });
        let resp = client
            .post(format!("{url}/v1/chat/completions"))
            .json(&body)
            .send()
            .map_err(|e| anyhow!("No se pudo hablar con el motor de IA: {e}"))?;
        let status = resp.status();
        let value: serde_json::Value = resp
            .json()
            .map_err(|e| anyhow!("Respuesta no válida del motor de IA: {e}"))?;
        if !status.is_success() {
            let msg = value["error"]["message"]
                .as_str()
                .unwrap_or("error desconocido");
            bail!("El motor de IA devolvió un error: {msg}");
        }
        self.last_used = Some(Instant::now());
        value["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("El motor de IA no devolvió texto"))
    }

    pub fn shutdown_if_idle(&mut self, idle: Duration) {
        if let Some(t) = self.last_used {
            if t.elapsed() >= idle {
                self.shutdown();
            }
        }
    }

    pub fn shutdown(&mut self) {
        kill(&self.child);
        self.url = None;
        self.model = None;
        self.last_used = None;
    }
}

impl Drop for Llm {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn kill(handle: &ChildHandle) {
    if let Some(mut c) = handle.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn log_tail() -> String {
    let text = std::fs::read_to_string(log_path()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(3)..];
    if tail.is_empty() {
        "sin información".into()
    } else {
        tail.join(" | ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Solo se ejecuta si MINUTA_LLAMA_SERVER apunta a un ejecutable de prueba.
    #[test]
    fn spawns_waits_answers_and_stops() {
        if std::env::var("MINUTA_LLAMA_SERVER").is_err() {
            return;
        }
        std::env::remove_var("MINUTA_LLM_URL");
        let mut llm = Llm::default();
        let t = Instant::now();
        let out = llm
            .chat(Path::new("/tmp/modelo.gguf"), "sistema", "hola", 123)
            .unwrap();
        assert_eq!(out, "Hola desde el falso, max_tokens=123");
        assert!(
            t.elapsed() >= Duration::from_millis(900),
            "debe esperar a /health"
        );
        let pid = llm.child.lock().unwrap().as_ref().unwrap().id();
        // Segunda petición: reutiliza el mismo proceso.
        llm.chat(Path::new("/tmp/modelo.gguf"), "sistema", "otra", 5)
            .unwrap();
        assert_eq!(llm.child.lock().unwrap().as_ref().unwrap().id(), pid);
        let handle = llm.child_handle();
        kill(&handle);
        assert!(handle.lock().unwrap().is_none());
        let log = std::fs::read_to_string(log_path()).unwrap();
        assert!(log.contains("-c 10240") && log.contains("-np 1"), "{log}");
    }
}
