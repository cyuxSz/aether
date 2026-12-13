//! Avisos de recursos del equipo (memoria, disco y carga) bajo demanda: no hay hilos ni
//! temporizadores, solo se lee el sistema cuando se pide.

use std::path::Path;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Umbrales de aviso. Memoria y disco en bytes libres; carga = carga media de 1 min por núcleo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Umbrales {
    pub memoria_justa: u64,
    pub memoria_critica: u64,
    pub disco_justo: u64,
    pub disco_critico: u64,
    pub carga_justa: f64,
    pub carga_critica: f64,
}

impl Default for Umbrales {
    fn default() -> Self {
        Self {
            memoria_justa: 2 * GIB,
            memoria_critica: 512 * MIB,
            disco_justo: 5 * GIB,
            disco_critico: GIB,
            carga_justa: 1.0,
            carga_critica: 2.0,
        }
    }
}

/// Lecturas puntuales; `None` si la métrica no está disponible.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Lecturas {
    pub memoria_libre: Option<u64>,
    pub disco_libre: Option<u64>,
    pub carga: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NivelRecursos {
    Ok,
    Justo,
    Critico,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recurso {
    Memoria,
    Disco,
    Carga,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AvisoRecursos {
    pub nivel: NivelRecursos,
    pub recurso: Option<Recurso>,
    pub motivo: String,
}

/// Origen de las lecturas; permite inyectar valores en pruebas.
pub trait FuenteRecursos {
    fn memoria_libre(&self) -> Option<u64>;
    fn disco_libre(&self, ruta: &Path) -> Option<u64>;
    fn carga(&self) -> Option<f64>;
}

/// Fuente real del sistema, sin estado.
pub struct Sistema;

impl FuenteRecursos for Sistema {
    fn memoria_libre(&self) -> Option<u64> {
        #[cfg(target_os = "linux")]
        {
            parsear_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            memoria_sysinfo()
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            None
        }
    }

    fn disco_libre(&self, ruta: &Path) -> Option<u64> {
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let s = nix::sys::statvfs::statvfs(ruta).ok()?;
            // El ancho de estos campos cambia según la plataforma.
            #[allow(clippy::useless_conversion)]
            let bloques: u64 = s.blocks_available().into();
            #[allow(clippy::useless_conversion)]
            let fragmento: u64 = s.fragment_size().into();
            Some(bloques.saturating_mul(fragmento))
        }
        #[cfg(target_os = "macos")]
        {
            disco_sysinfo(ruta)
        }
        #[cfg(windows)]
        {
            disco_sysinfo(ruta)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = ruta;
            None
        }
    }

    fn carga(&self) -> Option<f64> {
        #[cfg(target_os = "linux")]
        {
            let nucleos = std::thread::available_parallelism().ok()?.get();
            parsear_loadavg(&std::fs::read_to_string("/proc/loadavg").ok()?, nucleos)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn memoria_sysinfo() -> Option<u64> {
    let mut sistema = sysinfo::System::new();
    sistema.refresh_memory();
    Some(sistema.available_memory())
}

#[cfg(any(windows, target_os = "macos"))]
fn disco_sysinfo(ruta: &Path) -> Option<u64> {
    let ruta = std::fs::canonicalize(ruta).ok()?;
    let discos = sysinfo::Disks::new_with_refreshed_list();
    let montajes: Vec<(&Path, u64)> = discos
        .list()
        .iter()
        .map(|d| (d.mount_point(), d.available_space()))
        .collect();
    disco_de_ruta(&montajes, &ruta)
}

/// Espacio libre del montaje mas especifico que contiene la ruta.
#[cfg(any(windows, target_os = "macos", test))]
fn disco_de_ruta(montajes: &[(&Path, u64)], ruta: &Path) -> Option<u64> {
    let ruta = quitar_prefijo_verbatim(ruta);
    montajes
        .iter()
        .filter(|(m, _)| ruta.starts_with(quitar_prefijo_verbatim(m)))
        .max_by_key(|(m, _)| m.components().count())
        .map(|(_, libre)| *libre)
}

/// Quita el prefijo verbatim que anade `canonicalize` en Windows.
#[cfg(any(windows, target_os = "macos", test))]
fn quitar_prefijo_verbatim(ruta: &Path) -> std::path::PathBuf {
    let texto = ruta.to_string_lossy();
    match texto.strip_prefix(r"\\?\") {
        Some(resto) => std::path::PathBuf::from(resto),
        None => ruta.to_path_buf(),
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

fn nivel_bytes(libre: u64, justo: u64, critico: u64) -> NivelRecursos {
    if libre <= critico {
        NivelRecursos::Critico
    } else if libre <= justo {
        NivelRecursos::Justo
    } else {
        NivelRecursos::Ok
    }
}

/// Evalúa las lecturas contra los umbrales. Gana el recurso peor; a igual nivel,
/// memoria, luego disco, luego carga.
pub fn evaluar(lecturas: &Lecturas, umbrales: &Umbrales) -> AvisoRecursos {
    let mut candidatos: Vec<(NivelRecursos, Recurso, String)> = Vec::new();
    if let Some(libre) = lecturas.memoria_libre {
        let n = nivel_bytes(libre, umbrales.memoria_justa, umbrales.memoria_critica);
        candidatos.push((
            n,
            Recurso::Memoria,
            format!("queda poca memoria libre: {}", gib(libre)),
        ));
    }
    if let Some(libre) = lecturas.disco_libre {
        let n = nivel_bytes(libre, umbrales.disco_justo, umbrales.disco_critico);
        candidatos.push((
            n,
            Recurso::Disco,
            format!("queda poco espacio en disco: {}", gib(libre)),
        ));
    }
    if let Some(carga) = lecturas.carga.filter(|c| c.is_finite() && *c >= 0.0) {
        let n = if carga >= umbrales.carga_critica {
            NivelRecursos::Critico
        } else if carga >= umbrales.carga_justa {
            NivelRecursos::Justo
        } else {
            NivelRecursos::Ok
        };
        candidatos.push((
            n,
            Recurso::Carga,
            format!("carga alta del equipo: {carga:.2} por núcleo"),
        ));
    }
    let mut mejor: Option<(NivelRecursos, Recurso, String)> = None;
    for c in candidatos {
        if c.0 > NivelRecursos::Ok && mejor.as_ref().is_none_or(|m| c.0 > m.0) {
            mejor = Some(c);
        }
    }
    match mejor {
        Some((nivel, recurso, motivo)) => AvisoRecursos {
            nivel,
            recurso: Some(recurso),
            motivo,
        },
        None => AvisoRecursos {
            nivel: NivelRecursos::Ok,
            recurso: None,
            motivo: String::new(),
        },
    }
}

/// Consulta cada métrica una vez; la ruta se pasa tal cual a `disco_libre`.
pub fn leer_recursos<F: FuenteRecursos + ?Sized>(fuente: &F, ruta: &Path) -> Lecturas {
    Lecturas {
        memoria_libre: fuente.memoria_libre(),
        disco_libre: fuente.disco_libre(ruta),
        carga: fuente.carga(),
    }
}

pub fn consultar_recursos(ruta: &Path, umbrales: &Umbrales) -> AvisoRecursos {
    evaluar(&leer_recursos(&Sistema, ruta), umbrales)
}

/// `MemAvailable` de `/proc/meminfo` en bytes.
pub fn parsear_meminfo(texto: &str) -> Option<u64> {
    let resto = texto
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))?;
    let kb: u64 = resto.split_whitespace().next()?.parse().ok()?;
    kb.checked_mul(1024)
}

/// Carga media de 1 min de `/proc/loadavg` dividida entre los núcleos.
pub fn parsear_loadavg(texto: &str, nucleos: usize) -> Option<f64> {
    if nucleos == 0 {
        return None;
    }
    let carga: f64 = texto.split_whitespace().next()?.parse().ok()?;
    Some(carga / nucleos as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disco_de_ruta_elige_el_montaje_mas_especifico() {
        let montajes = [
            (Path::new("/"), 1),
            (Path::new("/datos"), 2),
            (Path::new("/otro"), 3),
        ];
        assert_eq!(disco_de_ruta(&montajes, Path::new("/datos/p/x")), Some(2));
        assert_eq!(disco_de_ruta(&montajes, Path::new("/usr")), Some(1));
        assert_eq!(disco_de_ruta(&[], Path::new("/usr")), None);
    }

    #[cfg(windows)]
    #[test]
    fn disco_de_ruta_ignora_el_prefijo_verbatim() {
        let montajes = [(Path::new(r"C:\"), 7), (Path::new(r"D:\"), 9)];
        assert_eq!(
            disco_de_ruta(&montajes, Path::new(r"\\?\D:\proyecto")),
            Some(9)
        );
    }

    #[cfg(windows)]
    #[test]
    fn sistema_lee_memoria_y_disco_en_windows() {
        let tmp = std::env::temp_dir();
        assert!(Sistema.memoria_libre().is_some());
        assert!(Sistema.disco_libre(&tmp).is_some());
    }
}
