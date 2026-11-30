use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::GitError;

/// Construye un arreglo de `OsString` de argumentos.
macro_rules! args {
    ($($x:expr),* $(,)?) => { [$(::std::ffi::OsString::from($x)),*] };
}
pub(crate) use args;

/// Variables `GIT_*` heredadas que se conservan: configuración legítima de credenciales.
const GIT_CONSERVADAS: [&str; 3] = ["GIT_SSH", "GIT_SSH_COMMAND", "GIT_ASKPASS"];

/// Ejecuta `programa` en `dir` quitando del entorno heredado todas las variables `GIT_*`
/// (config inyectada, GIT_DIR, GIT_WORK_TREE, directorios de objetos, etc.) salvo
/// `GIT_SSH`, `GIT_SSH_COMMAND` y `GIT_ASKPASS`; fija `GIT_TERMINAL_PROMPT=0` y, si se da,
/// `GIT_INDEX_FILE` al índice temporal.
/// Devuelve stdout; si falla, `GitError::Comando` con stderr (o stdout si stderr está vacío).
pub(crate) fn ejecutar(
    programa: &str,
    dir: &Path,
    argumentos: &[OsString],
    indice: Option<&Path>,
) -> Result<String, GitError> {
    let mut cmd = Command::new(programa);
    if programa == "git" {
        cmd.args(["-c", "core.quotePath=false"]);
    }
    cmd.args(argumentos).current_dir(dir).stdin(Stdio::null());
    for (clave, _) in std::env::vars_os() {
        let mayus = clave.to_string_lossy().to_ascii_uppercase();
        if mayus.starts_with("GIT_") && !GIT_CONSERVADAS.contains(&mayus.as_str()) {
            cmd.env_remove(&clave);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(i) = indice {
        cmd.env("GIT_INDEX_FILE", i);
    }
    let salida = cmd.output()?;
    let stdout = String::from_utf8_lossy(&salida.stdout).into_owned();
    if salida.status.success() {
        return Ok(stdout);
    }
    let mut stderr = String::from_utf8_lossy(&salida.stderr).trim().to_string();
    if stderr.is_empty() {
        stderr = stdout.trim().to_string();
    }
    let resumen: Vec<String> = argumentos
        .iter()
        .take(2)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    Err(GitError::Comando {
        comando: format!("{programa} {}", resumen.join(" ")),
        codigo: salida.status.code(),
        stderr,
    })
}

pub(crate) fn git(dir: &Path, argumentos: &[OsString]) -> Result<String, GitError> {
    ejecutar("git", dir, argumentos, None)
}

pub(crate) fn git_con_indice(
    dir: &Path,
    indice: &Path,
    argumentos: &[OsString],
) -> Result<String, GitError> {
    ejecutar("git", dir, argumentos, Some(indice))
}

/// Índice temporal en un directorio privado propio; se borra siempre al soltarse.
pub(crate) struct IndiceTemporal {
    dir: PathBuf,
    archivo: PathBuf,
}

/// Crea el directorio (no recursivo); en Unix con permisos 0700.
fn crear_dir_privado(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(dir)
    }
}

static CONTADOR: AtomicU64 = AtomicU64::new(0);

impl IndiceTemporal {
    pub(crate) fn nuevo() -> Result<Self, GitError> {
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let n = CONTADOR.fetch_add(1, Ordering::Relaxed);
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = base.join(format!("aether-git-{}-{n}-{t}", std::process::id()));
            match crear_dir_privado(&dir) {
                Ok(()) => {
                    let archivo = dir.join("indice");
                    return Ok(Self { dir, archivo });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(GitError::Salida(
            "no se pudo crear el índice temporal".into(),
        ))
    }

    pub(crate) fn ruta(&self) -> &Path {
        &self.archivo
    }
}

impl Drop for IndiceTemporal {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(all(test, unix))]
mod pruebas {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn indice_temporal_es_privado_0700() {
        let t = IndiceTemporal::nuevo().unwrap();
        let modo = std::fs::metadata(t.ruta().parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(modo & 0o777, 0o700);
    }
}
