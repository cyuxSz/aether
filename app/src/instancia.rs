//! Candado de instancia unica junto al almacen.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// Ruta del archivo de candado de una base de datos (`<db>.lock`).
pub fn ruta_candado(db: &Path) -> PathBuf {
    let mut nombre = db.as_os_str().to_owned();
    nombre.push(".lock");
    PathBuf::from(nombre)
}

/// Intenta tomar el candado exclusivo; `None` si otra instancia lo tiene o falla.
///
/// El candado se libera al soltar el `File` (o al terminar el proceso).
pub fn tomar_candado(db: &Path) -> Option<File> {
    let archivo = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ruta_candado(db))
        .ok()?;
    match archivo.try_lock() {
        Ok(()) => Some(archivo),
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => None,
    }
}

/// Ejecuta `recuperar` solo si se tiene el candado; devuelve si lo ejecuto.
pub fn recuperar_si_candado<E>(
    candado: &Option<File>,
    recuperar: impl FnOnce() -> Result<(), E>,
) -> Result<bool, E> {
    if candado.is_none() {
        return Ok(false);
    }
    recuperar()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(nombre: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-cand-{}-{nombre}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join("aether.db")
    }

    #[test]
    fn segundo_candado_no_se_obtiene() {
        let db = tmp("a");
        let primero = tomar_candado(&db);
        assert!(primero.is_some());
        assert!(tomar_candado(&db).is_none());
        drop(primero);
        assert!(tomar_candado(&db).is_some());
    }

    #[test]
    fn solo_recupera_con_candado() {
        let mut llamadas = 0;
        let r: Result<bool, ()> = recuperar_si_candado(&None, || {
            llamadas += 1;
            Ok(())
        });
        assert_eq!(r, Ok(false));
        assert_eq!(llamadas, 0);
        let db = tmp("b");
        let c = tomar_candado(&db);
        let r: Result<bool, ()> = recuperar_si_candado(&c, || {
            llamadas += 1;
            Ok(())
        });
        assert_eq!(r, Ok(true));
        assert_eq!(llamadas, 1);
    }
}
