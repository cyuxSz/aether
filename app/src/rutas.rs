//! Ubicacion del almacen en el directorio de datos del usuario.

use std::ffi::OsString;
use std::path::PathBuf;

fn no_vacia(var: &impl Fn(&str) -> Option<OsString>, nombre: &str) -> Option<PathBuf> {
    var(nombre).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Ruta de `aether.db`, o `None` si el entorno no permite deducirla.
pub fn ruta_almacen(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let base = directorio_datos(&var)?;
    Some(base.join("aether").join("aether.db"))
}

#[cfg(windows)]
fn directorio_datos(var: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    no_vacia(var, "LOCALAPPDATA")
}

#[cfg(target_os = "macos")]
fn directorio_datos(var: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    no_vacia(var, "HOME").map(|h| h.join("Library").join("Application Support"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn directorio_datos(var: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    no_vacia(var, "XDG_DATA_HOME")
        .or_else(|| no_vacia(var, "HOME").map(|h| h.join(".local").join("share")))
}
