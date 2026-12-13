//! Detección de CLIs instalados: búsqueda pasiva y consulta explícita de versión.

use std::path::{Path, PathBuf};
use std::time::Duration;

use aether_procesos::{Linea, Spec, lanzar};

use super::manifiesto::{Catalogo, Manifiesto};

const EXTENSIONES_PERMITIDAS: [&str; 4] = [".exe", ".cmd", ".bat", ".com"];
const BASES: [&str; 5] = [
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMFILES",
    "USERPROFILE",
    "HOME",
];
const MAX_LINEAS_VERSION: usize = 5;
const MAX_BYTES_VERSION: usize = 4096;
const MAX_LONGITUD_VERSION: usize = 64;

/// Dónde buscar ejecutables.
#[derive(Clone, Debug, Default)]
pub struct EntornoBusqueda {
    /// Directorios del `PATH`, en orden.
    pub path: Vec<PathBuf>,
    /// Extensiones ejecutables (con punto); solo se usan en Windows.
    pub extensiones: Vec<String>,
    /// Variables base (`LOCALAPPDATA`, ...) con su valor.
    pub bases: Vec<(String, PathBuf)>,
}

impl EntornoBusqueda {
    /// Lee `PATH`, `PATHEXT` (Windows) y las bases permitidas del proceso actual.
    pub fn del_sistema() -> Self {
        let path = std::env::var_os("PATH")
            .map(|p| {
                std::env::split_paths(&p)
                    .filter(|d| d.is_absolute())
                    .collect()
            })
            .unwrap_or_default();

        let extensiones = if cfg!(windows) {
            let crudo =
                std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_owned());
            crudo
                .split(';')
                .map(str::trim)
                .filter(|e| extension_permitida(e))
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };

        let bases = BASES
            .iter()
            .filter_map(|n| {
                let v = PathBuf::from(std::env::var_os(n)?);
                v.is_absolute().then(|| ((*n).to_owned(), v))
            })
            .collect();

        EntornoBusqueda {
            path,
            extensiones,
            bases,
        }
    }
}

fn extension_permitida(e: &str) -> bool {
    EXTENSIONES_PERMITIDAS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(e))
}

/// Agente encontrado en el sistema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgenteDetectado {
    pub id: String,
    pub ruta: PathBuf,
    pub version: Option<String>,
}

fn es_ejecutable(ruta: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(ruta) else {
        return false;
    };
    meta.is_file() && tiene_permiso_ejecucion(&meta)
}

#[cfg(unix)]
fn tiene_permiso_ejecucion(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn tiene_permiso_ejecucion(_meta: &std::fs::Metadata) -> bool {
    true
}

fn buscar_en_dir(dir: &Path, nombre: &str, entorno: &EntornoBusqueda) -> Option<PathBuf> {
    if !dir.is_absolute() {
        return None;
    }
    if cfg!(windows) {
        entorno
            .extensiones
            .iter()
            .filter(|e| extension_permitida(e))
            .map(|e| dir.join(format!("{nombre}{e}")))
            .find(|c| es_ejecutable(c))
    } else {
        let c = dir.join(nombre);
        es_ejecutable(&c).then_some(c)
    }
}

fn buscar(m: &Manifiesto, entorno: &EntornoBusqueda) -> Option<PathBuf> {
    for dir in &entorno.path {
        for nombre in &m.ejecutables {
            if let Some(r) = buscar_en_dir(dir, nombre, entorno) {
                return Some(r);
            }
        }
    }
    for u in &m.ubicaciones {
        for (base, raiz) in &entorno.bases {
            if *base != u.base || !raiz.is_absolute() {
                continue;
            }
            let dir = u.ruta.iter().fold(raiz.clone(), |acc, s| acc.join(s));
            for nombre in &m.ejecutables {
                if let Some(r) = buscar_en_dir(&dir, nombre, entorno) {
                    return Some(r);
                }
            }
        }
    }
    None
}

/// Busca los agentes del catálogo sin ejecutar nada.
pub fn detectar(catalogo: &Catalogo, entorno: &EntornoBusqueda) -> Vec<AgenteDetectado> {
    catalogo
        .agentes()
        .iter()
        .filter_map(|m| {
            buscar(m, entorno).map(|ruta| AgenteDetectado {
                id: m.id.clone(),
                ruta,
                version: None,
            })
        })
        .collect()
}

/// Como [`detectar`], pero ejecuta el flag de versión declarado de cada agente
/// con un `plazo` por agente. Los fallos solo dejan `version: None`.
pub async fn detectar_con_version(
    catalogo: &Catalogo,
    entorno: &EntornoBusqueda,
    plazo: Duration,
) -> Vec<AgenteDetectado> {
    let mut resultado = detectar(catalogo, entorno);
    for d in &mut resultado {
        let args = catalogo
            .obtener(&d.id)
            .and_then(|m| m.argumentos_version.as_ref());
        if let Some(args) = args {
            d.version = consultar_version(&d.ruta, args, plazo).await;
        }
    }
    resultado
}

async fn consultar_version(ruta: &Path, args: &[String], plazo: Duration) -> Option<String> {
    let spec = Spec::new(ruta)
        .args(args)
        .max_bytes_linea(MAX_BYTES_VERSION)
        .capacidad_stderr(MAX_BYTES_VERSION);
    let mut proceso = lanzar(spec).ok()?;
    let _ = proceso.cerrar_stdin().await;

    let leer = async {
        let mut texto = String::new();
        for _ in 0..MAX_LINEAS_VERSION {
            if texto.len() >= MAX_BYTES_VERSION {
                break;
            }
            match proceso.siguiente_linea().await {
                Some(Linea::Cruda(l)) => texto.push_str(&l),
                Some(Linea::Json(v)) => texto.push_str(&v.to_string()),
                Some(Linea::Truncada { .. }) => {}
                None => break,
            }
            texto.push('\n');
        }
        let fin = proceso.esperar().await.ok()?;
        if !fin.exito() {
            return None;
        }
        parsear_version(&texto).or_else(|| parsear_version(&proceso.stderr_reciente()))
    };

    match tokio::time::timeout(plazo, leer).await {
        Ok(v) => v,
        Err(_) => {
            let _ = proceso.cancelar().await;
            None
        }
    }
}

/// Primer token con forma de versión (`v?\d+(\.\d+)+([-+][0-9A-Za-z.]+)?`), sin la `v`.
pub fn parsear_version(texto: &str) -> Option<String> {
    texto.split_whitespace().find_map(version_en_token)
}

fn version_en_token(token: &str) -> Option<String> {
    let t = token.strip_prefix('v').unwrap_or(token);
    let b = t.as_bytes();
    let digitos = |desde: usize| b[desde..].iter().take_while(|c| c.is_ascii_digit()).count();

    let mut i = digitos(0);
    if i == 0 {
        return None;
    }
    let mut grupos = 0;
    while i < b.len() && b[i] == b'.' {
        let n = digitos(i + 1);
        if n == 0 {
            break;
        }
        i += 1 + n;
        grupos += 1;
    }
    if grupos == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        let n = b[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == b'.')
            .count();
        if n > 0 {
            i += 1 + n;
        }
    }
    (i <= MAX_LONGITUD_VERSION).then(|| t[..i].to_owned())
}
