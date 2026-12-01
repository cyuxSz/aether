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

/// Únicas variables `GIT_*` que se heredan: SSH, askpass, identidad y ubicación de la config
/// global/sistema. Cualquier otra `GIT_*` (redirección de repo, índice u objetos, config
/// inyectada, `GIT_EXEC_PATH`, `GIT_LITERAL_PATHSPECS`, fechas, ...) se descarta.
const GIT_PERMITIDAS: [&str; 11] = [
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_ASKPASS",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

fn variable_bloqueada(mayus: &str) -> bool {
    mayus.starts_with("GIT_") && !GIT_PERMITIDAS.contains(&mayus)
}

/// Entorno que se pasa a git: las variables heredadas sin las `GIT_*` que no estén en
/// `GIT_PERMITIDAS` (nombre comparado sin distinguir mayúsculas). Las que no son `GIT_*` pasan.
pub(crate) fn entorno_git(
    heredado: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    heredado
        .into_iter()
        .filter(|(clave, _)| !variable_bloqueada(&clave.to_string_lossy().to_ascii_uppercase()))
        .collect()
}

/// Ejecuta `programa` en `dir` con una lista blanca de variables `GIT_*` heredadas: solo
/// se conservan las de `GIT_PERMITIDAS`; el resto se quita del entorno.
/// La config global y de sistema del usuario se respeta a propósito (es su entorno): por eso
/// se conservan `GIT_CONFIG_GLOBAL/SYSTEM/NOSYSTEM` y la identidad `GIT_AUTHOR_*` /
/// `GIT_COMMITTER_*` (sin las fechas).
/// Fija `GIT_TERMINAL_PROMPT=0` y, si se da, `GIT_INDEX_FILE` al índice temporal (después de
/// quitar las heredadas). Fija también `LC_ALL=C` y `LANGUAGE` vacío: los mensajes de git que
/// el código interpreta (p. ej. "cannot lock ref") no dependen del idioma del usuario.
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
    cmd.env_clear().envs(entorno_git(std::env::vars_os()));
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANGUAGE", "");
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

#[cfg(test)]
mod pruebas_entorno {
    use super::*;

    fn par(k: &str) -> (OsString, OsString) {
        (OsString::from(k), OsString::from("v"))
    }

    #[test]
    fn entorno_git_aplica_la_lista_blanca() {
        let descartadas = [
            "GIT_EXEC_PATH",
            "GIT_LITERAL_PATHSPECS",
            "GIT_PROXY_COMMAND",
            "GIT_EXTERNAL_DIFF",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_DIR",
            "git_dir",
        ];
        let conservadas = [
            "GIT_CONFIG_GLOBAL",
            "GIT_SSH_COMMAND",
            "GIT_AUTHOR_NAME",
            "git_ssh_command",
            "PATH",
            "HOME",
        ];
        let entrada: Vec<_> = descartadas
            .iter()
            .chain(&conservadas)
            .map(|k| par(k))
            .collect();
        let salida: Vec<OsString> = entorno_git(entrada).into_iter().map(|(k, _)| k).collect();
        for k in descartadas {
            assert!(
                !salida.contains(&OsString::from(k)),
                "{k} debía descartarse"
            );
        }
        for k in conservadas {
            assert!(salida.contains(&OsString::from(k)), "{k} debía conservarse");
        }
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
