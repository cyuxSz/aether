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

/// Ejecuta `programa` en `dir` con entorno limpio de variables de git heredadas.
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
    cmd.args(argumentos)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0");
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
            match std::fs::create_dir(&dir) {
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
