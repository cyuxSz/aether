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
#[test]
fn el_directorio_se_crea_con_permisos_0700() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("aether-prueba-{}", std::process::id()));
    let dir = base.join("aether");
    aether_app::rutas::crear_directorio(&dir).unwrap();
    let modo = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    std::fs::remove_dir_all(&base).unwrap();
    assert_eq!(modo, 0o700);
}

#[cfg(unix)]
#[test]
fn los_padres_nuevos_no_quedan_en_0700() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("aether-prueba-padres-{}", std::process::id()));
    let padre = base.join("datos");
    let dir = padre.join("aether");
    aether_app::rutas::crear_directorio(&dir).unwrap();
    let modo = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    let modo_padre = std::fs::metadata(&padre).unwrap().permissions().mode() & 0o777;
    std::fs::remove_dir_all(&base).unwrap();
    assert_eq!(modo, 0o700);
    assert_ne!(modo_padre, 0o700);
}

#[cfg(unix)]
#[test]
fn un_directorio_existente_se_ajusta_a_0700() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("aether-prueba-ex-{}", std::process::id()));
    let dir = base.join("aether");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    aether_app::rutas::crear_directorio(&dir).unwrap();
    let modo = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    std::fs::remove_dir_all(&base).unwrap();
    assert_eq!(modo, 0o700);
}
