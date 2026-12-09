use std::ffi::{OsStr, OsString};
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
///
/// `GIT_SSH`, `GIT_SSH_COMMAND` y `GIT_ASKPASS` se heredan a propósito para usar las
/// credenciales del usuario; por eso el entorno del proceso padre es una frontera de
/// confianza: quien lo controla puede hacer que git ejecute un programa arbitrario.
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

/// Variables `GIT_*` que fija el propio crate después de limpiar el entorno heredado: el
/// índice temporal y, si se aíslan los objetos, el directorio de objetos temporal con el del
/// repo como alterno. Nunca se toman del entorno heredado.
#[derive(Default)]
pub(crate) struct EntornoPropio<'a> {
    pub(crate) indice: Option<&'a Path>,
    pub(crate) objetos: Option<&'a Path>,
    pub(crate) alternos: Option<&'a OsStr>,
}

/// `CREATE_NO_WINDOW`: git y gh no abren ventana de consola cuando el host es
/// una app sin consola (subsistema GUI).
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Flags de creación que se aplican a cada comando en Windows.
#[cfg(windows)]
fn flags_creacion() -> u32 {
    CREATE_NO_WINDOW
}

/// Ejecuta `programa` en `dir` con una lista blanca de variables `GIT_*` heredadas: solo
/// se conservan las de `GIT_PERMITIDAS`; el resto se quita del entorno.
/// La config global y de sistema del usuario se respeta a propósito (es su entorno): por eso
/// se conservan `GIT_CONFIG_GLOBAL/SYSTEM/NOSYSTEM` y la identidad `GIT_AUTHOR_*` /
/// `GIT_COMMITTER_*` (sin las fechas).
/// Con git desactiva siempre los hooks del repositorio (ver `ruta_sin_hooks`).
/// Fija `GIT_TERMINAL_PROMPT=0` y las variables de `EntornoPropio` (después de quitar las
/// heredadas). Fija también `LC_ALL=C` y `LANGUAGE` vacío: los mensajes de git que
/// el código interpreta (p. ej. "cannot lock ref") no dependen del idioma del usuario.
/// Devuelve stdout en bytes; si falla, `GitError::Comando` con stderr (o stdout si stderr
/// está vacío).
pub(crate) fn ejecutar_bytes(
    programa: &str,
    dir: &Path,
    argumentos: &[OsString],
    propio: &EntornoPropio,
) -> Result<Vec<u8>, GitError> {
    let mut cmd = Command::new(programa);
    if programa == "git" {
        let mut hooks = OsString::from("core.hooksPath=");
        hooks.push(ruta_sin_hooks()?);
        cmd.arg("-c").arg(hooks);
        cmd.args(["-c", "core.quotePath=false"]);
        if propio.indice.is_some() {
            // Con un índice temporal git no debe escribir `sharedindex.*` en el .git real ni
            // expirar el índice compartido que usa el índice del usuario.
            cmd.args([
                "-c",
                "core.splitIndex=false",
                "-c",
                "splitIndex.sharedIndexExpire=never",
            ]);
        }
    }
    cmd.args(argumentos).current_dir(dir).stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, flags_creacion());
    cmd.env_clear().envs(entorno_git(std::env::vars_os()));
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANGUAGE", "");
    if let Some(i) = propio.indice {
        cmd.env("GIT_INDEX_FILE", i);
    }
    if let Some(o) = propio.objetos {
        cmd.env("GIT_OBJECT_DIRECTORY", o);
    }
    if let Some(a) = propio.alternos {
        cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", a);
    }
    let salida = cmd.output()?;
    if salida.status.success() {
        return Ok(salida.stdout);
    }
    let mut stderr = String::from_utf8_lossy(&salida.stderr).trim().to_string();
    if stderr.is_empty() {
        stderr = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    }
    let resumen: Vec<String> = argumentos
        .iter()
        .take(2)
        .map(|a| redactar_argumento(&a.to_string_lossy()))
        .collect();
    Err(GitError::Comando {
        comando: format!("{programa} {}", resumen.join(" ")),
        codigo: salida.status.code(),
        stderr,
    })
}

/// Ruta que se pasa como `core.hooksPath` para que git no encuentre ningún hook: ni los de
/// `.git/hooks` ni los de un `core.hooksPath` configurado en el repo (la opción `-c` de la línea
/// de comandos tiene prioridad sobre la config del repo y se propaga a los subprocesos de git).
///
/// La ruta está fuera de cualquier árbol de trabajo y nunca puede existir como directorio:
/// - Unix: `/dev/null`, un dispositivo de caracteres; `/dev/null/<hook>` no puede existir.
/// - Otras plataformas: `<ejecutable actual>/sin-hooks`; el ejecutable en curso es un archivo
///   regular que el sistema no deja reemplazar mientras corre, así que no puede tener hijos.
pub(crate) fn ruta_sin_hooks() -> Result<&'static OsStr, GitError> {
    #[cfg(unix)]
    {
        Ok(OsStr::new("/dev/null"))
    }
    #[cfg(not(unix))]
    {
        use std::sync::OnceLock;
        static RUTA: OnceLock<Option<PathBuf>> = OnceLock::new();
        RUTA.get_or_init(|| {
            std::env::current_exe()
                .ok()
                .map(|exe| exe.join("sin-hooks"))
        })
        .as_deref()
        .map(Path::as_os_str)
        .ok_or_else(|| {
            GitError::Salida("no se pudo determinar la ruta para desactivar los hooks".into())
        })
    }
}

/// Oculta el valor de las opciones `--message=`, `--title=` y `--body=` para que el texto
/// del usuario no aparezca en el resumen del error.
fn redactar_argumento(a: &str) -> String {
    for prefijo in ["--message=", "--title=", "--body="] {
        if a.starts_with(prefijo) {
            return format!("{prefijo}…");
        }
    }
    a.to_string()
}

/// Como `ejecutar_bytes` pero con stdout decodificado de forma lossy (texto sin rutas).
pub(crate) fn ejecutar(
    programa: &str,
    dir: &Path,
    argumentos: &[OsString],
    propio: &EntornoPropio,
) -> Result<String, GitError> {
    let bytes = ejecutar_bytes(programa, dir, argumentos, propio)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn git(dir: &Path, argumentos: &[OsString]) -> Result<String, GitError> {
    ejecutar("git", dir, argumentos, &EntornoPropio::default())
}

/// Stdout de git en bytes, sin pérdida (para salidas con rutas).
pub(crate) fn git_bytes(dir: &Path, argumentos: &[OsString]) -> Result<Vec<u8>, GitError> {
    ejecutar_bytes("git", dir, argumentos, &EntornoPropio::default())
}

pub(crate) fn git_con_indice(
    dir: &Path,
    indice: &Path,
    argumentos: &[OsString],
) -> Result<String, GitError> {
    let propio = EntornoPropio {
        indice: Some(indice),
        ..EntornoPropio::default()
    };
    ejecutar("git", dir, argumentos, &propio)
}

/// Bytes de una ruta emitida por git a `PathBuf` sin pérdida. En Unix son los bytes tal cual;
/// en otras plataformas git emite UTF-8 y una secuencia inválida es un error.
pub(crate) fn bytes_a_ruta(bytes: &[u8]) -> Result<PathBuf, GitError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|_| GitError::Salida("ruta que no es UTF-8 válido".into()))
    }
}

/// Codifica una ruta como una única entrada de `GIT_ALTERNATE_OBJECT_DIRECTORIES`. Git acepta
/// entradas entre comillas estilo C, así que la ruta puede contener el separador (`:` en Unix)
/// sin partirse. Se escapan `"`, `\\`, los bytes de control y los no ASCII (en octal), de modo
/// que los bytes crudos de la ruta se conservan.
pub(crate) fn codificar_alterno(ruta: &Path) -> OsString {
    #[cfg(unix)]
    let bytes: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt;
        ruta.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes: Vec<u8> = ruta.to_string_lossy().into_owned().into_bytes();
    let mut salida = String::from("\"");
    for b in bytes {
        match b {
            b'"' => salida.push_str("\\\""),
            b'\\' => salida.push_str("\\\\"),
            0x20..=0x7e => salida.push(char::from(b)),
            _ => salida.push_str(&format!("\\{b:03o}")),
        }
    }
    salida.push('"');
    OsString::from(salida)
}

/// Índice temporal en un directorio privado propio; se borra siempre al soltarse.
pub(crate) struct IndiceTemporal {
    dir: PathBuf,
    archivo: PathBuf,
    objetos: PathBuf,
    alternos: Option<OsString>,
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
                    let objetos = dir.join("objetos");
                    return Ok(Self {
                        dir,
                        archivo,
                        objetos,
                        alternos: None,
                    });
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

    /// Redirige los objetos nuevos a un directorio propio (se borra con el índice) y deja el
    /// directorio de objetos del repo como alterno de solo lectura.
    pub(crate) fn aislar_objetos(&mut self, objetos_repo: &Path) -> Result<(), GitError> {
        crear_dir_privado(&self.objetos)?;
        self.alternos = Some(codificar_alterno(objetos_repo));
        Ok(())
    }

    /// Ejecuta git con este índice y, si se aislaron, con los objetos temporales.
    pub(crate) fn git(&self, dir: &Path, argumentos: &[OsString]) -> Result<String, GitError> {
        ejecutar("git", dir, argumentos, &self.propio())
    }

    pub(crate) fn git_bytes(
        &self,
        dir: &Path,
        argumentos: &[OsString],
    ) -> Result<Vec<u8>, GitError> {
        ejecutar_bytes("git", dir, argumentos, &self.propio())
    }

    fn propio(&self) -> EntornoPropio<'_> {
        EntornoPropio {
            indice: Some(&self.archivo),
            objetos: self.alternos.as_ref().map(|_| self.objetos.as_path()),
            alternos: self.alternos.as_deref(),
        }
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

    #[cfg(windows)]
    #[test]
    fn git_se_lanza_sin_ventana_de_consola() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        assert_ne!(flags_creacion() & CREATE_NO_WINDOW, 0);
    }

    #[test]
    fn redacta_el_valor_de_message_title_y_body() {
        assert_eq!(redactar_argumento("--message=secreto"), "--message=…");
        assert_eq!(redactar_argumento("--title=t"), "--title=…");
        assert_eq!(redactar_argumento("--body=b"), "--body=…");
        assert_eq!(redactar_argumento("commit"), "commit");
    }

    #[test]
    fn codifica_alternos_con_comillas_estilo_c() {
        assert_eq!(codificar_alterno(Path::new("/a/b")), "\"/a/b\"");
        assert_eq!(codificar_alterno(Path::new("/a:b")), "\"/a:b\"");
        assert_eq!(codificar_alterno(Path::new("/a\"b")), "\"/a\\\"b\"");
        assert_eq!(codificar_alterno(Path::new("/a\\b")), "\"/a\\\\b\"");
        assert_eq!(codificar_alterno(Path::new("/ñ\t")), "\"/\\303\\261\\011\"");
    }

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
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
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
