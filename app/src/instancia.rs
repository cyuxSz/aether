//! Candado de instancia unica junto al almacen.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// Ruta del archivo de candado de una base de datos (`<db>.lock`).
pub fn ruta_candado(db: &Path) -> PathBuf {
    let mut nombre = db.as_os_str().to_owned();
    nombre.push(".lock");
    PathBuf::from(nombre)
}

/// Registra esta instancia sobre la base de datos y ejecuta `recuperar` solo
/// si es la unica viva.
///
/// Protocolo: se intenta el candado exclusivo; si se obtiene, nadie mas esta
/// registrado, asi que se ejecuta `recuperar` y despues se baja a candado
/// compartido. Si otra instancia ya lo tiene, no se recupera y se toma
/// compartido (una instancia posterior no podra obtener el exclusivo mientras
/// esta viva). Ante un error de E/S no se recupera y se avisa una vez.
///
/// Devuelve el `File` que debe conservarse todo el proceso (`None` si hubo un
/// error de E/S) y si se ejecuto la recuperacion.
pub fn registrar_instancia<E>(
    db: &Path,
    recuperar: impl FnOnce() -> Result<(), E>,
) -> Result<(Option<File>, bool), E> {
    let archivo = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ruta_candado(db))
    {
        Ok(f) => f,
        Err(_) => return Ok((avisar_error(), false)),
    };
    match archivo.try_lock() {
        Ok(()) => {
            recuperar()?;
            if archivo.unlock().is_err() || archivo.lock_shared().is_err() {
                return Ok((avisar_error(), true));
            }
            Ok((Some(archivo), true))
        }
        Err(TryLockError::WouldBlock) => match archivo.lock_shared() {
            Ok(()) => Ok((Some(archivo), false)),
            Err(_) => Ok((avisar_error(), false)),
        },
        Err(TryLockError::Error(_)) => Ok((avisar_error(), false)),
    }
}

fn avisar_error() -> Option<File> {
    eprintln!("Aviso: no se pudo registrar esta instancia; no se recuperaran turnos pendientes.");
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp() -> (Tmp, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("aether-cand-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let db = d.join("aether.db");
        (Tmp(d), db)
    }

    fn registrar(db: &Path) -> (Option<File>, bool) {
        registrar_instancia::<()>(db, || Ok(())).unwrap()
    }

    #[test]
    fn sin_nadie_recupera() {
        let (_t, db) = tmp();
        let (f, rec) = registrar(&db);
        assert!(f.is_some());
        assert!(rec);
    }

    #[test]
    fn exclusivo_tomado_no_recupera() {
        let (_t, db) = tmp();
        let ocupado = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(ruta_candado(&db))
            .unwrap();
        ocupado.lock().unwrap();
        // Con el exclusivo ajeno vivo, try_lock da WouldBlock y lock_shared
        // bloquearia: se libera desde otro hilo tras un momento.
        let h = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(ocupado);
        });
        let (f, rec) = registrar(&db);
        h.join().unwrap();
        assert!(f.is_some());
        assert!(!rec);
    }

    #[test]
    fn instancia_viva_impide_recuperar() {
        let (_t, db) = tmp();
        let (primera, rec1) = registrar(&db);
        assert!(rec1);
        let (segunda, rec2) = registrar(&db);
        assert!(segunda.is_some());
        assert!(!rec2);
        drop(primera);
        drop(segunda);
        let (_tercera, rec3) = registrar(&db);
        assert!(rec3);
    }

    #[test]
    fn error_de_recuperacion_se_propaga() {
        let (_t, db) = tmp();
        let r = registrar_instancia(&db, || Err("fallo"));
        assert_eq!(r.err(), Some("fallo"));
    }

    #[test]
    fn error_de_es_no_recupera() {
        let (_t, db) = tmp();
        let sin_dir = db.parent().unwrap().join("no-existe").join("aether.db");
        let mut llamadas = 0;
        let (f, rec) = registrar_instancia::<()>(&sin_dir, || {
            llamadas += 1;
            Ok(())
        })
        .unwrap();
        assert!(f.is_none());
        assert!(!rec);
        assert_eq!(llamadas, 0);
    }
}
