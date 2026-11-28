//! Registro sencillo en %LOCALAPPDATA%\\Minuta\\minuta.log para diagnosticar
//! tiempos y errores. Se recorta solo para no crecer sin límite.

use std::io::Write;

pub fn path() -> std::path::PathBuf {
    crate::storage::app_data_dir().join("minuta.log")
}

pub fn write(msg: &str) {
    let p = path();
    let _ = std::fs::create_dir_all(crate::storage::app_data_dir());
    if std::fs::metadata(&p)
        .map(|m| m.len() > 1_000_000)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&p, p.with_extension("log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let _ = writeln!(
            f,
            "{} {msg}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
    }
}
