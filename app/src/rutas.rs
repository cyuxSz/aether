//! Ubicacion del almacen en el directorio de datos del usuario.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Valor de la variable como ruta, ignorando las vacías y las no absolutas.
fn no_vacia(var: &impl Fn(&str) -> Option<OsString>, nombre: &str) -> Option<PathBuf> {
    var(nombre)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Crea el directorio (y sus padres); en Unix el directorio final queda con permisos 0700.
pub fn crear_directorio(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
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
