//! Tests de la ruta del almacen en el directorio de datos del usuario.

use std::ffi::OsString;
use std::path::PathBuf;

use aether_app::rutas::ruta_almacen;

/// Entorno falso: solo existen las variables dadas.
fn entorno(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
    let vars: Vec<(String, OsString)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
        .collect();
    move |nombre| {
        vars.iter()
            .find(|(k, _)| k == nombre)
            .map(|(_, v)| v.clone())
    }
}

#[test]
fn sin_variables_no_hay_ruta() {
    assert_eq!(ruta_almacen(entorno(&[])), None);
}

#[cfg(windows)]
#[test]
fn en_windows_usa_localappdata() {
    let ruta = ruta_almacen(entorno(&[("LOCALAPPDATA", r"C:\Users\u\AppData\Local")]));
    assert_eq!(
        ruta,
        Some(PathBuf::from(r"C:\Users\u\AppData\Local\aether\aether.db"))
    );
}

#[cfg(windows)]
#[test]
fn en_windows_una_variable_vacia_cuenta_como_ausente() {
    assert_eq!(ruta_almacen(entorno(&[("LOCALAPPDATA", "")])), None);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn en_linux_prefiere_xdg_data_home() {
    let ruta = ruta_almacen(entorno(&[("XDG_DATA_HOME", "/datos"), ("HOME", "/home/u")]));
    assert_eq!(ruta, Some(PathBuf::from("/datos/aether/aether.db")));
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn en_linux_sin_xdg_usa_home_local_share() {
    let ruta = ruta_almacen(entorno(&[("XDG_DATA_HOME", ""), ("HOME", "/home/u")]));
    assert_eq!(
        ruta,
        Some(PathBuf::from("/home/u/.local/share/aether/aether.db"))
    );
}

#[cfg(windows)]
#[test]
fn en_windows_una_ruta_relativa_se_ignora() {
    assert_eq!(
        ruta_almacen(entorno(&[("LOCALAPPDATA", r"datos\local")])),
        None
    );
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn en_linux_xdg_relativo_se_ignora_y_se_usa_home() {
    let ruta = ruta_almacen(entorno(&[
        ("XDG_DATA_HOME", "relativa"),
        ("HOME", "/home/u"),
    ]));
    assert_eq!(
        ruta,
        Some(PathBuf::from("/home/u/.local/share/aether/aether.db"))
    );
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn en_linux_si_todas_son_relativas_no_hay_ruta() {
    let ruta = ruta_almacen(entorno(&[("XDG_DATA_HOME", "relativa"), ("HOME", "casa")]));
    assert_eq!(ruta, None);
}

#[cfg(target_os = "macos")]
#[test]
fn en_macos_home_relativo_se_ignora() {
    assert_eq!(ruta_almacen(entorno(&[("HOME", "casa")])), None);
}

#[cfg(unix)]
mod raiz_temporal {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static CONTADOR: AtomicU64 = AtomicU64::new(0);

    /// Raiz temporal exclusiva que se borra al soltarla, aunque el test falle.
    pub struct Raiz(PathBuf);

    impl Raiz {
        pub fn nueva() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let nombre = format!(
                "aether-prueba-{}-{}-{}",
                std::process::id(),
                CONTADOR.fetch_add(1, Ordering::Relaxed),
                nanos
            );
            let ruta = std::env::temp_dir().join(nombre);
            std::fs::create_dir(&ruta).unwrap();
            Self(ruta)
        }

        pub fn ruta(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Raiz {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(unix)]
#[test]
fn el_directorio_se_crea_con_permisos_0700() {
    use std::os::unix::fs::PermissionsExt;
    let raiz = raiz_temporal::Raiz::nueva();
    let dir = raiz.ruta().join("aether");
    aether_app::rutas::crear_directorio(&dir).unwrap();
    let modo = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(modo, 0o700);
}

#[cfg(unix)]
#[test]
fn los_padres_nuevos_no_quedan_en_0700() {
    use std::os::unix::fs::PermissionsExt;
    let raiz = raiz_temporal::Raiz::nueva();
    // Referencia: modo con el que el sistema crea un directorio normal (depende del umask).
    let referencia = raiz.ruta().join("referencia");
    std::fs::create_dir(&referencia).unwrap();
    let modo_referencia = std::fs::metadata(&referencia).unwrap().permissions().mode() & 0o777;
    let padre = raiz.ruta().join("datos");
    let dir = padre.join("aether");
    aether_app::rutas::crear_directorio(&dir).unwrap();
    let modo = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    let modo_padre = std::fs::metadata(&padre).unwrap().permissions().mode() & 0o777;
    assert_eq!(modo, 0o700);
    assert_eq!(modo_padre, modo_referencia);
}

#[cfg(unix)]
#[test]
fn un_directorio_existente_se_ajusta_a_0700() {
    use std::os::unix::fs::PermissionsExt;
    let raiz = raiz_temporal::Raiz::nueva();
    let dir = raiz.ruta().join("aether");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    aether_app::rutas::crear_directorio(&dir).unwrap();
    let modo = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(modo, 0o700);
}

#[cfg(unix)]
#[test]
fn un_symlink_en_la_ruta_final_se_rechaza_sin_tocar_el_destino() {
    use std::os::unix::fs::PermissionsExt;
    let raiz = raiz_temporal::Raiz::nueva();
    let destino = raiz.ruta().join("ajeno");
    std::fs::create_dir(&destino).unwrap();
    std::fs::set_permissions(&destino, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = raiz.ruta().join("aether");
    std::os::unix::fs::symlink(&destino, &dir).unwrap();

    assert!(aether_app::rutas::crear_directorio(&dir).is_err());
    let modo = std::fs::metadata(&destino).unwrap().permissions().mode() & 0o777;
    assert_eq!(modo, 0o755);
}
