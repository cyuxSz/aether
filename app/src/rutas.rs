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
        // Los padres se crean con el modo habitual; solo el directorio final es privado.
        if let Some(padre) = dir.parent() {
            std::fs::create_dir_all(padre)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Sin seguir enlaces: un symlink o un archivo en la ruta final no se toca.
                // Queda una ventana TOCTOU entre `symlink_metadata` y `set_permissions`;
                // solo la explota quien ya escribe en el directorio de datos del propio usuario.
                let meta = std::fs::symlink_metadata(dir)?;
                if meta.file_type().is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "la ruta del directorio de datos es un enlace simbólico; elimínalo o muévelo y vuelve a abrir la app",
                    ));
                }
                if !meta.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "la ruta del directorio de datos existe y no es un directorio; elimínalo o muévelo y vuelve a abrir la app",
                    ));
                }
                match std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
                    Ok(()) => Ok(()),
                    // Sin permisos POSIX (vfat, NTFS, montajes de red), el directorio sigue siendo usable.
                    // PermissionDenied también aparece si el directorio es de otro usuario; se
                    // acepta porque la ruta vive en el directorio personal del usuario actual.
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
                        ) =>
                    {
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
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
