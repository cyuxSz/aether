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
